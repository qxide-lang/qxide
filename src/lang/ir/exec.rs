// IR interpreter: runs a function of a lowered module once and records its circuit. All circuit,
// output and budget work goes through `Machine`, the same code the tree-walking interpreter
// uses, so both engines produce the same `Elaborated` value and the same diagnostics.

use qxide::Circuit;

use super::super::ast::Ty;
use super::super::diag::{Code, Diagnostic, Span};
use super::super::features::{self, HeapMode};
use super::super::interp::{Elaborated, Value};
use super::super::machine::{self, coerce, internal, Machine, R};
use super::super::stdlib::Host;
use super::super::{msg, Limits};
use super::objects::{self, Objects};
use super::*;

/// Runs the function `name` of a lowered module once with `args`.
pub fn run(
    module: &Module,
    name: &str,
    args: Vec<Value>,
    host: &mut dyn Host,
    limits: &Limits,
) -> R<(Elaborated, Value)> {
    run_with(module, name, args, host, limits, None)
}

/// Native code for some functions of a module (the Cranelift JIT, src/lang/jit/).
pub trait Native {
    /// Whether function `id` runs natively; may compile it (and the functions it calls) first.
    fn has(&mut self, id: FuncId) -> bool;

    /// Runs function `id` with `args` after the caller's `Machine::enter_call`. Steps, call
    /// depth and runtime errors are the IR interpreter's, charged at the same points.
    fn call(
        &mut self,
        id: FuncId,
        args: Vec<Value>,
        m: &mut Machine,
        heap: Option<Traced>,
    ) -> R<Value>;
}

/// The traced heap of a run and the frames below a native call.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub struct Traced<'a> {
    pub objects: &'a mut Objects,
    pub frames: &'a [Frame],
}

/// `run`, with the functions `native` has compiled running as native code.
pub fn run_with(
    module: &Module,
    name: &str,
    args: Vec<Value>,
    host: &mut dyn Host,
    limits: &Limits,
    native: Option<&mut dyn Native>,
) -> R<(Elaborated, Value)> {
    let id = *module
        .index
        .get(name)
        .ok_or_else(|| internal(Span::default()))?;
    let objects = match features::heap() {
        HeapMode::Off => None,
        mode => {
            let o = Objects::new(&module.layouts, mode, features::flat());
            Some(o.ok_or_else(|| internal(Span::default()))?)
        }
    };
    let mut x = Exec {
        module,
        m: Machine::new(host, limits, module.layouts.clone()),
        free: vec![Vec::new(); module.funcs.len()],
        native,
        objects,
        frames: Vec::new(),
        found: [None; FOUND],
    };
    let mut c = Circuit::new();
    let span = module.funcs[id as usize].span;
    // `main(String[] args)` receives the host's arguments.
    let args = if name == "main" && args.is_empty() && module.funcs[id as usize].params.len() == 1 {
        vec![x.m.main_args(span)?]
    } else {
        args
    };
    let args = match &mut x.objects {
        Some(o) => args
            .into_iter()
            .map(|v| o.import(v, span))
            .collect::<R<_>>()?,
        None => args,
    };
    let mut ret = x.call(&mut c, id, args, span).map_err(|d| x.m.stopped(d))?;
    if let Some(o) = &x.objects {
        ret = o.export(ret);
    }
    Ok((x.m.finish(c), ret))
}

struct Exec<'m, 'h, 'n> {
    module: &'m Module,
    m: Machine<'h>,
    native: Option<&'n mut dyn Native>,
    // Frames of returned calls, per function, reused as they are: lowering writes every register
    // and slot before reading it, so a call costs no work in proportion to the function's size.
    free: Vec<Vec<Frame>>,
    // The traced heap, if the run uses it, and the frames of the calls below the running one.
    objects: Option<Objects>,
    frames: Vec<Frame>,
    // Methods `CallDyn` looked up: the address of the name in the module, the type, the function.
    found: [Option<(*const u8, Ty, FuncId)>; FOUND],
}

