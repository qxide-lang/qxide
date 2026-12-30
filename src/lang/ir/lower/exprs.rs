// Lowering of expressions, calls and built-ins.

use super::*;

impl<'p, 'a> FnLower<'p, 'a> {
    // `e?`: branch on the tag; the failing side builds the function's `Err`/`None` and returns.
    fn try_expr(&mut self, inner: &'p Expr, span: Span) -> Reg {
        let v = self.expr(inner);
        let (IrTy::Enum(id), IrTy::Enum(ret)) = (self.ty(v), self.func.ret) else {
            self.trap(internal(span));
            return self.reg(IrTy::Unit);
        };
        let (ty, ret) = (Ty::Enum(id), Ty::Enum(ret));
        let found = super::super::super::record::try_tags(self.layouts, ty, ret);
        let payload = self.layouts.payload(ty, found.map_or(0, |(ok, _)| ok));
        let (Some((ok, fail)), Some(payload), 0) = (found, payload, self.regions) else {
            self.trap(internal(span));
            return self.reg(IrTy::Unit);
        };
        let tag = self.reg(IrTy::I64);
        self.emit(Inst::EnumTag {
            dst: tag,
            src: v,
            span,
        });
        let k = self.konst(Const::I64(i64::from(ok)));
        let cond = self.reg(IrTy::Bool);
        self.emit(Inst::IntOp {
            op: BinOp::Eq,
            dst: cond,
            a: tag,
            b: k,
            span,
        });
        let (yes, no) = (self.new_block(), self.new_block());
        self.terminate(Term::Br {
            cond,
            then: yes as BlockId,
            els: no as BlockId,
        });
        self.switch(no);
        let carried = self.layouts.payload(ret, fail).unwrap_or_default();
        let mut args = Vec::new();
        if let Some(&t) = carried.first() {
            let r = self.reg(IrTy::of(t));
            self.emit(Inst::EnumField {
                dst: r,
                src: v,
                tag: fail,
                index: 0,
                span,
            });
            args.push(r);
        }
        let out = self.reg(IrTy::Enum(match ret {
            Ty::Enum(r) => r,
            _ => id,
        }));
        self.emit(Inst::NewEnum {
            dst: out,
            ty: ret,
            tag: fail,
            args: args.into(),
            span,
        });
        self.terminate(Term::Ret(Some(out)));
        self.switch(yes);
        let dst = self.reg(IrTy::of(payload.first().copied().unwrap_or(Ty::Error)));
        self.emit(Inst::EnumField {
            dst,
            src: v,
            tag: ok,
            index: 0,
            span,
        });
        dst
    }

    // --- expressions ---------------------------------------------------------------------

