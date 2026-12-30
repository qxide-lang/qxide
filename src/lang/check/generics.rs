// Generic code and interfaces: type parameters and arguments, inference, the declarations of
// interfaces, and the ones a type implements once its arguments are known.

use super::*;

// A method an interface requires: name, parameter types with `consume`, return type.
#[derive(Clone)]
pub(super) struct IfaceMethod {
    pub(super) name: String,
    pub(super) params: Vec<(Ty, bool)>,
    pub(super) ret: Ty,
    // It has a body in this interface or one above it.
    pub(super) default: bool,
}

impl IfaceMethod {
    // `double area(int)`, for diagnostics.
    fn text(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|&(t, c)| {
                if c {
                    format!("consume {}", t.name())
                } else {
                    t.name().to_string()
                }
            })
            .collect();
        format!("{} {}({})", self.ret.name(), self.name, params.join(", "))
    }
}

// A classical type, possibly inside arrays (what a type argument must be).
fn shape_ok(mut t: Ty) -> bool {
    while let Some(e) = t.elem() {
        t = e;
    }
    t.is_element()
}

// Does type parameter `p` occur in `t`?
pub(super) fn mentions(t: Ty, p: Ty) -> bool {
    if t == p {
        return true;
    }
    if let Some(e) = t.elem().or_else(|| t.opt()) {
        return mentions(e, p);
    }
    t.generic_args()
        .is_some_and(|(_, args)| args.iter().any(|&a| mentions(a, p)))
}

// Binds the type parameters in `pat` (a callee's or a generic type's field type) by matching it
// against the type `act` of a value. The first binding wins, except that numbers
// widen (`pick(1, 2.5)` picks `double`).
pub(super) fn unify(pat: Ty, act: Ty, map: &mut HashMap<Ty, Ty>) {
    match pat {
        Ty::Param(_) if act != Ty::Error => {
            let slot = map.entry(pat).or_insert(act);
            if act.widens_from(*slot) {
                *slot = act;
            }
        }
        Ty::Array(_) => {
            if let (Some(p), Some(a)) = (pat.elem(), act.elem()) {
                unify(p, a, map);
            }
        }
        // A `T?` parameter takes a `T` as well as a `T?`.
        Ty::Opt(_) => {
            if let Some(p) = pat.opt() {
                unify(p, act.opt().unwrap_or(act), map);
            }
        }
        _ => {
            if let (Some((pb, pa)), Some((ab, aa))) = (pat.generic_args(), act.generic_args()) {
                if pb == ab {
                    for (p, a) in pa.into_iter().zip(aa) {
                        unify(p, a, map);
                    }
                }
            }
        }
    }
}

