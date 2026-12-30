// Cranelift JIT for the build-time classical functions of a lowered module (docs/design/qx-jit.md).
// A function is compiled when it only handles `int`, `double`, `boolean`, `String`, array, struct,
// enum, interface and `List`/`Map`/`Random` values and only calls such functions (directly or
// through an interface), `println` or `std`; everything
// else stays in the IR interpreter. Reference values are owned `Rc<Value>` pointers whose
// operations run the IR interpreter's own code (`exec::heap_inst`) through `qx_heap`. Native code charges the same steps
// at the same points as the interpreter (a fast inline check, else `Machine::charge_all` through
// `qx_charge`), checks the call depth like `Machine::enter_call`, and reports the interpreter's
// diagnostics, so results, errors and budget usage are identical.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{self as cl, types, AbiParam, InstBuilder, MemFlagsData};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId as ClId, Linkage, Module as _};

use super::ast::{Arith, BinOp, FmtPiece, Num, Ty, UnOp};
use super::diag::{Code, Diagnostic, Span};
use super::features::{self, HeapMode};
use super::interp::Value;
use std::borrow::Cow;
use std::rc::Rc;

use super::ir::exec::{heap_inst, Frame, Native, Traced};
use super::ir::objects::Objects;
use super::ir::ranges;
use super::ir::{BlockId, Const, Func, FuncId, Inst, IrTy, Module, Reg, Term};
use super::machine::{coerce, internal, Machine, R, STR_BYTE_STEPS};
use super::msg;
use super::pure;
use super::stack;
use super::stdlib::HostValue;

mod calls;
mod checks;
mod compile;
mod flat;
mod gen;
mod inline;
mod layout;
#[cfg(test)]
mod tests;
mod traced;
mod values;

pub use checks::jitable;
#[cfg(test)]
use checks::supported;
use checks::{
    borrowed_loads, borrowed_parts, builds_directly, callees_of, cl_ty, defined, dyn_candidates,
    element_sets, heap_operands, math_call, moved_regs, owned_refs, read_regs, use_counts,
    MAX_SSA_REFS, MAX_VALUES,
};
use compile::Entry;
pub use compile::Jit;
#[cfg(test)]
pub use compile::{set_hot_calls, DEFAULT_HOT_CALLS};
use gen::{stack_slot, Gen};
use traced::Traces;
use values::{elem_kind, field_ty, narrow, SlotCache};

// What native code shares with the runtime. Field offsets are used by the generated code.
#[repr(C)]
struct Ctx {
    steps: u64,
    next_poll: u64,
    max_steps: u64,
    depth: u64,
    // Return value of the last call: `i64`, `f64` bits, or a `boolean` in the low byte.
    ret: u64,
    rt: *mut Rt,
    // On the traced heap (`traced`), the two parts of its `View`.
    marking: *const u8,
    sizes: *mut u8,
    // `Machine::floor`.
    floor: u64,
}

const STEPS: i32 = 0;
const NEXT_POLL: i32 = 8;
const MAX_STEPS: i32 = 16;
const DEPTH: i32 = 24;
const RET: i32 = 32;
const MARKING: i32 = 48;
const SIZES: i32 = 56;
const FLOOR: i32 = 64;
const _: () = assert!(
    std::mem::offset_of!(Ctx, marking) == MARKING as usize
        && std::mem::offset_of!(Ctx, floor) == FLOOR as usize
        && std::mem::offset_of!(Ctx, sizes) == SIZES as usize
);

// Runtime state for the helpers, valid during one native call.
struct Rt {
    machine: *mut Machine<'static>,
    charges: *const Vec<ChargeSite>,
    fails: *const Vec<Diagnostic>,
    maths: *const Vec<MathSite>,
    heaps: *const Vec<HeapSite>,
    dyns: *const Vec<DynSite>,
    err: Option<Diagnostic>,
    // On the traced heap (`traced`): the heap, the interpreter's frames, and an address above
    // every frame of the native call.
    objects: *mut Objects,
    frames: *const [Frame],
    top: usize,
}

// One call through an interface value (`CallDyn`): the receiver types that have the method, in
// the order of the branches native code jumps to.
struct DynSite {
    types: Vec<Ty>,
}

// One instruction on reference values run by `qx_heap`: its operand registers (and their
// types), in the order native code stores their words, and the register it defines.
struct HeapSite {
    inst: Inst,
    regs: Vec<(Reg, IrTy)>,
    dst: Option<(Reg, IrTy)>,
    span: Span,
    // `qx_new`: which operands give their count to the new value (`moved_regs`).
    moved: Vec<bool>,
    // The type of the field a `SetField` stores to, when it keeps fewer bits than a register.
    narrows: Option<Ty>,
    // The format of a `println`, whose `fmt` is 0 here.
    formats: Vec<Vec<FmtPiece>>,
}