    pub(super) fn expr(&mut self, e: &'p Expr) -> Reg {
        self.charge(1, e.span);
        match &e.kind {
            ExprKind::Int(n) => self.konst(Const::I64(*n)),
            ExprKind::Double(v) => self.konst(Const::F64(*v)),
            ExprKind::Bool(b) => self.konst(Const::Bool(*b)),
            ExprKind::Str(pieces) => self.str_lit(pieces, e.span),
            ExprKind::Var(name) => self.var(name, e.span),
            ExprKind::Call { name, args } => self.call(name, args, e.span),
            ExprKind::Index { base, index } => {
                let b = self.expr(base);
                let i = self.expr(index);
                if self.ty(i) != IrTy::I64 {
                    self.trap(internal(index.span));
                    return self.reg(IrTy::Unit);
                }
                let ty = match self.ty(b) {
                    IrTy::QReg => IrTy::Qubit,
                    IrTy::Bits => IrTy::Bit,
                    t @ IrTy::Array(_) => t.elem().unwrap_or(IrTy::Unit),
                    IrTy::Native(id) => native::kind(Ty::Native(id))
                        .and_then(|(_, a)| a.first().copied())
                        .map_or(IrTy::Unit, IrTy::of),
                    _ => IrTy::Unit,
                };
                let dst = self.reg(ty);
                self.emit(Inst::Index {
                    dst,
                    base: b,
                    index: i,
                    span: e.span,
                });
                dst
            }
            ExprKind::NewArray { ty, dims } => {
                let dims: Box<[Reg]> = dims.iter().map(|d| self.expr(d)).collect();
                let dst = self.reg(IrTy::of(*ty));
                self.emit(Inst::NewArray {
                    dst,
                    ty: *ty,
                    dims,
                    span: e.span,
                });
                dst
            }
            ExprKind::NewStruct { ty, args } if matches!(ty, Ty::Native(_)) => {
                let base = native::kind(*ty).map_or("", |(b, _)| b);
                let mut regs = Vec::with_capacity(args.len());
                for (a, t) in args.iter().zip(native::new_params(base)) {
                    let r = self.expr(a);
                    regs.push(self.widen_to(r, IrTy::of(t)));
                }
                let dst = self.reg(IrTy::of(*ty));
                self.emit(Inst::NewNative {
                    dst,
                    ty: *ty,
                    args: regs.into(),
                    span: e.span,
                });
                dst
            }
            ExprKind::NewStruct { ty, args } => {
                let tys: Vec<Ty> = self
                    .layouts
                    .fields(*ty)
                    .map(|f| f.iter().map(|(_, t)| *t).collect())
                    .unwrap_or_default();
                let mut regs = Vec::with_capacity(args.len());
                for (a, t) in args
                    .iter()
                    .zip(tys.iter().chain(std::iter::repeat(&Ty::Error)))
                {
                    let r = self.expr(a);
                    regs.push(self.widen_to(r, IrTy::of(*t)));
                }
                let dst = self.reg(IrTy::of(*ty));
                self.emit(Inst::NewStruct {
                    dst,
                    ty: *ty,
                    args: regs.into(),
                    span: e.span,
                });
                dst
            }
            ExprKind::Variant { ty, name, args } => {
                let found = self.layouts.variant(*ty, &name.name);
                let tys = found.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
                let mut regs = Vec::with_capacity(args.len());
                for (a, t) in args
                    .iter()
                    .zip(tys.iter().chain(std::iter::repeat(&Ty::Error)))
                {
                    let r = self.expr(a);
                    regs.push(self.widen_to(r, IrTy::of(*t)));
                }
                let Some((tag, _)) = found else {
                    self.trap(internal(e.span));
                    return self.reg(IrTy::Unit);
                };
                let dst = self.reg(IrTy::of(*ty));
                self.emit(Inst::NewEnum {
                    dst,
                    ty: *ty,
                    tag,
                    args: regs.into(),
                    span: e.span,
                });
                dst
            }
            ExprKind::Field { recv, name } => {
                let r = self.expr(recv);
                let Some((index, ty)) = self.field_of(r, &name.name) else {
                    self.trap(internal(e.span));
                    return self.reg(IrTy::Unit);
                };
                let dst = self.reg(IrTy::of(ty));
                self.emit(Inst::GetField {
                    dst,
                    recv: r,
                    index,
                    span: e.span,
                });
                dst
            }
            ExprKind::Try { expr, .. } => self.try_expr(expr, e.span),
            // `values::lower` removes `inout` markers; an argument is its place.
            ExprKind::Inout { expr } => self.expr(expr),
            ExprKind::Null => {
                let dst = self.reg(IrTy::of(Ty::null()));
                self.emit(Inst::Null { dst });
                dst
            }
            ExprKind::Copy { expr, .. } => self.expr(expr),
            ExprKind::Is { expr, ty, bind } => {
                let src = self.expr(expr);
                let object = self.reg(IrTy::of(Ty::opt_of(*ty)));
                self.emit(Inst::As {
                    dst: object,
                    src,
                    ty: *ty,
                });
                if let Some(p) = bind {
                    let (slot, scanned) = self.lookup(&p.name);
                    if let Some(slot) = slot {
                        self.emit(Inst::Store { slot, src: object });
                    }
                    self.charge(scanned, p.span);
                }
                let null = self.reg(IrTy::of(Ty::null()));
                self.emit(Inst::Null { dst: null });
                let dst = self.reg(IrTy::Bool);
                self.emit(Inst::Same {
                    op: BinOp::NotSame,
                    dst,
                    a: object,
                    b: null,
                });
                dst
            }
            ExprKind::NonNull { expr } => {
                let src = self.expr(expr);
                let IrTy::Opt(id) = self.ty(src) else {
                    return src;
                };
                let inner = Ty::Opt(id).opt().unwrap_or(Ty::Error);
                let dst = self.reg(IrTy::of(inner));
                self.emit(Inst::NonNull {
                    dst,
                    src,
                    span: e.span,
                });
                dst
            }
            ExprKind::Lambda { .. } => unreachable!("`lambdas::lift` removes lambdas"),
            ExprKind::ArrayLit { ty, elems } => {
                let elems: Box<[Reg]> = elems.iter().map(|x| self.expr(x)).collect();
                let Some(ty) = *ty else {
                    self.trap(internal(e.span));
                    return self.reg(IrTy::Unit);
                };
                let dst = self.reg(IrTy::of(ty));
                self.emit(Inst::ArrayLit {
                    dst,
                    ty,
                    elems,
                    span: e.span,
                });
                dst
            }
            ExprKind::Method { recv, name, args } => {
                let v = self.expr(recv);
                if self.ty(v) == IrTy::Str {
                    let Some((name, _, ret)) = pure::string_method(&name.name) else {
                        self.trap(internal(e.span));
                        return self.reg(IrTy::Unit);
                    };
                    let args: Box<[Reg]> = args.iter().map(|a| self.expr(a)).collect();
                    let dst = self.reg(IrTy::of(ret));
                    self.emit(Inst::StrMethod {
                        name,
                        dst,
                        recv: v,
                        args,
                        span: e.span,
                    });
                    return dst;
                }
                if let IrTy::Native(id) = self.ty(v) {
                    let Some((params, ret, _)) = native::method_sig(Ty::Native(id), &name.name)
                    else {
                        self.trap(internal(e.span));
                        return self.reg(IrTy::Unit);
                    };
                    let mut regs = Vec::with_capacity(args.len());
                    for (a, t) in args.iter().zip(params) {
                        let r = self.expr(a);
                        regs.push(self.widen_to(r, IrTy::of(t)));
                    }
                    let dst = self.reg(IrTy::of(ret));
                    self.emit(Inst::NativeMethod {
                        name: Rc::from(name.name.as_str()),
                        dst,
                        recv: v,
                        args: regs.into(),
                        span: e.span,
                    });
                    return dst;
                }
                let sig = match self.ty(v) {
                    IrTy::Iface(id) => Some(self.iface_sig(Ty::Iface(id), &name.name)),
                    IrTy::Struct(id) => {
                        let key = (Ty::Struct(id), name.name.as_str());
                        let f = self
                            .virtuals
                            .table
                            .get(&key)
                            .map(|&i| &self.virtuals.fns[i]);
                        Some(f.map(|f| (f.params[1..].iter().map(|q| q.ty).collect(), f.ret)))
                    }
                    _ => None,
                };
                if let Some(sig) = sig {
                    let Some((params, ret)) = sig else {
                        self.trap(internal(e.span));
                        return self.reg(IrTy::Unit);
                    };
                    // An object of a class goes as an interface value, which native code calls.
                    let object = IrTy::of(Ty::iface_named("#object"));
                    let recv = match self.ty(v) {
                        IrTy::Iface(_) => v,
                        _ => self.widen_to(v, object),
                    };
                    let mut regs = vec![recv];
                    if matches!(self.ty(v), IrTy::Iface(_)) {
                        regs[0] = v;
                    }
                    for (a, t) in args.iter().zip(params) {
                        let r = self.expr(a);
                        regs.push(self.widen_to(r, IrTy::of(t)));
                    }
                    let dst = self.reg(IrTy::of(ret));
                    self.emit(Inst::CallDyn {
                        method: Rc::from(name.name.as_str()),
                        dst,
                        args: regs.into(),
                        span: e.span,
                    });
                    return dst;
                }
                let (name, ty) = match name.name.as_str() {
                    "asInt" => ("asInt", IrTy::ShotInt),
                    "toBinary" => ("toBinary", IrTy::ShotBinary),
                    _ => {
                        self.trap(internal(e.span));
                        return self.reg(IrTy::Unit);
                    }
                };
                let dst = self.reg(ty);
                self.emit(Inst::View {
                    dst,
                    src: v,
                    name,
                    span: e.span,
                });
                dst
            }
            ExprKind::Cast { ty, expr } => {
                let v = self.expr(expr);
                let object = matches!(ty, Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_));
                let to = if object && matches!(self.ty(v), IrTy::Opt(_)) {
                    Ty::opt_of(*ty)
                } else {
                    *ty
                };
                let dst = self.reg(IrTy::of(to));
                self.emit(Inst::Cast {
                    ty: *ty,
                    dst,
                    src: v,
                    span: e.span,
                });
                dst
            }
            ExprKind::Unary { op, expr } => {
                let v = self.expr(expr);
                let ty = match op {
                    UnOp::Neg => self.ty(v),
                    UnOp::Not => IrTy::Bool,
                    UnOp::BitNot => IrTy::I64,
                };
                let dst = self.reg(ty);
                self.emit(Inst::Unary {
                    op: *op,
                    dst,
                    src: v,
                    span: e.span,
                });
                dst
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, e.span),
        }
    }

    pub(super) fn str_lit(&mut self, pieces: &[FmtPiece], at: Span) -> Reg {
        let mut text = String::new();
        for p in pieces {
            match p {
                FmtPiece::Lit(t) => text.push_str(t),
                FmtPiece::Hole => {
                    self.trap(internal(at));
                    return self.reg(IrTy::Str);
                }
            }
        }
        let dst = self.reg(IrTy::Str);
        self.emit(Inst::Str {
            dst,
            text: text.into(),
            span: at,
        });
        dst
    }

    // The array or struct in `r`, just evaluated, read once more without charging for it: native
    // code only borrows a register that is used once. `r` itself if that could read another value.
    pub(super) fn again(&mut self, r: Reg) -> Reg {
        let insts = &self.blocks[self.cur].0;
        // Only reads and arithmetic since then: they change nothing.
        let from = insts.iter().rposition(|i| {
            !matches!(
                i,
                Inst::Charge { .. }
                    | Inst::Const { .. }
                    | Inst::Load { .. }
                    | Inst::IntOp { .. }
                    | Inst::GetField { .. }
                    | Inst::Index { .. }
            )
        });
        let read = insts[from.map_or(0, |k| k + 1)..].iter().find(|i| {
            matches!(i, Inst::Load { dst, .. } | Inst::GetField { dst, .. } | Inst::Index { dst, .. } if *dst == r)
        });
        let Some(mut read) = read.cloned() else {
            return r;
        };
        let new = self.reg(self.ty(r));
        match &mut read {
            Inst::Load { dst, .. } => *dst = new,
            Inst::GetField { dst, recv, .. } => {
                *recv = self.again(*recv);
                *dst = new;
            }
            Inst::Index { dst, base, .. } => {
                *base = self.again(*base);
                *dst = new;
            }
            _ => return r,
        }
        self.emit(read);
        new
    }

    fn var(&mut self, name: &str, at: Span) -> Reg {
        if let Some(v) = check::constant(name) {
            return self.konst(Const::F64(v));
        }
        let (slot, scanned) = self.lookup(name);
        let Some(slot) = slot else {
            self.trap(Diagnostic::new(
                Code::UnknownVar,
                at,
                msg::unknown_var(name),
            ));
            return self.reg(IrTy::Unit);
        };
        self.charge(scanned, at);
        let dst = self.reg(self.func.slots[slot as usize].ty);
        self.emit(Inst::Load { dst, slot });
        dst
    }

    fn binary(&mut self, op: BinOp, lhs: &'p Expr, rhs: &'p Expr, span: Span) -> Reg {
        let l = self.expr(lhs);
        if matches!(op, BinOp::And | BinOp::Or) && self.ty(l) == IrTy::Bool {
            return self.short_circuit(op, l, rhs, span);
        }
        let r = self.expr(rhs);
        self.binary_op(op, l, r, span)
    }

    // The interpreter's `binary_expr` after both operands are evaluated.
    fn binary_op(&mut self, op: BinOp, l: Reg, r: Reg, span: Span) -> Reg {
        use BinOp::*;
        enum Kind {
            Str,
            Int,
            Float,
            Bool,
            Dyn,
        }
        if matches!(op, Same | NotSame) {
            // Enums that hold no values: the same variant.
            if let (IrTy::Enum(_), IrTy::Enum(_)) = (self.ty(l), self.ty(r)) {
                let tag = |g: &mut Self, src: Reg| {
                    let dst = g.reg(IrTy::I64);
                    g.emit(Inst::EnumTag { dst, src, span });
                    dst
                };
                let (a, b) = (tag(self, l), tag(self, r));
                let dst = self.reg(IrTy::Bool);
                let op = if op == Same { Eq } else { Ne };
                self.emit(Inst::IntOp {
                    op,
                    dst,
                    a,
                    b,
                    span,
                });
                return dst;
            }
            let dst = self.reg(IrTy::Bool);
            let (a, b) = (l, r);
            self.emit(Inst::Same { op, dst, a, b });
            return dst;
        }
        let (lt, rt) = (self.ty(l), self.ty(r));
        let cmp = matches!(op, Eq | Ne | Lt | Le | Gt | Ge);
        let numeric = |t: IrTy| matches!(t, IrTy::I64 | IrTy::F64);
        let (kind, ty) = if lt == IrTy::Str || rt == IrTy::Str {
            (Kind::Str, if op == Add { IrTy::Str } else { IrTy::Bool })
        } else if matches!(op, And | Or) {
            (Kind::Dyn, IrTy::Bool)
        } else if lt == IrTy::I64 && rt == IrTy::I64 {
            (Kind::Int, if cmp { IrTy::Bool } else { IrTy::I64 })
        } else if numeric(lt) && numeric(rt) {
            (Kind::Float, if cmp { IrTy::Bool } else { IrTy::F64 })
        } else if lt == IrTy::Bool && rt == IrTy::Bool && op.on_booleans() {
            (Kind::Bool, IrTy::Bool)
        } else {
            (Kind::Dyn, IrTy::Unit)
        };
        let (a, b) = match kind {
            // Mixed `int` and `double` operands compute in `double`, as in Java.
            Kind::Float => (self.widen_to(l, IrTy::F64), self.widen_to(r, IrTy::F64)),
            _ => (l, r),
        };
        let dst = self.reg(ty);
        self.emit(match kind {
            Kind::Str => Inst::StrOp {
                op,
                dst,
                a,
                b,
                span,
            },
            Kind::Int => Inst::IntOp {
                op,
                dst,
                a,
                b,
                span,
            },
            Kind::Float => Inst::FloatOp {
                op,
                dst,
                a,
                b,
                span,
            },
            Kind::Bool => Inst::BoolOp {
                op,
                dst,
                a,
                b,
                span,
            },
            Kind::Dyn => Inst::DynOp {
                op,
                dst,
                a,
                b,
                span,
            },
        });
        dst
    }

    // `a && b` / `a || b` on a `boolean` left operand: the right one runs only when needed.
    fn short_circuit(&mut self, op: BinOp, l: Reg, rhs: &'p Expr, span: Span) -> Reg {
        let tmp = self.slot(if op == BinOp::And { "and" } else { "or" }, IrTy::Bool);
        let eval = self.new_block();
        let short = self.new_block();
        let join = self.new_block();
        let (then, els) = if op == BinOp::And {
            (eval, short)
        } else {
            (short, eval)
        };
        self.terminate(Term::Br {
            cond: l,
            then: then as BlockId,
            els: els as BlockId,
        });
        self.switch(short);
        let k = self.konst(Const::Bool(op == BinOp::Or));
        self.emit(Inst::Store { slot: tmp, src: k });
        self.terminate(Term::Jump(join as BlockId));
        self.switch(eval);
        let r = self.expr(rhs);
        let v = if self.ty(r) == IrTy::Bool {
            r
        } else {
            // A non-boolean right operand fails like the interpreter's `binary`.
            let dst = self.reg(IrTy::Bool);
            self.emit(Inst::DynOp {
                op,
                dst,
                a: l,
                b: r,
                span,
            });
            dst
        };
        self.emit(Inst::Store { slot: tmp, src: v });
        self.terminate(Term::Jump(join as BlockId));
        self.switch(join);
        let dst = self.reg(IrTy::Bool);
        self.emit(Inst::Load { dst, slot: tmp });
        dst
    }

    // --- calls ---------------------------------------------------------------------------

    fn call(&mut self, name: &'p Ident, args: &'p [Expr], span: Span) -> Reg {
        let n = name.name.as_str();
        if let Some(r) = self.builtin(n, args, span) {
            return r;
        }
        let (Some(&func), Some(sig)) = (self.index.get(n), self.sigs.get(n)) else {
            self.trap(Diagnostic::new(
                Code::UnknownFn,
                name.span,
                msg::unknown_fn(n),
            ));
            return self.reg(IrTy::Unit);
        };
        let params = sig.params.clone();
        let ret = sig.ret;
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.expr(a));
        }
        let vals: Vec<Reg> = vals
            .into_iter()
            .enumerate()
            .map(|(i, v)| match params.get(i) {
                Some(t) => self.widen_to(v, IrTy::of(*t)),
                None => v,
            })
            .collect();
        let dst = self.reg(IrTy::of(ret));
        self.emit(Inst::Call {
            func,
            dst,
            args: vals.into(),
            span,
        });
        dst
    }

    fn arg(&mut self, args: &'p [Expr], i: usize, span: Span) -> Option<&'p Expr> {
        let a = args.get(i);
        if a.is_none() {
            self.trap(internal(span));
        }
        a
    }

    // A gate operand: must evaluate to a qubit, else the interpreter's `place` fails there.
    fn place(&mut self, e: &'p Expr) -> Option<Reg> {
        let r = self.expr(e);
        if self.ty(r) == IrTy::Qubit {
            Some(r)
        } else {
            self.trap(internal(e.span));
            None
        }
    }

    fn unit(&mut self) -> Reg {
        self.reg(IrTy::Unit)
    }

    // The interpreter's `builtin`, in the same order of names.
    fn builtin(&mut self, n: &str, args: &'p [Expr], span: Span) -> Option<Reg> {
        Some(match n {
            "qubit" => {
                let dst = self.reg(IrTy::Qubit);
                self.emit(Inst::QAlloc { dst, span });
                dst
            }
            "qreg" => {
                let Some(size) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let k = self.expr(size);
                if self.ty(k) != IrTy::I64 {
                    self.trap(internal(size.span));
                    return Some(self.unit());
                }
                let dst = self.reg(IrTy::QReg);
                self.emit(Inst::QAllocReg {
                    dst,
                    size: k,
                    size_span: size.span,
                    span,
                });
                dst
            }
            "cx" | "ccx" => {
                let want = if n == "cx" { 2 } else { 3 };
                let mut q = Vec::with_capacity(want);
                for i in 0..want {
                    let Some(a) = self.arg(args, i, span) else {
                        return Some(self.unit());
                    };
                    let Some(r) = self.place(a) else {
                        return Some(self.unit());
                    };
                    q.push(r);
                }
                self.emit(if want == 2 {
                    Inst::Cx {
                        a: q[0],
                        b: q[1],
                        span,
                    }
                } else {
                    Inst::Ccx {
                        a: q[0],
                        b: q[1],
                        t: q[2],
                        span,
                    }
                });
                self.unit()
            }
            "measure" => {
                let Some(a) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let v = self.expr(a);
                let ty = match self.ty(v) {
                    IrTy::Qubit => IrTy::Bit,
                    IrTy::QReg => IrTy::Bits,
                    _ => IrTy::Unit,
                };
                let dst = self.reg(ty);
                self.emit(Inst::Measure { dst, src: v, span });
                dst
            }
            "discard" => {
                let Some(a) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let v = self.expr(a);
                self.emit(Inst::Discard { src: v, span });
                self.unit()
            }
            "len" => {
                let Some(a) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let v = self.expr(a);
                let dst = self.reg(IrTy::I64);
                self.emit(Inst::Len { dst, src: v, span });
                dst
            }
            "println" => {
                let Some(ExprKind::Str(pieces)) = args.first().map(|a| &a.kind) else {
                    self.trap(internal(span));
                    return Some(self.unit());
                };
                let mut vals = Vec::with_capacity(args.len() - 1);
                for a in &args[1..] {
                    vals.push(self.expr(a));
                }
                self.func.formats.push(pieces.clone());
                let fmt = (self.func.formats.len() - 1) as u32;
                self.emit(Inst::Print {
                    fmt,
                    args: vals.into(),
                    span,
                });
                self.unit()
            }
            "#adjoint" | "#control" => {
                let Some((call, by)) = args.split_last() else {
                    self.trap(internal(span));
                    return Some(self.unit());
                };
                let mut controls = Vec::with_capacity(by.len());
                for q in by {
                    controls.push(self.expr(q));
                }
                self.expr(call);
                // The call is the last instruction, after those that evaluate its arguments.
                match self.blocks[self.cur].0.pop() {
                    Some(i) if i.can_be_modified() => self.emit(Inst::Modified {
                        adjoint: n == "#adjoint",
                        controls: controls.into(),
                        call: Box::new(i),
                        span,
                    }),
                    other => {
                        self.blocks[self.cur].0.extend(other);
                        self.trap(internal(span));
                    }
                }
                self.unit()
            }
            _ if check::ROTATIONS.contains(&n) => {
                let Some(a) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let Some(q) = self.place(a) else {
                    return Some(self.unit());
                };
                let Some(b) = self.arg(args, 1, span) else {
                    return Some(self.unit());
                };
                let angle = self.expr(b);
                let rot = Rot::from_name(n).expect("rotation");
                self.emit(Inst::Rotate {
                    rot,
                    q,
                    angle,
                    angle_span: b.span,
                    span,
                });
                self.unit()
            }
            _ if check::ONE_QUBIT_OPS.contains(&n) => {
                let Some(a) = self.arg(args, 0, span) else {
                    return Some(self.unit());
                };
                let Some(q) = self.place(a) else {
                    return Some(self.unit());
                };
                let gate = Gate1::from_name(n).expect("one-qubit gate");
                self.emit(Inst::Gate { gate, q, span });
                self.unit()
            }
            _ if n.starts_with("std.") => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let v = self.expr(a);
                    // `Machine::std_arg` charges each argument right after it is evaluated; only
                    // build-time values reach the host, and `Json` values (and arrays of them)
                    // only `std.json`.
                    match self.ty(v) {
                        IrTy::Str => self.emit(Inst::HostText {
                            src: v,
                            span: a.span,
                        }),
                        IrTy::I64 | IrTy::F64 | IrTy::Bool => {}
                        IrTy::Native(_) | IrTy::Array(_) if n.starts_with("std.json.") => {}
                        _ => {
                            self.trap(internal(a.span));
                            return Some(self.unit());
                        }
                    }
                    vals.push((v, a.span));
                }
                let ret = self.sigs.get(n).map_or(Ty::Void, |s| s.ret);
                let dst = self.reg(IrTy::of(ret));
                self.emit(Inst::StdCall {
                    name: Rc::from(n),
                    dst,
                    args: vals.into(),
                    span,
                });
                dst
            }
            _ => {
                let gate = check::std_gate(n)?;
                let mut qubits = Vec::with_capacity(gate.num_qubits());
                let mut angles = Vec::with_capacity(gate.num_angles());
                for i in 0..gate.num_qubits() + gate.num_angles() {
                    let Some(a) = self.arg(args, i, span) else {
                        return Some(self.unit());
                    };
                    if i >= gate.num_qubits() {
                        angles.push((self.expr(a), a.span));
                        continue;
                    }
                    let Some(q) = self.place(a) else {
                        return Some(self.unit());
                    };
                    qubits.push(q);
                }
                self.emit(Inst::StdGate {
                    gate,
                    qubits: qubits.into(),
                    angles: angles.into(),
                    span,
                });
                self.unit()
            }
        })
    }
}
