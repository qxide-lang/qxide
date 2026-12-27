// Expressions: the type of each, operators, lambdas, literals, `new`, fields and `?`.

use super::*;

// The type a lambda `x -> new T(...)` returns.
pub(super) fn made_by(e: &Expr) -> Option<Ty> {
    let ExprKind::Lambda { body, .. } = &e.kind else {
        return None;
    };
    match body.stmts.last()? {
        Stmt::Return { value: Some(v), .. } => match &v.kind {
            // `new List()` leaves its own arguments open.
            ExprKind::NewStruct { ty, .. }
                if !matches!(ty, Ty::Native(_)) || ty.generic_args().is_some() =>
            {
                Some(*ty)
            }
            _ => None,
        },
        _ => None,
    }
}

impl Checker {
    // Records that `e`, of type `ty`, reads something stored, if `t` may be a value struct.
    pub(super) fn copied(&mut self, e: &Expr, t: Ty, ty: Ty) {
        if features::classes() && (matches!(t, Ty::Param(_)) || self.is_value(t)) {
            self.inferred.copies.exprs.insert(numbers::key(e), ty);
        }
    }

    // Whether storing to a field of `e` changes only a copy: `f().x = 1`, `xs.get(0).pos.x = 1`,
    // `for x in xs { x.y = 1; }`.
    pub(super) fn is_copy(&self, e: &Expr) -> bool {
        let mut e = e;
        loop {
            // The checker recorded the types of the parts.
            let t = self.inferred.numbers.exprs.get(&numbers::key(e));
            if t.is_none_or(|t| !self.is_value(*t)) {
                return false;
            }
            match &e.kind {
                ExprKind::Field { recv, .. } => e = recv,
                ExprKind::Index { .. } => return false,
                // The copy a loop took of an element.
                ExprKind::Var(n) => {
                    return self.lookup(n).is_some_and(|id| self.each.contains(&id));
                }
                _ => return true,
            }
        }
    }

    // The type of a value that is used: a `T?` must be tested first (`Q0236`).
    pub(super) fn used(&mut self, at: Span, t: Ty) -> Ty {
        if t.opt().is_none() {
            return t;
        }
        self.err(Code::NullableUse, at, msg::maybe_null(t.name()))
            .help = Some(msg::help_maybe_null());
        Ty::Error
    }

    // The type of lengths and positions: `int` in either edition.
    pub(super) fn length_ty(&self) -> Ty {
        if self.modern {
            Ty::I32
        } else {
            Ty::Int
        }
    }

    // The type arithmetic on `l` and `r` is done in. The first edition knows only 64-bit numbers.
    pub(super) fn promoted(&self, l: Ty, r: Ty) -> Ty {
        match numbers::promote(l, r) {
            t if self.modern => t,
            Ty::F32 | Ty::Double => Ty::Double,
            _ => Ty::Int,
        }
    }