// One `std.math` call of native code: the function and the IR types of its arguments.
struct MathSite {
    function: String,
    args: Vec<IrTy>,
    span: Span,
}

// Most arguments a `std.math` function takes (`pow`, `atan2`, `minInt`, ...).
const MATH_ARGS: usize = 2;

// One `charge` of native code: the interpreter's `Machine::charge` calls it stands for.
struct ChargeSite {
    total: u64,
    parts: Vec<(u64, Span)>,
}

// The slow path of a charge: replays it on the machine (limit and cancellation poll included).
extern "C" fn qx_charge(ctx: *mut Ctx, site: u32) -> u8 {
    // SAFETY: native code passes the `Ctx` of the running `Jit::call`, whose `rt` points at a
    // live `Rt` and whose machine is not otherwise borrowed while native code runs.
    let ctx = unsafe { &mut *ctx };
    let rt = unsafe { &mut *ctx.rt };
    let m = unsafe { &mut *rt.machine };
    let s = unsafe { &(&*rt.charges)[site as usize] };
    m.set_budget(ctx.steps, ctx.next_poll);
    let r = m.charge_all(s.total, &s.parts);
    let (steps, next_poll, _) = m.budget();
    ctx.steps = steps;
    ctx.next_poll = next_poll;
    match r {
        Ok(()) => 0,
        Err(d) => {
            rt.err = Some(d);
            1
        }
    }
}

// A runtime error at a known site (overflow, division by zero, call depth, a trap).
extern "C" fn qx_fail(ctx: *mut Ctx, site: u32) -> u8 {
    // SAFETY: as in `qx_charge`.
    let rt = unsafe { &mut *(*ctx).rt };
    rt.err = Some(unsafe { &(&*rt.fails)[site as usize] }.clone());
    1
}

// `double` `%`, which Cranelift has no instruction for (Rust's `%` is C's `fmod`).
extern "C" fn qx_fmod(a: f64, b: f64) -> f64 {
    a % b
}

// A `std.math` call: the interpreters' `pure::math` on the argument words (`i64`, `f64` bits or
// a `boolean` in the low byte), its result in `ctx.ret`.
extern "C" fn qx_math(ctx: *mut Ctx, site: u32, a: u64, b: u64) -> u8 {
    // SAFETY: as in `qx_charge`; `maths` lives as long as the `Jit` that runs this call.
    let ctx = unsafe { &mut *ctx };
    let rt = unsafe { &mut *ctx.rt };
    let s = unsafe { &(&*rt.maths)[site as usize] };
    let vals: Vec<HostValue> = s
        .args
        .iter()
        .zip([a, b])
        .map(|(t, w)| match t {
            IrTy::F64 => HostValue::Double(f64::from_bits(w)),
            IrTy::Bool => HostValue::Bool(w & 0xff != 0),
            _ => HostValue::Int(w as i64),
        })
        .collect();
    match pure::math(&s.function, &vals, s.span) {
        Ok(HostValue::Int(n)) => ctx.ret = n as u64,
        Ok(HostValue::Double(x)) => ctx.ret = x.to_bits(),
        Ok(HostValue::Bool(v)) => ctx.ret = u64::from(v),
        Ok(_) => {
            rt.err = Some(internal(s.span));
            return 1;
        }
        Err(d) => {
            rt.err = Some(d);
            return 1;
        }
    }
    0
}

// Strings, arrays, structs, enums and `List`/`Map`/`Random`: a word holding an owned `Rc`
// pointer (0 before the first store); each variable owns one count of its value. Arrays,
// structs, enums and natives use their own `Rc` (no allocation to pass one around); a `String`
// (`Rc<str>`, two words) is boxed as an `Rc<Value>`.
const BOXED: u8 = 0;
const ARRAY: u8 = 1;
const STRUCT: u8 = 2;
const ENUM: u8 = 3;
const NATIVE: u8 = 4;

fn ref_kind(t: IrTy) -> Option<u8> {
    match t {
        // An interface value is the struct or enum value itself, boxed like a `String`: its run-time
        // type decides which method a call runs.
        IrTy::Str | IrTy::Iface(_) => Some(BOXED),
        IrTy::Array(_) => Some(ARRAY),
        IrTy::Struct(_) => Some(STRUCT),
        IrTy::Enum(_) => Some(ENUM),
        IrTy::Native(_) => Some(NATIVE),
        // `Body?` is the word of a `Body`, or 0 for `null`; the type of `null` itself is always 0.
        IrTy::Opt(id) => match Ty::Opt(id).opt() {
            Some(Ty::Error) | None => Some(STRUCT),
            Some(t) => ref_kind(IrTy::of(t)),
        },
        _ => None,
    }
}

