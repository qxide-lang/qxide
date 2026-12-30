// Lowering of statements.

use super::*;

impl<'p, 'a> FnLower<'p, 'a> {
    // --- statements ----------------------------------------------------------------------

    pub(super) fn block(&mut self, b: &'p AstBlock) {
        self.scopes.push(Vec::new());
        for s in &b.stmts {
            self.stmt(s);
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &'p Stmt) {
        match s {
            Stmt::Decl { name, init, ty, .. } => self.decl(name, init, *ty),
            Stmt::Assign { name, value } => self.assign(name, value),
            Stmt::If(i) => self.if_stmt(i),
            Stmt::For {
                var,
                start,
                end,
                body,
            } => self.for_stmt(var, start, end, body),
            Stmt::Checked(b) => self.block(b),
            Stmt::While { cond, body, span } => self.while_stmt(cond, body, *span),
            Stmt::SetIndex {
                base,
                index,
                op,
                value,
                index_first,
                span,
            } => {
                let base = self.expr(base);
                let index = self.expr(index);
                if *index_first {
                    // Reads the element, for the error alone (`interp::set_index`).
                    let base = self.again(base);
                    if let Some(t) = self.ty(base).elem() {
                        let dst = self.reg(t);
                        self.emit(Inst::Index {
                            dst,
                            base,
                            index,
                            span: *span,
                        });
                    }
                }
                let value = self.expr(value);
                self.emit(Inst::SetIndex {
                    base,
                    index,
                    op: *op,
                    value,
                    span: *span,
                });
            }
            Stmt::SetField {
                base,
                name,
                op,
                value,
                span,
            } => {
                let base = self.expr(base);
                let value = self.expr(value);
                match self.field_of(base, &name.name) {
                    Some((index, _)) => self.emit(Inst::SetField {
                        base,
                        index,
                        op: *op,
                        value,
                        span: *span,
                    }),
                    None => self.trap(internal(*span)),
                }
            }
            Stmt::Match {
                scrutinee,
                arms,
                span,
            } => self.match_stmt(scrutinee, arms, *span),
            Stmt::Break { span } => self.loop_exit(false, *span),
            Stmt::Continue { span } => self.loop_exit(true, *span),
            Stmt::Return { value, .. } => self.return_stmt(value.as_ref()),
            Stmt::Expr(e) => {
                self.expr(e);
            }
        }
    }

    fn decl(&mut self, name: &'p Ident, init: &'p Expr, ty: Option<Ty>) {
        let v = self.expr(init);
        // `var` takes the type of its (classical) initializer.
        let slot_ty = match ty {
            Some(t) => IrTy::of(t),
            None => match self.ty(v) {
                IrTy::F64 => IrTy::F64,
                IrTy::Bool => IrTy::Bool,
                IrTy::Str => IrTy::Str,
                t @ (IrTy::Array(_)
                | IrTy::Struct(_)
                | IrTy::Enum(_)
                | IrTy::Iface(_)
                | IrTy::Native(_)
                | IrTy::Opt(_)) => t,
                _ => IrTy::I64,
            },
        };
        let v = self.widen_to(v, slot_ty);
        let slot = self.slot(&name.name, slot_ty);
        self.emit(Inst::Store { slot, src: v });
        self.scopes
            .last_mut()
            .expect("function scope")
            .push((&name.name, slot));
    }

    fn assign(&mut self, name: &'p Ident, value: &'p Expr) {
        let v = self.expr(value);
        let (slot, scanned) = self.lookup(&name.name);
        if let Some(slot) = slot {
            let v = self.widen_to(v, self.func.slots[slot as usize].ty);
            self.emit(Inst::Store { slot, src: v });
        }
        self.charge(scanned, name.span);
    }

    // `for v in a..b`: bounds evaluated once; a hidden counter drives the loop, so assigning
    // `v` in the body does not change the iteration (as with the interpreter's Rust range).
    fn for_stmt(&mut self, var: &'p Ident, start: &'p Expr, end: &'p Expr, body: &'p AstBlock) {
        let a = self.expr(start);
        if self.ty(a) != IrTy::I64 {
            self.trap(internal(start.span));
            return;
        }
        let b = self.expr(end);
        if self.ty(b) != IrTy::I64 {
            self.trap(internal(end.span));
            return;
        }
        let counter = self.slot(&format!("{}.next", var.name), IrTy::I64);
        self.emit(Inst::Store {
            slot: counter,
            src: a,
        });
        let head = self.new_block();
        let body_bb = self.new_block();
        let latch = self.new_block();
        let exit = self.new_block();
        self.terminate(Term::Jump(head as BlockId));
        self.switch(head);
        let k = self.reg(IrTy::I64);
        self.emit(Inst::Load {
            dst: k,
            slot: counter,
        });
        let more = self.reg(IrTy::Bool);
        self.emit(Inst::IntOp {
            op: BinOp::Lt,
            dst: more,
            a: k,
            b,
            span: var.span,
        });
        self.blocks[head].1 = Some(Term::Br {
            cond: more,
            then: body_bb as BlockId,
            els: exit as BlockId,
        });
        self.switch(body_bb);
        // An empty body still costs a step per iteration (B-01).
        self.charge(1, var.span);
        let v = self.slot(&var.name, IrTy::I64);
        self.emit(Inst::Store { slot: v, src: k });
        self.scopes.push(vec![(&var.name, v)]);
        self.loops
            .push((latch as BlockId, exit as BlockId, self.regions));
        self.block(body);
        self.loops.pop();
        self.scopes.pop();
        self.terminate(Term::Jump(latch as BlockId));
        self.switch(latch);
        // `k < b <= i64::MAX`, so the increment cannot overflow.
        let one = self.konst(Const::I64(1));
        let next = self.reg(IrTy::I64);
        self.emit(Inst::IntOp {
            op: BinOp::Add,
            dst: next,
            a: k,
            b: one,
            span: var.span,
        });
        self.emit(Inst::Store {
            slot: counter,
            src: next,
        });
        self.terminate(Term::Jump(head as BlockId));
        self.switch(exit);
    }

    // `while cond { body }`: the condition runs at the head of every iteration, then one step
    // per iteration at the `while` keyword, as in the interpreter.
    fn while_stmt(&mut self, cond: &'p Expr, body: &'p AstBlock, span: Span) {
        let head = self.new_block();
        let body_bb = self.new_block();
        let exit = self.new_block();
        self.terminate(Term::Jump(head as BlockId));
        self.switch(head);
        let c = self.expr(cond);
        if self.ty(c) != IrTy::Bool {
            self.trap(internal(cond.span));
            self.switch(exit);
            return;
        }
        self.terminate(Term::Br {
            cond: c,
            then: body_bb as BlockId,
            els: exit as BlockId,
        });
        self.switch(body_bb);
        self.charge(1, span);
        self.loops
            .push((head as BlockId, exit as BlockId, self.regions));
        self.block(body);
        self.loops.pop();
        self.terminate(Term::Jump(head as BlockId));
        self.switch(exit);
    }

    // `match`: the value once, then per arm one step at its pattern and a test that branches to
    // the arm or to the next test, like the interpreter trying arms in order. Enum arms compare
    // the variant tag; bindings load payload fields into slots of a scope around the arm.
    fn match_stmt(&mut self, scrutinee: &'p Expr, arms: &'p [Arm], span: Span) {
        let v = self.expr(scrutinee);
        let tag = match self.ty(v) {
            IrTy::Enum(_) => {
                let d = self.reg(IrTy::I64);
                self.emit(Inst::EnumTag {
                    dst: d,
                    src: v,
                    span: scrutinee.span,
                });
                Some(d)
            }
            _ => None,
        };
        let exit = self.new_block();
        'arms: for arm in arms {
            let body = self.new_block();
            let mut next = body;
            for p in arm.pat.choices() {
                self.charge(1, p.span);
                let cond = match (&p.kind, self.ty(v), tag) {
                    (PatKind::Wild, _, _) => None,
                    (PatKind::Int(n), IrTy::I64, _) => {
                        let k = self.konst(Const::I64(*n));
                        let d = self.reg(IrTy::Bool);
                        self.emit(Inst::IntOp {
                            op: BinOp::Eq,
                            dst: d,
                            a: v,
                            b: k,
                            span: p.span,
                        });
                        Some(d)
                    }
                    (PatKind::Bool(b), IrTy::Bool, _) => {
                        let k = self.konst(Const::Bool(*b));
                        let d = self.reg(IrTy::Bool);
                        self.emit(Inst::BoolOp {
                            op: BinOp::Eq,
                            dst: d,
                            a: v,
                            b: k,
                            span: p.span,
                        });
                        Some(d)
                    }
                    (PatKind::Str(pieces), IrTy::Str, _) => {
                        let k = self.str_lit(pieces, p.span);
                        let d = self.reg(IrTy::Bool);
                        self.emit(Inst::StrOp {
                            op: BinOp::Eq,
                            dst: d,
                            a: v,
                            b: k,
                            span: p.span,
                        });
                        Some(d)
                    }
                    (PatKind::Variant { name, .. }, IrTy::Enum(id), Some(tag)) => {
                        let Some((t, _)) = self.layouts.variant(Ty::Enum(id), &name.name) else {
                            self.trap(internal(p.span));
                            break 'arms;
                        };
                        let k = self.konst(Const::I64(i64::from(t)));
                        let d = self.reg(IrTy::Bool);
                        self.emit(Inst::IntOp {
                            op: BinOp::Eq,
                            dst: d,
                            a: tag,
                            b: k,
                            span: p.span,
                        });
                        Some(d)
                    }
                    _ => {
                        self.trap(internal(p.span));
                        break 'arms;
                    }
                };
                next = self.new_block();
                match cond {
                    Some(c) => self.terminate(Term::Br {
                        cond: c,
                        then: body as BlockId,
                        els: next as BlockId,
                    }),
                    None => self.terminate(Term::Jump(body as BlockId)),
                }
                self.switch(next);
            }
            let p = &arm.pat;
            self.switch(body);
            let mut scope = Vec::new();
            if let (PatKind::Variant { name, binds, .. }, IrTy::Enum(id)) = (&p.kind, self.ty(v)) {
                let (tag, tys) = self
                    .layouts
                    .variant(Ty::Enum(id), &name.name)
                    .unwrap_or_default();
                for (i, b) in binds.iter().enumerate() {
                    if b.name == "_" {
                        continue;
                    }
                    let t = IrTy::of(tys.get(i).copied().unwrap_or(Ty::Error));
                    let r = self.reg(t);
                    self.emit(Inst::EnumField {
                        dst: r,
                        src: v,
                        tag,
                        index: i as u32,
                        span: b.span,
                    });
                    let slot = self.slot(&b.name, t);
                    self.emit(Inst::Store { slot, src: r });
                    scope.push((b.name.as_str(), slot));
                }
            }
            self.scopes.push(scope);
            self.block(&arm.body);
            self.scopes.pop();
            self.terminate(Term::Jump(exit as BlockId));
            self.switch(next);
        }
        // The checker only accepts exhaustive matches.
        self.trap(internal(span));
        self.switch(exit);
    }

