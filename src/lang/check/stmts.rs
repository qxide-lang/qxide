// Statements: blocks, declarations, assignments and stores, `if`, loops and `match`.

use super::*;

// The variables assigned in `b`, nested blocks included.
fn assigned_names<'b>(b: &'b Block, out: &mut HashSet<&'b str>) {
    for s in &b.stmts {
        match s {
            Stmt::Assign { name, .. } => {
                out.insert(&name.name);
            }
            Stmt::If(i) => {
                let mut next = Some(i);
                while let Some(i) = next.take() {
                    assigned_names(&i.then, out);
                    match &i.els {
                        Some(Else::Block(b)) => assigned_names(b, out),
                        Some(Else::If(inner)) => next = Some(inner),
                        None => {}
                    }
                }
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Checked(body) => {
                assigned_names(body, out)
            }
            Stmt::Match { arms, .. } => arms.iter().for_each(|a| assigned_names(&a.body, out)),
            _ => {}
        }
    }
}

impl Checker {
    // The variables a condition shows not to be `null`: where it is true, and where it is false.
    pub(super) fn null_facts(&self, cond: &Expr) -> (Vec<usize>, Vec<usize>) {
        match &cond.kind {
            ExprKind::Is { expr, bind, .. } => {
                let mut yes: Vec<usize> =
                    bind.iter().filter_map(|p| self.lookup(&p.name)).collect();
                if let ExprKind::Var(n) = &expr.kind {
                    yes.extend(self.lookup(n));
                }
                (yes, Vec::new())
            }
            ExprKind::Unary {
                op: UnOp::Not,
                expr,
            } => {
                let (yes, no) = self.null_facts(expr);
                (no, yes)
            }
            ExprKind::Binary { op, lhs, rhs } => match (op, &lhs.kind, &rhs.kind) {
                (BinOp::Eq | BinOp::Ne, ExprKind::Var(n), ExprKind::Null)
                | (BinOp::Eq | BinOp::Ne, ExprKind::Null, ExprKind::Var(n)) => {
                    let ids: Vec<usize> = self.lookup(n).into_iter().collect();
                    if *op == BinOp::Ne {
                        (ids, Vec::new())
                    } else {
                        (Vec::new(), ids)
                    }
                }
                (BinOp::And, ..) => {
                    let (mut a, b) = (self.null_facts(lhs).0, self.null_facts(rhs).0);
                    a.extend(b);
                    (a, Vec::new())
                }
                (BinOp::Or, ..) => {
                    let (mut a, b) = (self.null_facts(lhs).1, self.null_facts(rhs).1);
                    a.extend(b);
                    (Vec::new(), a)
                }
                _ => (Vec::new(), Vec::new()),
            },
            _ => (Vec::new(), Vec::new()),
        }
    }