fn nullable(t: IrTy) -> bool {
    matches!(t, IrTy::Opt(_))
}

// The type of `null` where nothing else is known.
fn only_null(t: IrTy) -> bool {
    matches!(t, IrTy::Opt(id) if Ty::Opt(id).opt() == Some(Ty::Error))
}

fn is_ref(t: IrTy) -> bool {
    ref_kind(t).is_some()
}

// `v` as a word of type `t`, a new owned pointer for a reference.
fn to_word(v: Value, t: IrTy) -> Option<u64> {
    Some(match (v, ref_kind(t)) {
        (Value::Unit, Some(_)) if nullable(t) => 0,
        (Value::Array(a), Some(ARRAY)) => Rc::into_raw(a) as u64,
        (Value::Struct(x), Some(STRUCT)) => Rc::into_raw(x) as u64,
        (Value::Enum(x), Some(ENUM)) => Rc::into_raw(x) as u64,
        (Value::Native(x), Some(NATIVE)) => Rc::into_raw(x) as u64,
        (v @ Value::Str(_), Some(BOXED)) => Rc::into_raw(Rc::new(v)) as u64,
        (v @ (Value::Struct(_) | Value::Enum(_)), Some(BOXED)) if t != IrTy::Str => {
            Rc::into_raw(Rc::new(v)) as u64
        }
        (v, None) => match (
            coerce(v, if t == IrTy::F64 { Ty::Double } else { Ty::Int }),
            t,
        ) {
            (Value::Int(n), IrTy::I64) => n as u64,
            (Value::Double(x), IrTy::F64) => x.to_bits(),
            (Value::Bool(b), IrTy::Bool) => u64::from(b),
            _ => return None,
        },
        _ => return None,
    })
}

// A new count of the `Rc` behind a nonzero word.
//
// SAFETY: `w` was made by `to_word` from an `Rc<T>` and a count of it is still owned.
unsafe fn cloned<T>(w: u64) -> Rc<T> {
    unsafe {
        Rc::increment_strong_count(w as *const T);
        Rc::from_raw(w as *const T)
    }
}

// The value of word `w` of type `t`, borrowed from native code (`None` for a null reference).
//
// SAFETY: a nonzero reference word was made by `to_word` for type `t` and is still owned.
unsafe fn from_word(w: u64, t: IrTy) -> Option<Value> {
    let kind = ref_kind(t);
    if kind.is_some() && w == 0 {
        return nullable(t).then_some(Value::Unit);
    }
    Some(unsafe {
        match (kind, t) {
            (Some(ARRAY), _) => Value::Array(cloned(w)),
            (Some(STRUCT), _) => Value::Struct(cloned(w)),
            (Some(ENUM), _) => Value::Enum(cloned(w)),
            (Some(NATIVE), _) => Value::Native(cloned(w)),
            (Some(_), _) => (*(w as *const Value)).clone(),
            (None, IrTy::I64) => Value::Int(w as i64),
            (None, IrTy::F64) => Value::Double(f64::from_bits(w)),
            (None, IrTy::Bool) => Value::Bool(w & 0xff != 0),
            (None, _) => return None,
        }
    })
}

// Takes back the value of an owned reference word of type `t`.
//
// SAFETY: `w` is a nonzero word made by `to_word` for `t` whose count the caller owns.
unsafe fn take_word(w: u64, t: IrTy) -> Option<Value> {
    Some(unsafe {
        match ref_kind(t)? {
            ARRAY => Value::Array(Rc::from_raw(w as *const _)),
            STRUCT => Value::Struct(Rc::from_raw(w as *const _)),
            ENUM => Value::Enum(Rc::from_raw(w as *const _)),
            NATIVE => Value::Native(Rc::from_raw(w as *const _)),
            _ => {
                let rc = Rc::from_raw(w as *const Value);
                Rc::try_unwrap(rc).unwrap_or_else(|rc| (*rc).clone())
            }
        }
    })
}

// Another count (`up`) or one count less of the reference word `w` of kind `kind` (none for 0).
//
// SAFETY: `w` was made by `to_word` for `kind`; giving one up, the caller owns it.
unsafe fn count(w: u64, kind: u8, up: bool) {
    use super::array::ArrayData;
    use super::native::NativeVal;
    use super::record::{EnumVal, StructVal};
    use std::cell::RefCell;
    unsafe fn step<T>(w: u64, up: bool) {
        unsafe {
            if up {
                Rc::increment_strong_count(w as *const T);
            } else {
                Rc::decrement_strong_count(w as *const T);
            }
        }
    }
    if w == 0 {
        return;
    }
    unsafe {
        match kind {
            ARRAY => step::<RefCell<ArrayData>>(w, up),
            STRUCT => step::<StructVal>(w, up),
            ENUM => step::<EnumVal>(w, up),
            NATIVE => step::<NativeVal>(w, up),
            _ => step::<Value>(w, up),
        }
    }
}