    // `break` jumps to the loop exit, `continue` to the next iteration. The checker rejects
    // both outside a loop and inside an `if` on a measured bit within the loop.
    fn loop_exit(&mut self, cont: bool, span: Span) {
        match self.loops.last() {
            Some(&(next, exit, regions)) if regions == self.regions => {
                self.terminate(Term::Jump(if cont { next } else { exit }));
            }
            _ => self.trap(internal(span)),
        }
    }

    fn return_stmt(&mut self, value: Option<&'p Expr>) {
        let v = value.map(|e| self.expr(e));
        if self.regions > 0 {
            // The interpreter drops a `return` inside an `if` on a bit: the region just ends.
            self.terminate(Term::RegionEnd);
            return;
        }
        let v = v.map(|r| self.widen_to(r, self.func.ret));
        self.terminate(Term::Ret(v));
    }

    fn if_stmt(&mut self, i: &'p IfStmt) {
        let c = self.expr(&i.cond);
        match self.ty(c) {
            IrTy::Bool => {
                let then = self.new_block();
                let els = self.new_block();
                let join = self.new_block();
                self.terminate(Term::Br {
                    cond: c,
                    then: then as BlockId,
                    els: els as BlockId,
                });
                self.switch(then);
                self.block(&i.then);
                self.terminate(Term::Jump(join as BlockId));
                self.switch(els);
                match &i.els {
                    Some(Else::Block(b)) => self.block(b),
                    Some(Else::If(inner)) => self.if_stmt(inner),
                    None => {}
                }
                self.terminate(Term::Jump(join as BlockId));
                self.switch(join);
            }
            IrTy::Bit => {
                let back = self.cur;
                let then = self.region(|l| l.block(&i.then));
                let els = i.els.as_ref().map(|e| {
                    self.region(|l| match e {
                        Else::Block(b) => l.block(b),
                        Else::If(inner) => l.if_stmt(inner),
                    })
                });
                self.switch(back);
                self.emit(Inst::IfBit {
                    bit: c,
                    then,
                    els,
                    span: i.cond.span,
                });
            }
            _ => self.trap(internal(i.cond.span)),
        }
    }

    fn region(&mut self, body: impl FnOnce(&mut Self)) -> BlockId {
        let entry = self.new_block();
        self.switch(entry);
        self.regions += 1;
        body(self);
        self.regions -= 1;
        self.terminate(Term::RegionEnd);
        entry as BlockId
    }
}
