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
use super::ir::{Const, Func, FuncId, Inst, IrTy, Module, Reg, Term};
use super::machine::{coerce, internal, Machine, MAX_CALL_DEPTH, R, STR_BYTE_STEPS};
use super::msg;
use super::pure;
use super::stdlib::HostValue;

mod flat;
mod inline;
mod layout;
#[cfg(test)]
mod tests;
mod traced;
use traced::Traces;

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
}

const STEPS: i32 = 0;
const NEXT_POLL: i32 = 8;
const MAX_STEPS: i32 = 16;
const DEPTH: i32 = 24;
const RET: i32 = 32;
const MARKING: i32 = 48;
const SIZES: i32 = 56;
const _: () = assert!(
    std::mem::offset_of!(Ctx, marking) == MARKING as usize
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

// The methods named `method` a call through an interface value may run, by receiver type.
fn dyn_candidates(m: &Module, method: &str) -> Vec<(Ty, FuncId)> {
    let mut out: Vec<(Ty, FuncId)> = m
        .methods
        .iter()
        .filter_map(|(t, ms)| ms.get(method).map(|f| (*t, *f)))
        .collect();
    out.sort_by_key(|(_, f)| *f);
    out
}

// Whether native code can make the call `CallDyn { method, args, dst }` of `f`: every candidate
// takes a struct or enum receiver and the same argument and result words as the call site.
fn dyn_call_supported(m: &Module, f: &Func, method: &str, args: &[Reg], dst: Reg) -> bool {
    let same = |a: IrTy, b: IrTy| cl_ty(a) == cl_ty(b) && ref_kind(a) == ref_kind(b);
    let cands = dyn_candidates(m, method);
    !cands.is_empty()
        && ref_kind(f.regs[args[0] as usize]) == Some(BOXED)
        && cands.iter().all(|(_, id)| {
            let c = &m.funcs[*id as usize];
            c.params.len() == args.len()
                && matches!(ref_kind(c.params[0].ty), Some(STRUCT | ENUM))
                && c.params[1..]
                    .iter()
                    .zip(&args[1..])
                    .all(|(p, a)| same(p.ty, f.regs[*a as usize]))
                && (same(c.ret, f.regs[dst as usize])
                    || (c.ret == IrTy::Unit && f.regs[dst as usize] == IrTy::Unit))
        })
}

// The functions `inst` may call: its callee, or every candidate of a call through an interface.
fn callees_of(m: &Module, inst: &Inst) -> Vec<FuncId> {
    match inst {
        Inst::Call { func, .. } => vec![*func],
        Inst::CallDyn { method, .. } => dyn_candidates(m, method)
            .into_iter()
            .map(|(_, f)| f)
            .collect(),
        _ => Vec::new(),
    }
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

// Whether `qx_new` can build the value of `i`: a struct or enum whose operands already have the
// declared types, so nothing converts.
fn builds_directly(m: &Module, f: &Func, i: &Inst) -> bool {
    let (args, declared) = match i {
        Inst::NewEnum { ty, tag, args, .. } => (args, m.layouts.payload(*ty, *tag)),
        Inst::NewStruct { ty, args, .. } => (
            args,
            m.layouts
                .fields(*ty)
                .map(|l| l.iter().map(|(_, t)| *t).collect()),
        ),
        _ => return false,
    };
    declared.is_some_and(|d| {
        d.len() == args.len()
            && args
                .iter()
                .zip(d)
                .all(|(r, t)| f.regs[*r as usize] == IrTy::of(t) && cl_ty(IrTy::of(t)).is_some())
    })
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

// What native code keeps about the value of a local slot, refreshed whenever the slot is set
// (`Gen::refresh`): the buffer and length of an `int`, `double` or `boolean` array, or the
// addresses of the number and `boolean` fields of a struct (`qx_field`, 0 when unknown). Arrays
// never change length and fields never change type, so these stay valid while the slot holds
// the value, and an access through a register loaded from the slot (`borrowed_loads`) needs no
// call. Only accesses the function makes are kept.
#[derive(Clone)]
enum SlotCache {
    Array {
        kind: u32,
        ptr: Variable,
        len: Variable,
    },
    Struct {
        fields: Vec<(u32, u32, Variable)>,
    },
}

// `SlotCache` kind of an array whose elements are `Value`s.
const VALUES: u32 = 3;

// `qx_elem` kinds of the narrow arrays of the 2026 edition: `int[]`, `short[]`, `byte[]` and
// `float[]`. Registers hold their elements as any other integer or `double`.
const I32S: u32 = 4;
const I16S: u32 = 5;
const I8S: u32 = 6;
const F32S: u32 = 7;

// The numbers whose variables, fields and elements keep fewer bits than a register.
fn narrow(t: Ty) -> bool {
    matches!(t, Ty::I32 | Ty::I16 | Ty::I8 | Ty::F32)
}

// The declared type of field `f` of the struct type `t`.
fn field_ty(m: &Module, t: IrTy, f: u32) -> Option<Ty> {
    let IrTy::Struct(id) = t else {
        return None;
    };
    let fields = m.layouts.fields(Ty::Struct(id))?;
    fields.get(f as usize).map(|(_, t)| *t)
}

// The `qx_elem` kind of the elements of the array type `t`.
fn array_kind(t: IrTy) -> Option<u32> {
    let IrTy::Array(id) = t else {
        return None;
    };
    match Ty::Array(id).elem()? {
        Ty::I32 => Some(I32S),
        Ty::I16 => Some(I16S),
        Ty::I8 => Some(I8S),
        Ty::F32 => Some(F32S),
        e => elem_kind(IrTy::of(e)),
    }
}

// The size of an element of `kind` as a power of two.
fn kind_shift(kind: u32) -> i64 {
    match kind {
        I32S | F32S => 2,
        I16S => 1,
        2 | I8S => 0,
        _ => 3,
    }
}

// The `qx_elem` and `qx_field` kind of a register type.
fn elem_kind(t: IrTy) -> Option<u32> {
    match t {
        IrTy::I64 => Some(0),
        IrTy::F64 => Some(1),
        IrTy::Bool => Some(2),
        _ => None,
    }
}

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

// Registers loaded from a slot (`Load`) only to be read by the next heap instruction that uses
// them, as the array of `Index`, `SetIndex` or `Len`, the struct of `GetField` or `SetField` or
// the enum of `EnumTag` or `EnumField`:
// one definition, one use later in the same block, and no `Store` to the slot in between. Such
// a register borrows the slot's count of the value instead of taking one (a `qx_retain` and a
// `qx_release` call less per access), since the slot keeps the value alive until the use and
// `qx_heap` takes its own count of what it reads.
// `a[i].f = v` and `a[i].f op= v` whose `Index` (at the key) comes before the `SetField` (the value)
// with only instructions between that cannot replace or free the element: charges, slot loads,
// number stores, arithmetic, `std.math`, and reads of elements, fields and lengths. The `Index`
// result is read by that `SetField` alone, `f` is a number or `boolean` field and the operation
// one native code does (`Gen::elem_set_end`).
fn element_sets(
    m: &Module,
    f: &Func,
    uses: &[u32],
    insts: &[Inst],
) -> std::collections::HashMap<usize, usize> {
    let mut out = std::collections::HashMap::new();
    for (k, i) in insts.iter().enumerate() {
        let Inst::Index { dst: r, base, .. } = i else {
            continue;
        };
        if ref_kind(f.regs[*base as usize]) != Some(ARRAY)
            || ref_kind(f.regs[*r as usize]) != Some(STRUCT)
            || uses.get(*r as usize) != Some(&1)
        {
            continue;
        }
        for (n, later) in insts.iter().enumerate().skip(k + 1) {
            match later {
                Inst::SetField {
                    base: b,
                    index: field,
                    op,
                    value,
                    ..
                } if b == r => {
                    let t = f.regs[*value as usize];
                    let ok = matches!(
                        (t, op),
                        (
                            IrTy::F64,
                            None | Some(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
                        ) | (IrTy::I64, None | Some(BinOp::Add | BinOp::Sub | BinOp::Mul))
                            | (IrTy::Bool, None)
                            | (
                                IrTy::I64,
                                Some(BinOp::In(
                                    Num::I64 | Num::I32,
                                    Arith::Add | Arith::Sub | Arith::Mul
                                ))
                            )
                            | (
                                IrTy::F64,
                                Some(BinOp::In(
                                    Num::F32,
                                    Arith::Add | Arith::Sub | Arith::Mul | Arith::Div
                                ))
                            )
                    ) && field_ty(m, f.regs[*r as usize], *field).is_some();
                    if ok {
                        out.insert(k, n);
                    }
                    break;
                }
                later if inert(f, later) => {}
                _ => break,
            }
        }
    }
    out
}

// How many instructions and terminators read each register of `f`.
fn use_counts(f: &Func) -> Vec<u32> {
    let mut uses = vec![0u32; f.regs.len()];
    for b in &f.blocks {
        for i in &b.insts {
            for r in read_regs(i) {
                uses[r as usize] += 1;
            }
        }
        match &b.term {
            Term::Br { cond, .. } => uses[*cond as usize] += 1,
            Term::Ret(Some(r)) => uses[*r as usize] += 1,
            _ => {}
        }
    }
    uses
}

// Registers that give their count away at their only use instead of taking another one: a
// reference defined once and used once, later in the same block, by a store to a slot, as an
// argument, as an operand of a new struct or enum, or as the result. Outside the instructions
// between the two the register holds nothing.
fn moved_regs(m: &Module, f: &Func, borrowed: &[bool]) -> Vec<bool> {
    let uses = use_counts(f);
    let mut defs = vec![0u32; f.regs.len()];
    for r in f.blocks.iter().flat_map(|b| &b.insts).filter_map(defined) {
        defs[r as usize] += 1;
    }
    let mut out = vec![false; f.regs.len()];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let Some(d) = defined(i) else { continue };
            let r = d as usize;
            if ref_kind(f.regs[r]).is_none() || borrowed[r] || defs[r] != 1 || uses[r] != 1 {
                continue;
            }
            out[r] = match b.insts[k + 1..].iter().find(|x| read_regs(x).contains(&d)) {
                Some(Inst::Store { .. } | Inst::Call { .. }) => true,
                // The receiver is unboxed into a new word.
                Some(Inst::CallDyn { args, .. }) => args[0] != d,
                Some(i) => builds_directly(m, f, i),
                None => matches!(b.term, Term::Ret(Some(x)) if x == d),
            };
        }
    }
    out
}

// Whether native code runs `i` without replacing or freeing anything a reference is held by.
fn inert(f: &Func, i: &Inst) -> bool {
    match i {
        Inst::Store { slot, .. } => ref_kind(f.slots[*slot as usize].ty).is_none(),
        Inst::Leave { clear, .. } => clear.is_empty(),
        Inst::Charge { .. }
        | Inst::Enter { .. }
        | Inst::Const { .. }
        | Inst::Load { .. }
        | Inst::Widen { .. }
        | Inst::IntOp { .. }
        | Inst::FloatOp { .. }
        | Inst::BoolOp { .. }
        | Inst::Unary { .. }
        | Inst::Cast { .. }
        | Inst::StdCall { .. }
        | Inst::Index { .. }
        | Inst::GetField { .. }
        | Inst::NonNull { .. }
        | Inst::Len { .. } => true,
        _ => false,
    }
}

// Whether `i` only looks at the reference in `r`, or reads or writes a part of what it refers to.
fn looks_at(i: &Inst, r: Reg) -> bool {
    let at = match i {
        Inst::Index { base, .. } | Inst::SetIndex { base, .. } => *base,
        Inst::SetField { base, .. } => *base,
        Inst::GetField { recv, .. } => *recv,
        Inst::Len { src, .. } | Inst::EnumTag { src, .. } | Inst::EnumField { src, .. } => *src,
        Inst::NonNull { src, .. } | Inst::As { src, .. } => *src,
        Inst::Same { a, b, .. } => return *a == r || *b == r,
        _ => return false,
    };
    at == r
}

// Adds to `borrowed` the parts on the way to another one, as in `h.data[i]` or `w.rows[y].cells[x]`:
// an array or struct read from a borrowed one, used once, later in the same block, to reach a part
// of its own, with only `inert` instructions between. The object it was read from keeps it alive.
// The result marks these registers.
fn borrowed_parts(f: &Func, borrowed: &mut [bool]) -> Vec<bool> {
    let uses = use_counts(f);
    let mut defs = vec![0u32; f.regs.len()];
    for r in f.blocks.iter().flat_map(|b| &b.insts).filter_map(defined) {
        defs[r as usize] += 1;
    }
    let mut out = vec![false; f.regs.len()];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let (dst, from) = match i {
                Inst::GetField { dst, recv, .. } => (*dst, *recv),
                Inst::Index { dst, base, .. } => (*dst, *base),
                // `n.next!.v`: the same object.
                Inst::NonNull { dst, src, .. } => (*dst, *src),
                _ => continue,
            };
            let r = dst as usize;
            let (kind, holder) = (ref_kind(f.regs[r]), ref_kind(f.regs[from as usize]));
            if !matches!(kind, Some(ARRAY | STRUCT))
                || !matches!(holder, Some(ARRAY | STRUCT))
                || !borrowed[from as usize]
                || defs[r] != 1
                || uses[r] != 1
            {
                continue;
            }
            for later in &b.insts[k + 1..] {
                if read_regs(later).contains(&dst) {
                    out[r] = looks_at(later, dst);
                    break;
                }
                if !inert(f, later) {
                    break;
                }
            }
            borrowed[r] = out[r];
        }
    }
    out
}

// The slots and registers of `f` that own a count in native code.
fn owned_refs(f: &Func, borrowed: &[bool]) -> usize {
    let slots = f.slots.iter().filter(|s| ref_kind(s.ty).is_some());
    let regs = f.regs.iter().zip(borrowed);
    slots.count()
        + regs
            .filter(|(t, borrowed)| !**borrowed && ref_kind(**t).is_some())
            .count()
}

fn borrowed_loads(f: &Func) -> Vec<bool> {
    let n = f.regs.len();
    let mut defs = vec![0u32; n];
    let mut uses = vec![0u32; n];
    for b in &f.blocks {
        for i in &b.insts {
            if let Some(d) = defined(i) {
                defs[d as usize] += 1;
            }
            for r in read_regs(i) {
                uses[r as usize] += 1;
            }
        }
        match &b.term {
            Term::Br { cond, .. } => uses[*cond as usize] += 1,
            Term::Ret(Some(r)) => uses[*r as usize] += 1,
            _ => {}
        }
    }
    let mut out = vec![false; n];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let Inst::Load { dst, slot } = i else {
                continue;
            };
            let r = *dst as usize;
            if defs[r] != 1 || uses[r] != 1 || ref_kind(f.regs[r]).is_none() {
                continue;
            }
            for later in &b.insts[k + 1..] {
                if matches!(later, Inst::Store { slot: s, .. } if s == slot) {
                    break;
                }
                if read_regs(later).contains(dst) {
                    out[r] = looks_at(later, *dst)
                        && read_regs(later).iter().filter(|x| *x == dst).count() == 1;
                    break;
                }
            }
        }
    }
    out
}

// The register an instruction defines.
fn defined(i: &Inst) -> Option<Reg> {
    use Inst::*;
    match i {
        Const { dst, .. }
        | Str { dst, .. }
        | Load { dst, .. }
        | Widen { dst, .. }
        | Null { dst }
        | NonNull { dst, .. }
        | Same { dst, .. }
        | As { dst, .. }
        | Upcast { dst, .. }
        | IntOp { dst, .. }
        | FloatOp { dst, .. }
        | BoolOp { dst, .. }
        | StrOp { dst, .. }
        | DynOp { dst, .. }
        | Unary { dst, .. }
        | Cast { dst, .. }
        | Index { dst, .. }
        | View { dst, .. }
        | NewArray { dst, .. }
        | ArrayLit { dst, .. }
        | NewStruct { dst, .. }
        | NewEnum { dst, .. }
        | EnumTag { dst, .. }
        | EnumField { dst, .. }
        | GetField { dst, .. }
        | StrMethod { dst, .. }
        | NewNative { dst, .. }
        | NativeMethod { dst, .. }
        | QAlloc { dst, .. }
        | QAllocReg { dst, .. }
        | Measure { dst, .. }
        | Len { dst, .. }
        | StdCall { dst, .. }
        | Call { dst, .. }
        | CallDyn { dst, .. } => Some(*dst),
        Leave { result, .. } => result.map(|(dst, _)| dst),
        Charge { .. }
        | Enter { .. }
        | Store { .. }
        | SetField { .. }
        | SetIndex { .. }
        | Gate { .. }
        | Rotate { .. }
        | Cx { .. }
        | Ccx { .. }
        | Discard { .. }
        | Print { .. }
        | HostText { .. }
        | IfBit { .. } => None,
    }
}