impl Checker {
    // Interface names share the namespace of struct and enum names; each interface's methods
    // are distinct and of valid types. Then the interfaces each struct and enum claims to
    // implement (`Q0232` for a type that is not an interface).
    pub(super) fn iface_decls<'p>(&mut self, p: &'p Program, mut names: HashSet<&'p str>) {
        for d in &p.ifaces {
            if !names.insert(d.name.name.as_str()) {
                self.err(
                    Code::Duplicate,
                    d.name.span,
                    msg::duplicate_def(&d.name.name),
                );
                continue;
            }
            let mut methods: Vec<IfaceMethod> = Vec::new();
            self.extends(d);
            for m in &d.methods {
                if m.from.is_some() {
                    methods.push(self.iface_sig(d, m));
                    continue;
                }
                if methods.iter().any(|x| x.name == m.name.name) {
                    self.err(
                        Code::Duplicate,
                        m.name.span,
                        msg::duplicate_def(&m.name.name),
                    );
                    continue;
                }
                let mut seen = HashSet::new();
                for q in &m.params {
                    if !seen.insert(q.name.name.as_str()) {
                        self.err(
                            Code::Duplicate,
                            q.name.span,
                            msg::duplicate_def(&q.name.name),
                        );
                    }
                    if q.ty == Ty::Void {
                        self.err(Code::TypeMismatch, q.ty_span, msg::void_variable());
                    } else {
                        self.array_ty_ok(q.ty, q.ty_span);
                    }
                    if let Some(at) = q.consume {
                        if !q.ty.is_quantum() && !features::value_semantics() {
                            self.err(
                                Code::ConsumeNonQuantum,
                                at,
                                msg::consume_non_quantum(q.ty.name()),
                            );
                        }
                    }
                }
                self.array_ty_ok(m.ret, m.ret_span);
                methods.push(self.iface_sig(d, m));
            }
            self.ifaces.insert(Ty::iface_named(&d.name.name), methods);
        }
        self.same_methods(p);
        let owners = p
            .structs
            .iter()
            .map(|s| (Ty::struct_named(&s.name.name), &s.implements))
            .chain(
                p.enums
                    .iter()
                    .map(|e| (Ty::enum_named(&e.name.name), &e.implements)),
            );
        for (ty, list) in owners {
            let mut out: Vec<Ty> = Vec::new();
            for &(i, at) in list {
                if !matches!(i, Ty::Iface(_)) {
                    self.err(Code::Interface, at, msg::not_an_interface(i.name()));
                    continue;
                }
                if !self.generic_ok(i, at) {
                    continue;
                }
                if out.contains(&i) {
                    self.err(Code::Duplicate, at, msg::duplicate_def(i.name()));
                    continue;
                }
                out.push(i);
            }
            self.impls.entry(ty).or_insert(out);
        }
    }

    fn iface_sig(&self, d: &IfaceDecl, m: &MethodSig) -> IfaceMethod {
        let quantum = |q: &Param| q.consume.is_some() && q.ty.is_quantum();
        IfaceMethod {
            name: m.name.name.clone(),
            params: m.params.iter().map(|q| (q.ty, quantum(q))).collect(),
            ret: m.ret,
            default: self
                .defaults
                .get(Ty::iface_named(&d.name.name), &m.name.name)
                .is_some(),
        }
    }

    // `interface A extends B, C<int>`: interfaces, each once, without cycles.
    fn extends(&mut self, d: &IfaceDecl) {
        let t = Ty::iface_named(&d.name.name);
        self.iface_above.insert(t, d.above.clone());
        let mut seen = Vec::new();
        for &(up, at) in &d.extends {
            if !matches!(up, Ty::Iface(_)) {
                self.err(Code::Interface, at, msg::not_an_interface(up.name()));
            } else if self.generic_ok(up, at) {
                if seen.contains(&up) {
                    self.err(Code::Duplicate, at, msg::duplicate_def(up.name()));
                }
                seen.push(up);
            }
        }
        if let (true, Some((_, at))) = (d.above.iter().any(|u| base_of(*u) == t), d.extends.first())
        {
            self.err(Code::Interface, *at, msg::parent_cycle(&d.name.name));
        }
    }

    // A method that an interface has from several places, itself or the ones above, has one
    // signature; and of two bodies it must choose by its own.
    fn same_methods(&mut self, p: &Program) {
        for d in &p.ifaces {
            let own = Ty::iface_named(&d.name.name);
            let Some(&(_, at)) = d.extends.first() else {
                continue;
            };
            let mut seen: HashSet<String> = HashSet::new();
            for &up in &d.above {
                for m in self.iface_methods(up).unwrap_or_default() {
                    let mine = self.ifaces.get(&own).into_iter().flatten();
                    let mut mine = mine.filter(|x| x.name == m.name);
                    let wrong = mine.any(|x| x.params != m.params || x.ret != m.ret);
                    if wrong && seen.insert(m.name.clone()) {
                        let decl = d.methods.iter().find(|x| x.name.name == m.name);
                        let decl = decl.filter(|x| x.from.is_none());
                        let at = decl.map_or(at, |x| x.name.span);
                        let text = msg::iface_method_mismatch(&m.name, up.name(), &m.text());
                        self.err(Code::Interface, at, text);
                    }
                }
            }
        }
        for (t, m, a, b) in std::mem::take(&mut self.defaults.unclear) {
            let named = |n: &Ident, of: fn(&str) -> Ty| of(&n.name) == t;
            let structs = p
                .structs
                .iter()
                .map(|s| (&s.name, named(&s.name, Ty::struct_named)));
            let enums = p
                .enums
                .iter()
                .map(|e| (&e.name, named(&e.name, Ty::enum_named)));
            let ifaces = p
                .ifaces
                .iter()
                .map(|i| (&i.name, named(&i.name, Ty::iface_named)));
            let mut all = structs.chain(enums).chain(ifaces);
            let at = all
                .find(|(_, is)| *is)
                .map_or(Span::default(), |(n, _)| n.span);
            // Its interface has the same trouble and the error.
            let above = |i: Ty| self.unclear.contains(&(i, m.clone()));
            let mut list = p
                .structs
                .iter()
                .filter(|s| Ty::struct_named(&s.name.name) == t)
                .flat_map(|s| &s.implements);
            let known = list.any(|(i, _)| above(base_of(*i)));
            self.unclear.insert((t, m.clone()));
            if !known {
                let text = msg::unclear_default(t.name(), &m, a.name(), b.name());
                self.err(Code::Interface, at, text).help = Some(msg::help_unclear_default(&m));
            }
        }
    }

    // Every interface above the interface `t`.
    fn above_iface(&self, t: Ty) -> Vec<Ty> {
        let args = t.generic_args().map_or(Vec::new(), |(_, a)| a);
        let params = self.gparams.get(&base_of(t)).cloned().unwrap_or_default();
        let map: HashMap<Ty, Ty> = params.into_iter().zip(args).collect();
        let above = self.iface_above.get(&base_of(t)).into_iter().flatten();
        above.map(|u| u.subst(&|p| map.get(&p).copied())).collect()
    }

    // The methods an interface (or interface instance) requires, its type arguments substituted.
    pub(super) fn iface_methods(&self, t: Ty) -> Option<Vec<IfaceMethod>> {
        if let Some(ms) = self.ifaces.get(&t) {
            return Some(ms.clone());
        }
        let (base, map) = self.inst(t)?;
        let sub = |t: Ty| t.subst(&|p| map.get(&p).copied());
        Some(
            self.ifaces
                .get(&base)?
                .iter()
                .map(|m| IfaceMethod {
                    name: m.name.clone(),
                    params: m.params.iter().map(|&(t, c)| (sub(t), c)).collect(),
                    ret: sub(m.ret),
                    default: m.default,
                })
                .collect(),
        )
    }

    // Those of them without a body: a lambda stands for an interface that has one.
    pub(super) fn open_methods(&self, t: Ty) -> Option<Vec<IfaceMethod>> {
        let mut all = self.iface_methods(t)?;
        all.retain(|m| !m.default);
        Some(all)
    }

    // Whether a value of type `t` may be used where the interface `want` is expected: `t` is
    // that interface, a struct or enum that implements it, or a type parameter bounded by it.
    pub(super) fn implements(&self, t: Ty, want: Ty) -> bool {
        if t == want {
            return true;
        }
        match t {
            Ty::Param(_) => {
                let bound = self.bounds.get(&t).copied();
                bound.is_some_and(|b| b == want || self.above_iface(b).contains(&want))
            }
            Ty::Iface(_) => self.above_iface(t).contains(&want),
            Ty::Struct(_) | Ty::Enum(_) => {
                if self.above.get(&t).is_some_and(|a| a.contains(&want)) {
                    return true;
                }
                if let Some(list) = self.impls.get(&t) {
                    return list.contains(&want);
                }
                let Some((base, map)) = self.inst(t) else {
                    return false;
                };
                self.impls.get(&base).is_some_and(|list| {
                    list.iter()
                        .any(|i| i.subst(&|p| map.get(&p).copied()) == want)
                })
            }
            _ => false,
        }
    }

    // What `t` is where a type like `want` is expected: for `Fn<int, C>`, the `Fn<..>` that the
    // struct, class or enum `t` implements. `t` itself if there is none.
    pub(super) fn seen_as(&self, t: Ty, want: Ty) -> Ty {
        let act = t.opt().unwrap_or(t);
        let base = |t: Ty| t.generic_args().map(|(b, _)| b);
        let want = base(want.opt().unwrap_or(want));
        if want.is_none() || base(act) == want {
            return t;
        }
        let up = match act {
            Ty::Struct(_) | Ty::Enum(_) => None,
            Ty::Param(_) => self.bounds.get(&act).copied(),
            _ => Some(act),
        };
        if let Some(i) = up {
            let mut all = std::iter::once(i).chain(self.above_iface(i));
            return all.find(|i| base(*i) == want).unwrap_or(t);
        }
        let above = self.above.get(&act).into_iter().flatten().copied();
        let own = self.impls.get(&act).into_iter().flatten().copied();
        if let Some(i) = above.chain(own).find(|i| base(*i) == want) {
            return i;
        }
        let Some((of, map)) = self.inst(act) else {
            return t;
        };
        let mut list = self.impls.get(&of).into_iter().flatten();
        list.find(|i| base(**i) == want)
            .map_or(t, |i| i.subst(&|p| map.get(&p).copied()))
    }

    // Every struct and enum has each method of the interfaces it implements, with the same
    // parameter types, `consume` markers and return type (`Q0232`).
    pub(super) fn conformance(&mut self, p: &Program) {
        let owners = p
            .structs
            .iter()
            .map(|s| (Ty::struct_named(&s.name.name), &s.name.name, &s.implements))
            .chain(
                p.enums
                    .iter()
                    .map(|e| (Ty::enum_named(&e.name.name), &e.name.name, &e.implements)),
            );
        for (ty, name, list) in owners {
            let valid = self.impls.get(&ty).cloned().unwrap_or_default();
            let mut missing = HashSet::new();
            for &(i, at) in list {
                if !valid.contains(&i) {
                    continue;
                }
                for m in self.iface_methods(i).unwrap_or_default() {
                    // A monomorphized instance `Box<int>` has the method `Box.get<int>`.
                    let fname = match ty.generic_args() {
                        Some((base, args)) => {
                            let args: Vec<&str> = args.iter().map(|a| a.name()).collect();
                            format!("{}.{}<{}>", base.name(), m.name, args.join(", "))
                        }
                        None => format!("{name}.{}", m.name),
                    };
                    let fname = if self.fns.contains_key(&fname) {
                        fname
                    } else {
                        self.method_fn(ty, &m.name).unwrap_or(fname)
                    };
                    let Some(sig) = self.fns.get(&fname) else {
                        // Interfaces that both declare it have the same signature or an error.
                        if self.defaults.get(ty, &m.name).is_some()
                            || self.unclear.contains(&(base_of(ty), m.name.clone()))
                            || !missing.insert(m.name.clone())
                        {
                            continue;
                        }
                        self.err(
                            Code::Interface,
                            at,
                            msg::missing_iface_method(name, i.name(), &m.name),
                        );
                        continue;
                    };
                    // A generic method cannot be called through an interface.
                    let own = self.gparams.get(&ty).map_or(0, Vec::len);
                    if sig.params.get(1..) != Some(&m.params[..])
                        || sig.ret != m.ret
                        || sig.tparams.len() > own
                    {
                        let decl = p
                            .fns
                            .iter()
                            .find(|f| f.name.name == fname)
                            .map_or(at, |f| f.name.span);
                        self.err(
                            Code::Interface,
                            decl,
                            msg::iface_method_mismatch(&m.name, i.name(), &m.text()),
                        );
                    }
                }
            }
        }
    }

    // The type that holds every value of the types `all`, one of which it is, or its `T?`.
    pub(super) fn common_type(&self, all: &[Ty]) -> Option<Ty> {
        let mut nullable = false;
        let mut found: Option<Ty> = None;
        for &t in all.iter().filter(|t| !matches!(t, Ty::Error | Ty::Void)) {
            if t == Ty::null() {
                nullable = true;
                continue;
            }
            nullable |= t.opt().is_some();
            let t = t.opt().unwrap_or(t);
            found = match found {
                Some(f) if !t.widens_from(f) && !self.implements(f, t) => Some(f),
                _ => Some(t),
            };
        }
        found.map(|t| if nullable { Ty::opt_of(t) } else { t })
    }

    // Type arguments of a generic type (the right number, of classical types), and no generic
    // type without them; reported once at the type (`Q0230`).
    pub(super) fn generic_ok(&mut self, t: Ty, span: Span) -> bool {
        let mut t = t;
        while let Some(e) = t.elem().or_else(|| t.opt()) {
            let object = match e {
                Ty::Struct(_) => self.is_class(e),
                Ty::Native(_) => native::kind(e).is_some_and(|(b, _)| b != "Json"),
                _ => matches!(e, Ty::Iface(_) | Ty::Array(_) | Ty::String | Ty::Error),
            };
            if t.opt().is_some() && !object {
                self.err(Code::NullableUse, span, msg::bad_nullable(e.name()));
                return false;
            }
            t = e;
        }
        if let Some((base, args)) = native::kind(t) {
            let want = native::arity(base);
            if args.is_empty() && want > 0 {
                self.err(Code::TypeArgs, span, msg::needs_type_args(base))
                    .help = Some(msg::help_needs_type_args(base));
                return false;
            }
            if args.len() != want {
                self.err(
                    Code::TypeArgs,
                    span,
                    msg::type_args_count(base, want, args.len()),
                );
                return false;
            }
            if base == "Map" && !self.key_ok(args[0]) {
                let text = msg::map_key(args[0].name(), self.key_structs.is_some());
                self.err(Code::TypeArgs, span, text);
                return false;
            }
            return args.into_iter().all(|a| self.type_arg_ok(a, span));
        }
        // A monomorphized program declares its instances as ordinary types.
        if self.declared.contains(&t) && !self.gparams.contains_key(&t) {
            return true;
        }
        match t.generic_args() {
            Some((base, args)) => {
                let want = self.gparams.get(&base).map_or(0, Vec::len);
                if want != args.len() {
                    self.err(
                        Code::TypeArgs,
                        span,
                        msg::type_args_count(base.name(), want, args.len()),
                    );
                    return false;
                }
                args.into_iter().all(|a| self.type_arg_ok(a, span))
            }
            None if self.gparams.contains_key(&t) => {
                self.err(Code::TypeArgs, span, msg::needs_type_args(t.name()))
                    .help = Some(msg::help_needs_type_args(t.name()));
                false
            }
            None => true,
        }
    }

    pub(super) fn type_arg_ok(&mut self, a: Ty, span: Span) -> bool {
        let inner = a.innermost();
        if !inner.is_element() || a == Ty::null() {
            self.err(Code::TypeArgs, span, msg::bad_type_arg(a.name()));
            return false;
        }
        self.generic_ok(a, span)
    }

    // The type parameters of a generic declaration: distinct, and not named like a type.
    pub(super) fn type_params(&mut self, params: &[Ident], types: &HashSet<&str>) -> Vec<Ty> {
        let mut seen = HashSet::new();
        for p in params {
            if !seen.insert(p.name.as_str()) || types.contains(p.name.as_str()) {
                self.err(Code::Duplicate, p.span, msg::duplicate_def(&p.name));
            }
        }
        params.iter().map(|p| Ty::param_named(&p.name)).collect()
    }

    // An instance's generic type and the substitution of its type arguments.
    pub(super) fn inst(&self, t: Ty) -> Option<(Ty, HashMap<Ty, Ty>)> {
        let (base, args) = t.generic_args()?;
        let params = self.gparams.get(&base)?;
        Some((base, params.iter().copied().zip(args).collect()))
    }

    // `new Pair(1, "a")` or `Option.Some(5)` of a generic type `base`: the type arguments come
    // from the expected type, then from the values in order (`fields` mention the parameters).
    // A value whose field type is already known gets it as its own expected type, so
    // `Tree.Node(Tree.Leaf, 1, Tree.Leaf)` works inside out.
    pub(super) fn infer(
        &mut self,
        base: Ty,
        fields: &[Ty],
        args: &[Expr],
        span: Span,
        hint: Option<Ty>,
        variant: Option<&str>,
    ) -> Ty {
        let params = self.gparams.get(&base).cloned().unwrap_or_default();
        let mut map = HashMap::new();
        if let Some((hb, ha)) = hint.and_then(Ty::generic_args) {
            if hb == base {
                // The declared type is reported where it is written.
                if !ha.iter().all(|&a| shape_ok(a)) {
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Error;
                }
                map.extend(params.iter().copied().zip(ha));
            }
        }
        let mut found = Vec::with_capacity(args.len());
        for (f, a) in fields.iter().zip(args) {
            let known = f.subst(&|p| map.get(&p).copied());
            let t = if known.has_param() {
                self.expr(a)
            } else {
                self.expr_hint(a, known)
            };
            unify(*f, t, &mut map);
            found.push(t);
        }
        let targs: Option<Vec<Ty>> = params.iter().map(|p| map.get(p).copied()).collect();
        let Some(targs) = targs else {
            if !found.contains(&Ty::Error) {
                // What the values gave, and an example for the rest.
                let named: Vec<&str> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        map.get(p)
                            .map_or(msg::example_arg(base.name(), i), |t| t.name())
                    })
                    .collect();
                let ty = format!("{}<{}>", base.name(), named.join(", "));
                let call = if args.is_empty() { "()" } else { "(...)" };
                let example = match variant {
                    Some(v) if args.is_empty() => format!("{ty}.{v}"),
                    Some(v) => format!("{ty}.{v}{call}"),
                    None => format!("new {ty}{call}"),
                };
                self.err(Code::TypeArgs, span, msg::cannot_infer(base.name()))
                    .help = Some(msg::help_cannot_infer(&example));
            }
            return Ty::Error;
        };
        if !targs.iter().all(|&a| self.type_arg_ok(a, span)) {
            return Ty::Error;
        }
        for ((f, t), a) in fields.iter().zip(found).zip(args) {
            self.expect_ty(a.span, f.subst(&|p| map.get(&p).copied()), t);
        }
        let inst = Ty::instance(base, &targs);
        self.inferred.types.insert(key(span), inst);
        inst
    }
}