const FOUND: usize = 64;

#[derive(Clone, Default)]
pub struct Frame {
    pub slots: Vec<Value>,
    pub regs: Vec<Value>,
    // Of an unused frame: `Objects::cycles` when its call returned.
    cycles: u64,
}

enum Exit {
    Ret(Value),
    RegionEnd,
}

impl Frame {
    fn get(&self, r: Reg) -> Value {
        self.regs[r as usize].clone()
    }

    fn set(&mut self, r: Reg, v: Value) {
        self.regs[r as usize] = v;
    }

    fn int(&self, r: Reg, at: Span) -> R<i64> {
        match self.regs[r as usize] {
            Value::Int(n) => Ok(n),
            _ => Err(internal(at)),
        }
    }

    fn double(&self, r: Reg, at: Span) -> R<f64> {
        match self.regs[r as usize] {
            Value::Double(v) => Ok(v),
            _ => Err(internal(at)),
        }
    }

    fn qubit(&self, r: Reg, at: Span) -> R<usize> {
        match self.regs[r as usize] {
            Value::Qubit(i) => Ok(i),
            _ => Err(internal(at)),
        }
    }
}

impl<'m> Exec<'m, '_, '_> {
    // The interpreter's `call_fn`: a step and the depth limit, then the body.
    fn call(&mut self, c: &mut Circuit, id: FuncId, args: Vec<Value>, at: Span) -> R<Value> {
        let module: &'m Module = self.module;
        let f = &module.funcs[id as usize];
        self.m.enter_call(at)?;
        if let Some(n) = self.native.as_deref_mut() {
            if n.has(id) {
                let heap = self.objects.as_mut().map(|objects| Traced {
                    objects,
                    frames: &self.frames,
                });
                let r = n.call(id, args, &mut self.m, heap);
                self.m.leave_call();
                return r;
            }
        }
        let mut fr = self.free[id as usize].pop().unwrap_or_else(|| Frame {
            slots: vec![Value::Unit; f.slots.len()],
            regs: vec![Value::Unit; f.regs.len()],
            cycles: 0,
        });
        // What the frame's last call left in it is gone if a collection began since then, and
        // still an object otherwise: a cycle frees nothing that was in use after it began.
        if let Some(o) = &self.objects {
            if fr.cycles != o.cycles() {
                fr.slots.fill(Value::Unit);
                fr.regs.fill(Value::Unit);
            }
        }
        for (i, (v, ty)) in args.into_iter().zip(&f.param_tys).enumerate() {
            fr.slots[i] = coerce(v, *ty);
        }
        self.safe_point(&fr);
        let exit = if f.host {
            Err(internal(at))
        } else {
            self.run(c, f, &mut fr, 0)
        };
        if let Some(o) = &self.objects {
            fr.cycles = o.cycles();
        }
        self.free[id as usize].push(fr);
        self.m.leave_call();
        match exit? {
            Exit::Ret(v) if f.ret == IrTy::F64 => Ok(coerce(v, Ty::Double)),
            Exit::Ret(v) => Ok(v),
            Exit::RegionEnd => Err(internal(at)),
        }
    }

    // Where the traced heap may collect: `fr` is the running frame, and no reference is held
    // outside of the frames.
    #[inline]
    fn safe_point(&mut self, fr: &Frame) {
        if let Some(o) = &mut self.objects {
            if o.due() {
                o.safe_point(self.frames.iter().chain([fr]), &mut std::iter::empty());
            }
        }
    }

    // The function that `name`, a text of the module, calls on a value of type `t`.
    fn method(&mut self, t: Ty, name: &'m str) -> Option<FuncId> {
        let raw = match t {
            Ty::Struct(id) | Ty::Enum(id) => id.raw() as usize,
            _ => 0,
        };
        let at = (name.as_ptr() as usize / 8 + raw * 5) % FOUND;
        match self.found[at] {
            Some((n, of, id)) if n == name.as_ptr() && of == t => Some(id),
            _ => {
                let id = *self.module.methods.get(&t)?.get(name)?;
                self.found[at] = Some((name.as_ptr(), t, id));
                Some(id)
            }
        }
    }