    // A lambda where a value of type `hint` is expected.
    fn lambda(
        &mut self,
        at: Span,
        params: &[Ident],
        body: &Block,
        value: bool,
        hint: Option<Ty>,
    ) -> Ty {
        let asked = std::mem::take(&mut self.asked);
        let iface = hint.filter(|t| matches!(t, Ty::Iface(_)));
        let methods = iface.and_then(|t| self.open_methods(t));
        let (Some(iface), Some([m])) = (iface, methods.as_deref()) else {
            if hint != Some(Ty::Error) {
                self.err(Code::BadLambda, at, msg::lambda_target(hint.map(Ty::name)));
            }
            return Ty::Error;
        };
        if m.params.len() != params.len() {
            let text = msg::arity(&m.name, m.params.len(), params.len());
            self.err(Code::BadLambda, at, text);
            return Ty::Error;
        }
        // The body would have to consume it on every path, which is a function's rule.
        if m.params.iter().any(|(_, consume)| *consume) {
            self.err(Code::BadLambda, at, msg::lambda_consume(&m.name));
            return Ty::Error;
        }
        let key = (at.start, at.end);
        let l = self.inferred.lambdas.entry(key).or_default();
        l.iface = Some(iface);
        l.method = m.name.clone();
        l.params = m.params.iter().map(|(t, _)| *t).collect();
        l.ret = Some(m.ret);
        // The body is another function: it sees the classical variables around it, and none of
        // the qubits and measurement results, whose names are hidden meanwhile.
        let quantum = |t: Ty| {
            let e = t.elem().unwrap_or(t);
            e.is_quantum() || matches!(e, Ty::Bit | Ty::BitReg)
        };
        let mut hidden = Vec::new();
        for (id, v) in self.vars.iter_mut().enumerate() {
            if quantum(v.ty) {
                hidden.push((id, std::mem::replace(&mut v.name, "\0".to_string())));
            }
        }
        let first = self.vars.len();
        self.in_lambdas.push((first, key));
        // Anything may be returned where the question is what.
        let result = if asked { Ty::Error } else { m.ret };
        let ret = std::mem::replace(&mut self.ret, result);
        let returned = std::mem::replace(&mut self.returned, asked.then(Vec::new));
        let loops = std::mem::take(&mut self.loops);
        let bit_ifs = std::mem::take(&mut self.bit_ifs);
        let held = std::mem::take(&mut self.held);
        // What the body learns about `null` is not so where the lambda is made.
        let known = self.narrow.clone();
        let errors = self.errors.len();
        self.scopes.push(Vec::new());
        for (p, (t, _)) in params.iter().zip(&m.params) {
            self.declare(p, *t, true);
            if t.is_quantum() {
                self.vars.last_mut().unwrap().borrowed = Some(p.span);
            }
        }
        let done = match body.stmts.as_slice() {
            [Stmt::Return { value: Some(e), .. }] if value && result == Ty::Void => {
                self.expr(e);
                true
            }
            _ => self.block(body),
        };
        self.scopes.pop();
        self.narrow = known;
        self.held = held;
        self.bit_ifs = bit_ifs;
        self.loops = loops;
        self.ret = ret;
        // `lambda_result` takes the types, then puts those of the enclosing lambda back.
        if !asked {
            self.returned = returned;
        }
        self.in_lambdas.pop();
        for (id, name) in hidden {
            let unknown = msg::unknown_var(&name);
            for d in &mut self.errors[errors..] {
                if d.code == Code::UnknownVar && d.message == unknown {
                    d.code = Code::BadLambda;
                    d.message = msg::lambda_quantum(&name);
                }
            }
            self.vars[id].name = name;
        }
        if !done && !matches!(result, Ty::Void | Ty::Error) {
            let text = msg::missing_return(&m.name, m.ret.name());
            self.err(Code::MissingReturn, body.close, text);
        }
        iface
    }

    // The type that the lambda `e` returns when its parameters have the types `params`: its body is
    // checked once for that, and again when the type is known. `None` if it returns nothing or
    // the types do not agree; the errors are those of the body.
    pub(super) fn lambda_result(&mut self, e: &Expr, iface: Ty, params: Vec<Ty>) -> LambdaResult {
        let at = (key(e.span), params);
        if let Some(known) = self.results.get(&at) {
            return known.clone();
        }
        let errors = self.errors.len();
        let captured = self.captured.len();
        let not_iterable = self.for_each_bad.clone();
        let outer = self.returned.take();
        let trying = std::mem::replace(&mut self.trying, true);
        self.asked = true;
        self.expr_hint(e, iface);
        self.asked = false;
        self.trying = trying;
        let all = std::mem::replace(&mut self.returned, outer);
        self.for_each_bad = not_iterable;
        self.captured.truncate(captured);
        let errors = self.errors.split_off(errors);
        let found = self.common_type(&all.unwrap_or_default());
        let result = (found, errors);
        self.results.insert(at, result.clone());
        result
    }

    // Operand of arithmetic or an ordering comparison; reports and returns false otherwise.
    pub(super) fn numeric(&mut self, at: Span, t: Ty) -> bool {
        if t.is_numeric() || t == Ty::Error {
            return true;
        }
        self.expect_ty(at, Ty::Int, t);
        false
    }