// The registers an instruction reads.
fn read_regs(i: &Inst) -> Vec<Reg> {
    use Inst::*;
    match i {
        Charge { .. }
        | Const { .. }
        | Str { .. }
        | Load { .. }
        | Null { .. }
        | QAlloc { .. }
        | Enter { .. }
        | Leave { .. } => Vec::new(),
        Same { a, b, .. } => vec![*a, *b],
        Store { src, .. }
        | Widen { src, .. }
        | NonNull { src, .. }
        | As { src, .. }
        | Upcast { src, .. }
        | Unary { src, .. }
        | Cast { src, .. }
        | View { src, .. }
        | EnumTag { src, .. }
        | EnumField { src, .. }
        | Measure { src, .. }
        | Discard { src, .. }
        | Len { src, .. }
        | HostText { src, .. } => vec![*src],
        IntOp { a, b, .. }
        | FloatOp { a, b, .. }
        | BoolOp { a, b, .. }
        | StrOp { a, b, .. }
        | DynOp { a, b, .. }
        | Cx { a, b, .. } => vec![*a, *b],
        Ccx { a, b, t, .. } => vec![*a, *b, *t],
        Index { base, index, .. } => vec![*base, *index],
        NewArray { dims: rs, .. }
        | ArrayLit { elems: rs, .. }
        | NewStruct { args: rs, .. }
        | NewEnum { args: rs, .. }
        | NewNative { args: rs, .. }
        | Print { args: rs, .. }
        | Call { args: rs, .. }
        | CallDyn { args: rs, .. } => rs.to_vec(),
        GetField { recv, .. } => vec![*recv],
        SetField { base, value, .. } => vec![*base, *value],
        SetIndex {
            base, index, value, ..
        } => vec![*base, *index, *value],
        StrMethod { recv, args, .. } | NativeMethod { recv, args, .. } => {
            let mut v = vec![*recv];
            v.extend_from_slice(args);
            v
        }
        QAllocReg { size, .. } => vec![*size],
        Gate { q, .. } => vec![*q],
        Rotate { q, angle, .. } => vec![*q, *angle],
        StdCall { args, .. } => args.iter().map(|(r, _)| *r).collect(),
        IfBit { bit, .. } => vec![*bit],
    }
}

// The operand registers and the defined register of an instruction `qx_heap` runs.
fn heap_operands(i: &Inst) -> Option<(Vec<Reg>, Option<Reg>, Span)> {
    let list = |x: &[Reg]| x.to_vec();
    Some(match i {
        Inst::Str { dst, span, .. } => (vec![], Some(*dst), *span),
        Inst::StrOp {
            dst, a, b, span, ..
        } => (vec![*a, *b], Some(*dst), *span),
        Inst::Index {
            dst,
            base,
            index,
            span,
        } => (vec![*base, *index], Some(*dst), *span),
        Inst::NewArray {
            dst, dims, span, ..
        } => (list(dims), Some(*dst), *span),
        Inst::ArrayLit {
            dst, elems, span, ..
        } => (list(elems), Some(*dst), *span),
        Inst::NewStruct {
            dst, args, span, ..
        }
        | Inst::NewEnum {
            dst, args, span, ..
        }
        | Inst::NewNative {
            dst, args, span, ..
        } => (list(args), Some(*dst), *span),
        Inst::EnumTag { dst, src, span }
        | Inst::EnumField { dst, src, span, .. }
        | Inst::Len { dst, src, span } => (vec![*src], Some(*dst), *span),
        // Rarely where the time goes, and often in a branch that never runs: the interpreter's code
        // runs them, so the function around them can still be native.
        Inst::Print { args, span, .. } => (list(args), None, *span),
        Inst::HostText { src, span } => (vec![*src], None, *span),
        Inst::Same { dst, a, b, .. } => (vec![*a, *b], Some(*dst), Span::default()),
        Inst::As { dst, src, .. } => (vec![*src], Some(*dst), Span::default()),
        Inst::StdCall {
            dst, args, span, ..
        } => (args.iter().map(|(r, _)| *r).collect(), Some(*dst), *span),
        Inst::GetField {
            dst, recv, span, ..
        } => (vec![*recv], Some(*dst), *span),
        Inst::SetField {
            base, value, span, ..
        } => (vec![*base, *value], None, *span),
        Inst::SetIndex {
            base,
            index,
            value,
            span,
            ..
        } => (vec![*base, *index, *value], None, *span),
        Inst::StrMethod {
            dst,
            recv,
            args,
            span,
            ..
        }
        | Inst::NativeMethod {
            dst,
            recv,
            args,
            span,
            ..
        } => {
            let mut regs = vec![*recv];
            regs.extend_from_slice(args);
            (regs, Some(*dst), *span)
        }
        _ => return None,
    })
}

// `std.math.sqrt` and the like, with build-time numeric arguments and result.
fn math_call(f: &Func, name: &str, args: &[(u32, Span)], dst: u32) -> bool {
    let num = |t: IrTy| matches!(t, IrTy::I64 | IrTy::F64 | IrTy::Bool);
    name.strip_prefix("std.math.").is_some()
        && args.len() <= MATH_ARGS
        && args.iter().all(|(r, _)| num(f.regs[*r as usize]))
        && num(f.regs[dst as usize])
}

fn cl_ty(t: IrTy) -> Option<cl::Type> {
    match t {
        IrTy::I64 => Some(types::I64),
        IrTy::F64 => Some(types::F64),
        IrTy::Bool => Some(types::I8),
        t if is_ref(t) => Some(types::I64),
        _ => None,
    }
}

// Larger functions stay interpreted: with at most this many slots and registers a native frame
// stays a few tens of KiB, so 200 nested calls fit easily in the interpreter's thread stack.
const MAX_VALUES: usize = 4096;

// Every instruction that can fail jumps to one block that releases all reference variables. As
// SSA values they would all be live, and merged there, from every such instruction: time that
// grows with the product of the two (200 array literals took nine seconds).
const MAX_SSA_REFS: usize = 48;

// Whether a function's own code can be compiled (its callees are checked by `jitable`).
fn supported(m: &Module, f: &Func) -> bool {
    let reg = |r: u32| f.regs[r as usize];
    !f.host
        && f.slots.len() + f.regs.len() <= MAX_VALUES
        && f.params.iter().all(|p| cl_ty(p.ty).is_some())
        && (f.ret == IrTy::Unit || cl_ty(f.ret).is_some())
        && f.slots.iter().all(|s| cl_ty(s.ty).is_some())
        && f.regs
            .iter()
            .all(|t| *t == IrTy::Unit || cl_ty(*t).is_some())
        && f.blocks.iter().all(|b| {
            !matches!(b.term, Term::RegionEnd)
                && b.insts.iter().all(|i| match i {
                    Inst::Charge { .. }
                    | Inst::Const { .. }
                    | Inst::Load { .. }
                    | Inst::Store { .. }
                    | Inst::Widen { .. }
                    | Inst::IntOp { .. }
                    | Inst::FloatOp { .. }
                    | Inst::BoolOp { .. }
                    | Inst::Call { .. } => true,
                    Inst::Null { .. } | Inst::NonNull { .. } => true,
                    Inst::Upcast { dst, src } => {
                        let from = ref_kind(reg(*src));
                        matches!(from, Some(STRUCT | ENUM)) || from == ref_kind(reg(*dst))
                    }
                    Inst::CallDyn {
                        method, args, dst, ..
                    } => dyn_call_supported(m, f, method, args, *dst),
                    i if heap_operands(i).is_some() => true,
                    Inst::Unary { op, src, .. } => matches!(
                        (op, reg(*src)),
                        (UnOp::Neg | UnOp::BitNot, IrTy::I64)
                            | (UnOp::Neg, IrTy::F64)
                            | (UnOp::Not, IrTy::Bool)
                    ),
                    Inst::Cast { ty, src, .. } => {
                        ty.is_numeric() && matches!(reg(*src), IrTy::I64 | IrTy::F64)
                    }
                    _ => false,
                })
        })
}

/// Functions native code can run: supported code that only calls such functions (fixpoint).
pub fn jitable(m: &Module) -> Vec<bool> {
    let mut ok: Vec<bool> = m.funcs.iter().map(|f| supported(m, f)).collect();
    loop {
        let mut changed = false;
        for (i, f) in m.funcs.iter().enumerate() {
            let calls_other = ok[i]
                && f.blocks
                    .iter()
                    .flat_map(|b| &b.insts)
                    .any(|inst| callees_of(m, inst).iter().any(|c| !ok[*c as usize]));
            if calls_other {
                ok[i] = false;
                changed = true;
            }
        }
        if !changed {
            return ok;
        }
    }
}

type Entry = unsafe extern "C" fn(*mut Ctx, *const u64) -> u8;

// Calls after which a function without loops or direct recursion is compiled; until then the
// IR interpreter runs it (compiling costs more than running a short function a few times).
const HOT_CALLS: u32 = 16;

thread_local! {
    // Tests compile on the first call, so `dual` runs as much native code as possible.
    static HOT: std::cell::Cell<u32> = const {
        std::cell::Cell::new(if cfg!(test) { 1 } else { HOT_CALLS })
    };
}

/// Sets this thread's compile threshold (the benchmarks use the real one).
#[cfg(test)]
pub fn set_hot_calls(n: u32) {
    HOT.with(|h| h.set(n));
}

#[cfg(test)]
pub const DEFAULT_HOT_CALLS: u32 = HOT_CALLS;

// A loop (a branch back to an earlier block; lowering numbers blocks in source order) or a call
// of itself: likely to run long, so it is compiled on its first call.
fn eager(f: &Func, id: FuncId) -> bool {
    f.blocks.iter().enumerate().any(|(k, b)| {
        let back = |t: &u32| (*t as usize) <= k;
        let loops = match &b.term {
            Term::Jump(t) => back(t),
            Term::Br { then, els, .. } => back(then) || back(els),
            _ => false,
        };
        loops
            || b.insts
                .iter()
                .any(|i| matches!(i, Inst::Call { func, .. } if *func == id))
    })
}

/// Native code for one lowered module, compiled function by function on first call.
pub struct Jit<'m> {
    ir: &'m Module,
    cl: Option<JITModule>,
    ok: Vec<bool>,
    // Cranelift ids of each compiled function's body and of its entry trampoline.
    ids: Vec<Option<(ClId, ClId)>>,
    entries: Vec<Option<Entry>>,
    helpers: [ClId; 19],
    charges: Vec<ChargeSite>,
    fails: Vec<Diagnostic>,
    maths: Vec<MathSite>,
    heaps: Vec<HeapSite>,
    dyns: Vec<DynSite>,
    fctx: FunctionBuilderContext,
    calls: Vec<u32>,
    hot: u32,
    // `rc_counts_inline`.
    inline_rc: bool,
    // Where native code reads struct and enum values itself (`None`: always through helpers).
    layout: Option<layout::Layout>,
    // The objects of the traced heap, when values are on it (`traced`).
    traced: Option<Traces>,
    // `Limits::step_budget`: without it, native code has no step checks at all.
    budget: bool,
    // After a failed compilation nothing more runs natively (the module may hold declarations
    // without code).
    broken: bool,
    // Tests: make the next compilation fail.
    #[cfg(test)]
    inject_failure: bool,
}

impl Drop for Jit<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.cl.take() {
            // SAFETY: entry pointers die with `self`; no native call is running (calls borrow
            // `self` mutably).
            unsafe { m.free_memory() };
        }
    }
}