    // `call` from the frame `fr`, which the traced heap finds in `frames` meanwhile.
    fn call_from(
        &mut self,
        c: &mut Circuit,
        fr: &mut Frame,
        id: FuncId,
        args: Vec<Value>,
        at: Span,
    ) -> R<Value> {
        if self.objects.is_none() {
            return self.call(c, id, args, at);
        }
        self.frames.push(std::mem::take(fr));
        let r = self.call(c, id, args, at);
        *fr = self.frames.pop().ok_or_else(|| internal(at))?;
        r
    }

    fn run(&mut self, c: &mut Circuit, f: &'m Func, fr: &mut Frame, entry: BlockId) -> R<Exit> {
        let mut b = entry as usize;
        loop {
            let blk = &f.blocks[b];
            let from = b;
            for i in &blk.insts {
                self.inst(c, f, fr, i)?;
            }
            match &blk.term {
                Term::Jump(t) => b = *t as usize,
                Term::Br { cond, then, els } => {
                    b = match fr.regs[*cond as usize] {
                        Value::Bool(true) => *then as usize,
                        Value::Bool(false) => *els as usize,
                        _ => return Err(internal(f.span)),
                    }
                }
                Term::Ret(r) => return Ok(Exit::Ret(r.map_or(Value::Unit, |r| fr.get(r)))),
                Term::RegionEnd => return Ok(Exit::RegionEnd),
                Term::FallOff { span } => {
                    return Err(Diagnostic::new(
                        Code::NoReturn,
                        *span,
                        msg::no_return(&f.name),
                    ))
                }
                Term::Trap(d) => return Err((**d).clone()),
            }
            if b <= from {
                self.safe_point(fr);
            }
        }
    }