    // `==` or `<` on two values of one type that has no such comparison: one error that names the
    // operator and says what to write instead.
    fn no_comparison(&mut self, at: Span, op: BinOp, l: Ty, r: Ty) -> bool {
        use BinOp::*;
        let sign = match op {
            Eq => "==",
            Ne => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            _ => return false,
        };
        if l != r || l.is_numeric() || l == Ty::Error {
            return false;
        }
        let help = if matches!(op, Eq | Ne) {
            let plain = self.modern && self.plain_enum(l);
            if matches!(l, Ty::Boolean | Ty::String) || self.references(l, r) || plain {
                return false;
            }
            if self.variants_of(l).is_some() {
                msg::help_compare_enum()
            } else if l.elem().is_some() {
                msg::help_compare_array()
            } else if matches!(l, Ty::Struct(_)) {
                msg::help_compare_struct()
            } else {
                return false;
            }
        } else if l == Ty::String {
            msg::help_order_string()
        } else {
            return false;
        };
        self.err(Code::TypeMismatch, at, msg::no_comparison(sign, l.name()))
            .help = Some(help);
        true
    }

    // `expr` with an expected type (only the outermost expression sees it).
    pub(super) fn expr_hint(&mut self, e: &Expr, hint: Ty) -> Ty {
        self.hint = Some(hint);
        let t = self.expr(e);
        self.hint = None;
        t
    }

    // `x.copy()` with `--experimental value-semantics`: a copy of a classical value that shares
    // nothing with `x` (docs/design/memory-model.md). A struct or enum's own `copy` method comes
    // first; `None` leaves the call to the ordinary method rules.
    fn copy_method(&mut self, t: Ty, name: &Ident, args: &[Expr]) -> Option<Ty> {
        if name.name != "copy" || !args.is_empty() || !features::value_semantics() {
            return None;
        }
        if matches!(t, Ty::Struct(_) | Ty::Enum(_)) {
            let base = t.generic_args().map_or(t, |(b, _)| b);
            if self.fns.contains_key(&format!("{}.copy", base.name())) {
                return None;
            }
        }
        if t == Ty::Error {
            return Some(t);
        }
        match self.uncopyable(t, &mut Vec::new()) {
            None => Some(t),
            Some(inner) => {
                self.err(
                    Code::ValueCopy,
                    name.span,
                    msg::vs_cannot_copy(t.name(), inner.name()),
                );
                Some(Ty::Error)
            }
        }
    }

    // A value of a type parameter can only be moved; any other operation is `Q0230`.
    pub(super) fn param_op(&mut self, at: Span, tys: &[Ty]) -> bool {
        let Some(p) = tys.iter().find(|t| matches!(t, Ty::Param(_))) else {
            return false;
        };
        self.err(Code::TypeArgs, at, msg::type_param_op(p.name()));
        true
    }

    pub(super) fn expr(&mut self, e: &Expr) -> Ty {
        let t = self.expr_kind(e);
        if let Some(v) = &mut self.inferred.values {
            v.exprs.insert((v.current, e.span.start, e.span.end), t);
        }
        let stored = matches!(
            e.kind,
            ExprKind::Var(_)
                | ExprKind::Field { .. }
                | ExprKind::Index { .. }
                | ExprKind::Try { .. }
                | ExprKind::Cast { .. }
        );
        if stored {
            self.copied(e, t, t);
        }
        if self.modern {
            self.inferred.numbers.exprs.insert(numbers::key(e), t);
        }
        t
    }