// Whether the strong count of every reference kind sits two words before the value, where `Rc::into_raw` points (std's `RcInner` is `repr(C)`: strong, weak, value). Native
// code then adds and removes counts itself and calls `qx_release` only to drop the last one.
// Checked once on real values, since the layout is std's and not a promise; when the check
// fails, native code calls `qx_retain` and `qx_release` for every count.
fn rc_counts_inline() -> bool {
    use super::array::ArrayData;
    use super::native::NativeVal;
    use super::record::{EnumVal, StructVal};
    use std::cell::RefCell;
    fn probe<T>(v: T) -> bool {
        if std::mem::align_of::<T>() > 8 {
            return false;
        }
        let p = Rc::into_raw(Rc::new(v));
        // SAFETY: `p` came from `Rc::into_raw` and is live; the word read is inside the
        // allocation whatever its layout (it holds two counts before the value).
        let ok = unsafe {
            let strong = (p as *const u8).sub(RC_STRONG_BACK) as *const usize;
            let one = strong.read() == 1;
            Rc::increment_strong_count(p);
            let two = strong.read() == 2;
            Rc::decrement_strong_count(p);
            one && two && strong.read() == 1
        };
        // SAFETY: the count taken by `into_raw` is given back.
        drop(unsafe { Rc::from_raw(p) });
        ok
    }
    // `RcInner<T>` is one generic layout: for `T` aligned to 8 bytes or less the value starts
    // two words in. Values of each alignment class stand in for the struct, enum and native
    // kinds, whose alignment is checked.
    std::mem::align_of::<StructVal>() <= 8
        && std::mem::align_of::<EnumVal>() <= 8
        && std::mem::align_of::<NativeVal>() <= 8
        && probe(0u8)
        && probe(0u64)
        && probe(Value::Int(0))
        && probe(RefCell::new(ArrayData::Int(Vec::new())))
}

// Bytes from an `Rc::into_raw` pointer back to the strong count (`rc_counts_inline`).
const RC_STRONG_BACK: usize = 16;

extern "C" fn qx_retain(w: u64, kind: u32) {
    // SAFETY: native code passes only words of `kind` that it owns a count of.
    unsafe { count(w, kind as u8, true) }
}

extern "C" fn qx_release(w: u64, kind: u32) {
    // SAFETY: as in `qx_retain`; the count given up is the caller's own.
    unsafe { count(w, kind as u8, false) }
}

// `Upcast`: a new boxed interface word for the struct or enum word `w` of kind `kind`.
extern "C" fn qx_upcast(w: u64, kind: u32) -> u64 {
    // A null word stays null, so a lowering bug is an internal error in `qx_heap`, not UB here.
    if w == 0 {
        return 0;
    }
    // SAFETY: native code passes a live, nonzero word of `kind` (a struct or an enum) it owns.
    let v = unsafe {
        match kind as u8 {
            STRUCT => Value::Struct(cloned(w)),
            _ => Value::Enum(cloned(w)),
        }
    };
    Rc::into_raw(Rc::new(v)) as u64
}

// The receiver of a call through an interface: a new word of kind `kind` for the struct or enum
// inside the boxed interface word `w` (0 if it holds something else).
extern "C" fn qx_unbox(w: u64, kind: u32) -> u64 {
    if w == 0 {
        return 0;
    }
    // SAFETY: native code passes a live, nonzero boxed interface word.
    match (unsafe { &*(w as *const Value) }, kind as u8) {
        (Value::Struct(s), STRUCT) => Rc::into_raw(s.clone()) as u64,
        (Value::Enum(e), ENUM) => Rc::into_raw(e.clone()) as u64,
        _ => 0,
    }
}

// `CallDyn`: the branch for the run-time type of the boxed interface word `w`, like the IR
// interpreter's `dyn_type` lookup in `Module::methods`; `u32::MAX` if no branch has it.
extern "C" fn qx_dyn(ctx: *mut Ctx, site: u32, w: u64) -> u32 {
    // SAFETY: as in `qx_charge`; `w` is a live boxed interface word (0 is refused).
    let rt = unsafe { &*(*ctx).rt };
    let s = unsafe { &(&*rt.dyns)[site as usize] };
    if w == 0 {
        return u32::MAX;
    }
    super::interp::dyn_type(unsafe { &*(w as *const Value) })
        .and_then(|t| s.types.iter().position(|x| *x == t))
        .map_or(u32::MAX, |k| k as u32)
}