    fn inst(&mut self, c: &mut Circuit, f: &'m Func, fr: &mut Frame, i: &'m Inst) -> R<()> {
        let heap = match &mut self.objects {
            Some(o) => o.inst(&mut self.m, &f.formats, i, &|r| fr.get(r)),
            None => heap_inst(&mut self.m, i, &|r| fr.get(r)),
        };
        if let Some(r) = heap {
            if let Some((dst, v)) = r? {
                debug_assert!(self.objects.is_none() || !objects::foreign(&v), "{i:?}");
                fr.set(dst, v);
            }
            return Ok(());
        }
        match i {
            Inst::Charge { total, first, len } => {
                let parts = &f.charges[*first as usize..(*first + *len) as usize];
                self.m.charge_all(*total, parts)?;
            }
            Inst::Const { dst, value } => fr.set(
                *dst,
                match value {
                    Const::I64(n) => Value::Int(*n),
                    Const::F64(v) => Value::Double(*v),
                    Const::Bool(b) => Value::Bool(*b),
                },
            ),
            Inst::Load { dst, slot } => {
                let v = fr.slots[*slot as usize].clone();
                fr.set(*dst, v);
            }
            Inst::Store { slot, src } => fr.slots[*slot as usize] = fr.get(*src),
            Inst::Widen { dst, src } => {
                let v = coerce(fr.get(*src), Ty::Double);
                fr.set(*dst, v);
            }
            Inst::Null { dst } => fr.set(*dst, Value::Unit),
            Inst::NonNull { dst, src, span } => {
                let v = machine::non_null(fr.get(*src), *span)?;
                fr.set(*dst, v);
            }
            Inst::As { dst, src, ty } => {
                let v = fr.get(*src);
                let yes = self.m.layouts().is(&v, *ty);
                fr.set(*dst, if yes { v } else { Value::Unit });
            }
            Inst::Same { op, dst, a, b } => {
                let v = machine::same(*op, &fr.get(*a), &fr.get(*b));
                fr.set(*dst, v);
            }
            Inst::Upcast { dst, src } => {
                let v = fr.get(*src);
                fr.set(*dst, v);
            }
            Inst::IntOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let v = machine::int_op(*op, fr.int(*a, *span)?, fr.int(*b, *span)?, *span)?;
                fr.set(*dst, v);
            }
            Inst::FloatOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let v =
                    machine::double_op(*op, fr.double(*a, *span)?, fr.double(*b, *span)?, *span)?;
                fr.set(*dst, v);
            }
            Inst::BoolOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let v = machine::binary(*op, fr.get(*a), fr.get(*b), *span)?;
                fr.set(*dst, v);
            }
            Inst::DynOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let (l, r) = (fr.get(*a), fr.get(*b));
                let v = if matches!(l, Value::Str(_)) || matches!(r, Value::Str(_)) {
                    self.m.str_binary(*op, l, r, *span)?
                } else {
                    machine::binary(*op, l, r, *span)?
                };
                fr.set(*dst, v);
            }
            Inst::Unary { op, dst, src, span } => {
                let v = machine::unary(*op, fr.get(*src), *span)?;
                fr.set(*dst, v);
            }
            Inst::Cast { ty, dst, src, span } => {
                let v = self.m.cast(*ty, fr.get(*src), *span)?;
                fr.set(*dst, v);
            }
            Inst::View {
                dst,
                src,
                name,
                span,
            } => {
                let v = machine::method(fr.get(*src), name, *span)?;
                fr.set(*dst, v);
            }
            Inst::QAlloc { dst, span } => {
                let v = self.m.qubit(c, *span)?;
                fr.set(*dst, v);
            }
            Inst::QAllocReg {
                dst,
                size,
                size_span,
                span,
            } => {
                let k = fr.int(*size, *size_span)?;
                let v = self.m.qreg(c, k, *size_span, *span)?;
                fr.set(*dst, v);
            }
            Inst::Gate { gate, q, span } => {
                let q = fr.qubit(*q, *span)?;
                self.m.one_qubit(c, *gate, q, *span)?;
            }
            Inst::Rotate {
                rot,
                q,
                angle,
                angle_span,
                span,
            } => {
                let q = fr.qubit(*q, *span)?;
                self.m
                    .rotation(c, *rot, q, fr.get(*angle), *angle_span, *span)?;
            }
            Inst::Cx { a, b, span } => {
                let (a, b) = (fr.qubit(*a, *span)?, fr.qubit(*b, *span)?);
                self.m.cx(c, a, b, *span)?;
            }
            Inst::Ccx { a, b, t, span } => {
                let idx = [
                    fr.qubit(*a, *span)?,
                    fr.qubit(*b, *span)?,
                    fr.qubit(*t, *span)?,
                ];
                self.m.ccx(c, idx, *span)?;
            }
            Inst::StdGate {
                gate,
                qubits,
                angles,
                span,
            } => {
                let mut idx = Vec::with_capacity(qubits.len());
                for q in qubits.iter() {
                    idx.push(fr.qubit(*q, *span)?);
                }
                let angles: Vec<_> = angles.iter().map(|(a, at)| (fr.get(*a), *at)).collect();
                self.m.std_gate(c, *gate, &idx, &angles, *span)?;
            }
            Inst::Modified {
                adjoint,
                controls,
                call,
                span,
            } => {
                let controls: Vec<Value> = controls.iter().map(|q| fr.get(*q)).collect();
                let region = self.m.open_region(&controls, *span)?;
                let mut res = Ok(());
                region.record(c, *adjoint, |c| {
                    let done = self.inst(c, f, fr, call);
                    res = done.and_then(|()| self.m.charge_region(&region, *span));
                });
                self.m.close_region(region);
                res?;
            }
            Inst::Measure { dst, src, span } => {
                let v = self.m.measure(c, fr.get(*src), *span)?;
                fr.set(*dst, v);
            }
            Inst::Discard { src, span } => {
                self.m.discard(fr.get(*src), *span)?;
            }
            Inst::Print { fmt, args, span } => {
                let values = args.iter().map(|a| fr.get(*a)).collect();
                self.m.print(&f.formats[*fmt as usize], values, *span)?;
            }
            Inst::HostText { src, span } => {
                if let Value::Str(s) = &fr.regs[*src as usize] {
                    let n = s.len();
                    self.m.charge_text(n, *span)?;
                }
            }
            Inst::StdCall {
                name,
                dst,
                args,
                span,
            } => {
                let mut vals = Vec::with_capacity(args.len());
                for (a, _) in args.iter() {
                    vals.push(fr.get(*a));
                }
                let v = self.m.std_call(name, vals, *span)?;
                fr.set(*dst, v);
            }
            Inst::Call {
                func,
                dst,
                args,
                span,
            } => {
                let vals: Vec<Value> = args.iter().map(|a| fr.get(*a)).collect();
                let module: &'m Module = self.module;
                let callee = &module.funcs[*func as usize];
                self.m.check_aliasing(&vals, &callee.name, *span)?;
                let v = self.call_from(c, fr, *func, vals, *span)?;
                fr.set(*dst, v);
            }
            Inst::CallDyn {
                method,
                dst,
                args,
                span,
            } => {
                let vals: Vec<Value> = args.iter().map(|a| fr.get(*a)).collect();
                let module: &'m Module = self.module;
                let func = vals
                    .first()
                    .and_then(|v| match &self.objects {
                        Some(o) => o.dyn_type(v),
                        None => super::super::interp::dyn_type(v),
                    })
                    .and_then(|t| self.method(t, method))
                    .ok_or_else(|| internal(*span))?;
                let callee = &module.funcs[func as usize];
                self.m.check_aliasing(&vals, &callee.name, *span)?;
                let v = self.call_from(c, fr, func, vals, *span)?;
                fr.set(*dst, v);
            }
            // Only native code has these.
            Inst::Enter { span, .. } => return Err(internal(*span)),
            Inst::Leave { .. } => {}
            Inst::IfBit {
                bit,
                then,
                els,
                span,
            } => self.if_bit(c, f, fr, *bit, *then, *els, *span)?,
            // Strings, arrays, records and `List`/`Map`/`Random`: `heap_inst` above.
            _ => return Err(internal(Span::default())),
        }
        Ok(())
    }

    // The interpreter's `if_bit`: each region is recorded as a conditional block of the circuit.
    #[allow(clippy::too_many_arguments)]
    fn if_bit(
        &mut self,
        c: &mut Circuit,
        f: &'m Func,
        fr: &mut Frame,
        bit: Reg,
        then: BlockId,
        els: Option<BlockId>,
        span: Span,
    ) -> R<()> {
        let Value::Bit(b) = fr.regs[bit as usize] else {
            return Err(internal(span));
        };
        self.m.enter_bit_if(span)?;
        let mut res = Ok(Exit::RegionEnd);
        c.if_one(b, |c| res = self.run(c, f, fr, then));
        self.m.leave_bit_if();
        res?;
        if let Some(e) = els {
            self.m.enter_bit_else(span)?;
            let mut res = Ok(Exit::RegionEnd);
            c.if_zero(b, |c| res = self.run(c, f, fr, e));
            self.m.leave_bit_if();
            res?;
        }
        Ok(())
    }
}