    fn expr_kind(&mut self, e: &Expr) -> Ty {
        // Where `T?` is expected, a new value is a `T`.
        let hint = self.hint.take().map(|t| t.opt().unwrap_or(t));
        match &e.kind {
            // `copies::mark` runs later.
            ExprKind::Copy { expr, .. } => self.expr(expr),
            ExprKind::Null => Ty::null(),
            ExprKind::Is { expr, ty, bind } => {
                let t = self.expr(expr);
                if self.generic_ok(*ty, e.span) {
                    self.may_be(e.span, t, *ty);
                }
                if let Some(id) = bind.as_ref().and_then(|p| self.lookup(&p.name)) {
                    self.narrow.remove(&id);
                }
                Ty::Boolean
            }
            ExprKind::NonNull { expr } => {
                let t = self.expr(expr);
                if t == Ty::null() {
                    self.err(Code::NullableUse, e.span, msg::null_needs_type());
                    return Ty::Error;
                }
                t.opt().unwrap_or(t)
            }
            // `f(inout x)` (`--experimental value-semantics`): `values::check` checks the place.
            ExprKind::Lambda {
                params,
                body,
                value,
            } => self.lambda(e.span, params, body, *value, hint),
            ExprKind::Inout { expr } => {
                self.hint = hint;
                self.expr(expr)
            }
            ExprKind::Int(n) if self.modern => {
                self.ints.insert((e.span.start, e.span.end), *n);
                Ty::I32
            }
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Double(_) => Ty::Double,
            ExprKind::Bool(_) => Ty::Boolean,
            // A `String` value; `{}` holes only make sense in `println`'s format string.
            ExprKind::Str(pieces) => {
                if pieces.contains(&FmtPiece::Hole) {
                    self.err(Code::StringNotAllowed, e.span, msg::string_not_allowed());
                    return Ty::Error;
                }
                Ty::String
            }
            ExprKind::Var(name) => match self.lookup(name) {
                Some(id) => {
                    self.capture(id, name, e.span);
                    if self.vars[id].ty.is_quantum() {
                        self.use_var(id, e.span);
                    }
                    let t = self.vars[id].ty;
                    match t.opt() {
                        Some(inner) if self.narrow.contains(&id) => {
                            self.inferred.nonnull.insert((e.span.start, e.span.end));
                            inner
                        }
                        _ => t,
                    }
                }
                None if self.consts.contains_key(&(e.span.start, e.span.end)) => {
                    let at = (e.span.start, e.span.end);
                    let q = self.consts[&at].clone();
                    let t = self.fns.get(&q).map_or(Ty::Error, |f| f.ret);
                    self.inferred.consts.insert(at, q);
                    t
                }
                None if constant(name).is_some() => Ty::Double,
                None => {
                    self.err(Code::UnknownVar, e.span, msg::unknown_var(name));
                    Ty::Error
                }
            },
            ExprKind::Call { name, args } => {
                self.ret_hint = hint;
                self.call(name, args, e.span)
            }
            ExprKind::Index { base, index } => {
                let b = self.expr(base);
                let b = self.used(base.span, b);
                self.forbid_temp(base, b);
                let i = self.expr(index);
                self.expect_ty(index.span, Ty::Int, i);
                match b {
                    Ty::QReg => Ty::Qubit,
                    Ty::BitReg => Ty::Bit,
                    Ty::Array(_) => b.elem().unwrap_or(Ty::Error),
                    Ty::Native(_) if native::kind(b).is_some_and(|(k, _)| k == "List") => {
                        native::kind(b).map_or(Ty::Error, |(_, a)| a[0])
                    }
                    Ty::Error => Ty::Error,
                    // Reported once, at the collection of a `for x in xs` loop.
                    _ if self.for_each_bad.contains(&base.span.start) => Ty::Error,
                    other => {
                        self.err(
                            Code::NotIndexable,
                            base.span,
                            msg::not_indexable(other.name()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::NewArray { ty, dims } => {
                for d in dims {
                    let t = self.expr(d);
                    self.expect_ty(d.span, Ty::Int, t);
                }
                if !self.array_ty_ok(*ty, e.span) {
                    return Ty::Error;
                }
                let mut elem = *ty;
                for _ in 0..dims.len() {
                    elem = elem.elem().unwrap_or(Ty::Error);
                }
                if self.is_class(elem) {
                    let text = msg::no_default_class(elem.name());
                    self.err(Code::BadArrayElement, e.span, text).help =
                        Some(msg::help_no_default_class(elem.name()));
                    return Ty::Error;
                }
                if !self.has_default(elem, 0) {
                    self.err(Code::BadArrayElement, e.span, msg::no_default(elem.name()))
                        .help = Some(msg::help_no_default());
                    return Ty::Error;
                }
                *ty
            }
            ExprKind::ArrayLit { ty, elems } => self.array_lit(*ty, elems, e.span),
            ExprKind::NewStruct { ty, args } => self.new_struct(*ty, args, e.span, hint),
            ExprKind::Variant { ty, name, args } => self.variant(*ty, name, args, e.span, hint),
            ExprKind::Field { recv, name } => {
                let t = self.expr(recv);
                let t = self.used(recv.span, t);
                self.field_ty(t, name)
            }
            ExprKind::Try { expr, op } => self.try_expr(expr, *op),
            ExprKind::Method { recv, name, args } => {
                let t = self.expr(recv);
                let t = self.used(recv.span, t);
                if let Some(copied) = self.copy_method(t, name, args) {
                    return copied;
                }
                match t {
                    Ty::Native(_) => {
                        let r = self.native_method(t, name, args, e.span);
                        // New arrays of the stored elements, or a stored element.
                        let fresh = matches!(name.name.as_str(), "toArray" | "keys" | "values");
                        self.copied(e, r.elem().filter(|_| fresh).unwrap_or(r), r);
                        return r;
                    }
                    Ty::Struct(_) | Ty::Enum(_) => {
                        return self.user_method(t, recv.span, name, args, e.span)
                    }
                    Ty::Iface(_) => {
                        let how = MethodCall::Dynamic;
                        return self.iface_method(t, t, recv.span, name, args, e.span, how);
                    }
                    Ty::Param(_) => {
                        if let Some(&b) = self.bounds.get(&t) {
                            let how = MethodCall::Bound(t);
                            return self.iface_method(t, b, recv.span, name, args, e.span, how);
                        }
                    }
                    _ => {}
                }
                if self.param_op(recv.span, &[t]) {
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Error;
                }
                if t == Ty::String {
                    return self.string_method(name, args, e.span);
                }
                // What is wrong with the receiver is reported already.
                if t == Ty::Error {
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Error;
                }
                if !args.is_empty() {
                    self.err(Code::Arity, e.span, msg::arity(&name.name, 0, args.len()));
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Error;
                }
                let mut m = name.name.clone();
                if t == Ty::BitReg {
                    if let Some(new) = names::canonical("BitReg", &m) {
                        m = self.deprecated(name, new, None).name;
                    }
                }
                match (t, m.as_str()) {
                    (Ty::BitReg, "asInt") => Ty::ShotInt,
                    (Ty::BitReg, "toBinary") => Ty::ShotBinary,
                    (Ty::Error, _) => Ty::Error,
                    _ => {
                        self.err(
                            Code::UnknownMethod,
                            name.span,
                            msg::unknown_method(&name.name, t.name()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Cast { ty, expr } => {
                let t = self.expr(expr);
                if self.param_op(expr.span, &[t]) {
                    return Ty::Error;
                }
                if matches!(ty, Ty::Struct(_) | Ty::Iface(_)) {
                    if !self.generic_ok(*ty, e.span) || !self.may_be(e.span, t, *ty) {
                        return Ty::Error;
                    }
                    return if t.opt().is_some() {
                        Ty::opt_of(*ty)
                    } else {
                        *ty
                    };
                }
                match (t, ty) {
                    _ if ty.is_numeric() && (t.is_numeric() || t == Ty::Error) => *ty,
                    (Ty::Error, _) => Ty::Error,
                    _ if t.is_shot_time() => {
                        self.err(
                            Code::BitAtBuildTime,
                            expr.span,
                            msg::bit_at_build_time(t.name()),
                        );
                        Ty::Error
                    }
                    _ => {
                        self.err(
                            Code::InvalidCast,
                            e.span,
                            msg::invalid_cast(t.name(), ty.name()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Unary { op, expr } => {
                let t = self.expr(expr);
                if self.param_op(expr.span, &[t]) {
                    return Ty::Error;
                }
                match op {
                    UnOp::Neg => {
                        // `--x` written together: double negation, likely meant as a decrement.
                        // Parentheses widen an expression's span to the `(`: in `-(-x)` the inner
                        // `-` is not next to its operand; `(--x)` is widened at both ends.
                        let joined = match &expr.kind {
                            ExprKind::Unary {
                                op: UnOp::Neg,
                                expr: inner,
                            } => {
                                inner.span.start == expr.span.start + 1
                                    && (expr.span.start == e.span.start + 1
                                        || (expr.span.start == e.span.start + 2
                                            && e.span.end == expr.span.end + 1))
                            }
                            _ => false,
                        };
                        let at = Span::new(expr.span.start - 1, expr.span.start + 1);
                        if joined && !self.inferred.warnings.iter().any(|w| w.span == at) {
                            let target = match &expr.kind {
                                ExprKind::Unary { expr: inner, .. } => match &inner.kind {
                                    ExprKind::Var(n) => n.clone(),
                                    _ => "x".to_string(),
                                },
                                _ => "x".to_string(),
                            };
                            self.inferred.warnings.push(
                                Diagnostic::new(Code::DoubleNegation, at, msg::double_negation())
                                    .with_help(msg::help_double_negation(&target)),
                            );
                        }
                        self.numeric(expr.span, t);
                        if let Some(&n) = self
                            .ints
                            .get(&(expr.span.start, expr.span.end))
                            .filter(|_| self.modern)
                        {
                            self.ints.insert((e.span.start, e.span.end), -n);
                        }
                        self.promoted(t, t)
                    }
                    UnOp::Not => {
                        self.expect_ty(expr.span, Ty::Boolean, t);
                        Ty::Boolean
                    }
                    UnOp::BitNot => {
                        self.expect_ty(expr.span, Ty::Int, t);
                        if t.is_int() {
                            self.promoted(t, t)
                        } else {
                            self.length_ty()
                        }
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let l = self.expr(lhs);
                let r = if matches!(op, BinOp::And | BinOp::Or) {
                    // The right side runs only if the left one did not decide.
                    let known = self.narrow.clone();
                    let (yes, no) = self.null_facts(lhs);
                    self.narrow.extend(if *op == BinOp::And { yes } else { no });
                    let r = self.short_circuit_rhs(*op, rhs);
                    self.narrow = known;
                    r
                } else {
                    self.expr(rhs)
                };
                if self.param_op(e.span, &[l, r]) {
                    return Ty::Error;
                }
                use BinOp::*;
                // `+` with a `String` on either side concatenates any build-time value.
                if *op == Add && (l == Ty::String || r == Ty::String) {
                    for (side, t) in [(lhs, l), (rhs, r)] {
                        if !t.is_numeric() && !matches!(t, Ty::Boolean | Ty::String | Ty::Error) {
                            self.expect_ty(side.span, Ty::String, t);
                        }
                    }
                    return Ty::String;
                }
                if self.no_comparison(e.span, *op, l, r) {
                    return Ty::Boolean;
                }
                match op {
                    Add | Sub | Mul | Div | Rem | Lt | Le | Gt | Ge => {
                        self.numeric(lhs.span, l);
                        self.numeric(rhs.span, r);
                        if matches!(op, Lt | Le | Gt | Ge) {
                            Ty::Boolean
                        } else {
                            self.promoted(l, r)
                        }
                    }
                    And | Or => {
                        self.expect_ty(lhs.span, Ty::Boolean, l);
                        self.expect_ty(rhs.span, Ty::Boolean, r);
                        Ty::Boolean
                    }
                    // Only `numbers::lower` makes these, after the check.
                    In(..) | Same | NotSame => Ty::Error,
                    // Both sides run, unlike with `&&` and `||`.
                    BitAnd | BitOr | BitXor
                        if self.modern && l == Ty::Boolean && r == Ty::Boolean =>
                    {
                        Ty::Boolean
                    }
                    BitAnd | BitOr | BitXor | Shl | Shr | UShr => {
                        self.expect_ty(lhs.span, Ty::Int, l);
                        self.expect_ty(rhs.span, Ty::Int, r);
                        // One report per mistake: a wrong operand does not also mistype the result.
                        if l.is_int() && r.is_int() {
                            let shift = matches!(op, Shl | Shr | UShr);
                            self.promoted(l, if shift { l } else { r })
                        } else {
                            Ty::Error
                        }
                    }
                    Eq | Ne => {
                        if l == Ty::Boolean && r == Ty::Boolean {
                            self.bits_beside_equality(e, lhs, rhs);
                        }
                        if self.references(l, r) {
                            // The same object, or `null`.
                        } else if self.modern && l == r && self.plain_enum(l) {
                            // The same variant.
                        } else if matches!(l, Ty::Boolean | Ty::String) {
                            self.expect_ty(rhs.span, l, r);
                        } else if r == Ty::String {
                            self.expect_ty(lhs.span, Ty::String, l);
                        } else if l == Ty::Boolean {
                            self.expect_ty(rhs.span, Ty::Boolean, r);
                        } else {
                            self.numeric(lhs.span, l);
                            self.numeric(rhs.span, r);
                        }
                        Ty::Boolean
                    }
                }
            }
        }
    }

    // `new Point(1.0, 2.0)`: the field values in declaration order.
    fn new_struct(&mut self, ty: Ty, args: &[Expr], span: Span, hint: Option<Ty>) -> Ty {
        if let Some((base, targs)) = native::kind(ty) {
            return self.new_native(ty, base, targs.is_empty(), args, span, hint);
        }
        let generic = self.gparams.contains_key(&ty);
        let fields = if generic {
            self.structs.get(&ty).map(|(order, _)| order.clone())
        } else if ty.generic_args().is_some() && !self.generic_ok(ty, span) {
            None
        } else {
            self.field_types(ty)
        };
        let Some(fields) = fields.clone().filter(|f| f.len() == args.len()) else {
            if let Some(n) = fields.map(|f| f.len()) {
                self.err(Code::Arity, span, msg::arity(ty.name(), n, args.len()));
            }
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        if generic {
            return self.infer(ty, &fields, args, span, hint, None);
        }
        for (a, want) in args.iter().zip(fields) {
            let found = self.expr_hint(a, want);
            self.expect_ty(a.span, want, found);
        }
        ty
    }

    // `{1, 2}` of a declaration or `new int[]{1, 2}`; the parser passed the array type down.
    fn array_lit(&mut self, ty: Option<Ty>, elems: &[Expr], span: Span) -> Ty {
        let t = match ty {
            Some(t) if self.array_ty_ok(t, span) => Some(t),
            Some(_) => None,
            None => {
                self.err(Code::TypeMismatch, span, msg::array_lit_needs_type());
                None
            }
        };
        let elem = t.and_then(Ty::elem);
        for e in elems {
            if let Some(want) = elem {
                let found = self.expr_hint(e, want);
                self.expect_ty(e.span, want, found);
            } else {
                self.expr(e);
            }
        }
        t.unwrap_or(Ty::Error)
    }

    // `Shape.Circle(r)`: the payload values in declaration order.
    fn variant(&mut self, ty: Ty, name: &Ident, args: &[Expr], span: Span, hint: Option<Ty>) -> Ty {
        let generic = self.gparams.contains_key(&ty);
        let variants = if !generic && ty.generic_args().is_some() && !self.generic_ok(ty, span) {
            None
        } else {
            self.variants_of(ty)
        };
        let found = variants
            .as_ref()
            .and_then(|vs| vs.iter().find(|(n, _)| *n == name.name))
            .map(|(_, tys)| tys.clone());
        let Some(tys) = found else {
            if variants.is_some() {
                self.err(
                    Code::BadPattern,
                    name.span,
                    msg::unknown_variant(&name.name, ty.name()),
                );
            }
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        if tys.len() != args.len() {
            self.err(
                Code::Arity,
                span,
                msg::variant_args(&name.name, tys.len(), args.len()),
            );
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        }
        if generic {
            return self.infer(ty, &tys, args, span, hint, Some(&name.name));
        }
        for (a, want) in args.iter().zip(tys) {
            let found = self.expr_hint(a, want);
            self.expect_ty(a.span, want, found);
        }
        ty
    }

    // `e?`: the payload of an `Ok` or `Some`, or an early return of the `Err` or `None`. The
    // function must return a `Result` with the same error type (or an `Option`). Like `return`,
    // it is rejected inside an `if` on a measured bit and may not leave an owned qubit live.
    fn try_expr(&mut self, inner: &Expr, op: Span) -> Ty {
        let t = self.expr(inner);
        if t == Ty::Error {
            return Ty::Error;
        }
        let Some((kind, ok, err)) = self.try_shape(t) else {
            self.err(Code::BadTry, op, msg::try_operand(t.name()));
            return Ty::Error;
        };
        if let Some(&at) = self.bit_ifs.last() {
            self.err(Code::ForbiddenInBitIf, op, msg::forbidden_in_bit_if("?"))
                .notes
                .push(note(at, msg::note_bit_if_here()));
            return ok;
        }
        let ret = self.ret;
        let fits = match self.try_shape(ret) {
            Some((k, _, e)) => k == kind && e == err,
            None => false,
        };
        if ret != Ty::Error && !fits {
            self.err(Code::BadTry, op, msg::try_return(t.name(), ret.name()));
            return ok;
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
                .push(note(op, msg::note_try_returns_here()));
        }
        ok
    }

    // The prelude shapes `?` works on: `Result<T, E>` gives ("Result", T, Some(E)) and
    // `Option<T>` gives ("Option", T, None).
    pub(super) fn try_shape(&self, t: Ty) -> Option<(&'static str, Ty, Option<Ty>)> {
        let (base, _) = t.generic_args()?;
        let vs = self.variants_of(t)?;
        let shape: Vec<(&str, usize)> = vs.iter().map(|(n, f)| (n.as_str(), f.len())).collect();
        match (base.name(), shape.as_slice()) {
            ("Result", [("Ok", 1), ("Err", 1)]) => Some(("Result", vs[0].1[0], Some(vs[1].1[0]))),
            ("Option", [("None", 0), ("Some", 1)]) => Some(("Option", vs[1].1[0], None)),
            _ => None,
        }
    }

    // `new List<int>()`, `new Map<String, int>()` (the type arguments may come from the declared
    // type: `List<int> xs = new List();`) or `new Random(seed)`.
    fn new_native(
        &mut self,
        ty: Ty,
        base: &'static str,
        bare: bool,
        args: &[Expr],
        span: Span,
        hint: Option<Ty>,
    ) -> Ty {
        let params = native::new_params(base);
        let mut ty = ty;
        // A declared type is checked where it is written.
        let mut from_hint = false;
        if bare && native::arity(base) > 0 {
            let same = |h: &Ty| native::kind(*h).is_some_and(|(b, a)| b == base && !a.is_empty());
            match hint.filter(same) {
                Some(h) => {
                    self.inferred.types.insert(key(span), h);
                    ty = h;
                    from_hint = true;
                }
                None => {
                    let named: Vec<&str> = (0..native::arity(base))
                        .map(|i| msg::example_arg(base, i))
                        .collect();
                    let example = format!("new {base}<{}>()", named.join(", "));
                    self.err(Code::TypeArgs, span, msg::cannot_infer(base)).help =
                        Some(msg::help_cannot_infer(&example));
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Error;
                }
            }
        }
        if !from_hint && !self.generic_ok(ty, span) {
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        }
        if params.len() != args.len() {
            self.err(
                Code::Arity,
                span,
                msg::arity(base, params.len(), args.len()),
            );
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        }
        for (a, want) in args.iter().zip(params) {
            let found = self.expr_hint(a, want);
            self.expect_ty(a.span, want, found);
        }
        ty
    }

    fn short_circuit_rhs(&mut self, op: BinOp, rhs: &Expr) -> Ty {
        let before = self.states();
        let t = self.expr(rhs);
        for (id, was) in before.into_iter().enumerate() {
            if let (State::Live, State::Consumed(at)) = (was, self.vars[id].state) {
                if self.vars[id].ty.is_quantum() {
                    let name = self.vars[id].name.clone();
                    let op = if op == BinOp::And { "&&" } else { "||" };
                    self.err(
                        Code::ShortCircuitConsume,
                        at,
                        msg::short_circuit_consume(&name, op),
                    );
                }
            }
        }
        t
    }
}
