// Calls: functions, methods of declared types and interfaces, and the methods of `String` and the
// library's types.

use super::*;
use qxide::StandardGate;

impl Checker {
    // `xs.add(1)`, `m.get("a")`, `rng.nextInt(6)`: methods of the built-in types.
    pub(super) fn native_method(&mut self, t: Ty, name: &Ident, args: &[Expr], span: Span) -> Ty {
        if native::method_sig(t, &name.name).is_none() {
            let alias = native::kind(t).and_then(|(base, _)| names::canonical(base, &name.name));
            if let Some(new) = alias {
                let id = self.deprecated(name, new, None);
                return self.native_method(t, &id, args, span);
            }
        }
        let sig = native::method_sig(t, &name.name);
        let Some((params, ret, mutates)) = sig.clone().filter(|(p, _, _)| p.len() == args.len())
        else {
            match sig {
                Some((params, _, _)) => {
                    self.err(
                        Code::Arity,
                        span,
                        msg::arity(&name.name, params.len(), args.len()),
                    );
                }
                None => {
                    self.err(
                        Code::UnknownMethod,
                        name.span,
                        msg::unknown_method(&name.name, t.name()),
                    );
                }
            }
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        let mut long = false;
        for (a, want) in args.iter().zip(params) {
            let found = self.expr_hint(a, want);
            self.expect_ty(a.span, want, found);
            long |= found == Ty::Int;
        }
        if mutates && !self.bit_ifs.is_empty() {
            self.err(
                Code::ForbiddenInBitIf,
                span,
                msg::forbidden_in_bit_if(&format!("x.{}(...)", name.name)),
            );
        }
        // `get`, `pop` and `remove` return the prelude's `Option`.
        if ret
            .generic_args()
            .is_some_and(|(b, _)| b.name() == "Option")
            && !ret.has_param()
        {
            let shaped = self.try_shape(ret).is_some_and(|(k, _, _)| k == "Option");
            if !shaped {
                self.err(
                    Code::BadTry,
                    name.span,
                    msg::native_needs_option(&name.name),
                );
                return Ty::Error;
            }
        }
        // Lengths, and random numbers below an `int`, are `int`.
        if self.modern && (name.name == "size" || name.name == "nextInt" && !long) {
            return Ty::I32;
        }
        ret
    }

    // `s.substring(0, 3)` and the other methods of `String` (src/lang/pure.rs).
    pub(super) fn string_method(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
        // In the 2026 edition `tryParseInt` gives an `int` or an error, and never a `long`.
        if self.modern && matches!(name.name.as_str(), "tryParseInt" | "try_parse_int") {
            if name.name == "try_parse_int" {
                self.deprecated(name, "tryParseInt", None);
            }
            let mut id = name.clone();
            id.name = pure::TRY_PARSE_I32.to_string();
            let at = (name.span.start, name.span.end);
            self.inferred.renames.insert(at, id.name.clone());
            return self.string_method(&id, args, span);
        }
        if pure::string_method(&name.name).is_none() {
            if let Some(new) = names::canonical("String", &name.name) {
                let id = self.deprecated(name, new, None);
                return self.string_method(&id, args, span);
            }
        }
        let known = self.modern || !pure::modern_method(&name.name);
        let sig = pure::string_method(&name.name).filter(|_| known);
        let Some((_, params, ret)) = sig.clone().filter(|(_, p, _)| p.len() == args.len()) else {
            match sig {
                Some((_, params, _)) => {
                    self.err(
                        Code::Arity,
                        span,
                        msg::arity(pure::shown_method(&name.name), params.len(), args.len()),
                    );
                }
                None => {
                    self.err(
                        Code::UnknownMethod,
                        name.span,
                        msg::unknown_method(&name.name, Ty::String.name()),
                    );
                }
            }
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        for (a, want) in args.iter().zip(params.iter()) {
            let found = self.expr(a);
            self.expect_ty(a.span, *want, found);
        }
        // `tryParseInt` returns the prelude `Result`; a program's own `Result` replaces it.
        if let Some(ok) = pure::try_parse_ok(&name.name) {
            let shaped = self
                .try_shape(ret)
                .is_some_and(|(_, t, e)| t == ok && e == Some(Ty::String));
            if !shaped {
                self.err(
                    Code::BadTry,
                    name.span,
                    msg::try_parse_needs_result(pure::shown_method(&name.name)),
                );
                return Ty::Error;
            }
        }
        if self.modern && matches!(name.name.as_str(), "length" | "indexOf" | "parseInt") {
            return Ty::I32;
        }
        ret
    }

    pub(super) fn arity(&mut self, name: &Ident, args: &[Expr], want: usize, span: Span) -> bool {
        if args.len() != want {
            self.err(Code::Arity, span, msg::arity(&name.name, want, args.len()));
            for a in args {
                self.expr(a);
            }
            return false;
        }
        true
    }

    // `v.m(args)` on a struct or enum: a call of its method function `Type.m` with `v` first.
    pub(super) fn user_method(
        &mut self,
        t: Ty,
        at: Span,
        name: &Ident,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        // `super.m()`: the parser's name cannot be written in a program.
        let above = name.name.strip_prefix("super.");
        let own = format!("{}.{}", base.name(), name.name);
        let fname = match above {
            Some(m) => {
                let parent = self.above.get(&base).and_then(|a| a.first().copied());
                parent.and_then(|p| self.method_fn(p, m))
            }
            None => self.method_fn(base, &name.name),
        }
        .unwrap_or(own);
        if !self.fns.contains_key(&fname) && self.prelude.contains(&base) {
            if let Some(new) = names::canonical(base.name(), &name.name) {
                let id = self.deprecated(name, new, None);
                return self.user_method(t, at, &id, args, span);
            }
        }
        if !self.fns.contains_key(&fname) {
            if let Some(ret) = self.default_method(t, at, name, args, span) {
                return ret;
            }
        }
        let Some(sig) = self.fns.get(&fname) else {
            self.err(
                Code::UnknownMethod,
                name.span,
                msg::unknown_method(&name.name, t.name()),
            );
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        let mut call = Callee {
            params: sig.params.clone(),
            ret: sig.ret,
            tparams: sig.tparams.clone(),
            bounds: sig.bounds.clone(),
            uncond: self.unconditional.get(&fname).cloned(),
        };
        let how = if above.is_none() && self.replaced(base, &name.name) {
            // The object's own class decides: any method of that name may run.
            let fns = self.method_fns.get(&name.name).into_iter().flatten();
            call.uncond = fns
                .filter_map(|f| self.unconditional.get(f).cloned())
                .next();
            MethodCall::Dynamic
        } else {
            MethodCall::Static(fname.clone())
        };
        self.inferred.methods.insert(key(span), how);
        self.call_sig(&fname, name, call, Some((t, at)), args, span)
    }

    // `v.m(args)` where the type of `v` takes `m` from an interface; `None` if it does not.
    fn default_method(
        &mut self,
        t: Ty,
        at: Span,
        name: &Ident,
        args: &[Expr],
        span: Span,
    ) -> Option<Ty> {
        let base = base_of(t);
        let above = name.name.strip_prefix("super.");
        let (of, m) = match above {
            Some(m) => (self.above.get(&base)?.first().copied()?, m),
            None => (base, name.name.as_str()),
        };
        let found = self.defaults.get(of, m)?.clone();
        let map = self.inst(t).map_or(HashMap::new(), |(_, map)| map);
        let iface = found.iface.subst(&|p| map.get(&p).copied());
        let how = if above.is_none() && self.replaced(base, m) {
            MethodCall::Dynamic
        } else {
            MethodCall::Static(found.func)
        };
        let mut id = name.clone();
        id.name = m.to_string();
        let ret = self.iface_method(t, iface, at, &id, args, span, how);
        let mut tys = vec![if above.is_some() { of } else { t }];
        tys.extend(iface.generic_args().map_or(Vec::new(), |(_, a)| a));
        self.inferred.calls.insert(key(span), tys);
        Some(ret)
    }

    // `v.m(args)` on an interface value or a value of a type parameter bounded by `iface`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn iface_method(
        &mut self,
        t: Ty,
        iface: Ty,
        at: Span,
        name: &Ident,
        args: &[Expr],
        span: Span,
        how: MethodCall,
    ) -> Ty {
        let found = self
            .iface_methods(iface)
            .and_then(|ms| ms.into_iter().find(|m| m.name == name.name));
        let Some(m) = found else {
            self.err(
                Code::UnknownMethod,
                name.span,
                msg::unknown_method(&name.name, t.name()),
            );
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        self.inferred.methods.insert(key(span), how);
        // The call may run any method of that name.
        let uncond = self
            .method_fns
            .get(&name.name)
            .and_then(|fs| fs.iter().find_map(|f| self.unconditional.get(f).cloned()));
        let mut params = vec![(t, false)];
        params.extend(m.params);
        let call = Callee {
            params,
            ret: m.ret,
            tparams: Vec::new(),
            bounds: Vec::new(),
            uncond,
        };
        let label = format!("{}.{}", iface.name(), name.name);
        self.call_sig(&label, name, call, Some((t, at)), args, span)
    }

    pub(super) fn call(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
        let n = name.name.as_str();
        if is_builtin(n) {
            return self.builtin(name, args, span);
        }
        // Old names of standard functions are declared as stubs too (`names::std_alias_stubs`).
        if n.starts_with("std.") {
            if let Some(new) = names::canonical_std(n) {
                let short = new.rsplit('.').next().unwrap_or_default().to_string();
                self.deprecated(name, &short, Some(new));
            }
        }
        let known = !self.constant_fns.contains(n);
        // A standard gate, unless the program has a function of that name. The linker may have
        // put the name of the calling module in front.
        let gate = n.rsplit('.').next().unwrap_or(n);
        if !self.fns.contains_key(n) && !BUILTINS.contains(&gate) {
            if let Some(g) = StandardGate::from_name(gate) {
                let hidden = format!("#{gate}");
                self.inferred.renames.insert(key(name.span), hidden);
                return self.gate(g, name, args, span);
            }
        }
        let Some(sig) = self.fns.get(n).filter(|_| known) else {
            let d = self.err(Code::UnknownFn, name.span, msg::unknown_fn(n));
            if let Some(help) = msg::help_missing_gate(n) {
                d.help = Some(help);
            }
            for a in args {
                self.expr(a);
            }
            return Ty::Error;
        };
        let call = Callee {
            params: sig.params.clone(),
            ret: sig.ret,
            tparams: sig.tparams.clone(),
            bounds: sig.bounds.clone(),
            uncond: self.unconditional.get(n).cloned(),
        };
        self.call_sig(n, name, call, None, args, span)
    }

    // A call of a function, method or interface method `n`; `recv` is the type and span of an
    // already checked receiver, passed as the first parameter.
    fn call_sig(
        &mut self,
        n: &str,
        name: &Ident,
        call: Callee,
        recv: Option<(Ty, Span)>,
        args: &[Expr],
        span: Span,
    ) -> Ty {
        let Callee {
            params,
            mut ret,
            tparams,
            bounds,
            uncond,
        } = call;
        // Generic calls: type parameters bound from the arguments, then their types checked.
        let mut map = HashMap::new();
        let mut deferred = Vec::new();
        let ret_hint = self.ret_hint.take();
        let mut later = Vec::new();
        if let Some(&cond) = self.bit_ifs.last() {
            if let Some((at, why)) = uncond {
                let d = self.err(Code::ConditionalCall, span, msg::conditional_call(n));
                d.notes.push(note(at, why.note()));
                d.notes.push(note(cond, msg::note_bit_if_here()));
                // Already rejected; a returned qubit should not also be reported as leaked.
                if ret.is_quantum() {
                    ret = Ty::Error;
                }
            }
        }
        let mark = self.held.len();
        let skip = usize::from(recv.is_some());
        if let (Some((t, at)), Some(&(want, _))) = (recv, params.first()) {
            if want.has_param() {
                unify(want, self.seen_as(t, want), &mut map);
                deferred.push((at, want, t));
            } else {
                self.expect_ty(at, want, t);
            }
        }
        let want_args = params.len().saturating_sub(skip);
        if self.arity(name, args, want_args, span) {
            // Quantum arguments already passed, as (argument index, place).
            let mut passed: Vec<(usize, (usize, Idx))> = Vec::new();
            for (j, (a, (want, consume))) in args
                .iter()
                .zip(params.iter().skip(skip).copied())
                .enumerate()
            {
                if !want.is_quantum() {
                    if want.has_param() && matches!(a.kind, ExprKind::Lambda { .. }) {
                        later.push((a, want));
                    } else if want.has_param() {
                        let t = self.expr(a);
                        unify(want, self.seen_as(t, want), &mut map);
                        deferred.push((a.span, want, t));
                    } else {
                        let t = self.expr_hint(a, want);
                        self.expect_ty(a.span, want, t);
                    }
                    continue;
                }
                if let Some(key) = self.place_key(a) {
                    if let Some(&(i, _)) = passed.iter().find(|(_, k)| overlaps(*k, key)) {
                        self.err(Code::DuplicateQubit, a.span, msg::duplicate_qubit(n))
                            .notes
                            .push(note(args[i].span, msg::note_first_use()));
                        // Already reported; treat a handed-over variable as moved so it does not
                        // also leak.
                        if consume && key.1 == Idx::Whole && self.vars[key.0].borrowed.is_none() {
                            self.vars[key.0].state = State::Consumed(span);
                            self.held.retain(|&(h, _)| h != key.0);
                        }
                        continue;
                    }
                    passed.push((j, key));
                }
                if consume {
                    let t = self.consume(a, span, want);
                    self.expect_ty(a.span, want, t);
                } else {
                    self.borrow(a, want);
                }
            }
        }
        // A lambda takes its types from the other arguments and the expected result.
        if !later.is_empty() {
            if let Some(t) = ret_hint {
                let mut more = HashMap::new();
                unify(ret, t, &mut more);
                for (p, t) in more {
                    map.entry(p).or_insert(t);
                }
            }
            // Whether `t` waits for a type parameter of the callee. The types that take their
            // place may mention the caller's own parameters, even one of the same name.
            let open = |t: Ty, map: &HashMap<Ty, Ty>| {
                let mut unknown = tparams.iter().filter(|p| !map.contains_key(*p));
                unknown.any(|p| mentions(t, *p))
            };
            for (a, want) in later {
                let methods = self.open_methods(want).unwrap_or_default();
                if let ([m], true) = (&methods[..], open(want, &map)) {
                    let mut errors = Vec::new();
                    // `var ds = map(xs, x -> x * 2)`: what its body comes to.
                    if open(m.ret, &map) && !m.params.iter().any(|(t, _)| open(*t, &map)) {
                        let known = |t: Ty| t.subst(&|p| map.get(&p).copied());
                        let params = m.params.iter().map(|(t, _)| known(*t)).collect();
                        let (made, wrong) = self.lambda_result(a, known(want), params);
                        errors = wrong;
                        if let Some(t) = made {
                            unify(m.ret, self.seen_as(t, m.ret), &mut map);
                        }
                    }
                    // `x -> new Body(1)` says it even where the type of `x` is not known.
                    if open(m.ret, &map) {
                        if let Some(made) = made_by(a).filter(|t| !self.gparams.contains_key(t)) {
                            unify(m.ret, made, &mut map);
                        }
                    }
                    if open(m.ret, &map) && !errors.is_empty() {
                        self.errors.extend(errors);
                        continue;
                    }
                }
                if open(want, &map) {
                    self.err(Code::BadLambda, a.span, msg::lambda_unknown());
                    continue;
                }
                let want = want.subst(&|p| map.get(&p).copied());
                let t = self.expr_hint(a, want);
                self.expect_ty(a.span, want, t);
            }
        }
        self.release(mark);
        if tparams.is_empty() {
            return ret;
        }
        let targs: Option<Vec<Ty>> = tparams.iter().map(|p| map.get(p).copied()).collect();
        let ok = targs
            .as_ref()
            .is_some_and(|ts| ts.iter().all(|&a| self.type_arg_ok(a, span)));
        for (at, want, t) in deferred {
            self.expect_ty(at, want.subst(&|p| map.get(&p).copied()), t);
        }
        match targs {
            Some(ts) if ok => {
                for ((p, b), a) in tparams.iter().zip(&bounds).zip(&ts) {
                    let Some(b) = b else { continue };
                    let want = b.subst(&|q| map.get(&q).copied());
                    if !self.implements(*a, want) {
                        self.err(
                            Code::Interface,
                            span,
                            msg::bound_not_satisfied(a.name(), want.name(), p.name()),
                        );
                    }
                }
                self.inferred.calls.insert(key(span), ts);
                ret.subst(&|p| map.get(&p).copied())
            }
            _ if ret.has_param() => Ty::Error,
            _ => ret,
        }
    }
}