// `println`, `std` calls and tests of values that have no word of their own, kept out of the path
// of the heap instructions.
#[cold]
#[inline(never)]
fn host_inst(m: &mut Machine, s: &HeapSite, get: &dyn Fn(Reg) -> Value) -> R<Option<(Reg, Value)>> {
    match &s.inst {
        Inst::Print { fmt, args, .. } => {
            let values = args.iter().map(|a| get(*a)).collect();
            m.print(&s.formats[*fmt as usize], values, s.span)
                .map(|_| None)
        }
        Inst::HostText { src, span } => match get(*src) {
            Value::Str(t) => m.charge_text(t.len(), *span).map(|()| None),
            _ => Ok(None),
        },
        Inst::StdCall {
            name,
            dst,
            args,
            span,
        } => {
            let vals = args.iter().map(|(a, _)| get(*a)).collect();
            m.std_call(name, vals, *span).map(|v| Some((*dst, v)))
        }
        Inst::Same { op, dst, a, b } => {
            Ok(Some((*dst, super::machine::same(*op, &get(*a), &get(*b)))))
        }
        Inst::As { dst, src, ty } => {
            let v = get(*src);
            let yes = m.layouts().is(&v, *ty);
            Ok(Some((*dst, if yes { v } else { Value::Unit })))
        }
        _ => Err(internal(s.span)),
    }
}

// An instruction on reference values: `exec::heap_inst` on the operand words at `ops`, the
// defined register's word (an owned pointer for a reference) in `ctx.ret`.
extern "C" fn qx_heap(ctx: *mut Ctx, site: u32, ops: *const u64) -> u8 {
    // SAFETY: as in `qx_charge`; native code stores one word per operand register at `ops`.
    let ctx = unsafe { &mut *ctx };
    let rt = unsafe { &mut *ctx.rt };
    let m = unsafe { &mut *rt.machine };
    let s = unsafe { &(&*rt.heaps)[site as usize] };
    let words = unsafe { std::slice::from_raw_parts(ops, s.regs.len()) };
    if words
        .iter()
        .zip(&s.regs)
        .any(|(w, (_, t))| is_ref(*t) && *w == 0 && !nullable(*t))
    {
        rt.err = Some(internal(s.span));
        return 1;
    }
    // SAFETY: the words are this function's live registers of the listed types.
    let fast = unsafe { store_fast(ctx, &s.inst, words, &s.regs, s.narrows) };
    if let Some(r) = fast {
        return match r {
            Ok(()) => 0,
            Err(d) => {
                rt.err = Some(d);
                1
            }
        };
    }
    // SAFETY: as above.
    if let Some(r) = unsafe { heap_fast(&s.inst, words, &s.regs, s.dst.map(|(_, t)| t)) } {
        return match r {
            Ok(w) => {
                ctx.ret = w;
                0
            }
            Err(d) => {
                rt.err = Some(d);
                1
            }
        };
    }
    let get = |r: Reg| {
        s.regs
            .iter()
            .position(|(x, _)| *x == r)
            // SAFETY: as above; null references were refused.
            .and_then(|k| unsafe { from_word(words[k], s.regs[k].1) })
            .unwrap_or(Value::Unit)
    };
    m.set_budget(ctx.steps, ctx.next_poll);
    let r = heap_inst(m, &s.inst, &get).unwrap_or_else(|| host_inst(m, s, &get));
    let (steps, next_poll, _) = m.budget();
    ctx.steps = steps;
    ctx.next_poll = next_poll;
    match (r, s.dst) {
        (Ok(Some((_, v))), Some((_, t))) if cl_ty(t).is_some() => match to_word(v, t) {
            Some(w) => ctx.ret = w,
            None => {
                rt.err = Some(internal(s.span));
                return 1;
            }
        },
        (Ok(_), _) => {}
        (Err(d), _) => {
            rt.err = Some(d);
            return 1;
        }
    }
    0
}