    // Forgets what is known of the variables `blocks` assign: they run again, or maybe not.
    fn forget_assigned<'b>(&mut self, blocks: impl IntoIterator<Item = &'b Block>) {
        if self.narrow.is_empty() {
            return;
        }
        let mut names = HashSet::new();
        for b in blocks {
            assigned_names(b, &mut names);
        }
        let vars = &self.vars;
        self.narrow
            .retain(|&id| !names.contains(vars[id].name.as_str()));
    }

    /// Returns true when every path through the block ends in `return`.
    pub(super) fn block(&mut self, b: &Block) -> bool {
        self.scopes.push(Vec::new());
        let mut diverges = false;
        for s in &b.stmts {
            diverges |= self.stmt(s);
        }
        let scope = self.scopes.pop().unwrap();
        if !diverges {
            for id in scope {
                if self.owned_live(id) {
                    let (decl, name) = (self.vars[id].decl, self.vars[id].name.clone());
                    self.err(Code::NeverConsumed, decl, msg::never_consumed(&name))
                        .notes
                        .push(note(b.close, msg::note_scope_ends()));
                }
            }
        }
        diverges
    }

    fn stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Decl {
                is_final,
                ty,
                ty_span,
                name,
                init,
            } => {
                // `x instanceof V v`: `null` where the test fails is what a value cannot be.
                if matches!(init.kind, ExprKind::Null) && init.span == name.span {
                    let value = |t: &Ty| self.is_value(*t) || matches!(t, Ty::Enum(_));
                    if let Some(t) = ty.and_then(Ty::opt).filter(value) {
                        let text = msg::no_value_pattern(t.name());
                        self.err(Code::NullableUse, name.span, text).help =
                            Some(msg::help_no_value_pattern(t.name()));
                        self.declare(name, Ty::Error, false);
                        return false;
                    }
                }
                self.hint = *ty;
                let found = self.let_init(init);
                self.hint = None;
                let var_ty = match *ty {
                    // `var` infers classical types only; quantum and per-shot values need a type.
                    None => match found {
                        t if t.is_numeric() && !self.modern => self.promoted(t, t),
                        Ty::Int
                        | Ty::I32
                        | Ty::I16
                        | Ty::I8
                        | Ty::F32
                        | Ty::Double
                        | Ty::Boolean
                        | Ty::String
                        | Ty::Array(_)
                        | Ty::Struct(_)
                        | Ty::Enum(_)
                        | Ty::Param(_)
                        | Ty::Iface(_)
                        | Ty::Native(_)
                        | Ty::Error => found,
                        Ty::Opt(_) if found == Ty::null() => {
                            self.err(Code::NullableUse, init.span, msg::null_needs_type());
                            Ty::Error
                        }
                        Ty::Opt(_) => found,
                        other => {
                            self.err(Code::VarInfer, *ty_span, msg::var_infer(other.name()));
                            Ty::Error
                        }
                    },
                    Some(Ty::Void) => {
                        self.err(Code::TypeMismatch, *ty_span, msg::void_variable());
                        Ty::Error
                    }
                    // The initializer was already rejected; do not also report a leak.
                    Some(t) if t.is_quantum() && found == Ty::Error => Ty::Error,
                    Some(t) if !self.array_ty_ok(t, *ty_span) => Ty::Error,
                    Some(t) => {
                        self.expect_ty(init.span, t, found);
                        t
                    }
                };
                let call_reported = matches!(init.kind, ExprKind::Call { .. });
                if var_ty.is_quantum() && !self.bit_ifs.is_empty() && !call_reported {
                    let at = *self.bit_ifs.last().unwrap();
                    self.err(
                        Code::ForbiddenInBitIf,
                        name.span,
                        msg::forbidden_in_bit_if(var_ty.name()),
                    )
                    .notes
                    .push(note(at, msg::note_bit_if_here()));
                }
                let shadowed = self.scopes.last().unwrap().iter().copied().find(|&id| {
                    let v = &self.vars[id];
                    v.name == name.name && v.ty.is_quantum() && v.state == State::Live
                });
                if let Some(id) = shadowed {
                    let decl = self.vars[id].decl;
                    self.err(Code::ShadowLive, name.span, msg::shadow_live(&name.name))
                        .notes
                        .push(note(decl, msg::note_declared_here()));
                    // Already reported; do not report the leak again at scope end.
                    self.vars[id].state = State::Consumed(name.span);
                }
                // `var x = #it0[#i0];`, which starts the body of `for x in xs`.
                if let ExprKind::Index { base, .. } = &init.kind {
                    if matches!(&base.kind, ExprKind::Var(n) if n.starts_with("#it")) {
                        self.each.insert(self.vars.len());
                    }
                }
                // The parser's declaration of an `instanceof` variable.
                if matches!(init.kind, ExprKind::Null) && init.span == name.span {
                    if self
                        .lookup(&name.name)
                        .is_some_and(|v| !self.patterns.contains(&v))
                    {
                        self.err(Code::Duplicate, name.span, msg::bind_shadows(&name.name));
                    }
                    self.patterns.insert(self.vars.len());
                }
                self.declare(name, var_ty, !is_final);
                if var_ty.opt().is_some() && found.opt().is_none() {
                    self.narrow.insert(self.vars.len() - 1);
                }
                false
            }
            Stmt::Assign { name, value } => {
                self.hint = self.lookup(&name.name).map(|id| self.vars[id].ty);
                let found = self.expr(value);
                self.hint = None;
                let Some(id) = self.lookup(&name.name) else {
                    if constant(&name.name).is_some() {
                        self.err(
                            Code::ImmutableAssign,
                            name.span,
                            msg::constant_assign(&name.name),
                        )
                        .help = Some(msg::help_constant_assign());
                    } else {
                        self.err(Code::UnknownVar, name.span, msg::unknown_var(&name.name));
                    }
                    return false;
                };
                self.assigned.insert(id);
                if found.opt().is_some() {
                    self.narrow.remove(&id);
                } else if self.vars[id].ty.opt().is_some() {
                    self.narrow.insert(id);
                }
                let (ty, mutable, depth) = {
                    let v = &self.vars[id];
                    (v.ty, v.mutable, v.bit_if_depth)
                };
                if ty.is_quantum() {
                    self.err(
                        Code::QuantumAssign,
                        name.span,
                        msg::quantum_assign(&name.name),
                    );
                } else if !mutable {
                    let decl = self.vars[id].decl;
                    self.err(
                        Code::ImmutableAssign,
                        name.span,
                        msg::immutable_assign(&name.name),
                    )
                    .notes
                    .push(note(decl, msg::note_declared_here()));
                } else if depth < self.bit_ifs.len() {
                    let at = self.bit_ifs[depth];
                    self.err(
                        Code::OuterAssignInBitIf,
                        name.span,
                        msg::outer_assign_in_bit_if(&name.name),
                    )
                    .notes
                    .push(note(at, msg::note_bit_if_here()));
                } else if !(numbers::is_compound(name, value) && self.narrows(ty, found)) {
                    self.expect_ty(value.span, ty, found);
                }
                false
            }
            Stmt::If(i) => self.if_stmt(i),
            Stmt::For {
                var,
                start,
                end,
                body,
            } => {
                let mut var_ty = self.length_ty();
                for e in [start, end] {
                    let t = self.expr(e);
                    self.expect_ty(e.span, Ty::Int, t);
                    if t == Ty::Int {
                        var_ty = Ty::Int;
                    }
                }
                let before = self.states();
                self.enter_loop(before.clone());
                self.scopes.push(Vec::new());
                self.declare(var, var_ty, false);
                self.forget_assigned([body]);
                let known = self.narrow.clone();
                let diverges = self.block(body);
                self.narrow = known;
                self.scopes.pop();
                self.loops.pop();
                if !diverges {
                    self.consumed_in_loop(&before);
                }
                // The loop may run zero times.
                self.restore(&before);
                false
            }
            Stmt::Checked(b) => self.block(b),
            Stmt::While { cond, body, .. } => {
                // The condition runs on every iteration, so it belongs to the loop.
                let before = self.states();
                self.forget_assigned([body]);
                let t = self.expr(cond);
                if !matches!(t, Ty::Boolean | Ty::Error) {
                    self.err(
                        Code::BadCondition,
                        cond.span,
                        msg::while_condition(t.name()),
                    );
                }
                self.enter_loop(before.clone());
                let known = self.narrow.clone();
                let (yes, no) = self.null_facts(cond);
                self.narrow.extend(yes);
                let diverges = self.block(body);
                self.narrow = known;
                let breaks = self.loops.pop().is_some_and(|l| l.breaks);
                if !breaks {
                    self.narrow.extend(no);
                }
                if !diverges {
                    self.consumed_in_loop(&before);
                }
                self.restore(&before);
                // Like Java, `while true` without `break` never completes normally.
                matches!(cond.kind, ExprKind::Bool(true)) && !breaks
            }
            Stmt::SetIndex {
                base,
                index,
                op,
                value,
                span,
                ..
            } => {
                self.set_index(base, index, *op, value, *span);
                false
            }
            Stmt::SetField {
                base,
                name,
                op,
                value,
                span,
            } => {
                self.set_field(base, name, *op, value, *span);
                false
            }
            Stmt::Match {
                scrutinee,
                arms,
                span,
            } => self.match_stmt(scrutinee, arms, *span),
            Stmt::Break { span } => self.loop_exit("break", *span),
            Stmt::Continue { span } => self.loop_exit("continue", *span),
            Stmt::Return { value, span } => {
                if let Some(&at) = self.bit_ifs.last() {
                    self.err(
                        Code::ForbiddenInBitIf,
                        *span,
                        msg::forbidden_in_bit_if("return"),
                    )
                    .notes
                    .push(note(at, msg::note_bit_if_here()));
                    // Already rejected; skip the leak analysis so it does not cascade.
                    return false;
                }
                let want = self.ret;
                // Returning a qubit moves it to the caller, which becomes responsible for it.
                let found = match value {
                    Some(e) if want.is_quantum() => self.consume(e, *span, want),
                    Some(e) => self.expr_hint(e, want),
                    None => Ty::Void,
                };
                self.expect_ty(value.as_ref().map_or(*span, |e| e.span), want, found);
                if let Some(all) = &mut self.returned {
                    all.push(found);
                }
                let live: Vec<usize> = self
                    .scopes
                    .iter()
                    .flatten()
                    .copied()
                    .filter(|&id| self.owned_live(id))
                    .collect();
                for id in live {
                    let (decl, name) = (self.vars[id].decl, self.vars[id].name.clone());
                    self.err(Code::NeverConsumed, decl, msg::never_consumed(&name))
                        .notes
                        .push(note(*span, msg::note_returns_here()));
                    self.vars[id].state = State::Consumed(*span);
                }
                true
            }
            Stmt::Expr(e) => {
                // Naming an existing qubit (`q;`, `r[0];`) is a no-op; only a new allocation leaks.
                if self.expr(e).is_quantum() && self.place_key(e).is_none() {
                    self.err(Code::TempDropped, e.span, msg::temp_dropped());
                }
                false
            }
        }
    }

    fn enter_loop(&mut self, before: Vec<State>) {
        self.loops.push(Loop {
            before,
            bit_ifs: self.bit_ifs.len(),
            scopes: self.scopes.len(),
            breaks: false,
        });
    }

    // `break` or `continue` leaves the loop body like `return` leaves a function, so qubits
    // declared inside the loop must be consumed by then. Returns true: the rest is unreachable.
    fn loop_exit(&mut self, word: &str, span: Span) -> bool {
        let Some(l) = self.loops.last_mut() else {
            self.err(Code::LoopControl, span, msg::loop_control_outside(word));
            return false;
        };
        if self.bit_ifs.len() > l.bit_ifs {
            let at = *self.bit_ifs.last().unwrap();
            self.err(Code::ForbiddenInBitIf, span, msg::forbidden_in_bit_if(word))
                .notes
                .push(note(at, msg::note_bit_if_here()));
            return false;
        }
        if word == "break" {
            l.breaks = true;
        }
        let (before, depth) = (l.before.clone(), l.scopes);
        self.consumed_in_loop(&before);
        let live: Vec<usize> = self.scopes[depth..]
            .iter()
            .flatten()
            .copied()
            .filter(|&id| self.owned_live(id))
            .collect();
        for id in live {
            let (decl, name) = (self.vars[id].decl, self.vars[id].name.clone());
            self.err(Code::NeverConsumed, decl, msg::never_consumed(&name))
                .notes
                .push(note(span, msg::note_loop_exits_here(word)));
            self.vars[id].state = State::Consumed(span);
        }
        true
    }

    fn if_stmt(&mut self, i: &IfStmt) -> bool {
        let cond = self.expr(&i.cond);
        match cond {
            Ty::Bit => {
                self.bit_ifs.push(i.cond.span);
                self.block(&i.then);
                match &i.els {
                    Some(Else::Block(b)) => {
                        self.block(b);
                    }
                    Some(Else::If(inner)) => {
                        self.if_stmt(inner);
                    }
                    None => {}
                }
                self.bit_ifs.pop();
                false
            }
            _ => {
                if !matches!(cond, Ty::Boolean | Ty::Error) {
                    self.err(
                        Code::BadCondition,
                        i.cond.span,
                        msg::bad_condition(cond.name()),
                    );
                }
                let before = self.states();
                let known = self.narrow.clone();
                let (yes, no) = self.null_facts(&i.cond);
                self.narrow.extend(yes);
                let d1 = self.block(&i.then);
                let s1 = self.states();
                self.restore(&before);
                let after_then = std::mem::replace(&mut self.narrow, known);
                self.narrow.extend(no);
                let d2 = match &i.els {
                    Some(Else::Block(b)) => self.block(b),
                    Some(Else::If(inner)) => self.if_stmt(inner),
                    None => false,
                };
                let s2 = self.states();
                if d2 {
                    self.narrow = after_then;
                } else if !d1 {
                    self.narrow.retain(|id| after_then.contains(id));
                }
                match (d1, d2) {
                    (true, false) => self.restore(&s2),
                    (false, true) | (true, true) => self.restore(&s1),
                    (false, false) => {
                        for id in 0..before.len() {
                            let (a, b) = (s1[id], s2[id]);
                            if !self.vars[id].ty.is_quantum() || a == b {
                                continue;
                            }
                            let (at, merged) = match (a, b) {
                                (State::Consumed(x), State::Live) => (x, a),
                                (State::Live, State::Consumed(y)) => (y, b),
                                // Consumed in both branches at different places.
                                _ => {
                                    self.vars[id].state = a;
                                    continue;
                                }
                            };
                            self.vars[id].state = merged;
                            let name = self.vars[id].name.clone();
                            self.err(Code::BranchMismatch, at, msg::branch_mismatch(&name));
                        }
                    }
                }
                d1 && d2
            }
        }
    }

    // `Qubit p = q;` moves a qubit; `Qubit q = r[i];` would move a register element out.
    fn let_init(&mut self, init: &Expr) -> Ty {
        match &init.kind {
            ExprKind::Var(name) => {
                if let Some(id) = self.lookup(name) {
                    if self.vars[id].ty.is_quantum() {
                        self.use_var(id, init.span);
                        if self.borrowed_consumed(id, init.span) {
                            return Ty::Error;
                        }
                        self.vars[id].state = State::Consumed(init.span);
                        return self.vars[id].ty;
                    }
                }
                self.expr(init)
            }
            ExprKind::Index { base, .. } if self.is_qreg_var(base) => {
                self.expr(init);
                self.err(Code::PartialMove, init.span, msg::partial_move());
                Ty::Error
            }
            _ => self.expr(init),
        }
    }

    // `a[i] = v` and `a[i] op= v`: like assigning `a[i]` as a variable of the element type.
    fn set_index(
        &mut self,
        base: &Expr,
        index: &Expr,
        op: Option<BinOp>,
        value: &Expr,
        span: Span,
    ) {
        let b = self.expr(base);
        let i = self.expr(index);
        self.expect_ty(index.span, Ty::Int, i);
        self.hint = b.elem();
        let v = self.expr(value);
        self.hint = None;
        if let Some(&at) = self.bit_ifs.last() {
            self.err(
                Code::ForbiddenInBitIf,
                span,
                msg::forbidden_in_bit_if(ARRAY_STORE),
            )
            .notes
            .push(note(at, msg::note_bit_if_here()));
            return;
        }
        let elem = match b {
            Ty::Array(_) => b.elem().unwrap_or(Ty::Error),
            Ty::Error => return,
            other => {
                self.err(
                    Code::TypeMismatch,
                    base.span,
                    msg::element_not_assignable(other.name()),
                );
                return;
            }
        };
        self.replaces(elem, op, span);
        self.store(elem, op, v, value);
    }

    // `place = v` for a value struct: `copies` needs to know the place's type.
    fn replaces(&mut self, slot: Ty, op: Option<BinOp>, span: Span) {
        if op.is_none()
            && features::classes()
            && (matches!(slot, Ty::Param(_)) || self.is_value(slot))
        {
            let stores = &mut self.inferred.copies.stores;
            stores.insert((span.start, span.end), slot);
        }
    }

    // Arms run like the branches of an `if`/`else if` chain: qubit states merge the same way,
    // and the statement diverges only if it is exhaustive and every arm diverges.
    // A pattern that is the name of a constant which may equal a value of type `t`. Its value is
    // not known yet: `constants::inline` finds the arms it makes unreachable.
    fn constant_pattern(&mut self, p: &Pattern, t: Ty) -> bool {
        let at = (p.span.start, p.span.end);
        let (true, Some(name)) = (self.modern, p.as_name()) else {
            return false;
        };
        if self.lookup(&name.name).is_some() {
            return false;
        }
        let Some(q) = self.consts.get(&at).cloned() else {
            return false;
        };
        let of = self.fns.get(&q).map_or(Ty::Error, |f| f.ret);
        // As in Java, an `int` constant may stand for a `byte`, and a `long` one not for an `int`.
        let fits = match t {
            Ty::I32 | Ty::I16 | Ty::I8 => of.is_int() && of != Ty::Int,
            Ty::Int => of.is_int(),
            Ty::Error => true,
            _ => of == t,
        };
        if fits {
            self.inferred.consts.insert(at, q);
        }
        fits
    }

    fn match_stmt(&mut self, scrutinee: &Expr, arms: &[Arm], span: Span) -> bool {
        let t = self.expr(scrutinee);
        let kind_ok = matches!(
            t,
            Ty::Enum(_)
                | Ty::Int
                | Ty::I32
                | Ty::I16
                | Ty::I8
                | Ty::String
                | Ty::Boolean
                | Ty::Error
        );
        if !kind_ok {
            self.err(
                Code::BadPattern,
                scrutinee.span,
                msg::bad_scrutinee(t.name()),
            );
        }
        let variants = self.variants_of(t).unwrap_or_default();
        // A pattern may name the enum: `Option.Some(x)` for an `Option<int>`.
        let enum_name = t.generic_args().map_or(t, |(b, _)| b).name();
        let mut covered = vec![false; variants.len()];
        let mut ints = HashSet::new();
        let mut texts = HashSet::new();
        let mut bools = [false; 2];
        let mut wild = false;
        let before = self.states();
        // States after each arm that falls through.
        let mut ends: Vec<Vec<State>> = Vec::new();
        let mut first_end: Option<Vec<State>> = None;
        // Each arm starts from what was known not to be `null` before the `match`; after it, only
        // what every arm that falls through knows is known.
        let known = self.narrow.clone();
        let mut after: Option<HashSet<usize>> = None;
        for arm in arms {
            let mut binds: Vec<(&Ident, Ty)> = Vec::new();
            let several = matches!(arm.pat.kind, PatKind::Or(_));
            for p in arm.pat.choices() {
                let unreachable = wild;
                let mut fits = kind_ok && t != Ty::Error;
                let dup = match &p.kind {
                    PatKind::Wild => {
                        wild = true;
                        false
                    }
                    PatKind::Int(n) if t.is_int() || t == Ty::Error => !ints.insert(*n),
                    PatKind::Bool(b) if matches!(t, Ty::Boolean | Ty::Error) => {
                        std::mem::replace(&mut bools[usize::from(*b)], true)
                    }
                    PatKind::Str(pieces) if matches!(t, Ty::String | Ty::Error) => {
                        if pieces.contains(&FmtPiece::Hole) {
                            self.err(Code::StringNotAllowed, p.span, msg::string_not_allowed());
                            false
                        } else {
                            !texts.insert(format!("{pieces:?}"))
                        }
                    }
                    PatKind::Variant {
                        qual,
                        name,
                        binds: names,
                    } if matches!(t, Ty::Enum(_)) => {
                        let qual_ok = qual.as_ref().is_none_or(|q| q.name == enum_name);
                        match variants.iter().position(|(n, _)| *n == name.name) {
                            Some(tag) if qual_ok => {
                                let tys = &variants[tag].1;
                                if tys.len() != names.len() {
                                    self.err(
                                        Code::BadPattern,
                                        p.span,
                                        msg::pattern_arity(&name.name, tys.len(), names.len()),
                                    );
                                }
                                for (i, b) in names.iter().enumerate() {
                                    binds.push((b, tys.get(i).copied().unwrap_or(Ty::Error)));
                                }
                                std::mem::replace(&mut covered[tag], true)
                            }
                            Some(_) => {
                                self.err(Code::BadPattern, p.span, msg::pattern_mismatch(t.name()));
                                fits = false;
                                false
                            }
                            None => {
                                if qual_ok {
                                    self.err(
                                        Code::BadPattern,
                                        name.span,
                                        msg::unknown_variant(&name.name, t.name()),
                                    );
                                } else {
                                    self.err(
                                        Code::BadPattern,
                                        p.span,
                                        msg::pattern_mismatch(t.name()),
                                    );
                                }
                                fits = false;
                                false
                            }
                        }
                    }
                    PatKind::Variant { .. } if self.constant_pattern(p, t) => false,
                    PatKind::Variant { binds: names, .. } => {
                        if fits {
                            let named = p.as_name().filter(|_| self.modern).map(|n| n.name.clone());
                            let help = named.map(|n| match self.lookup(&n) {
                                Some(_) => msg::help_pattern_variable(&n),
                                None => msg::help_pattern_constant(&n),
                            });
                            let d =
                                self.err(Code::BadPattern, p.span, msg::pattern_mismatch(t.name()));
                            d.help = help.or(d.help.take());
                        }
                        for b in names {
                            binds.push((b, Ty::Error));
                        }
                        fits = false;
                        false
                    }
                    _ => {
                        if fits {
                            self.err(Code::BadPattern, p.span, msg::pattern_mismatch(t.name()));
                        }
                        fits = false;
                        false
                    }
                };
                if fits && (unreachable || dup) {
                    self.err(Code::BadPattern, p.span, msg::unreachable_arm());
                }
                if let (true, Some(b)) = (several, binds.iter().find(|(b, _)| b.name != "_")) {
                    self.err(
                        Code::BadPattern,
                        b.0.span,
                        msg::binding_in_choice(&b.0.name),
                    );
                    binds.clear();
                }
            }
            self.restore(&before);
            self.scopes.push(Vec::new());
            for (b, ty) in binds {
                if b.name == "_" {
                    continue;
                }
                if self
                    .scopes
                    .last()
                    .unwrap()
                    .iter()
                    .any(|&id| self.vars[id].name == b.name)
                {
                    self.err(Code::Duplicate, b.span, msg::duplicate_def(&b.name));
                }
                self.declare(b, ty, false);
            }
            let diverges = self.block(&arm.body);
            self.scopes.pop();
            let end = self.states();
            if first_end.is_none() {
                first_end = Some(end.clone());
            }
            let learned = std::mem::replace(&mut self.narrow, known.clone());
            if !diverges {
                ends.push(end);
                match &mut after {
                    Some(all) => all.retain(|id| learned.contains(id)),
                    None => after = Some(learned),
                }
            }
        }
        if let Some(after) = after {
            self.narrow = after;
        }
        let missing: Vec<String> = match t {
            _ if wild => Vec::new(),
            Ty::Enum(_) => variants
                .iter()
                .zip(&covered)
                .filter(|(_, c)| !**c)
                .map(|((n, _), _)| format!("`{n}`"))
                .collect(),
            Ty::Boolean => [false, true]
                .into_iter()
                .filter(|b| !bools[usize::from(*b)])
                .map(|b| format!("`{b}`"))
                .collect(),
            Ty::Int | Ty::I32 | Ty::I16 | Ty::I8 | Ty::String => vec!["`_`".to_string()],
            _ => Vec::new(),
        };
        let exhaustive = missing.is_empty();
        if !exhaustive {
            self.err(
                Code::NonExhaustive,
                span,
                msg::non_exhaustive(&missing.join(", ")),
            )
            .help = Some(msg::help_non_exhaustive());
            // Values no arm matches fall through unchanged.
            ends.push(before.clone());
        }
        match ends.split_first() {
            None => {
                self.restore(&first_end.unwrap_or(before));
                exhaustive
            }
            Some((first, rest)) => {
                self.restore(first);
                for id in 0..before.len() {
                    if !self.vars[id].ty.is_quantum() {
                        continue;
                    }
                    let a = first[id];
                    for s in rest {
                        let b = s[id];
                        if a == b {
                            continue;
                        }
                        let (at, merged) = match (a, b) {
                            (State::Consumed(x), State::Live) => (x, a),
                            (State::Live, State::Consumed(y)) => (y, b),
                            // Consumed in both arms at different places.
                            _ => continue,
                        };
                        self.vars[id].state = merged;
                        let name = self.vars[id].name.clone();
                        self.err(Code::BranchMismatch, at, msg::branch_mismatch(&name));
                        break;
                    }
                }
                false
            }
        }
    }

    // `p.f = v` and `p.f op= v`: like `a[i] = v` with the field's type.
    fn set_field(
        &mut self,
        base: &Expr,
        name: &Ident,
        op: Option<BinOp>,
        value: &Expr,
        span: Span,
    ) {
        let b = self.expr(base);
        let b = self.used(base.span, b);
        self.hint = self.field_named(b, &name.name);
        let v = self.expr(value);
        self.hint = None;
        if let Some(&at) = self.bit_ifs.last() {
            self.err(
                Code::ForbiddenInBitIf,
                span,
                msg::forbidden_in_bit_if(FIELD_STORE),
            )
            .notes
            .push(note(at, msg::note_bit_if_here()));
            return;
        }
        let ft = self.field_ty(b, name);
        if self.modern && self.is_copy(base) {
            self.err(Code::StoreToCopy, span, msg::store_to_copy(b.name()))
                .help = Some(msg::help_store_to_copy());
        }
        if self.modern {
            let slot = numbers::key(&numbers::slot_marker(name));
            self.inferred.numbers.exprs.insert(slot, ft);
        }
        self.replaces(ft, op, span);
        self.store(ft, op, v, value);
    }

    // Storing a value of type `v` (or `slot op v`) into a slot of type `slot`.
    fn store(&mut self, elem: Ty, op: Option<BinOp>, v: Ty, value: &Expr) {
        if elem == Ty::Error {
            return;
        }
        let found = match op {
            None => v,
            Some(_) if v == Ty::Error || elem == Ty::Error => Ty::Error,
            Some(BinOp::Add) if elem == Ty::String => Ty::String,
            Some(BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor)
                if self.modern && elem == Ty::Boolean =>
            {
                v
            }
            Some(op) if op.is_bitwise() => {
                self.expect_ty(value.span, Ty::Int, v);
                if !elem.is_int() {
                    self.err(
                        Code::TypeMismatch,
                        value.span,
                        msg::type_mismatch(Ty::Int.name(), elem.name()),
                    );
                }
                return;
            }
            Some(_) if elem.is_numeric() && v.is_numeric() => {
                let t = self.promoted(elem, v);
                if self.narrows(elem, t) {
                    return;
                }
                t
            }
            Some(_) => {
                self.err(
                    Code::TypeMismatch,
                    value.span,
                    msg::type_mismatch(elem.name(), v.name()),
                );
                return;
            }
        };
        self.expect_ty(value.span, elem, found);
    }
}