impl<'m> Jit<'m> {
    /// `None` when Cranelift does not support this machine; the interpreter runs everything.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(ir: &'m Module) -> Option<Self> {
        Self::with_budget(ir, true)
    }

    /// `new`, with step checks in the code only when `budget` is on (`Limits::step_budget`).
    pub fn with_budget(ir: &'m Module, budget: bool) -> Option<Self> {
        // Arguments and return values are 64-bit words whose low byte holds a `boolean`.
        if cfg!(target_endian = "big") {
            return None;
        }
        let traces = match features::heap() {
            HeapMode::Off => None,
            _ if !traced::SUPPORTED => return None,
            mode => Some(Traces::of(ir, mode)?),
        };
        let traced = traces.is_some();
        cranelift_native::builder().ok()?;
        // Inline stack probes touch every page of a large frame (Windows grows the stack only
        // through its guard page).
        let flags = [
            ("opt_level", "speed"),
            ("enable_probestack", "true"),
            ("probestack_strategy", "inline"),
        ];
        let mut b = JITBuilder::with_flags(&flags, default_libcall_names()).ok()?;
        b.symbol("qx_charge", qx_charge as *const u8);
        b.symbol("qx_fail", qx_fail as *const u8);
        b.symbol("qx_fmod", qx_fmod as *const u8);
        b.symbol("qx_math", qx_math as *const u8);
        let heap = if traced { traced::qx_object } else { qx_heap };
        b.symbol("qx_heap", heap as *const u8);
        b.symbol("qx_retain", qx_retain as *const u8);
        b.symbol("qx_release", qx_release as *const u8);
        b.symbol("qx_upcast", qx_upcast as *const u8);
        b.symbol("qx_unbox", qx_unbox as *const u8);
        b.symbol("qx_dyn", qx_dyn as *const u8);
        b.symbol("qx_elem", qx_elem as *const u8);
        b.symbol("qx_field", qx_field as *const u8);
        b.symbol("qx_span", qx_span as *const u8);
        b.symbol("qx_elem_ref", qx_elem_ref as *const u8);
        b.symbol("qx_fields", qx_fields as *const u8);
        b.symbol("qx_elem_field", qx_elem_field as *const u8);
        let new = if traced {
            traced::qx_object_new
        } else {
            qx_new
        };
        b.symbol("qx_new", new as *const u8);
        b.symbol("qx_barrier", traced::qx_barrier as *const u8);
        b.symbol("qx_map_find", traced::qx_map_find as *const u8);
        let mut cl = JITModule::new(b);
        let ptr = cl.target_config().pointer_type();
        let mut sig = cl.make_signature();
        sig.params = vec![AbiParam::new(ptr), AbiParam::new(types::I32)];
        sig.returns = vec![AbiParam::new(types::I8)];
        let charge = cl
            .declare_function("qx_charge", Linkage::Import, &sig)
            .ok()?;
        let fail = cl.declare_function("qx_fail", Linkage::Import, &sig).ok()?;
        let mut fsig = cl.make_signature();
        fsig.params = vec![AbiParam::new(types::F64), AbiParam::new(types::F64)];
        fsig.returns = vec![AbiParam::new(types::F64)];
        let fmod = cl
            .declare_function("qx_fmod", Linkage::Import, &fsig)
            .ok()?;
        let mut msig = cl.make_signature();
        msig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        msig.returns = vec![AbiParam::new(types::I8)];
        let math = cl
            .declare_function("qx_math", Linkage::Import, &msig)
            .ok()?;
        let mut hsig = cl.make_signature();
        hsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(ptr),
        ];
        hsig.returns = vec![AbiParam::new(types::I8)];
        let heap = cl
            .declare_function("qx_heap", Linkage::Import, &hsig)
            .ok()?;
        let mut rsig = cl.make_signature();
        // A full 32-bit kind: Cranelift does not extend narrow arguments for Rust callees.
        rsig.params = vec![AbiParam::new(types::I64), AbiParam::new(types::I32)];
        let retain = cl
            .declare_function("qx_retain", Linkage::Import, &rsig)
            .ok()?;
        let release = cl
            .declare_function("qx_release", Linkage::Import, &rsig)
            .ok()?;
        let mut usig = cl.make_signature();
        usig.params = vec![AbiParam::new(types::I64), AbiParam::new(types::I32)];
        usig.returns = vec![AbiParam::new(types::I64)];
        let upcast = cl
            .declare_function("qx_upcast", Linkage::Import, &usig)
            .ok()?;
        let unbox = cl
            .declare_function("qx_unbox", Linkage::Import, &usig)
            .ok()?;
        let mut dsig = cl.make_signature();
        dsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(types::I64),
        ];
        dsig.returns = vec![AbiParam::new(types::I32)];
        let dynf = cl.declare_function("qx_dyn", Linkage::Import, &dsig).ok()?;
        let mut esig = cl.make_signature();
        esig.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
            AbiParam::new(types::I32),
        ];
        esig.returns = vec![AbiParam::new(types::I64)];
        let elem = cl
            .declare_function("qx_elem", Linkage::Import, &esig)
            .ok()?;
        let field = cl
            .declare_function("qx_field", Linkage::Import, &esig)
            .ok()?;
        let mut ssig = cl.make_signature();
        ssig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I64),
            AbiParam::new(types::I32),
        ];
        ssig.returns = vec![AbiParam::new(types::I64)];
        let span = cl
            .declare_function("qx_span", Linkage::Import, &ssig)
            .ok()?;
        let elem_ref = cl
            .declare_function("qx_elem_ref", Linkage::Import, &esig)
            .ok()?;
        let mut fsig2 = cl.make_signature();
        fsig2.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
        ];
        let fields = cl
            .declare_function("qx_fields", Linkage::Import, &fsig2)
            .ok()?;
        let mut efsig = cl.make_signature();
        efsig.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        efsig.returns = vec![AbiParam::new(types::I64)];
        let elem_field = cl
            .declare_function("qx_elem_field", Linkage::Import, &efsig)
            .ok()?;
        let mut nsig = cl.make_signature();
        nsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(ptr),
        ];
        nsig.returns = vec![AbiParam::new(types::I64)];
        let new = cl.declare_function("qx_new", Linkage::Import, &nsig).ok()?;
        let mut bsig = cl.make_signature();
        bsig.params = vec![AbiParam::new(ptr), AbiParam::new(types::I64)];
        let barrier = cl
            .declare_function("qx_barrier", Linkage::Import, &bsig)
            .ok()?;
        let mut msig = cl.make_signature();
        msig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        msig.returns = vec![AbiParam::new(types::I64)];
        let map_find = cl
            .declare_function("qx_map_find", Linkage::Import, &msig)
            .ok()?;
        Some(Jit {
            ir,
            cl: Some(cl),
            ok: jitable(ir),
            ids: vec![None; ir.funcs.len()],
            entries: vec![None; ir.funcs.len()],
            helpers: [
                charge, fail, fmod, math, heap, retain, release, upcast, unbox, dynf, elem, field,
                span, elem_ref, fields, elem_field, new, barrier, map_find,
            ],
            charges: Vec::new(),
            fails: Vec::new(),
            maths: Vec::new(),
            heaps: Vec::new(),
            dyns: Vec::new(),
            fctx: FunctionBuilderContext::new(),
            calls: vec![0; ir.funcs.len()],
            hot: HOT.with(std::cell::Cell::get),
            inline_rc: rc_counts_inline(),
            layout: layout::Layout::probe().filter(|_| rc_counts_inline() && !traced),
            traced: traces,
            budget,
            broken: false,
            #[cfg(test)]
            inject_failure: false,
        })
    }

    /// Whether function `id` is native code once called.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn compiles(&self, id: FuncId) -> bool {
        self.ok[id as usize]
    }

    // What a native call shares with the runtime; `ctx.rt` is still to be set.
    fn context(&self, m: &mut Machine) -> (Rt, Ctx) {
        let (steps, next_poll, max_steps) = m.budget();
        let rt = Rt {
            machine: (m as *mut Machine<'_>).cast::<Machine<'static>>(),
            charges: &self.charges,
            fails: &self.fails,
            maths: &self.maths,
            heaps: &self.heaps,
            dyns: &self.dyns,
            err: None,
            objects: std::ptr::null_mut(),
            frames: &[],
            top: 0,
        };
        let ctx = Ctx {
            steps,
            next_poll,
            max_steps,
            depth: m.depth() as u64,
            ret: 0,
            rt: std::ptr::null_mut(),
            marking: std::ptr::null(),
            sizes: std::ptr::null_mut(),
        };
        (rt, ctx)
    }

    // `id` and the functions it calls that are not compiled yet.
    fn closure(&self, id: FuncId) -> Vec<(FuncId, Cow<'m, Func>)> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(f) = stack.pop() {
            if !seen.insert(f) || self.ids[f as usize].is_some() {
                continue;
            }
            // A function with every call of it copied (`inline`) needs no code of its own here.
            let func = inline::expand(self.ir, f, self.traced.is_none())
                .map_or(Cow::Borrowed(&self.ir.funcs[f as usize]), Cow::Owned);
            for i in func.blocks.iter().flat_map(|b| &b.insts) {
                stack.extend(callees_of(self.ir, i));
            }
            out.push((f, func));
        }
        out
    }

    fn compile(&mut self, id: FuncId) -> Result<(), String> {
        #[cfg(test)]
        if std::mem::take(&mut self.inject_failure) {
            return Err("injected failure".into());
        }
        let batch = self.closure(id);
        if batch.iter().any(|(f, _)| !self.ok[*f as usize]) {
            return Err("calls a function that is not compiled".into());
        }
        let mut cl = self.cl.take().ok_or("no module")?;
        let r = self.compile_batch(&mut cl, &batch);
        self.cl = Some(cl);
        r
    }

    fn compile_batch(
        &mut self,
        cl: &mut JITModule,
        batch: &[(FuncId, Cow<'m, Func>)],
    ) -> Result<(), String> {
        let ptr = cl.target_config().pointer_type();
        for &(f, _) in batch {
            let func = &self.ir.funcs[f as usize];
            let mut sig = cl.make_signature();
            sig.params.push(AbiParam::new(ptr));
            for p in &func.params {
                sig.params
                    .push(AbiParam::new(cl_ty(p.ty).ok_or("param type")?));
            }
            sig.returns.push(AbiParam::new(types::I8));
            let body = cl
                .declare_function(&format!("f{f}"), Linkage::Local, &sig)
                .map_err(|e| e.to_string())?;
            let mut tsig = cl.make_signature();
            tsig.params = vec![AbiParam::new(ptr), AbiParam::new(ptr)];
            tsig.returns = vec![AbiParam::new(types::I8)];
            let entry = cl
                .declare_function(&format!("t{f}"), Linkage::Local, &tsig)
                .map_err(|e| e.to_string())?;
            self.ids[f as usize] = Some((body, entry));
        }
        let mut ctx = cl.make_context();
        for (f, src) in batch {
            let f = *f;
            let (body, entry) = self.ids[f as usize].ok_or("undeclared")?;
            ctx.func.signature = cl.declarations().get_function_decl(body).signature.clone();
            self.body(cl, &mut ctx.func, src)?;
            cl.define_function(body, &mut ctx)
                .map_err(|e| format!("fn {}: {e:?}", self.ir.funcs[f as usize].name))?;
            cl.clear_context(&mut ctx);
            ctx.func.signature = cl.declarations().get_function_decl(entry).signature.clone();
            self.trampoline(cl, &mut ctx.func, f, body);
            cl.define_function(entry, &mut ctx)
                .map_err(|e| format!("entry {f}: {e:?}"))?;
            cl.clear_context(&mut ctx);
        }
        cl.finalize_definitions().map_err(|e| e.to_string())?;
        for &(f, _) in batch {
            let (_, entry) = self.ids[f as usize].ok_or("undeclared")?;
            let p = cl.get_finalized_function(entry);
            // SAFETY: `t{f}` was defined with the `Entry` signature in the default call
            // convention, which is `extern "C"` on this target.
            self.entries[f as usize] = Some(unsafe { std::mem::transmute::<*const u8, Entry>(p) });
        }
        Ok(())
    }

    // `t{f}(ctx, args)`: loads the arguments from the array and calls the body.
    fn trampoline(&mut self, cl: &mut JITModule, func: &mut cl::Function, f: FuncId, body: ClId) {
        let fref = cl.declare_func_in_func(body, func);
        let mut b = FunctionBuilder::new(func, &mut self.fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (ctx, args) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let mut vals = vec![ctx];
        for (i, p) in self.ir.funcs[f as usize].params.iter().enumerate() {
            let t = cl_ty(p.ty).expect("checked by `supported`");
            vals.push(b.ins().load(t, MemFlagsData::trusted(), args, 8 * i as i32));
        }
        let call = b.ins().call(fref, &vals);
        let st = b.inst_results(call)[0];
        b.ins().return_(&[st]);
        b.seal_all_blocks();
        b.finalize(cl.target_config());
    }

    fn body(
        &mut self,
        cl: &mut JITModule,
        func: &mut cl::Function,
        src: &Func,
    ) -> Result<(), String> {
        let ir = self.ir;
        let mut callees = std::collections::HashMap::new();
        for inst in src.blocks.iter().flat_map(|b| &b.insts) {
            for callee in callees_of(ir, inst) {
                if let (Some((body, _)), false) =
                    (self.ids[callee as usize], callees.contains_key(&callee))
                {
                    callees.insert(callee, cl.declare_func_in_func(body, func));
                }
            }
        }
        let helpers = self.helpers.map(|h| cl.declare_func_in_func(h, func));
        let layout = self.layout;
        let traced = self.traced.is_some();
        let mut borrowed = match traced {
            true => vec![false; src.regs.len()],
            false => borrowed_loads(src),
        };
        // Without a layout these reads go to helpers, which return counted values.
        let parts = match layout {
            Some(_) => borrowed_parts(src, &mut borrowed),
            None => vec![false; src.regs.len()],
        };
        let g = Gen {
            config: cl.target_config(),
            b: FunctionBuilder::new(func, &mut self.fctx),
            ir,
            src,
            callees,
            charge: helpers[0],
            fail: helpers[1],
            fmod: helpers[2],
            math: helpers[3],
            heap: helpers[4],
            retain: helpers[5],
            release: helpers[6],
            upcast: helpers[7],
            unbox: helpers[8],
            dynf: helpers[9],
            elem: helpers[10],
            field: helpers[11],
            span: helpers[12],
            elem_ref: helpers[13],
            fields: helpers[14],
            elem_field: helpers[15],
            new: helpers[16],
            barrier: helpers[17],
            map_find: helpers[18],
            charges: &mut self.charges,
            fails: &mut self.fails,
            maths: &mut self.maths,
            heaps: &mut self.heaps,
            dyns: &mut self.dyns,
            ctx: cl::Value::from_u32(0),
            depth: cl::Value::from_u32(0),
            level: 0,
            err: cl::Block::from_u32(0),
            slots: Vec::new(),
            regs: Vec::new(),
            owned: Vec::new(),
            frame: None,
            in_frame: std::collections::HashMap::new(),
            moved: match traced {
                true => vec![false; src.regs.len()],
                false => moved_regs(ir, src, &borrowed),
            },
            borrowed,
            parts,
            cache: std::collections::HashMap::new(),
            uses: use_counts(src),
            pending_sets: std::collections::HashMap::new(),
            floats: std::collections::HashMap::new(),
            live: std::collections::HashSet::new(),
            reg_slot: Vec::new(),
            inline_rc: self.inline_rc,
            layout: self.layout,
            traced,
            traces: self.traced.as_ref(),
            known: std::collections::HashSet::new(),
            places: flat::Places::default(),
            held: flat::Held::default(),
            now: flat::Now::default(),
            lens: std::collections::HashMap::new(),
            budget: self.budget,
            steps: Variable::from_u32(0),
            limit: Variable::from_u32(0),
        };
        g.function()
    }
}

impl Native for Jit<'_> {
    fn has(&mut self, id: FuncId) -> bool {
        if self.broken || !self.ok[id as usize] {
            return false;
        }
        if self.entries[id as usize].is_some() {
            return true;
        }
        let calls = &mut self.calls[id as usize];
        *calls = calls.saturating_add(1);
        if *calls < self.hot && !eager(&self.ir.funcs[id as usize], id) {
            return false;
        }
        if let Err(e) = self.compile(id) {
            // A Cranelift failure is a bug: tests and debug builds stop; release builds interpret
            // everything from here on.
            #[cfg(test)]
            let injected = e == "injected failure";
            #[cfg(not(test))]
            let injected = false;
            debug_assert!(injected, "JIT of {}: {e}", self.ir.funcs[id as usize].name);
            self.broken = true;
            return false;
        }
        self.entries[id as usize].is_some()
    }

    fn call(
        &mut self,
        id: FuncId,
        args: Vec<Value>,
        m: &mut Machine,
        heap: Option<Traced>,
    ) -> R<Value> {
        debug_assert!(self.traced.is_some() == heap.is_some());
        if let Some(heap) = heap {
            return self.call_traced(id, args, m, heap);
        }
        let f = &self.ir.funcs[id as usize];
        let entry = self.entries[id as usize].ok_or_else(|| internal(f.span))?;
        if args.len() != f.params.len() {
            return Err(internal(f.span));
        }
        // The callee owns the reference words it receives.
        let mut raw: Vec<u64> = Vec::with_capacity(args.len());
        for ((v, ty), p) in args.into_iter().zip(&f.param_tys).zip(&f.params) {
            match to_word(coerce(v, *ty), p.ty) {
                Some(w) => raw.push(w),
                None => {
                    for (w, p) in raw.iter().zip(&f.params) {
                        if let Some(kind) = ref_kind(p.ty) {
                            qx_release(*w, u32::from(kind));
                        }
                    }
                    return Err(internal(f.span));
                }
            }
        }
        let (mut rt, mut ctx) = self.context(m);
        ctx.rt = &mut rt;
        // SAFETY: `entry` is finalized code of this module with the `Entry` signature; `raw`
        // holds one word per parameter; `m` is only used through `rt` until the call returns.
        let status = unsafe { entry(&mut ctx, raw.as_ptr()) };
        m.set_budget(ctx.steps, ctx.next_poll);
        m.set_depth(ctx.depth as usize);
        if status != 0 {
            return Err(rt.err.take().unwrap_or_else(|| internal(f.span)));
        }
        Ok(match f.ret {
            IrTy::I64 => Value::Int(ctx.ret as i64),
            IrTy::F64 => Value::Double(f64::from_bits(ctx.ret)),
            IrTy::Bool => Value::Bool(ctx.ret & 0xff != 0),
            // SAFETY: a nonzero reference result is an owned word the callee handed over.
            t if is_ref(t) && ctx.ret != 0 => {
                unsafe { take_word(ctx.ret, t) }.ok_or_else(|| internal(f.span))?
            }
            t if is_ref(t) && !nullable(t) => return Err(internal(f.span)),
            _ => Value::Unit,
        })
    }
}

// A stack slot of at least `bytes` bytes. Cranelift puts the registers it spills after the slots
// and gives a `double` 16 bytes there: were the slots not a multiple of 16, such a value could lie
// across two cache lines or pages, and a loop that spills one ran up to four times slower.
fn stack_slot(b: &mut FunctionBuilder, bytes: u32) -> cl::StackSlot {
    let size = bytes.next_multiple_of(16);
    let data = cl::StackSlotData::new(cl::StackSlotKind::ExplicitSlot, size, 3);
    b.create_sized_stack_slot(data)
}

// Translation of one IR function.
struct Gen<'a, 'b> {
    b: FunctionBuilder<'b>,
    config: cranelift_codegen::isa::TargetFrontendConfig,
    ir: &'a Module,
    src: &'a Func,
    callees: std::collections::HashMap<FuncId, cl::FuncRef>,
    charge: cl::FuncRef,
    fail: cl::FuncRef,
    fmod: cl::FuncRef,
    math: cl::FuncRef,
    heap: cl::FuncRef,
    retain: cl::FuncRef,
    release: cl::FuncRef,
    upcast: cl::FuncRef,
    unbox: cl::FuncRef,
    dynf: cl::FuncRef,
    elem: cl::FuncRef,
    field: cl::FuncRef,
    span: cl::FuncRef,
    elem_ref: cl::FuncRef,
    fields: cl::FuncRef,
    elem_field: cl::FuncRef,
    new: cl::FuncRef,
    barrier: cl::FuncRef,
    // `qx_map_find`.
    map_find: cl::FuncRef,
    charges: &'a mut Vec<ChargeSite>,
    fails: &'a mut Vec<Diagnostic>,
    maths: &'a mut Vec<MathSite>,
    heaps: &'a mut Vec<HeapSite>,
    dyns: &'a mut Vec<DynSite>,
    ctx: cl::Value,
    // `ctx.depth` on entry, and how many copied calls (`inline`) the code being made is inside.
    depth: cl::Value,
    level: u32,
    // Returns status 1: a helper stored the diagnostic.
    err: cl::Block,
    slots: Vec<Variable>,
    regs: Vec<Option<Variable>>,
    // Slots and registers holding reference words: each owns one count of its value, given up
    // when it is overwritten and when the function returns or fails.
    owned: Vec<(Variable, u8, bool)>,
    // The stack slot of the reference variables, and the offset of each by its number, when there
    // are many.
    frame: Option<cl::StackSlot>,
    in_frame: std::collections::HashMap<u32, i32>,
    // Registers that borrow the count of the slot they are loaded from (`borrowed_loads`).
    borrowed: Vec<bool>,
    // The borrowed registers of `borrowed_parts`, whose value is never 0.
    parts: Vec<bool>,
    // Registers that give their count to their only use (`moved_regs`).
    moved: Vec<bool>,
    cache: std::collections::HashMap<u32, SlotCache>,
    // How many instructions and terminators read each register.
    uses: Vec<u32>,
    // `elem_set_start` of the current block: by the position of the `SetField` that stores
    // through it, the variable holding the field address (0 for none), the `Index`
    // and whether the address is always there (`element_field`).
    pending_sets: std::collections::HashMap<usize, (Variable, Inst, bool)>,
    // The `float` each `double` made by `promote` came from.
    floats: std::collections::HashMap<cl::Value, cl::Value>,
    // Struct slots known to hold a value at this point of the current block.
    live: std::collections::HashSet<u32>,
    // The slot each borrowing register is loaded from.
    reg_slot: Vec<Option<u32>>,
    inline_rc: bool,
    layout: Option<layout::Layout>,
    traced: bool,
    traces: Option<&'a Traces>,
    // References known not to be 0 at this point of the current block, on the traced heap.
    known: std::collections::HashSet<cl::Value>,
    places: flat::Places,
    held: flat::Held,
    now: flat::Now,
    // The length of the array in a slot of the traced heap, kept while the slot holds it.
    lens: std::collections::HashMap<u32, Variable>,
    budget: bool,
    // `ctx.steps` and the first step count that needs `qx_charge` (`Gen::load_budget`), kept in
    // registers: written back before every call that reads or charges the budget (`qx_charge`,
    // `qx_heap`, native callees) and before returning, read again after those calls. A failure
    // ends the run, so the error path writes nothing back.
    steps: Variable,
    limit: Variable,
}

impl Gen<'_, '_> {
    fn function(mut self) -> Result<(), String> {
        let src = self.src;
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        let blocks: Vec<cl::Block> = src.blocks.iter().map(|_| self.b.create_block()).collect();
        self.err = self.b.create_block();
        self.b.switch_to_block(entry);
        self.ctx = self.b.block_params(entry)[0];
        self.steps = self.b.declare_var(types::I64);
        self.limit = self.b.declare_var(types::I64);
        self.load_budget();
        let flags = MemFlagsData::trusted();
        self.depth = self.b.ins().load(types::I64, flags, self.ctx, DEPTH);
        // The traced heap finds references by itself: nothing here owns one.
        let refs = match self.traced {
            true => 0,
            false => owned_refs(src, &self.borrowed),
        };
        if refs > MAX_SSA_REFS {
            self.frame = Some(stack_slot(&mut self.b, 8 * refs as u32));
        }
        for s in &src.slots {
            let t = cl_ty(s.ty).ok_or("slot type")?;
            let v = self.b.declare_var(t);
            if ref_kind(s.ty).is_some() {
                self.place(v);
            }
            let zero = self.zero(t);
            self.write_var(v, zero);
            self.slots.push(v);
            if let Some(kind) = ref_kind(s.ty) {
                self.owned.push((v, kind, false));
            }
        }
        for (k, r) in src.regs.iter().enumerate() {
            let var = cl_ty(*r).map(|t| self.b.declare_var(t));
            if self.borrowed[k] {
                if let Some(v) = var {
                    let zero = self.b.ins().iconst(types::I64, 0);
                    self.write_var(v, zero);
                }
                self.regs.push(var);
                continue;
            }
            if let (Some(v), Some(kind)) = (var, ref_kind(*r)) {
                self.place(v);
                let zero = self.b.ins().iconst(types::I64, 0);
                self.write_var(v, zero);
                self.owned.push((v, kind, self.moved[k]));
            }
            self.regs.push(var);
        }
        if self.traced {
            self.plan_lengths();
            if let Some(t) = self.traces.filter(|t| t.shapes().any_flat()) {
                self.places = flat::Places::of(self.ir, self.src, t);
            }
        } else {
            self.plan_cache();
        }
        for i in 0..src.params.len() {
            let p = self.b.block_params(entry)[i + 1];
            self.write_var(self.slots[i], p);
            self.refresh(i as u32);
        }
        self.b.ins().jump(blocks[0], &[]);
        for (k, blk) in src.blocks.iter().enumerate() {
            self.b.switch_to_block(blocks[k]);
            let sets = match self.traced {
                true => Default::default(),
                false => element_sets(self.ir, src, &self.uses, &blk.insts),
            };
            self.pending_sets.clear();
            self.known.clear();
            self.held.clear();
            self.now.clear();
            self.live.clear();
            let mut at = 0;
            while at < blk.insts.len() {
                if let Some(&m) = sets.get(&at) {
                    self.elem_set_start(&blk.insts[at], &blk.insts[m], m)?;
                    at += 1;
                    continue;
                }
                if let Some((var, index, direct)) = self.pending_sets.remove(&at) {
                    match &blk.insts[at] {
                        Inst::SetField {
                            base,
                            index: f,
                            op,
                            value,
                            span,
                        } if direct => {
                            let ptr = self.read_var(var);
                            let t = self.declared(*base, Some(*f)).ok_or("element field")?;
                            let kind = elem_kind(IrTy::of(t)).ok_or("element field")?;
                            self.store_through(ptr, *op, *value, (kind, t), *span)?;
                        }
                        set => self.elem_set_end(var, &index, set)?,
                    }
                    at += 1;
                    continue;
                }
                if let Some(pair) = blk.insts.get(at..at + 2) {
                    if self.elem_field(pair)? {
                        self.held.clear();
                        self.now.clear();
                        at += 2;
                        continue;
                    }
                }
                self.inst(&blk.insts[at])?;
                self.after(&blk.insts[at]);
                at += 1;
            }
            self.term(&blk.term, &blocks)?;
        }
        self.b.switch_to_block(self.err);
        self.release_all(true);
        let one = self.b.ins().iconst(types::I8, 1);
        self.b.ins().return_(&[one]);
        self.b.seal_all_blocks();
        self.b.finalize(self.config);
        Ok(())
    }

    // The reference variables of a function with more than `MAX_SSA_REFS` of them are in memory
    // (`frame`), every other variable in registers.
    fn read_var(&mut self, var: Variable) -> cl::Value {
        match (self.frame, self.in_frame.get(&var.as_u32())) {
            (Some(slot), Some(&at)) => self.b.ins().stack_load(types::I64, types::I64, slot, at),
            _ => self.b.use_var(var),
        }
    }

    fn write_var(&mut self, var: Variable, v: cl::Value) {
        match (self.frame, self.in_frame.get(&var.as_u32())) {
            (Some(slot), Some(&at)) => {
                self.b.ins().stack_store(types::I64, v, slot, at);
            }
            _ => self.b.def_var(var, v),
        }
    }

    // Gives the reference variable `var` a place in the frame, if this function has one.
    fn place(&mut self, var: Variable) {
        if self.frame.is_some() {
            let at = 8 * self.in_frame.len() as i32;
            self.in_frame.insert(var.as_u32(), at);
        }
    }

    fn zero(&mut self, t: cl::Type) -> cl::Value {
        if t == types::F64 {
            self.b.ins().f64const(0.0)
        } else {
            self.b.ins().iconst(t, 0)
        }
    }

    fn get(&mut self, r: u32) -> Result<cl::Value, String> {
        if let Some(v) = self.now.regs.get(&r) {
            return Ok(*v);
        }
        let v = self.regs[r as usize].ok_or("unit register used")?;
        Ok(self.read_var(v))
    }

    // Defines register `r`; a reference `v` must be owned (it is given to the register), unless
    // the register only borrows (`borrowed_loads`).
    fn set(&mut self, r: u32, v: cl::Value) -> Result<(), String> {
        let var = self.regs[r as usize].ok_or("unit register defined")?;
        self.now.regs.remove(&r);
        if self.borrowed[r as usize] {
            self.write_var(var, v);
            return Ok(());
        }
        match ref_kind(self.src.regs[r as usize]) {
            // A moved register was emptied by its use.
            Some(kind) if !self.moved[r as usize] && !self.traced => {
                let old = self.read_var(var);
                self.write_var(var, v);
                self.count(old, kind, false);
            }
            _ => self.write_var(var, v),
        }
        Ok(())
    }

    // The value of `r` with a count for whoever receives it: the register's own if this is its
    // last use, else a new one.
    fn give(&mut self, r: u32) -> Result<cl::Value, String> {
        let v = self.get(r)?;
        if self.moved[r as usize] {
            self.forget(r)?;
        } else if let Some(kind) = ref_kind(self.src.regs[r as usize]) {
            self.count(v, kind, true);
        }
        Ok(v)
    }

    // The value of `slot`, with its count if it is a reference: the slot is empty afterwards.
    fn take(&mut self, slot: u32) -> cl::Value {
        let var = self.slots[slot as usize];
        let v = self.read_var(var);
        self.now.slots.remove(&slot);
        if ref_kind(self.src.slots[slot as usize].ty).is_some() {
            let zero = self.b.ins().iconst(types::I64, 0);
            self.write_var(var, zero);
            self.live.remove(&slot);
        }
        v
    }

    // Empties a moved register, whose count now belongs to another value.
    fn forget(&mut self, r: u32) -> Result<(), String> {
        let var = self.regs[r as usize].ok_or("unit register moved")?;
        self.now.regs.remove(&r);
        let zero = self.b.ins().iconst(types::I64, 0);
        self.write_var(var, zero);
        Ok(())
    }

    // `qx_retain` (`up`) or `qx_release` of a reference word.
    fn count(&mut self, v: cl::Value, kind: u8, up: bool) {
        if self.traced {
            return;
        }
        let k = self.b.ins().iconst(types::I32, i64::from(kind));
        if !self.inline_rc {
            let f = if up { self.retain } else { self.release };
            self.b.ins().call(f, &[v, k]);
            return;
        }
        // The count is updated here; only dropping the last count calls `qx_release`. A null
        // word has no count.
        let (live, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(v, live, &[], done, &[]);
        self.b.switch_to_block(live);
        let flags = MemFlagsData::trusted();
        let back = -(RC_STRONG_BACK as i32);
        let n = self.b.ins().load(types::I64, flags, v, back);
        if up {
            let n = self.b.ins().iadd_imm_s(n, 1);
            self.b.ins().store(flags, n, v, back);
            self.b.ins().jump(done, &[]);
        } else {
            let only = self.b.ins().icmp_imm_s(IntCC::Equal, n, 1);
            let (last, keep) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(only, last, &[], keep, &[]);
            self.b.switch_to_block(keep);
            let n = self.b.ins().iadd_imm_s(n, -1);
            self.b.ins().store(flags, n, v, back);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(last);
            self.b.ins().call(self.release, &[v, k]);
            self.b.ins().jump(done, &[]);
        }
        self.b.switch_to_block(done);
    }

    // Gives up the counts of every reference variable when the function returns or, with `failed`,
    // fails: only then can a moved register still hold a count.
    fn release_all(&mut self, failed: bool) {
        // On the traced heap there are none, and to read the variables here would keep all of them
        // in registers up to every place that can fail.
        if self.traced {
            return;
        }
        for k in 0..self.owned.len() {
            let (var, kind, moved) = self.owned[k];
            if moved && !failed {
                continue;
            }
            let v = self.read_var(var);
            self.count(v, kind, false);
        }
    }

    // Continues in a fresh block when `cond` is zero; otherwise reports `d`.
    fn fail_if(&mut self, cond: cl::Value, d: Diagnostic) {
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        self.fail_here(d);
        self.b.switch_to_block(cont);
    }

    // Reports `d` and returns status 1.
    fn fail_here(&mut self, d: Diagnostic) {
        self.fails.push(d);
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.fails.len() - 1) as i64);
        self.b.ins().call(self.fail, &[self.ctx, site]);
        self.b.ins().jump(self.err, &[]);
    }

    // Reads `ctx.steps` into `self.steps` and the first count that is not below both the next
    // cancellation poll and `max_steps + 1` into `self.limit`: a charge whose sum stays below
    // `limit` is what `Machine::charge_all` adds at once.
    fn load_budget(&mut self) {
        let flags = MemFlagsData::trusted();
        let ctx = self.ctx;
        let steps = self.b.ins().load(types::I64, flags, ctx, STEPS);
        let poll = self.b.ins().load(types::I64, flags, ctx, NEXT_POLL);
        let max = self.b.ins().load(types::I64, flags, ctx, MAX_STEPS);
        let next = self.b.ins().iadd_imm_s(max, 1);
        let wrapped = self.b.ins().icmp_imm_s(IntCC::Equal, next, 0);
        let all = self.b.ins().iconst(types::I64, -1);
        let next = self.b.ins().select(wrapped, all, next);
        let limit = self.b.ins().umin(poll, next);
        self.write_var(self.steps, steps);
        self.write_var(self.limit, limit);
    }

    // Writes `self.steps` back to `ctx.steps`.
    fn store_budget(&mut self) {
        let steps = self.read_var(self.steps);
        self.b
            .ins()
            .store(MemFlagsData::trusted(), steps, self.ctx, STEPS);
    }

    // `self.steps + n` and whether it is below `self.limit` (no limit or poll in reach).
    fn steps_after(&mut self, n: u64) -> (cl::Value, cl::Value) {
        let steps = self.read_var(self.steps);
        let limit = self.read_var(self.limit);
        let after = self.b.ins().iadd_imm_s(steps, n as i64);
        let fast = self.b.ins().icmp(IntCC::UnsignedLessThan, after, limit);
        (after, fast)
    }

    // `Machine::charge_all(total, parts)`: inline when no limit or poll is in reach.
    fn charge(&mut self, total: u64, parts: Vec<(u64, Span)>) {
        if !self.budget {
            return;
        }
        self.charges.push(ChargeSite { total, parts });
        let site = (self.charges.len() - 1) as i64;
        let (after, fast) = self.steps_after(total);
        let (fast_bb, slow_bb, reload, cont) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(slow_bb);
        self.b.set_cold_block(reload);
        self.b.ins().brif(fast, fast_bb, &[], slow_bb, &[]);
        self.b.switch_to_block(fast_bb);
        self.write_var(self.steps, after);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(slow_bb);
        self.store_budget();
        let site = self.b.ins().iconst(types::I32, site);
        let call = self.b.ins().call(self.charge, &[self.ctx, site]);
        let st = self.b.inst_results(call)[0];
        self.b.ins().brif(st, self.err, &[], reload, &[]);
        self.b.switch_to_block(reload);
        self.load_budget();
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
    }

    fn inst(&mut self, i: &Inst) -> Result<(), String> {
        let src = self.src;
        match i {
            Inst::Charge { total, first, len } => {
                let parts = src.charges[*first as usize..(*first + *len) as usize].to_vec();
                self.charge(*total, parts);
            }
            Inst::Const { dst, value } => {
                let v = match value {
                    Const::I64(n) => self.b.ins().iconst(types::I64, *n),
                    Const::F64(x) => self.b.ins().f64const(*x),
                    Const::Bool(b) => self.b.ins().iconst(types::I8, i64::from(*b)),
                };
                self.set(*dst, v)?;
            }
            Inst::Load { dst, slot } => {
                let v = match self.now.slots.get(slot) {
                    Some(v) => *v,
                    None => self.read_var(self.slots[*slot as usize]),
                };
                if let Some(kind) = ref_kind(src.slots[*slot as usize].ty) {
                    if !self.borrowed[*dst as usize] {
                        self.count(v, kind, true);
                    }
                }
                self.set(*dst, v)?;
            }
            Inst::Store { slot, src: r } => {
                let v = self.give(*r)?;
                let var = self.slots[*slot as usize];
                if let Some(kind) = ref_kind(src.slots[*slot as usize].ty) {
                    if self.traced {
                        self.write_var(var, v);
                    } else {
                        let old = self.read_var(var);
                        self.write_var(var, v);
                        self.count(old, kind, false);
                    }
                    self.refresh(*slot);
                } else {
                    self.write_var(var, v);
                }
            }
            Inst::Widen { dst, src: r } => {
                let x = self.get(*r)?;
                let v = self.b.ins().fcvt_from_sint(types::F64, x);
                self.set(*dst, v)?;
            }
            Inst::IntOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = self.int_op(*op, x, y, *span)?;
                self.set(*dst, v)?;
            }
            Inst::FloatOp { op, dst, a, b, .. } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = self.float_op(*op, x, y)?;
                self.set(*dst, v)?;
            }
            Inst::BoolOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = match op {
                    BinOp::Eq => self.b.ins().icmp(IntCC::Equal, x, y),
                    BinOp::Ne => self.b.ins().icmp(IntCC::NotEqual, x, y),
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                        self.int_op(*op, x, y, *span)?
                    }
                    _ => return Err("boolean op".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Unary {
                op,
                dst,
                src: r,
                span,
            } => {
                let x = self.get(*r)?;
                let v = match (op, src.regs[*r as usize]) {
                    (UnOp::Neg, IrTy::I64) => {
                        let min = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                        self.fail_if(min, overflow(*span));
                        self.b.ins().ineg(x)
                    }
                    (UnOp::Neg, IrTy::F64) => self.b.ins().fneg(x),
                    (UnOp::Not, IrTy::Bool) => self.b.ins().bxor_imm_s(x, 1),
                    (UnOp::BitNot, IrTy::I64) => self.b.ins().bnot(x),
                    _ => return Err("unary operand".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Cast {
                ty, dst, src: r, ..
            } => {
                let x = self.get(*r)?;
                let v = match (ty, src.regs[*r as usize]) {
                    (Ty::Int, IrTy::I64) | (Ty::Double, IrTy::F64) => x,
                    // Java's `(long)` rule, like Rust's `as`: toward zero, NaN -> 0, saturating.
                    (Ty::Int, IrTy::F64) => self.b.ins().fcvt_to_sint_sat(types::I64, x),
                    (Ty::Double, IrTy::I64) => self.b.ins().fcvt_from_sint(types::F64, x),
                    (Ty::F32, IrTy::I64) => {
                        let f = self.b.ins().fcvt_from_sint(types::F32, x);
                        self.promote(f)
                    }
                    (Ty::F32, IrTy::F64) => self.fit(x, Ty::F32),
                    (Ty::I32 | Ty::I16 | Ty::I8, IrTy::I64) => self.wrap(x, *ty),
                    // To an `int` first, saturating, as Java does.
                    (Ty::I32 | Ty::I16 | Ty::I8, IrTy::F64) => {
                        let n = self.b.ins().fcvt_to_sint_sat(types::I32, x);
                        let n = self.b.ins().sextend(types::I64, n);
                        self.wrap(n, *ty)
                    }
                    _ => return Err("cast operand".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Call {
                func,
                dst,
                args,
                span,
            } => self.call(*func, *dst, args, *span)?,
            Inst::Enter { level, span } => {
                self.go_deeper(*span);
                self.level = *level;
            }
            Inst::Leave {
                level,
                clear,
                result,
            } => {
                self.level = *level;
                if let Some((dst, slot)) = result {
                    let v = self.take(*slot);
                    self.set(*dst, v)?;
                }
                for slot in clear.iter() {
                    let kind = ref_kind(src.slots[*slot as usize].ty).ok_or("cleared slot")?;
                    let v = self.take(*slot);
                    self.count(v, kind, false);
                }
            }
            Inst::Upcast { dst, src: r } => {
                if self.flat_struct(*r).is_some() {
                    let x = self.whole(*r)?;
                    return self.set(*dst, x);
                }
                let x = self.get(*r)?;
                // An object as one of a class above it is the same word.
                let kind = ref_kind(src.regs[*r as usize]).ok_or("upcast operand")?;
                if only_null(src.regs[*r as usize]) {
                    return self.set(*dst, x);
                }
                if self.traced || ref_kind(src.regs[*dst as usize]) == Some(kind) {
                    self.count(x, kind, true);
                    return self.set(*dst, x);
                }
                let k = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(self.upcast, &[x, k]);
                let v = self.b.inst_results(call)[0];
                self.set(*dst, v)?;
            }
            Inst::Null { dst } => {
                let v = self.b.ins().iconst(types::I64, 0);
                self.set(*dst, v)?;
            }
            Inst::NonNull { dst, src: r, span } => {
                let x = self.get(*r)?;
                let null = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                let d = Diagnostic::new(Code::NullValue, *span, msg::null_value());
                self.fail_if(null, d);
                if !self.borrowed[*dst as usize] {
                    let kind = ref_kind(src.regs[*r as usize]).ok_or("nullable operand")?;
                    self.count(x, kind, true);
                }
                self.set(*dst, x)?;
            }
            Inst::CallDyn {
                method,
                dst,
                args,
                span,
            } => self.dyn_call(method, *dst, args, *span)?,
            Inst::StdCall {
                name,
                dst,
                args,
                span,
            } if math_call(src, name, args, *dst) => self.math(name, *dst, args, *span)?,
            i if self.traced && self.object(i)? => {}
            i if self.field_ref(i)?
                || self.part_len(i)?
                || self.same(i)?
                || self.class_test(i)? => {}
            i if self.elem(i)? || self.enum_read(i)? => {}
            i if !self.traced && builds_directly(self.ir, src, i) => self.new_value(i)?,
            i => match heap_operands(i) {
                Some((regs, dst, span)) => self.heap(i, regs, dst, span)?,
                None => return Err(format!("unsupported instruction {i:?}")),
            },
        }
        Ok(())
    }

    fn int_op(
        &mut self,
        op: BinOp,
        x: cl::Value,
        y: cl::Value,
        span: Span,
    ) -> Result<cl::Value, String> {
        Ok(match op {
            BinOp::In(num, a) => return self.int_in(num, a, x, y, span),
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                let (v, of) = match op {
                    BinOp::Add => self.b.ins().sadd_overflow(x, y),
                    BinOp::Sub => self.b.ins().ssub_overflow(x, y),
                    _ => self.b.ins().smul_overflow(x, y),
                };
                self.fail_if(of, overflow(span));
                v
            }
            BinOp::Div | BinOp::Rem => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                self.fail_if(
                    zero,
                    Diagnostic::new(Code::DivByZero, span, msg::div_by_zero()),
                );
                let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                if op == BinOp::Div {
                    let min = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                    let of = self.b.ins().band(min, minus_one);
                    self.fail_if(of, overflow(span));
                    self.b.ins().sdiv(x, y)
                } else {
                    // `int.MIN % -1` is 0 (Java, `wrapping_rem`); avoid the hardware trap.
                    let one = self.b.ins().iconst(types::I64, 1);
                    let d = self.b.ins().select(minus_one, one, y);
                    let r = self.b.ins().srem(x, d);
                    let zero = self.b.ins().iconst(types::I64, 0);
                    self.b.ins().select(minus_one, zero, r)
                }
            }
            BinOp::BitAnd => self.b.ins().band(x, y),
            BinOp::BitOr => self.b.ins().bor(x, y),
            BinOp::BitXor => self.b.ins().bxor(x, y),
            BinOp::Shl | BinOp::Shr | BinOp::UShr => {
                // The interpreters' rule: an amount outside 0..=63 is `Q0420`.
                let bad = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, y, 63);
                self.fail_if(
                    bad,
                    Diagnostic::new(Code::ShiftRange, span, msg::shift_range()),
                );
                match op {
                    BinOp::Shl => self.b.ins().ishl(x, y),
                    BinOp::Shr => self.b.ins().sshr(x, y),
                    _ => self.b.ins().ushr(x, y),
                }
            }
            _ => {
                let cc = match op {
                    BinOp::Eq => IntCC::Equal,
                    BinOp::Ne => IntCC::NotEqual,
                    BinOp::Lt => IntCC::SignedLessThan,
                    BinOp::Le => IntCC::SignedLessThanOrEqual,
                    BinOp::Gt => IntCC::SignedGreaterThan,
                    BinOp::Ge => IntCC::SignedGreaterThanOrEqual,
                    _ => return Err("logical op on int".into()),
                };
                self.b.ins().icmp(cc, x, y)
            }
        })
    }

    // The low bits of the integer `v` as a value of type `t`.
    fn wrap(&mut self, v: cl::Value, t: Ty) -> cl::Value {
        let ct = match t {
            Ty::I32 => types::I32,
            Ty::I16 => types::I16,
            Ty::I8 => types::I8,
            _ => return v,
        };
        let low = self.b.ins().ireduce(ct, v);
        self.b.ins().sextend(types::I64, low)
    }

    // The `double` `v` rounded to a `float`: the value it was widened from if it is one.
    fn demote(&mut self, v: cl::Value) -> cl::Value {
        match self.floats.get(&v) {
            Some(f) => *f,
            None => self.b.ins().fdemote(types::F32, v),
        }
    }

    // A `float` as a register holds it.
    fn promote(&mut self, f: cl::Value) -> cl::Value {
        let v = self.b.ins().fpromote(types::F64, f);
        self.floats.insert(v, f);
        v
    }

    // `v` as a variable, field or element of type `t` keeps it (`machine::coerce`).
    fn fit(&mut self, v: cl::Value, t: Ty) -> cl::Value {
        if t == Ty::F32 {
            let f = self.demote(v);
            return self.promote(f);
        }
        self.wrap(v, t)
    }

    // The number at `ptr`, an element of `kind` or a field, as a register of type `ct` holds it.
    fn load_kind(&mut self, ptr: cl::Value, kind: u32, ct: cl::Type) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let at = match kind {
            I32S => types::I32,
            I16S => types::I16,
            I8S => types::I8,
            F32S => types::F32,
            _ => return self.b.ins().load(ct, flags, ptr, 0),
        };
        let v = self.b.ins().load(at, flags, ptr, 0);
        if kind == F32S {
            self.promote(v)
        } else {
            self.b.ins().sextend(types::I64, v)
        }
    }

    // Stores `v` at `ptr`, an element of `kind` or a field, whose declared type is `t`.
    fn save_kind(&mut self, ptr: cl::Value, v: cl::Value, kind: u32, t: Ty) {
        let v = match kind {
            I32S => self.b.ins().ireduce(types::I32, v),
            I16S => self.b.ins().ireduce(types::I16, v),
            I8S => self.b.ins().ireduce(types::I8, v),
            F32S => self.demote(v),
            _ => self.fit(v, t),
        };
        self.b.ins().store(MemFlagsData::trusted(), v, ptr, 0);
    }

    // `BinOp::In` on integers (`machine::int_in`).
    fn int_in(
        &mut self,
        num: Num,
        op: Arith,
        x: cl::Value,
        y: cl::Value,
        span: Span,
    ) -> Result<cl::Value, String> {
        let (t, checked) = match num {
            Num::I64 => (Ty::Int, false),
            Num::I32 => (Ty::I32, false),
            Num::C32 => (Ty::I32, true),
            Num::C16 => (Ty::I16, true),
            Num::C8 => (Ty::I8, true),
            Num::F32 => return Err("float op on int".into()),
        };
        let v = match op {
            // Operands of `checked` operations may be wider than the result's type.
            Arith::Add | Arith::Sub | Arith::Mul if checked => {
                let plain = match op {
                    Arith::Add => BinOp::Add,
                    Arith::Sub => BinOp::Sub,
                    _ => BinOp::Mul,
                };
                self.int_op(plain, x, y, span)?
            }
            Arith::Add => self.b.ins().iadd(x, y),
            Arith::Sub => self.b.ins().isub(x, y),
            Arith::Mul => self.b.ins().imul(x, y),
            Arith::Div | Arith::Rem => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                self.fail_if(
                    zero,
                    Diagnostic::new(Code::DivByZero, span, msg::div_by_zero()),
                );
                if op == Arith::Rem {
                    self.int_op(BinOp::Rem, x, y, span)?
                } else if checked {
                    self.int_op(BinOp::Div, x, y, span)?
                } else if t == Ty::I32 {
                    // Sign-extended `int`s: `MIN / -1` is in range of a `long`.
                    self.b.ins().sdiv(x, y)
                } else {
                    let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                    let one = self.b.ins().iconst(types::I64, 1);
                    let d = self.b.ins().select(minus_one, one, y);
                    let q = self.b.ins().sdiv(x, d);
                    let n = self.b.ins().ineg(x);
                    self.b.ins().select(minus_one, n, q)
                }
            }
            Arith::Shl | Arith::Shr | Arith::UShr => {
                let mask = if t == Ty::Int { 63 } else { 31 };
                let k = self.b.ins().band_imm_s(y, mask);
                match op {
                    Arith::Shl => self.b.ins().ishl(x, k),
                    Arith::Shr => self.b.ins().sshr(x, k),
                    _ if t == Ty::Int => self.b.ins().ushr(x, k),
                    _ => {
                        let low = self.b.ins().ireduce(types::I32, x);
                        let u = self.b.ins().ushr(low, k);
                        self.b.ins().uextend(types::I64, u)
                    }
                }
            }
            Arith::And => self.b.ins().band(x, y),
            Arith::Or => self.b.ins().bor(x, y),
            Arith::Xor => self.b.ins().bxor(x, y),
        };
        let w = self.wrap(v, t);
        if checked {
            let of = self.b.ins().icmp(IntCC::NotEqual, v, w);
            self.fail_if(of, overflow(span));
        }
        Ok(w)
    }

    fn float_op(&mut self, op: BinOp, x: cl::Value, y: cl::Value) -> Result<cl::Value, String> {
        if let BinOp::In(Num::F32, a) = op {
            let (f, g) = (self.demote(x), self.demote(y));
            let v = match a {
                Arith::Add => self.b.ins().fadd(f, g),
                Arith::Sub => self.b.ins().fsub(f, g),
                Arith::Mul => self.b.ins().fmul(f, g),
                Arith::Div => self.b.ins().fdiv(f, g),
                Arith::Rem => {
                    let r = self.float_op(BinOp::Rem, x, y)?;
                    self.b.ins().fdemote(types::F32, r)
                }
                _ => return Err("shift on float".into()),
            };
            return Ok(self.promote(v));
        }
        Ok(match op {
            BinOp::Add => self.b.ins().fadd(x, y),
            BinOp::Sub => self.b.ins().fsub(x, y),
            BinOp::Mul => self.b.ins().fmul(x, y),
            BinOp::Div => self.b.ins().fdiv(x, y),
            BinOp::Rem => {
                let call = self.b.ins().call(self.fmod, &[x, y]);
                self.b.inst_results(call)[0]
            }
            _ => {
                // Rust's float comparisons: `!=` is true for NaN, the others false.
                let cc = match op {
                    BinOp::Eq => FloatCC::Equal,
                    BinOp::Ne => FloatCC::NotEqual,
                    BinOp::Lt => FloatCC::LessThan,
                    BinOp::Le => FloatCC::LessThanOrEqual,
                    BinOp::Gt => FloatCC::GreaterThan,
                    BinOp::Ge => FloatCC::GreaterThanOrEqual,
                    _ => return Err("logical op on double".into()),
                };
                self.b.ins().fcmp(cc, x, y)
            }
        })
    }

    // The IR interpreter's `Call`: aliasing is moot without qubits, then `Machine::enter_call`
    // (one step, then the depth limit), the call, `leave_call`.
    fn call(&mut self, func: FuncId, dst: u32, args: &[u32], span: Span) -> Result<(), String> {
        let vals = self.enter_call(args, span)?;
        let callee = *self.callees.get(&func).ok_or("callee not declared")?;
        self.store_budget();
        let call = self.b.ins().call(callee, &vals);
        let st = self.b.inst_results(call)[0];
        self.leave_call(st, dst)
    }

    // The IR interpreter's `CallDyn`: the method of the receiver's run-time type (`qx_dyn`), then
    // a call like `call`, the receiver passed as that type's own word (`qx_unbox`).
    fn dyn_call(&mut self, method: &str, dst: u32, args: &[u32], span: Span) -> Result<(), String> {
        let cands = dyn_candidates(self.ir, method);
        if self.traced {
            return self.object_call(&cands, dst, args, span);
        }
        self.dyns.push(DynSite {
            types: cands.iter().map(|(t, _)| *t).collect(),
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.dyns.len() - 1) as i64);
        let recv = self.get(args[0])?;
        let call = self.b.ins().call(self.dynf, &[self.ctx, site, recv]);
        let k = self.b.inst_results(call)[0];
        let missing = self.b.ins().icmp_imm_s(IntCC::Equal, k, -1);
        self.fail_if(missing, internal(span));
        // The receiver is replaced by its unboxed word below, so only the other arguments count.
        let mut vals = self.enter_call(&args[1..], span)?;
        self.store_budget();
        let merge = self.b.create_block();
        self.b.append_block_param(merge, types::I8);
        let branches: Vec<cl::Block> = cands.iter().map(|_| self.b.create_block()).collect();
        let mut switch = cranelift_frontend::Switch::new();
        for (i, blk) in branches.iter().enumerate() {
            switch.set_entry(i as u128, *blk);
        }
        // `k` is a valid index here, so the default is never taken.
        let last = *branches.last().ok_or("no candidates")?;
        switch.emit(&mut self.b, k, last);
        for ((_, func), blk) in cands.iter().zip(&branches) {
            self.b.switch_to_block(*blk);
            let kind = ref_kind(self.ir.funcs[*func as usize].params[0].ty).ok_or("receiver")?;
            let kv = self.b.ins().iconst(types::I32, i64::from(kind));
            let un = self.b.ins().call(self.unbox, &[recv, kv]);
            let r = self.b.inst_results(un)[0];
            vals.insert(1, r);
            let callee = *self.callees.get(func).ok_or("callee not declared")?;
            let c = self.b.ins().call(callee, &vals);
            vals.remove(1);
            let st = self.b.inst_results(c)[0];
            self.b.ins().jump(merge, &[cl::BlockArg::Value(st)]);
        }
        self.b.switch_to_block(merge);
        let st = self.b.block_params(merge)[0];
        self.leave_call(st, dst)
    }

    // The start of a call: one step at the call, the depth limit, one level deeper, and the
    // argument words (`ctx` first), each reference retained for the callee.
    fn enter_call(&mut self, args: &[u32], span: Span) -> Result<Vec<cl::Value>, String> {
        self.go_deeper(span);
        let deeper = self
            .b
            .ins()
            .iadd_imm_s(self.depth, i64::from(self.level) + 1);
        self.b
            .ins()
            .store(MemFlagsData::trusted(), deeper, self.ctx, DEPTH);
        let mut vals = vec![self.ctx];
        for a in args {
            // The callee owns its reference arguments.
            vals.push(self.give(*a)?);
        }
        Ok(vals)
    }

    // The step and the depth limit of a call.
    fn go_deeper(&mut self, span: Span) {
        self.charge(1, vec![(1, span)]);
        let deep = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            self.depth,
            MAX_CALL_DEPTH as i64 - i64::from(self.level),
        );
        self.fail_if(
            deep,
            Diagnostic::new(
                Code::RecursionLimit,
                span,
                msg::recursion_limit(MAX_CALL_DEPTH),
            ),
        );
    }

    // The end of a call with status `st`: back one level, then the error path or the result.
    fn leave_call(&mut self, st: cl::Value, dst: u32) -> Result<(), String> {
        let flags = MemFlagsData::trusted();
        let ctx = self.ctx;
        self.b.ins().store(flags, self.depth, ctx, DEPTH);
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        self.load_budget();
        if let Some(t) = cl_ty(self.src.regs[dst as usize]) {
            let v = self.b.ins().load(t, flags, ctx, RET);
            self.set(dst, v)?;
        }
        Ok(())
    }

    // `std.math` through `qx_math`: like `Machine::std_call`, no steps of its own.
    fn math(
        &mut self,
        name: &str,
        dst: u32,
        args: &[(u32, Span)],
        span: Span,
    ) -> Result<(), String> {
        let function = name.strip_prefix("std.math.").ok_or("not std.math")?;
        // Functions with one exact IEEE result and no errors run as one instruction, with the
        // `int` argument widened as `pure::math` does. Only `sqrt` and `abs`: Cranelift may turn
        // `floor`, `ceil` and `trunc` into library calls on x86-64 without SSE4.1.
        if let ([(r, _)], "sqrt" | "abs") = (args, function) {
            if self.src.regs[dst as usize] == IrTy::F64 {
                let x = self.get(*r)?;
                let x = match self.src.regs[*r as usize] {
                    IrTy::F64 => x,
                    IrTy::I64 => self.b.ins().fcvt_from_sint(types::F64, x),
                    _ => return Err("std.math argument".into()),
                };
                let v = if function == "sqrt" {
                    self.b.ins().sqrt(x)
                } else {
                    self.b.ins().fabs(x)
                };
                return self.set(dst, v);
            }
        }
        // Wrapping `int` arithmetic is the plain machine instruction.
        if let [(a, _), (b, _)] = args {
            let int = |r: u32| self.src.regs[r as usize] == IrTy::I64;
            if int(*a) && int(*b) && int(dst) && function.starts_with("wrapping") {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = match function {
                    "wrappingAdd" => self.b.ins().iadd(x, y),
                    "wrappingSub" => self.b.ins().isub(x, y),
                    "wrappingMul" => self.b.ins().imul(x, y),
                    _ => return Err("std.math wrapping function".into()),
                };
                return self.set(dst, v);
            }
        }
        let mut words = Vec::with_capacity(MATH_ARGS);
        let mut tys = Vec::with_capacity(args.len());
        for (r, _) in args {
            let t = self.src.regs[*r as usize];
            let v = self.get(*r)?;
            words.push(match t {
                IrTy::F64 => self.b.ins().bitcast(types::I64, MemFlagsData::new(), v),
                IrTy::Bool => self.b.ins().uextend(types::I64, v),
                _ => v,
            });
            tys.push(t);
        }
        while words.len() < MATH_ARGS {
            words.push(self.b.ins().iconst(types::I64, 0));
        }
        self.maths.push(MathSite {
            function: function.to_string(),
            args: tys,
            span,
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.maths.len() - 1) as i64);
        let call = self
            .b
            .ins()
            .call(self.math, &[self.ctx, site, words[0], words[1]]);
        let st = self.b.inst_results(call)[0];
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        if let Some(t) = cl_ty(self.src.regs[dst as usize]) {
            let v = self.b.ins().load(t, MemFlagsData::trusted(), self.ctx, RET);
            self.set(dst, v)?;
        }
        Ok(())
    }

    // The `Index` of an `element_sets` pair: the address of the field its `SetField` (at `pos`)
    // stores to, in a variable. Without one (out of bounds, ...) the `Index` runs as it is,
    // which reports the error or leaves the element for the `SetField` to run as it is.
    fn elem_set_start(&mut self, index: &Inst, set: &Inst, pos: usize) -> Result<(), String> {
        let (
            Inst::Index { base, index: i, .. },
            Inst::SetField {
                index: f, value, ..
            },
        ) = (index, set)
        else {
            return Err("element store pair".into());
        };
        let t = self.src.regs[*value as usize];
        if let Some(ptr) = self.element_field(index, *f, t)? {
            let var = self.b.declare_var(types::I64);
            self.write_var(var, ptr);
            self.pending_sets.insert(pos, (var, index.clone(), true));
            return Ok(());
        }
        let kind = elem_kind(t).ok_or("element store kind")?;
        let (a, k) = (self.get(*base)?, self.get(*i)?);
        let spec = self
            .b
            .ins()
            .iconst(types::I64, i64::from(*f) << 2 | i64::from(kind));
        let call = self.b.ins().call(self.elem_field, &[a, k, spec]);
        let ptr = self.b.inst_results(call)[0];
        let var = self.b.declare_var(types::I64);
        self.write_var(var, ptr);
        let (slow, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(ptr, done, &[], slow, &[]);
        self.b.switch_to_block(slow);
        self.inst(index)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.pending_sets.insert(pos, (var, index.clone(), false));
        Ok(())
    }

    // The `SetField` of an `element_sets` pair: through the address `elem_set_start` kept, with
    // the store's steps charged inline as in `elem`. Without an address the `SetField` runs as
    // it is; when a limit or poll is in reach or an `int` overflows, the `Index` runs again
    // (nothing between them changed the element) and then the `SetField` as it is.
    fn elem_set_end(&mut self, var: Variable, index: &Inst, set: &Inst) -> Result<(), String> {
        let Inst::SetField {
            base,
            index: f,
            op,
            value,
            ..
        } = set
        else {
            return Err("element store".into());
        };
        let slot_ty = self.declared(*base, Some(*f)).ok_or("element field")?;
        let t = self.src.regs[*value as usize];
        let ct = cl_ty(t).ok_or("element store type")?;
        let ptr = self.read_var(var);
        let (fast, plain, again, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], plain, &[]);
        self.b.switch_to_block(fast);
        let store = self.b.create_block();
        let after = if self.budget {
            let (after, ok) = self.steps_after(1 + u64::from(op.is_some()));
            self.b.ins().brif(ok, store, &[], again, &[]);
            Some(after)
        } else {
            self.b.ins().jump(store, &[]);
            None
        };
        self.b.switch_to_block(store);
        let flags = MemFlagsData::trusted();
        let v = self.get(*value)?;
        let new = match op {
            None => v,
            Some(o) if t == IrTy::F64 => {
                let old = self.b.ins().load(ct, flags, ptr, 0);
                self.float_op(*o, old, v)?
            }
            Some(o) => {
                let old = self.b.ins().load(ct, flags, ptr, 0);
                if let BinOp::In(num, a) = o {
                    self.int_in(*num, *a, old, v, self.src.span)?
                } else {
                    let (n, of) = match o {
                        BinOp::Add => self.b.ins().sadd_overflow(old, v),
                        BinOp::Sub => self.b.ins().ssub_overflow(old, v),
                        _ => self.b.ins().smul_overflow(old, v),
                    };
                    let no = self.b.create_block();
                    self.b.ins().brif(of, again, &[], no, &[]);
                    self.b.switch_to_block(no);
                    n
                }
            }
        };
        self.save_kind(ptr, new, elem_kind(t).ok_or("element store kind")?, slot_ty);
        if let Some(after) = after {
            self.write_var(self.steps, after);
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(plain);
        self.inst(set)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(again);
        self.inst(index)?;
        self.inst(set)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // `a[i].f` as `Index` then `GetField` of its only use, `f` a number or `boolean`: one
    // `qx_elem_field` call gives the field's address and native code loads it, without taking
    // a count of the element. Anything else (no address) runs the two instructions as they are.
    // `false` when the pair is not of that form.
    fn elem_field(&mut self, pair: &[Inst]) -> Result<bool, String> {
        let src = self.src;
        let [Inst::Index {
            dst: r,
            base,
            index,
            ..
        }, Inst::GetField {
            dst,
            recv,
            index: f,
            ..
        }] = pair
        else {
            return Ok(false);
        };
        let t = src.regs[*dst as usize];
        let (Some(kind), Some(ct)) = (elem_kind(t), cl_ty(t)) else {
            return Ok(false);
        };
        if self.traced
            || recv != r
            || ref_kind(src.regs[*base as usize]) != Some(ARRAY)
            || ref_kind(src.regs[*r as usize]) != Some(STRUCT)
            || self.uses.get(*r as usize) != Some(&1)
        {
            return Ok(false);
        }
        if let Some(ptr) = self.element_field(&pair[0], *f, t)? {
            let v = self.b.ins().load(ct, MemFlagsData::trusted(), ptr, 0);
            self.set(*dst, v)?;
            return Ok(true);
        }
        let (a, k) = (self.get(*base)?, self.get(*index)?);
        let spec = self
            .b
            .ins()
            .iconst(types::I64, i64::from(*f) << 2 | i64::from(kind));
        let call = self.b.ins().call(self.elem_field, &[a, k, spec]);
        let ptr = self.b.inst_results(call)[0];
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let v = self.b.ins().load(ct, MemFlagsData::trusted(), ptr, 0);
        self.set(*dst, v)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.inst(&pair[0])?;
        self.inst(&pair[1])?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // The reference word held by the `Value` at address `at` (no count taken): what
    // `Rc::into_raw` gives, past the two counts (`rc_counts_inline`).
    fn reference(&mut self, at: cl::Value) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let rc = self.b.ins().load(types::I64, flags, at, layout::WORD);
        self.b.ins().iadd_imm_s(rc, RC_STRONG_BACK as i64)
    }

    // Leaves the function at an access that native code found to be impossible: `qx_heap` runs the
    // instruction `i` and reports its error with the interpreter's steps. Nothing returns to the
    // code after the access, so its registers and loads need not survive this call.
    fn leave_unless(&mut self, ok: cl::Value, i: &Inst) -> Result<(), String> {
        let (regs, dst, span) = heap_operands(i).ok_or("access operands")?;
        let (dead, cont) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(dead);
        self.b.ins().brif(ok, cont, &[], dead, &[]);
        self.b.switch_to_block(dead);
        self.heap_call(i, &regs, dst, span)?;
        self.fail_here(internal(span));
        self.b.switch_to_block(cont);
        Ok(())
    }

    // The address of element `index` of the array in the slot `base` was loaded from, checked
    // against the length kept in the `SlotCache`; `None` without one for elements of `kind`.
    fn element_address(
        &mut self,
        i: &Inst,
        base: Reg,
        index: Reg,
        kind: u32,
    ) -> Result<Option<cl::Value>, String> {
        let slot = self.reg_slot.get(base as usize).copied().flatten();
        let cached = match slot.and_then(|s| self.cache.get(&s)) {
            Some(SlotCache::Array { kind: k, ptr, len }) if *k == kind => Some((*ptr, *len)),
            _ => None,
        };
        let (p, n) = match (cached, self.layout) {
            // An unknown buffer has length 0, so every index leaves.
            (Some((ptr, len)), _) => (self.read_var(ptr), self.read_var(len)),
            (None, Some(l)) if self.parts[base as usize] => {
                let w = self.get(base)?;
                let flags = MemFlagsData::trusted();
                let tag = self.b.ins().uload8(types::I32, flags, w, l.array_tag);
                let same = self.b.ins().icmp_imm_u(IntCC::Equal, tag, i64::from(kind));
                self.leave_unless(same, i)?;
                let p = self.b.ins().load(types::I64, flags, w, l.array_ptr);
                (p, self.b.ins().load(types::I64, flags, w, l.array_len))
            }
            _ => return Ok(None),
        };
        let k = self.get(index)?;
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, n);
        self.leave_unless(inside, i)?;
        let off = match kind {
            VALUES => self.b.ins().imul_imm_s(k, layout::VALUE_BYTES),
            _ => self.b.ins().ishl_imm_u(k, kind_shift(kind)),
        };
        Ok(Some(self.b.ins().iadd(p, off)))
    }

    // The word of the array, struct, enum or `List`/`Map`/`Random` element (`kind`) that `Index`
    // `i` reads, without a count of its own; `None` without a `SlotCache` of the array.
    fn element(
        &mut self,
        i: &Inst,
        base: Reg,
        index: Reg,
        kind: u8,
    ) -> Result<Option<cl::Value>, String> {
        let Some(tag) = layout::tag(kind) else {
            return Ok(None);
        };
        let Some(at) = self.element_address(i, base, index, VALUES)? else {
            return Ok(None);
        };
        let flags = MemFlagsData::trusted();
        let t = self.b.ins().uload8(types::I32, flags, at, 0);
        let opt = matches!(self.declared(base, None), Some(Ty::Opt(_)));
        self.tagged(i, at, t, tag, opt).map(Some)
    }

    // The reference word of the `Value` at `at`, whose tag byte `t` must be `tag`, or, when `opt`,
    // that of `null` (the word 0).
    fn tagged(
        &mut self,
        i: &Inst,
        at: cl::Value,
        t: cl::Value,
        tag: u8,
        opt: bool,
    ) -> Result<cl::Value, String> {
        let same = self.b.ins().icmp_imm_u(IntCC::Equal, t, i64::from(tag));
        if !opt {
            self.leave_unless(same, i)?;
            return Ok(self.reference(at));
        }
        let unit = i64::from(super::interp::value_tag::UNIT);
        let null = self.b.ins().icmp_imm_u(IntCC::Equal, t, unit);
        let known = self.b.ins().bor(same, null);
        self.leave_unless(known, i)?;
        let w = self.reference(at);
        let zero = self.b.ins().iconst(types::I64, 0);
        Ok(self.b.ins().select(same, w, zero))
    }

    // `==` and `!=` of references that are the same object exactly when their words are equal, and
    // of anything with `null`. `false` for the rest (`String`, enums, interface values).
    fn same(&mut self, i: &Inst) -> Result<bool, String> {
        let Inst::Same { op, dst, a, b } = i else {
            return Ok(false);
        };
        let (ta, tb) = (self.src.regs[*a as usize], self.src.regs[*b as usize]);
        // Two objects of the traced heap may own the same built-in value.
        let words = ref_kind(ta) == ref_kind(tb)
            && match ref_kind(ta) {
                Some(STRUCT | ARRAY) => true,
                Some(NATIVE) => !self.traced,
                _ => false,
            };
        if !words && !only_null(ta) && !only_null(tb) {
            return Ok(false);
        }
        let (x, y) = (self.get(*a)?, self.get(*b)?);
        let cc = match op {
            BinOp::Same => IntCC::Equal,
            _ => IntCC::NotEqual,
        };
        let v = self.b.ins().icmp(cc, x, y);
        self.set(*dst, v)?;
        Ok(true)
    }

    // `x instanceof C` and `(C) x` of an object: its type is `C` or one of the few below it.
    fn class_test(&mut self, i: &Inst) -> Result<bool, String> {
        const MAX_BELOW: usize = 8;
        let Inst::As { dst, src, ty } = i else {
            return Ok(false);
        };
        let kind = |r: Reg| ref_kind(self.src.regs[r as usize]);
        let below = self.ir.layouts.below(*ty);
        let (Some(l), Some(STRUCT), Some(STRUCT)) = (self.layout, kind(*src), kind(*dst)) else {
            return Ok(false);
        };
        if below.is_empty() || below.len() > MAX_BELOW {
            return Ok(false);
        }
        let w = self.get(*src)?;
        let (look, yes, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        let zero = self.b.ins().iconst(types::I64, 0);
        let out = self.b.declare_var(types::I64);
        self.b.def_var(out, zero);
        self.b.ins().brif(w, look, &[], done, &[]);
        self.b.switch_to_block(look);
        let flags = MemFlagsData::trusted();
        let t = self.b.ins().load(types::I32, flags, w, l.struct_ty);
        let mut any = self.b.ins().iconst(types::I8, 0);
        for id in below {
            let is = self
                .b
                .ins()
                .icmp_imm_u(IntCC::Equal, t, i64::from(id.raw()));
            any = self.b.ins().bor(any, is);
        }
        self.b.ins().brif(any, yes, &[], done, &[]);
        self.b.switch_to_block(yes);
        self.count(w, STRUCT, true);
        self.b.def_var(out, w);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        let v = self.b.use_var(out);
        self.set(*dst, v)?;
        Ok(true)
    }

    // The declared type of the element or field that an access to the array or struct in `base`
    // reads or writes.
    fn declared(&self, base: Reg, field: Option<u32>) -> Option<Ty> {
        let t = self.src.regs[base as usize];
        match (t, field) {
            (IrTy::Array(id), None) => Ty::Array(id).elem(),
            (_, Some(f)) => field_ty(self.ir, t, f),
            _ => None,
        }
    }

    // The address of field `f` of the struct word `w`, whose type is `kind`.
    fn field_address(&mut self, l: layout::Layout, w: cl::Value, f: u32, kind: u32) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let buf = self.b.ins().load(types::I64, flags, w, l.struct_fields);
        let payload = if kind == 2 {
            layout::BOOL
        } else {
            layout::WORD
        };
        let off = i64::from(f) * layout::VALUE_BYTES + i64::from(payload);
        self.b.ins().iadd_imm_s(buf, off)
    }

    // The address of the number or `boolean` field `f` of the struct element that `Index` `i`
    // reads, without a count of the element; `None` when native code cannot compute it.
    fn element_field(&mut self, i: &Inst, f: u32, t: IrTy) -> Result<Option<cl::Value>, String> {
        let Inst::Index {
            dst, base, index, ..
        } = i
        else {
            return Ok(None);
        };
        let (Some(l), Some(kind)) = (self.layout, elem_kind(t)) else {
            return Ok(None);
        };
        if self.declared(*dst, Some(f)).map(IrTy::of) != Some(t) {
            return Ok(None);
        }
        let w = self.element(i, *base, *index, STRUCT)?;
        Ok(w.map(|w| self.field_address(l, w, f, kind)))
    }

    // `*ptr = value` or `*ptr op= value` for an element or field of type `t`, charged like
    // `set_index` and `set_field`: a step for the store and one for the operation.
    fn store_through(
        &mut self,
        ptr: cl::Value,
        op: Option<BinOp>,
        value: Reg,
        (kind, t): (u32, Ty),
        span: Span,
    ) -> Result<(), String> {
        if !self.budget {
            return self.store_value(ptr, op, value, (kind, t), span);
        }
        // The rare path, with a limit or poll in reach, makes the store itself: joining the common
        // path before it would keep every value of the store alive across the call to `qx_charge`.
        let steps = 1 + usize::from(op.is_some());
        let (after, fast) = self.steps_after(steps as u64);
        let (common, rare, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(rare);
        self.b.ins().brif(fast, common, &[], rare, &[]);
        self.b.switch_to_block(rare);
        self.charge(steps as u64, vec![(1, span); steps]);
        self.store_value(ptr, op, value, (kind, t), span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(common);
        self.write_var(self.steps, after);
        self.store_value(ptr, op, value, (kind, t), span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // The store of `store_through`, once charged.
    fn store_value(
        &mut self,
        ptr: cl::Value,
        op: Option<BinOp>,
        value: Reg,
        (kind, t): (u32, Ty),
        span: Span,
    ) -> Result<(), String> {
        let mut v = self.get(value)?;
        let reg = IrTy::of(t);
        if reg == IrTy::F64 && self.src.regs[value as usize] == IrTy::I64 {
            v = self.b.ins().fcvt_from_sint(types::F64, v);
        }
        let Some(op) = op else {
            // Not always of type `t`: `compound::lower` stores the result of `p.s += f()` this way.
            self.save_kind(ptr, v, kind, t);
            return Ok(());
        };
        let ct = cl_ty(reg).ok_or("stored type")?;
        let old = self.load_kind(ptr, kind, ct);
        v = match reg {
            IrTy::F64 => self.float_op(op, old, v)?,
            _ => self.int_op(op, old, v, span)?,
        };
        self.save_kind(ptr, v, kind, t);
        Ok(())
    }

    // `elem` through the `SlotCache` of the array or struct: the only checks are the bounds and,
    // once per block, that the slot holds a struct, and a failed one leaves the function.
    fn elem_direct(&mut self, i: &Inst) -> Result<bool, String> {
        let (base, at, value, store) = match i {
            Inst::Index {
                dst, base, index, ..
            } => (*base, Ok(*index), *dst, None),
            Inst::GetField {
                dst, recv, index, ..
            } => (*recv, Err(*index), *dst, None),
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                span,
            } => (*base, Ok(*index), *value, Some((*op, *span))),
            Inst::SetField {
                base,
                index,
                op,
                value,
                span,
            } => (*base, Err(*index), *value, Some((*op, *span))),
            _ => return Ok(false),
        };
        let Some(slot_ty) = self.declared(base, at.err()) else {
            return Ok(false);
        };
        let t = IrTy::of(slot_ty);
        let have = self.src.regs[value as usize];
        let widens = store.is_some() && slot_ty == Ty::Double && have == IrTy::I64;
        let kind = match at {
            Ok(_) => array_kind(self.src.regs[base as usize]),
            Err(_) => elem_kind(t),
        };
        let (Some(kind), Some(ct)) = (kind, cl_ty(t)) else {
            return Ok(false);
        };
        if have != t && !widens || self.layout.is_none() {
            return Ok(false);
        }
        if t == IrTy::Bool && matches!(store, Some((Some(_), _))) {
            return Ok(false);
        }
        let ptr = match at {
            Ok(index) => match self.element_address(i, base, index, kind)? {
                Some(p) => p,
                None => return Ok(false),
            },
            Err(f) if self.parts[base as usize] => {
                let Some(l) = self.layout else {
                    return Ok(false);
                };
                let w = self.get(base)?;
                self.field_address(l, w, f, kind)
            }
            Err(f) => {
                let Some(slot) = self.reg_slot.get(base as usize).copied().flatten() else {
                    return Ok(false);
                };
                let var = match self.cache.get(&slot) {
                    Some(SlotCache::Struct { fields }) => fields
                        .iter()
                        .find(|(g, k, _)| *g == f && *k == kind)
                        .map(|(_, _, var)| *var),
                    _ => None,
                };
                let Some(var) = var else {
                    return Ok(false);
                };
                if self.live.insert(slot) {
                    let w = self.read_var(self.slots[slot as usize]);
                    self.leave_unless(w, i)?;
                }
                self.read_var(var)
            }
        };
        match store {
            Some((op, span)) => self.store_through(ptr, op, value, (kind, slot_ty), span)?,
            None => {
                let v = self.load_kind(ptr, kind, ct);
                self.set(value, v)?;
            }
        }
        Ok(true)
    }

    // `p.f` of an array, struct, enum or `List`/`Map`/`Random` field, read from the struct itself.
    // `false` when native code cannot.
    fn field_ref(&mut self, i: &Inst) -> Result<bool, String> {
        let Inst::GetField {
            dst, recv, index, ..
        } = i
        else {
            return Ok(false);
        };
        let kind = ref_kind(self.src.regs[*dst as usize]);
        let (Some(l), Some(kind)) = (self.layout, kind) else {
            return Ok(false);
        };
        let Some(tag) = layout::tag(kind) else {
            return Ok(false);
        };
        if ref_kind(self.src.regs[*recv as usize]) != Some(STRUCT) {
            return Ok(false);
        }
        let w = self.get(*recv)?;
        if !self.parts[*recv as usize] {
            self.leave_unless(w, i)?;
        }
        let flags = MemFlagsData::trusted();
        let buf = self.b.ins().load(types::I64, flags, w, l.struct_fields);
        let off = i64::from(*index) * layout::VALUE_BYTES;
        let at = self.b.ins().iadd_imm_s(buf, off);
        let t = self.b.ins().uload8(types::I32, flags, at, 0);
        let opt = nullable(self.src.regs[*dst as usize]);
        let v = self.tagged(i, at, t, tag, opt)?;
        if !self.borrowed[*dst as usize] {
            self.count(v, kind, true);
        }
        self.set(*dst, v)?;
        Ok(true)
    }

    // The length of an array on the way (`borrowed_parts`), read from the array itself.
    fn part_len(&mut self, i: &Inst) -> Result<bool, String> {
        let (Inst::Len { dst, src, .. }, Some(l)) = (i, self.layout) else {
            return Ok(false);
        };
        if !self.parts[*src as usize] || ref_kind(self.src.regs[*src as usize]) != Some(ARRAY) {
            return Ok(false);
        }
        let w = self.get(*src)?;
        let flags = MemFlagsData::trusted();
        let n = self.b.ins().load(types::I64, flags, w, l.array_len);
        self.set(*dst, n)?;
        Ok(true)
    }

    // `a[i]` of an array, struct, enum or `List`/`Map`/`Random` element through `qx_elem_ref`,
    // else `qx_heap`.
    fn elem_ref(&mut self, i: &Inst, kind: u8) -> Result<(), String> {
        let Inst::Index {
            dst, base, index, ..
        } = i
        else {
            return Err("element of reference type".into());
        };
        let (regs, d, span) = heap_operands(i).ok_or("element operands")?;
        if let Some(w) = self.element(i, *base, *index, kind)? {
            if !self.borrowed[*dst as usize] {
                self.count(w, kind, true);
            }
            return self.set(*dst, w);
        }
        if self.borrowed[*dst as usize] {
            return Err("borrowed element".into());
        }
        let (a, k) = (self.get(*base)?, self.get(*index)?);
        let kind = self.b.ins().iconst(types::I32, i64::from(kind));
        let call = self.b.ins().call(self.elem_ref, &[a, k, kind]);
        let w = self.b.inst_results(call)[0];
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(w, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        self.set(*dst, w)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, d, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // The slots whose array buffer or struct field addresses this function keeps (`SlotCache`):
    // those whose borrowing registers are the base of an element or field access of a number or
    // `boolean`.
    fn plan_cache(&mut self) {
        let src = self.src;
        self.reg_slot = vec![None; src.regs.len()];
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            if let Inst::Load { dst, slot } = i {
                if self.borrowed[*dst as usize] {
                    self.reg_slot[*dst as usize] = Some(*slot);
                }
            }
        }
        let mut arrays: std::collections::HashMap<u32, Option<u32>> = Default::default();
        let mut structs: std::collections::HashMap<u32, Vec<(u32, u32)>> = Default::default();
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            let (base, field, value) = match i {
                Inst::Index { dst, base, .. } => (*base, None, *dst),
                Inst::SetIndex { base, value, .. } => (*base, None, *value),
                Inst::GetField {
                    dst, recv, index, ..
                } => (*recv, Some(*index), *dst),
                Inst::SetField {
                    base, index, value, ..
                } => (*base, Some(*index), *value),
                _ => continue,
            };
            // An `int` stored into a `double` is converted first (`store_through`).
            let t = self
                .declared(base, field)
                .map(IrTy::of)
                .filter(|_| self.layout.is_some())
                .unwrap_or(src.regs[value as usize]);
            let in_array = self.layout.is_some() && field.is_none();
            let wide = src.regs[base as usize];
            let elem = match field {
                None if elem_kind(t).is_some() && wide.elem() == Some(t) => array_kind(wide),
                _ => elem_kind(t),
            };
            let kind = elem.or_else(|| {
                (in_array && ref_kind(t).and_then(layout::tag).is_some()).then_some(VALUES)
            });
            let (Some(slot), Some(kind)) = (self.reg_slot[base as usize], kind) else {
                continue;
            };
            match (src.slots[slot as usize].ty, field) {
                (IrTy::Array(_), None) => {
                    let e = arrays.entry(slot).or_insert(Some(kind));
                    if *e != Some(kind) {
                        *e = None;
                    }
                }
                // Only fields declared with the accessed type: `d = 1` on a `double` field
                // converts, which `qx_heap` does.
                (IrTy::Struct(id), Some(f)) => {
                    let declared = self.ir.layouts.fields(Ty::Struct(id));
                    if declared
                        .and_then(|d| d.get(f as usize))
                        .map(|d| IrTy::of(d.1))
                        != Some(t)
                    {
                        continue;
                    }
                    let fs = structs.entry(slot).or_default();
                    if !fs.contains(&(f, kind)) {
                        fs.push((f, kind));
                    }
                }
                _ => {}
            }
        }
        let var = |b: &mut FunctionBuilder<'_>| {
            let v = b.declare_var(types::I64);
            let zero = b.ins().iconst(types::I64, 0);
            b.def_var(v, zero);
            v
        };
        for (slot, kind) in arrays {
            if let Some(kind) = kind {
                let (ptr, len) = (var(&mut self.b), var(&mut self.b));
                self.cache.insert(slot, SlotCache::Array { kind, ptr, len });
            }
        }
        for (slot, fs) in structs {
            let fields = fs
                .into_iter()
                .map(|(f, k)| (f, k, var(&mut self.b)))
                .collect();
            self.cache.insert(slot, SlotCache::Struct { fields });
        }
    }

    // Recomputes the `SlotCache` of `slot` from its value.
    fn refresh(&mut self, slot: u32) {
        if self.traced {
            return self.keep_length(slot);
        }
        let Some(c) = self.cache.get(&slot).cloned() else {
            return;
        };
        let w = self.read_var(self.slots[slot as usize]);
        match c {
            SlotCache::Array { kind, ptr, len } => {
                let k = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(self.span, &[self.ctx, w, k]);
                let p = self.b.inst_results(call)[0];
                let n = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), self.ctx, RET);
                self.write_var(ptr, p);
                self.write_var(len, n);
            }
            SlotCache::Struct { fields } if self.layout.is_some() => {
                // A field keeps its declared type for life, and a struct its fields buffer.
                let at = self.layout.map_or(0, |l| l.struct_fields);
                let null = self.b.ins().icmp_imm_s(IntCC::Equal, w, 0);
                self.fail_if(null, internal(self.src.span));
                let flags = MemFlagsData::trusted();
                let buf = self.b.ins().load(types::I64, flags, w, at);
                for (f, kind, var) in &fields {
                    let payload = if *kind == 2 {
                        layout::BOOL
                    } else {
                        layout::WORD
                    };
                    let off = i64::from(*f) * layout::VALUE_BYTES + i64::from(payload);
                    let p = self.b.ins().iadd_imm_s(buf, off);
                    self.write_var(*var, p);
                }
                self.live.insert(slot);
            }
            SlotCache::Struct { fields } => {
                let slot = stack_slot(&mut self.b, 8 * fields.len() as u32);
                for (k, (f, kind, _)) in fields.iter().enumerate() {
                    let spec = self
                        .b
                        .ins()
                        .iconst(types::I64, i64::from(*f) << 2 | i64::from(*kind));
                    {
                        let ptr = self.config.pointer_type();
                        self.b.ins().stack_store(ptr, spec, slot, 8 * k as i32);
                    }
                }
                let ptr = self.config.pointer_type();
                let io = self.b.ins().stack_addr(ptr, slot, 0);
                let n = self.b.ins().iconst(types::I32, fields.len() as i64);
                self.b.ins().call(self.fields, &[w, io, n]);
                for (k, (_, _, var)) in fields.iter().enumerate() {
                    let p = {
                        let ptr = self.config.pointer_type();
                        self.b.ins().stack_load(ptr, types::I64, slot, 8 * k as i32)
                    };
                    self.write_var(*var, p);
                }
            }
        }
    }

    // The address of the accessed number from the `SlotCache` of the slot `base` was loaded from
    // (0 when out of bounds or unknown), or `None` without one.
    fn cached(&mut self, base: Reg, at: Result<Reg, u32>, kind: u32) -> Option<cl::Value> {
        let slot = self.reg_slot.get(base as usize).copied().flatten()?;
        match (self.cache.get(&slot)?.clone(), at) {
            (SlotCache::Array { kind: k, ptr, len }, Ok(index)) if k == kind => {
                let i = self.get(index).ok()?;
                let (p, n) = (self.read_var(ptr), self.read_var(len));
                let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, n);
                let off = match kind {
                    VALUES => self.b.ins().imul_imm_s(i, layout::VALUE_BYTES),
                    _ => self.b.ins().ishl_imm_u(i, kind_shift(kind)),
                };
                let addr = self.b.ins().iadd(p, off);
                let zero = self.b.ins().iconst(types::I64, 0);
                Some(self.b.ins().select(inside, addr, zero))
            }
            (SlotCache::Struct { fields }, Err(f)) => {
                let (_, _, var) = fields.iter().find(|(g, k, _)| *g == f && *k == kind)?;
                Some(self.read_var(*var))
            }
            _ => None,
        }
    }

    // `a[i]`, `a[i] = v`, `a[i] op= v` on an `int`, `double` or `boolean` array and `p.f`,
    // `p.f = v`, `p.f op= v` on a field of those types in native code: `qx_elem` or `qx_field`
    // gives the element's address, and a store charges its steps inline like `charge`. Whenever
    // that is not possible (no address, a step limit or poll in reach, an `int` overflow) the
    // instruction goes to `qx_heap` from the start, which nothing here has changed yet. `false`
    // for any other instruction.
    fn elem(&mut self, i: &Inst) -> Result<bool, String> {
        let src = self.src;
        if self.traced {
            return Ok(false);
        }
        if self.elem_direct(i)? {
            return Ok(true);
        }
        let is = |r: Reg, k: u8| ref_kind(src.regs[r as usize]) == Some(k);
        // The base register, the index register or field number, the value register, the store.
        let (base, at, value, op) = match i {
            Inst::Index {
                dst, base, index, ..
            } if is(*base, ARRAY) => (*base, Ok(*index), *dst, None),
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                ..
            } if is(*base, ARRAY) => (*base, Ok(*index), *value, Some(*op)),
            Inst::GetField {
                dst, recv, index, ..
            } if is(*recv, STRUCT) => (*recv, Err(*index), *dst, None),
            Inst::SetField {
                base,
                index,
                op,
                value,
                ..
            } if is(*base, STRUCT) => (*base, Err(*index), *value, Some(*op)),
            _ => return Ok(false),
        };
        let t = src.regs[value as usize];
        if let (Inst::Index { .. }, Some(rk @ (ARRAY | STRUCT | ENUM | NATIVE))) = (i, ref_kind(t))
        {
            return self.elem_ref(i, rk).map(|()| true);
        }
        let slot_ty = self.declared(base, at.err());
        let array = src.regs[base as usize];
        let kind = match at {
            Ok(_) if array.elem() == Some(t) => array_kind(array),
            _ => elem_kind(t),
        };
        let (Some(kind), Some(ct), Some(slot_ty)) = (kind, cl_ty(t), slot_ty) else {
            return Ok(false);
        };
        let int_ops = [
            BinOp::Add,
            BinOp::Sub,
            BinOp::Mul,
            BinOp::BitAnd,
            BinOp::BitOr,
            BinOp::BitXor,
        ];
        let float_ops = [BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Rem];
        match op {
            // These wrap around: nothing in them can fail.
            Some(Some(BinOp::In(Num::I64 | Num::I32, a)))
                if !matches!(a, Arith::Div | Arith::Rem) => {}
            Some(Some(BinOp::In(Num::F32, _))) => {}
            Some(Some(o)) if t == IrTy::I64 && !int_ops.contains(&o) => return Ok(false),
            Some(Some(o)) if t == IrTy::F64 && !float_ops.contains(&o) => return Ok(false),
            Some(Some(o)) if t == IrTy::Bool && !o.on_booleans() => return Ok(false),
            _ => {}
        }
        let Some((regs, dst, span)) = heap_operands(i) else {
            return Ok(false);
        };
        let ptr = match self.cached(base, at, kind) {
            Some(p) => p,
            None => {
                let a = self.get(base)?;
                let (helper, k) = match at {
                    Ok(index) => (self.elem, self.get(index)?),
                    Err(field) => (
                        self.field,
                        self.b.ins().iconst(types::I64, i64::from(field)),
                    ),
                };
                let kind = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(helper, &[a, k, kind]);
                self.b.inst_results(call)[0]
            }
        };
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        match op {
            None => {
                let v = self.load_kind(ptr, kind, ct);
                self.set(value, v)?;
            }
            Some(op) => {
                // `set_index` (src/lang/array.rs) and `set_field` (src/lang/record.rs): one step
                // for the store, one for the operation.
                let store = self.b.create_block();
                let after = if self.budget {
                    let (after, ok) = self.steps_after(1 + u64::from(op.is_some()));
                    self.b.ins().brif(ok, store, &[], slow, &[]);
                    Some(after)
                } else {
                    self.b.ins().jump(store, &[]);
                    None
                };
                self.b.switch_to_block(store);
                let v = self.get(value)?;
                let new = match op {
                    None => v,
                    Some(o) if t == IrTy::F64 => {
                        let old = self.load_kind(ptr, kind, ct);
                        self.float_op(o, old, v)?
                    }
                    Some(o) => {
                        let old = self.load_kind(ptr, kind, ct);
                        match o {
                            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                                let (n, of) = match o {
                                    BinOp::Add => self.b.ins().sadd_overflow(old, v),
                                    BinOp::Sub => self.b.ins().ssub_overflow(old, v),
                                    _ => self.b.ins().smul_overflow(old, v),
                                };
                                let no = self.b.create_block();
                                self.b.ins().brif(of, slow, &[], no, &[]);
                                self.b.switch_to_block(no);
                                n
                            }
                            BinOp::In(num, a) => self.int_in(num, a, old, v, span)?,
                            BinOp::BitAnd => self.b.ins().band(old, v),
                            BinOp::BitOr => self.b.ins().bor(old, v),
                            _ => self.b.ins().bxor(old, v),
                        }
                    }
                };
                self.save_kind(ptr, new, kind, slot_ty);
                if let Some(after) = after {
                    self.write_var(self.steps, after);
                }
            }
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, dst, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // The variant of an enum value and its payload fields, read in place. A null word or a payload
    // of another type goes to `qx_heap`; `false` for any other instruction.
    fn enum_read(&mut self, i: &Inst) -> Result<bool, String> {
        let Some(l) = self.layout else {
            return Ok(false);
        };
        // The register read and defined, the payload index, its tag byte and offset.
        let (from, dst, field) = match i {
            Inst::EnumTag { dst, src, .. } => (*src, *dst, None),
            Inst::EnumField {
                dst, src, index, ..
            } => {
                use super::interp::value_tag as tags;
                let t = self.src.regs[*dst as usize];
                let (tag, at) = match (t, ref_kind(t).and_then(layout::tag)) {
                    (IrTy::I64, _) => (tags::INT, layout::WORD),
                    (IrTy::F64, _) => (tags::DOUBLE, layout::WORD),
                    (IrTy::Bool, _) => (tags::BOOL, layout::BOOL),
                    (_, Some(tag)) => (tag, layout::WORD),
                    _ => return Ok(false),
                };
                (*src, *dst, Some((*index, tag, at)))
            }
            _ => return Ok(false),
        };
        let (regs, d, span) = heap_operands(i).ok_or("enum operands")?;
        let flags = MemFlagsData::trusted();
        let w = self.get(from)?;
        let (live, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(w, live, &[], slow, &[]);
        self.b.switch_to_block(live);
        let v = match field {
            None => self.b.ins().uload32(flags, w, l.enum_tag),
            Some((index, tag, at)) => {
                let buf = self.b.ins().load(types::I64, flags, w, l.enum_fields);
                let off = i64::from(index) * layout::VALUE_BYTES;
                let p = self.b.ins().iadd_imm_s(buf, off);
                let t = self.b.ins().uload8(types::I32, flags, p, 0);
                let same = self.b.ins().icmp_imm_u(IntCC::Equal, t, i64::from(tag));
                let fast = self.b.create_block();
                self.b.ins().brif(same, fast, &[], slow, &[]);
                self.b.switch_to_block(fast);
                let t = self.src.regs[dst as usize];
                match ref_kind(t) {
                    Some(kind) => {
                        let v = self.reference(p);
                        self.count(v, kind, true);
                        v
                    }
                    None => {
                        let ct = cl_ty(t).ok_or("payload type")?;
                        self.b.ins().load(ct, flags, p, at)
                    }
                }
            }
        };
        self.set(dst, v)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, d, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // `new P(...)` or `E.V(...)` through `qx_new`, charged first like `Machine::charge_struct`.
    fn new_value(&mut self, i: &Inst) -> Result<(), String> {
        let (regs, dst, span) = heap_operands(i).ok_or("new operands")?;
        let dst = dst.ok_or("new result")?;
        let steps = regs.len() as u64 * layout::VALUE_BYTES as u64 * STR_BYTE_STEPS;
        if steps > 0 {
            self.charge(steps, vec![(steps, span)]);
        }
        let (addr, tys) = self.operands(&regs)?;
        self.heaps.push(HeapSite {
            inst: i.clone(),
            regs: tys,
            dst: None,
            span,
            moved: regs.iter().map(|r| self.moved[*r as usize]).collect(),
            narrows: None,
            formats: Vec::new(),
        });
        let site = self.heaps.len() - 1;
        let site = self.b.ins().iconst(types::I32, site as i64);
        let call = self.b.ins().call(self.new, &[self.ctx, site, addr]);
        let v = self.b.inst_results(call)[0];
        let made = self.b.create_block();
        self.b.ins().brif(v, made, &[], self.err, &[]);
        self.b.switch_to_block(made);
        for r in regs {
            if self.moved[r as usize] {
                self.forget(r)?;
            }
        }
        self.set(dst, v)
    }

    // The words of `regs` in a new stack slot: its address, and the registers with their types.
    fn operands(&mut self, regs: &[Reg]) -> Result<(cl::Value, Vec<(Reg, IrTy)>), String> {
        let slot = stack_slot(&mut self.b, 8 * regs.len().max(1) as u32);
        let mut tys = Vec::with_capacity(regs.len());
        for (k, r) in regs.iter().enumerate() {
            let t = self.src.regs[*r as usize];
            let v = self.get(*r)?;
            let w = match t {
                IrTy::F64 => self.b.ins().bitcast(types::I64, MemFlagsData::new(), v),
                IrTy::Bool => self.b.ins().uextend(types::I64, v),
                _ => v,
            };
            let ptr = self.config.pointer_type();
            self.b.ins().stack_store(ptr, w, slot, 8 * k as i32);
            tys.push((*r, t));
        }
        let ptr = self.config.pointer_type();
        let addr = self.b.ins().stack_addr(ptr, slot, 0);
        Ok((addr, tys))
    }

    // Calls `qx_heap` for `i` and goes on where it succeeds, its result in `ctx.ret`.
    fn heap_call(
        &mut self,
        i: &Inst,
        regs: &[Reg],
        dst: Option<Reg>,
        span: Span,
    ) -> Result<(), String> {
        let (addr, tys) = self.operands(regs)?;
        let dst = dst.map(|d| (d, self.src.regs[d as usize]));
        let narrows = match i {
            Inst::SetField { base, index, .. } => {
                self.declared(*base, Some(*index)).filter(|t| narrow(*t))
            }
            _ => None,
        };
        let mut inst = i.clone();
        let mut formats = Vec::new();
        if let Inst::Print { fmt, .. } = &mut inst {
            formats.push(self.src.formats[*fmt as usize].clone());
            *fmt = 0;
        }
        self.heaps.push(HeapSite {
            inst,
            regs: tys,
            dst,
            span,
            moved: Vec::new(),
            narrows,
            formats,
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.heaps.len() - 1) as i64);
        self.store_budget();
        let call = self.b.ins().call(self.heap, &[self.ctx, site, addr]);
        let st = self.b.inst_results(call)[0];
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        Ok(())
    }

    // An instruction on reference values through `qx_heap`: the operand words in a stack slot,
    // the defined register (owned) from `ctx.ret`.
    fn heap(
        &mut self,
        i: &Inst,
        regs: Vec<Reg>,
        dst: Option<Reg>,
        span: Span,
    ) -> Result<(), String> {
        self.heap_call(i, &regs, dst, span)?;
        let dst = dst.map(|d| (d, self.src.regs[d as usize]));
        self.load_budget();
        if let Some((d, t)) = dst {
            if let Some(ct) = cl_ty(t) {
                let v = self
                    .b
                    .ins()
                    .load(ct, MemFlagsData::trusted(), self.ctx, RET);
                self.set(d, v)?;
            }
        }
        Ok(())
    }

    fn term(&mut self, t: &Term, blocks: &[cl::Block]) -> Result<(), String> {
        match t {
            Term::Jump(b) => {
                self.b.ins().jump(blocks[*b as usize], &[]);
            }
            Term::Br { cond, then, els } => {
                let c = self.get(*cond)?;
                self.b
                    .ins()
                    .brif(c, blocks[*then as usize], &[], blocks[*els as usize], &[]);
            }
            Term::Ret(r) => {
                if let Some(r) = r {
                    // The caller gets its own count of a returned reference.
                    self.returned(*r)?;
                }
                self.release_all(false);
                self.store_budget();
                let zero = self.b.ins().iconst(types::I8, 0);
                self.b.ins().return_(&[zero]);
            }
            Term::FallOff { span } => self.fail_here(Diagnostic::new(
                Code::NoReturn,
                *span,
                msg::no_return(&self.src.name),
            )),
            Term::Trap(d) => self.fail_here((**d).clone()),
            Term::RegionEnd => return Err("region in a compiled function".into()),
        }
        Ok(())
    }
}

fn overflow(at: Span) -> Diagnostic {
    Diagnostic::new(Code::Overflow, at, msg::overflow())
}