// `new P(...)` and `E.V(...)` once charged and with operands of the declared types
// (`builds_directly`): the new value's word, or 0 after an internal error. Operands marked `moved`
// give up their count to it.
extern "C" fn qx_new(ctx: *mut Ctx, site: u32, ops: *const u64) -> u64 {
    use super::record::{EnumVal, StructVal};
    // SAFETY: as in `qx_heap`.
    let rt = unsafe { &mut *(*ctx).rt };
    let s = unsafe { &(&*rt.heaps)[site as usize] };
    let words = unsafe { std::slice::from_raw_parts(ops, s.regs.len()) };
    let null = |(w, (_, t)): (&u64, &(Reg, IrTy))| is_ref(*t) && *w == 0 && !nullable(*t);
    if words.iter().zip(&s.regs).any(null) {
        rt.err = Some(internal(s.span));
        return 0;
    }
    let mut fields = Vec::with_capacity(words.len());
    for ((w, (_, t)), moved) in words.iter().zip(&s.regs).zip(&s.moved) {
        // SAFETY: nonzero words of the listed types; native code forgets the moved ones.
        let v = unsafe {
            if *moved && *w != 0 {
                take_word(*w, *t)
            } else {
                from_word(*w, *t)
            }
        };
        fields.push(v.unwrap_or(Value::Unit));
    }
    match s.inst {
        Inst::NewEnum {
            ty: Ty::Enum(ty),
            tag,
            ..
        } => Rc::into_raw(Rc::new(EnumVal { ty, tag, fields })) as u64,
        Inst::NewStruct {
            ty: Ty::Struct(ty), ..
        } => Rc::into_raw(Rc::new(StructVal {
            ty,
            fields: std::cell::RefCell::new(fields),
        })) as u64,
        _ => {
            rt.err = Some(internal(s.span));
            0
        }
    }
}

// The address of element `i` of an `int` (`kind` 0), `double` (1), `boolean` (2) or narrow
// (`array_kind`) array, for
// native code to load or store the element itself; 0 when the index is out of bounds, the array
// holds another element type or is borrowed, and native code takes `qx_heap`, which reports the
// error or does the conversion.
extern "C" fn qx_elem(w: u64, i: i64, kind: u32) -> u64 {
    use super::array::ArrayData;
    use std::cell::RefCell;
    if w == 0 {
        return 0;
    }
    // SAFETY: an `ARRAY` word points at a live `RefCell<ArrayData>` that the caller keeps alive.
    let cell = unsafe { &*(w as *const RefCell<ArrayData>) };
    if cell.try_borrow_mut().is_err() {
        return 0;
    }
    // SAFETY: nothing else borrows the array (checked above), and native code uses the address
    // before it calls anything that could reach the array; an array never changes its length, so the buffer does not move.
    let a = unsafe { &mut *cell.as_ptr() };
    let Ok(k) = usize::try_from(i) else {
        return 0;
    };
    match (a, kind) {
        (ArrayData::Int(v), 0) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::Double(v), 1) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::Bool(v), 2) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::I32(v), I32S) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::I16(v), I16S) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::I8(v), I8S) if k < v.len() => v[k..].as_mut_ptr() as u64,
        (ArrayData::F32(v), F32S) if k < v.len() => v[k..].as_mut_ptr() as u64,
        _ => 0,
    }
}

// Element `i` of an array of arrays, structs, enums or `List`/`Map`/`Random` values as a new owned
// word of ref `kind`; 0 when the index is out of bounds, the element is of another kind or the
// array is borrowed, and native code takes `qx_heap`.
extern "C" fn qx_elem_ref(w: u64, i: i64, kind: u32) -> u64 {
    use super::array::ArrayData;
    use std::cell::RefCell;
    if w == 0 {
        return 0;
    }
    // SAFETY: as in `qx_elem`.
    let cell = unsafe { &*(w as *const RefCell<ArrayData>) };
    let Ok(a) = cell.try_borrow() else {
        return 0;
    };
    let ArrayData::Other(v) = &*a else {
        return 0;
    };
    let Some(x) = usize::try_from(i).ok().and_then(|k| v.get(k)) else {
        return 0;
    };
    match (x, u8::try_from(kind).unwrap_or(BOXED)) {
        (Value::Array(x), ARRAY) => Rc::into_raw(x.clone()) as u64,
        (Value::Struct(x), STRUCT) => Rc::into_raw(x.clone()) as u64,
        (Value::Enum(x), ENUM) => Rc::into_raw(x.clone()) as u64,
        (Value::Native(x), NATIVE) => Rc::into_raw(x.clone()) as u64,
        _ => 0,
    }
}

// The address of the number or `boolean` held by field `index` of a struct, as `qx_elem`; 0 when
// the field holds another type (a `String`, an array, ...) or the struct is borrowed. The field
// keeps its variant: native code writes only a value of the same type.
extern "C" fn qx_field(w: u64, index: i64, kind: u32) -> u64 {
    use super::record::StructVal;
    if w == 0 {
        return 0;
    }
    // SAFETY: a `STRUCT` word points at a live `StructVal` that the caller keeps alive.
    let st = unsafe { &*(w as *const StructVal) };
    if st.fields.try_borrow_mut().is_err() {
        return 0;
    }
    // SAFETY: as in `qx_elem`; a struct never changes its number of fields.
    let fields = unsafe { &mut *st.fields.as_ptr() };
    let Some(v) = usize::try_from(index).ok().and_then(|k| fields.get_mut(k)) else {
        return 0;
    };
    match (v, kind) {
        (Value::Int(n), 0) => n as *mut i64 as u64,
        (Value::Double(x), 1) => x as *mut f64 as u64,
        (Value::Bool(b), 2) => b as *mut bool as u64,
        _ => 0,
    }
}