pub fn int_of(v: Value, at: Span) -> R<i64> {
    match v {
        Value::Int(n) => Ok(n),
        _ => Err(internal(at)),
    }
}

/// Executes instructions on strings, arrays, structs, enums, and `List`/`Map`/`Random` values,
/// reading operand registers via `get`. Returns `None` for unhandled instructions,
/// `Some(Ok(Some((register, value))))` for instructions that define a register, and
/// `Some(Ok(None))` for stores. Native code invokes these through `qx_heap` (`src/lang/jit/`), so
/// both engines share steps and diagnostics.
pub fn heap_inst(
    m: &mut Machine,
    i: &Inst,
    get: &dyn Fn(Reg) -> Value,
) -> Option<R<Option<(Reg, Value)>>> {
    let set = |dst: &Reg, v: R<Value>| v.map(|v| Some((*dst, v)));
    Some(match i {
        Inst::Str { dst, text, span } => set(
            dst,
            m.charge_text(text.len(), *span)
                .map(|()| Value::Str(text.clone())),
        ),
        Inst::StrOp {
            op,
            dst,
            a,
            b,
            span,
        } => set(dst, m.str_binary(*op, get(*a), get(*b), *span)),
        Inst::Index {
            dst,
            base,
            index,
            span,
        } => set(
            dst,
            int_of(get(*index), *span).and_then(|i| machine::index(get(*base), i, *span)),
        ),
        Inst::NewArray {
            dst,
            ty,
            dims,
            span,
        } => set(
            dst,
            dims.iter()
                .map(|d| int_of(get(*d), *span))
                .collect::<R<Vec<i64>>>()
                .and_then(|lens| m.new_array(*ty, &lens, *span)),
        ),
        Inst::ArrayLit {
            dst,
            ty,
            elems,
            span,
        } => {
            let vals = elems.iter().map(|a| get(*a)).collect();
            set(dst, m.array_lit(*ty, vals, *span))
        }
        Inst::NewStruct {
            dst,
            ty,
            args,
            span,
        } => {
            let vals = args.iter().map(|a| get(*a)).collect();
            set(dst, m.new_struct(*ty, vals, *span))
        }
        Inst::NewEnum {
            dst,
            ty,
            tag,
            args,
            span,
        } => {
            let vals = args.iter().map(|a| get(*a)).collect();
            set(dst, m.new_enum(*ty, *tag, vals, *span))
        }
        Inst::EnumTag { dst, src, span } => set(
            dst,
            super::super::record::enum_tag(&get(*src), *span).map(|t| Value::Int(i64::from(t))),
        ),
        Inst::EnumField {
            dst,
            src,
            index,
            tag: _,
            span,
        } => set(
            dst,
            super::super::record::enum_field(&get(*src), *index as usize, *span),
        ),
        Inst::GetField {
            dst,
            recv,
            index,
            span,
        } => set(
            dst,
            super::super::record::get_field(&get(*recv), *index as usize, *span),
        ),
        Inst::SetField {
            base,
            index,
            op,
            value,
            span,
        } => m
            .set_field(get(*base), *index as usize, *op, get(*value), *span)
            .map(|()| None),
        Inst::SetIndex {
            base,
            index,
            op,
            value,
            span,
        } => int_of(get(*index), *span)
            .and_then(|i| m.set_index(get(*base), i, *op, get(*value), *span))
            .map(|()| None),
        Inst::StrMethod {
            name,
            dst,
            recv,
            args,
            span,
        } => {
            let vals = args.iter().map(|a| get(*a)).collect();
            set(dst, m.str_method(name, get(*recv), vals, *span))
        }
        Inst::NewNative {
            dst,
            ty,
            args,
            span,
        } => {
            let vals = args.iter().map(|a| get(*a)).collect();
            set(dst, m.new_native(*ty, vals, *span))
        }
        Inst::NativeMethod {
            name,
            dst,
            recv,
            args,
            span,
        } => {
            let vals = args.iter().map(|a| get(*a)).collect();
            set(dst, m.native_method(name, get(*recv), vals, *span))
        }
        Inst::Len { dst, src, span } => set(dst, m.len(get(*src), *span)),
        _ => return None,
    })
}