// The buffer of an `int` (`kind` 0), `double` (1), `boolean` (2) or other (`VALUES`) array, its length in
// `ctx.ret`; 0 and length 0 when the word is null, the array holds another element type or is
// borrowed. An array never changes its length, so the buffer stays where it is while the array
// lives (`SlotCache`).
extern "C" fn qx_span(ctx: *mut Ctx, w: u64, kind: u32) -> u64 {
    use super::array::ArrayData;
    use std::cell::RefCell;
    // SAFETY: as in `qx_charge`.
    let ctx = unsafe { &mut *ctx };
    ctx.ret = 0;
    if w == 0 {
        return 0;
    }
    // SAFETY: as in `qx_elem`.
    let cell = unsafe { &*(w as *const RefCell<ArrayData>) };
    if cell.try_borrow_mut().is_err() {
        return 0;
    }
    // SAFETY: as in `qx_elem`.
    let a = unsafe { &mut *cell.as_ptr() };
    let (p, n) = match (a, kind) {
        (ArrayData::Int(v), 0) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::Double(v), 1) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::Bool(v), 2) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::I32(v), I32S) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::I16(v), I16S) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::I8(v), I8S) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::F32(v), F32S) => (v.as_mut_ptr() as u64, v.len()),
        (ArrayData::Other(v), VALUES) => (v.as_mut_ptr() as u64, v.len()),
        _ => return 0,
    };
    ctx.ret = n as u64;
    p
}

// The address of the number or `boolean` field `spec >> 2` (of kind `spec & 3`, as `qx_elem`)
// of the struct element `i` of an array, read in place: no count of the element is taken, since
// native code loads the field at once (`Gen::elem_field`). 0 when the index is out of bounds, the
// element is not such a struct, or the array or struct is borrowed.
extern "C" fn qx_elem_field(w: u64, i: i64, spec: u64) -> u64 {
    use super::array::ArrayData;
    use std::cell::RefCell;
    if w == 0 {
        return 0;
    }
    // SAFETY: as in `qx_elem`.
    let cell = unsafe { &*(w as *const RefCell<ArrayData>) };
    let Ok(a) = cell.try_borrow() else {
        return 0;
    };
    let ArrayData::Other(v) = &*a else {
        return 0;
    };
    let Some(Value::Struct(st)) = usize::try_from(i).ok().and_then(|k| v.get(k)) else {
        return 0;
    };
    let p = Rc::as_ptr(st) as u64;
    drop(a);
    qx_field(p, (spec >> 2) as i64, (spec & 3) as u32)
}

// `qx_field` for `n` fields at once: each of the `n` words at `io` holds `index << 2 | kind` and
// is replaced by that field's address (0 when unknown).
extern "C" fn qx_fields(w: u64, io: *mut u64, n: u32) {
    // SAFETY: native code passes `n` words of its own stack.
    let io = unsafe { std::slice::from_raw_parts_mut(io, n as usize) };
    for x in io {
        *x = qx_field(w, (*x >> 2) as i64, (*x & 3) as u32);
    }
}

// `SlotCache` kind of an array whose elements are `Value`s.
const VALUES: u32 = 3;

// `qx_elem` kinds of the narrow arrays of the 2026 edition: `int[]`, `short[]`, `byte[]` and
// `float[]`. Registers hold their elements as any other integer or `double`.
const I32S: u32 = 4;
const I16S: u32 = 5;
const I8S: u32 = 6;
const F32S: u32 = 7;

// Reads that need neither the machine nor a new allocation: an array element, a struct field,
// an array length. The same results and diagnostics as `heap_inst`, which runs everything else
// (`None`).
//
// SAFETY: `words` are live registers of the types in `regs`, references nonzero.
unsafe fn heap_fast(
    i: &Inst,
    words: &[u64],
    regs: &[(Reg, IrTy)],
    dst: Option<IrTy>,
) -> Option<R<u64>> {
    use super::array::ArrayData;
    use super::record::StructVal;
    use std::cell::RefCell;
    let dst = dst?;
    // A `String` result would need a new box: the general path is as fast.
    if ref_kind(dst) == Some(BOXED) {
        return None;
    }
    match i {
        Inst::Index { span, .. } if ref_kind(regs[0].1) == Some(ARRAY) => {
            // SAFETY: an `ARRAY` word points at a live `RefCell<ArrayData>`.
            let a = unsafe { &*(words[0] as *const RefCell<ArrayData>) }.borrow();
            let k = match super::machine::checked_index(words[1] as i64, a.len(), *span) {
                Ok(k) => k,
                Err(d) => return Some(Err(d)),
            };
            to_word(a.get(k), dst).map(Ok)
        }
        Inst::Len { .. } if ref_kind(regs[0].1) == Some(ARRAY) => {
            // SAFETY: as above.
            let a = unsafe { &*(words[0] as *const RefCell<ArrayData>) }.borrow();
            to_word(Value::Int(a.len() as i64), dst).map(Ok)
        }
        Inst::GetField { index, .. } if ref_kind(regs[0].1) == Some(STRUCT) => {
            // SAFETY: a `STRUCT` word points at a live `StructVal`.
            let st = unsafe { &*(words[0] as *const StructVal) };
            let v = st.fields.borrow().get(*index as usize)?.clone();
            to_word(v, dst).map(Ok)
        }
        _ => None,
    }
}

// Stores of a number or `boolean` into an element of a number or `boolean` array, or into a
// struct field: `exec::heap_inst` without the machine (`set_index` and `set_field`), with the
// same results, diagnostics and steps. Their one or two charges are added here when no step
// limit or cancellation poll is due (as `Machine::charge_all` does); otherwise, and for any
// other store, `None` leaves the instruction to `heap_inst`.
//
// SAFETY: as `heap_fast`.
unsafe fn store_fast(
    ctx: &mut Ctx,
    i: &Inst,
    words: &[u64],
    regs: &[(Reg, IrTy)],
    narrows: Option<Ty>,
) -> Option<R<()>> {
    use super::array::ArrayData;
    use super::record::StructVal;
    use std::cell::RefCell;
    let scalar = |t: IrTy| matches!(t, IrTy::I64 | IrTy::F64 | IrTy::Bool);
    let (op, span) = match i {
        Inst::SetIndex { op, span, .. } | Inst::SetField { op, span, .. } => (*op, *span),
        _ => return None,
    };
    let after = ctx.steps.saturating_add(1 + u64::from(op.is_some()));
    if after >= ctx.next_poll || after > ctx.max_steps {
        return None;
    }
    let (vt, vw) = *regs
        .last()
        .zip(words.last())
        .map(|((_, t), w)| (*t, *w))
        .as_ref()?;
    if !scalar(vt) {
        return None;
    }
    // SAFETY: a number or `boolean` word owns nothing.
    let v = unsafe { from_word(vw, vt) }?;
    match i {
        Inst::SetIndex { .. } if ref_kind(regs[0].1) == Some(ARRAY) => {
            // SAFETY: an `ARRAY` word points at a live `RefCell<ArrayData>`.
            let cell = unsafe { &*(words[0] as *const RefCell<ArrayData>) };
            let mut a = cell.try_borrow_mut().ok()?;
            if matches!(*a, ArrayData::Other(_)) {
                return None;
            }
            let k = match super::machine::checked_index(words[1] as i64, a.len(), span) {
                Ok(k) => k,
                Err(d) => return Some(Err(d)),
            };
            ctx.steps = after;
            let v = match op {
                None => v,
                Some(op) => match super::machine::binary(op, a.get(k), v, span) {
                    Ok(x) => x,
                    Err(d) => return Some(Err(d)),
                },
            };
            Some(a.set(k, v, span))
        }
        Inst::SetField { index, .. } if ref_kind(regs[0].1) == Some(STRUCT) => {
            // SAFETY: a `STRUCT` word points at a live `StructVal`.
            let st = unsafe { &*(words[0] as *const StructVal) };
            let mut fields = st.fields.try_borrow_mut().ok()?;
            let slot = fields.get_mut(*index as usize)?;
            // A `String` field takes `str_binary`, which charges for the text.
            if !matches!(slot, Value::Int(_) | Value::Double(_) | Value::Bool(_)) {
                return None;
            }
            let new = match op {
                None => Ok(v),
                Some(op) => super::machine::binary(op, slot.clone(), v, span),
            };
            let new = match narrows {
                Some(t) => new.map(|x| super::machine::coerce(x, t)),
                None => new,
            };
            // A field keeps its declared type: `int` widens to `double` (`machine::coerce`).
            let new = match (&*slot, new) {
                (_, Err(d)) => {
                    ctx.steps = after;
                    return Some(Err(d));
                }
                (Value::Double(_), Ok(Value::Int(n))) => Value::Double(n as f64),
                (Value::Int(_), Ok(x @ Value::Int(_)))
                | (Value::Double(_), Ok(x @ Value::Double(_)))
                | (Value::Bool(_), Ok(x @ Value::Bool(_))) => x,
                _ => return None,
            };
            ctx.steps = after;
            *slot = new;
            Some(Ok(()))
        }
        _ => None,
    }
}
