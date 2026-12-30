// Declared types: structs, enums, classes and the signatures of functions, what each type is and
// can do, and which type fits where another is expected. Interfaces are in generics.rs.

use super::*;

impl Checker {
    // Struct names are unique, fields are unique and of build-time classical types, and no
    // struct contains itself (directly or through arrays): there is no `null` to end a chain.
    pub(super) fn struct_decls(&mut self, p: &Program) {
        // Structs as `Map` keys belong to the 2026 edition; a field may name a later struct.
        if features::modern() || p.fns.iter().any(|f| f.modern) {
            let fields = p.structs.iter().map(|s| {
                let params = s.params.iter().map(|p| Ty::param_named(&p.name));
                let tys = s.fields.iter().map(|f| f.ty);
                let t = Ty::struct_named(&s.name.name);
                (t, (params.collect(), tys.collect()))
            });
            // An enum without payloads compares by its variant, like a struct without fields.
            let plain = p
                .enums
                .iter()
                .filter(|e| e.variants.iter().all(|v| v.fields.is_empty()));
            let plain = plain.map(|e| {
                let params = e.params.iter().map(|p| Ty::param_named(&p.name));
                (Ty::enum_named(&e.name.name), (params.collect(), Vec::new()))
            });
            self.key_structs = Some(fields.chain(plain).collect());
        }
        let types: HashSet<&str> = p
            .structs
            .iter()
            .map(|s| s.name.name.as_str())
            .chain(p.enums.iter().map(|e| e.name.name.as_str()))
            .chain(p.ifaces.iter().map(|i| i.name.name.as_str()))
            .collect();
        let decls = p
            .structs
            .iter()
            .map(|s| (Ty::struct_named(&s.name.name), &s.params))
            .chain(
                p.enums
                    .iter()
                    .map(|e| (Ty::enum_named(&e.name.name), &e.params)),
            )
            .chain(
                p.ifaces
                    .iter()
                    .map(|i| (Ty::iface_named(&i.name.name), &i.params)),
            );
        for (ty, params) in decls {
            self.declared.insert(ty);
            if !params.is_empty() {
                let tys = self.type_params(params, &types);
                self.gparams.entry(ty).or_insert(tys);
            }
        }
        // A field may name a later class.
        for s in &p.structs {
            let ty = Ty::struct_named(&s.name.name);
            if s.class {
                self.classes.insert(ty);
            }
            if s.value {
                self.values.insert(ty);
            }
        }
        // Structs and enums share one namespace of type names.
        let mut names = HashSet::new();
        for s in &p.structs {
            let ty = Ty::struct_named(&s.name.name);
            if !names.insert(s.name.name.as_str()) {
                self.err(
                    Code::Duplicate,
                    s.name.span,
                    msg::duplicate_def(&s.name.name),
                );
                continue;
            }
            let mut order = Vec::new();
            let mut by_name: HashMap<String, Ty> = HashMap::new();
            for f in &s.fields {
                if by_name.contains_key(&f.name.name) {
                    self.err(
                        Code::Duplicate,
                        f.name.span,
                        msg::duplicate_def(&f.name.name),
                    );
                    continue;
                }
                let inner = f.ty.innermost();
                let ty = if !inner.is_element() {
                    self.err(
                        Code::BadFieldType,
                        f.ty_span,
                        msg::bad_field_type(inner.name()),
                    );
                    Ty::Error
                } else if self.generic_ok(f.ty, f.ty_span) {
                    f.ty
                } else {
                    Ty::Error
                };
                order.push(ty);
                by_name.insert(f.name.name.clone(), ty);
            }
            self.structs.insert(ty, (order, by_name));
        }
        for e in &p.enums {
            if !names.insert(e.name.name.as_str()) {
                self.err(
                    Code::Duplicate,
                    e.name.span,
                    msg::duplicate_def(&e.name.name),
                );
                continue;
            }
            let mut variants: Vec<(String, Vec<Ty>)> = Vec::new();
            for v in &e.variants {
                if variants.iter().any(|(n, _)| *n == v.name.name) {
                    self.err(
                        Code::Duplicate,
                        v.name.span,
                        msg::duplicate_def(&v.name.name),
                    );
                    continue;
                }
                let mut seen = HashSet::new();
                let mut tys = Vec::new();
                for f in &v.fields {
                    if !seen.insert(f.name.name.as_str()) {
                        self.err(
                            Code::Duplicate,
                            f.name.span,
                            msg::duplicate_def(&f.name.name),
                        );
                    }
                    let mut inner = f.ty;
                    while let Some(e) = inner.elem() {
                        inner = e;
                    }
                    tys.push(if !inner.is_element() {
                        self.err(
                            Code::BadFieldType,
                            f.ty_span,
                            msg::bad_payload_type(inner.name()),
                        );
                        Ty::Error
                    } else if self.generic_ok(f.ty, f.ty_span) {
                        f.ty
                    } else {
                        Ty::Error
                    });
                }
                variants.push((v.name.name.clone(), tys));
            }
            self.enums.insert(Ty::enum_named(&e.name.name), variants);
        }
        self.iface_decls(p, names);
        self.struct_cycles(p);
    }

    // Whether `l == r` compares references: two that can be the same object, or `null`.
    pub(super) fn references(&self, l: Ty, r: Ty) -> bool {
        if !features::classes() || (l.opt().is_none() && r.opt().is_none()) {
            let object = |t| self.is_class(t) || matches!(t, Ty::Iface(_));
            if !features::classes() || !object(l) || !object(r) {
                return false;
            }
        }
        let (a, b) = (l.opt().unwrap_or(l), r.opt().unwrap_or(r));
        a == Ty::Error || b == Ty::Error || self.implements(a, b) || self.implements(b, a)
    }

    pub(super) fn is_value(&self, t: Ty) -> bool {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        matches!(t, Ty::Struct(_)) && self.values.contains(&base)
    }

    pub(super) fn is_class(&self, t: Ty) -> bool {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        matches!(t, Ty::Struct(_)) && self.classes.contains(&base)
    }

    // Whether `new T[n]` can fill elements of type `t`: interface values have no default, and
    // neither has a struct with such a field or an enum whose first variant holds one.
    pub(super) fn has_default(&self, t: Ty, depth: usize) -> bool {
        // Defaults never form cycles (`Q0227`); the cap only bounds the search after errors.
        if depth > 256 {
            return true;
        }
        match t {
            Ty::Iface(_) => false,
            Ty::Struct(_) if self.is_class(t) => false,
            Ty::Native(_) => native::kind(t).is_none_or(|(b, _)| native::has_default(b)),
            Ty::Struct(_) => self
                .field_types(t)
                .is_none_or(|fs| fs.iter().all(|&f| self.has_default(f, depth + 1))),
            Ty::Enum(_) => self.variants_of(t).is_none_or(|vs| {
                vs.first()
                    .is_none_or(|(_, fs)| fs.iter().all(|&f| self.has_default(f, depth + 1)))
            }),
            _ => true,
        }
    }

    // The function of method `name` of the type `t`: its own or the nearest class's above.
    pub(super) fn method_fn(&self, t: Ty, name: &str) -> Option<String> {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        let above = self.above.get(&base).into_iter().flatten().copied();
        std::iter::once(base)
            .chain(above)
            .map(|c| format!("{}.{name}", c.name()))
            .find(|f| self.fns.contains_key(f))
    }

    // Whether a class below `t` replaces the method `name`, or takes another default for it.
    pub(super) fn replaced(&self, t: Ty, name: &str) -> bool {
        let of = |t: Ty| self.defaults.get(t, name).map(|m| (&m.func, m.iface));
        self.above.iter().any(|(c, above)| {
            above.contains(&t)
                && (self.fns.contains_key(&format!("{}.{name}", c.name())) || of(*c) != of(t))
        })
    }

    // `extends`: a class above, without cycles, whose replaced methods keep their signatures.
    pub(super) fn inheritance(&mut self, p: &Program) {
        for s in &p.structs {
            let Some((parent, at)) = s.parent else {
                continue;
            };
            let t = Ty::struct_named(&s.name.name);
            let plain = |t: Ty| {
                let mut all = p.structs.iter();
                all.any(|s| s.class && s.params.is_empty() && Ty::struct_named(&s.name.name) == t)
            };
            if !plain(parent) || !s.params.is_empty() {
                self.err(Code::Inheritance, at, msg::bad_parent(parent.name()));
                continue;
            }
            if self.above.get(&t).is_none_or(Vec::is_empty) {
                // The class above it has the error, unless the parents form a cycle.
                let mut seen = vec![t];
                let mut next = Some(parent);
                while let Some(n) = next.filter(|n| !seen.contains(n)) {
                    seen.push(n);
                    let of = |s: &&StructDecl| Ty::struct_named(&s.name.name) == n;
                    next = p
                        .structs
                        .iter()
                        .find(of)
                        .and_then(|s| s.parent)
                        .map(|q| q.0);
                }
                if next.is_some() {
                    self.err(Code::Inheritance, at, msg::parent_cycle(&s.name.name));
                }
                continue;
            }
            for f in &p.fns {
                let (Some(m), true) = (&f.method, f.params.first().is_some_and(|q| q.ty == t))
                else {
                    continue;
                };
                let Some(over) = self.method_fn(parent, m) else {
                    continue;
                };
                let (new, old) = (&self.fns[&f.name.name], &self.fns[&over]);
                if new.params.get(1..) != old.params.get(1..)
                    || new.ret != old.ret
                    || !new.tparams.is_empty()
                    || !old.tparams.is_empty()
                {
                    let owner = over.split('.').next().unwrap_or_default().to_string();
                    let generic = !new.tparams.is_empty() || !old.tparams.is_empty();
                    let text = msg::override_mismatch(m, &owner);
                    let d = self.err(Code::Inheritance, f.name.span, text);
                    if generic {
                        d.help = Some(msg::help_generic_override());
                    }
                }
            }
        }
    }

    // `x instanceof T` and `(T) x`: whether an object of type `from` may be a `to`.
    pub(super) fn may_be(&mut self, at: Span, from: Ty, to: Ty) -> bool {
        if from == Ty::Error {
            return true;
        }
        let f = from.opt().unwrap_or(from);
        let object = |t| matches!(t, Ty::Iface(_)) || self.is_class(t);
        let ok = match (f, to) {
            (Ty::Iface(_), Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_)) => true,
            (_, Ty::Iface(_)) => object(f),
            _ => object(f) && object(to) && (self.implements(f, to) || self.implements(to, f)),
        };
        if !ok {
            self.err(Code::InvalidCast, at, msg::never_is(from.name(), to.name()));
        }
        ok
    }

    // Two checks over "contains" edges between the structs and enums (nodes: the structs, then
    // the enums), each edge a field, through arrays or not:
    // - default values: struct fields and the payload of each enum's first variant form no cycle
    //   (one iterative depth-first search; each edge that closes a cycle is reported);
    // - shared values: a cycle through any variant may only link enums directly. Structs and
    //   arrays are mutable, so a cycle through one would let a value refer to itself (a reference
    //   cycle never freed). One error per such strongly connected component.
    fn struct_cycles(&mut self, p: &Program) {
        let ns = p.structs.len();
        // Objects may refer to each other (docs/design/classes.md): only a value that would
        // contain itself directly is left.
        let shared: HashSet<Ty> = if features::classes() {
            let classes = p.structs.iter().filter(|s| s.class);
            classes.map(|s| Ty::struct_named(&s.name.name)).collect()
        } else {
            HashSet::new()
        };
        // Interfaces are nodes too (after the structs and enums), linked to every type that
        // implements them: a struct can reach itself through an interface-typed field.
        let typed = ns + p.enums.len();
        let ids: HashMap<Ty, usize> = p
            .structs
            .iter()
            .map(|s| Ty::struct_named(&s.name.name))
            .chain(p.enums.iter().map(|e| Ty::enum_named(&e.name.name)))
            .chain(p.ifaces.iter().map(|i| Ty::iface_named(&i.name.name)))
            .enumerate()
            .map(|(i, t)| (t, i))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        // (target, field span, through an array). An instance `Box<S>` links to its generic type
        // and, conservatively, to each type argument as if through an array (a mutable path).
        let edge = |f: &Field| {
            let mut out = Vec::new();
            let mut stack = vec![(f.ty, false)];
            while let Some((mut t, mut array)) = stack.pop() {
                while let Some(e) = t.elem().or_else(|| t.opt()) {
                    t = e;
                    array = true;
                }
                if shared.contains(&t.generic_args().map_or(t, |(b, _)| b)) {
                    array = true;
                }
                // A monomorphized program declares its instances: they are nodes themselves.
                if let Some(&v) = ids.get(&t) {
                    out.push((v, f.ty_span, array));
                    continue;
                }
                if let Some((base, args)) = t.generic_args() {
                    t = base;
                    stack.extend(args.into_iter().map(|a| (a, true)));
                }
                if let Some(&v) = ids.get(&t) {
                    out.push((v, f.ty_span, array));
                }
            }
            out
        };
        let defaults = p.structs.iter().map(|s| s.fields.as_slice()).chain(
            p.enums
                .iter()
                .map(|e| e.variants.first().map_or(&[][..], |v| v.fields.as_slice())),
        );
        // Interface values have no default, so defaults never lead through one.
        let edges: Vec<Vec<(usize, Span)>> = defaults
            .map(|fs| {
                fs.iter()
                    .flat_map(edge)
                    .filter(|&(v, _, through)| v < typed && !(through && features::classes()))
                    .map(|(v, s, _)| (v, s))
                    .collect()
            })
            .collect();
        let reported = self.default_cycles(p, &edges);
        if features::classes() {
            return;
        }
        let all: Vec<Vec<(usize, Span, bool)>> = p
            .structs
            .iter()
            .map(|s| {
                s.fields
                    .iter()
                    .flat_map(edge)
                    .map(|(v, s, _)| (v, s, true))
                    .collect()
            })
            .chain(p.enums.iter().map(|e| {
                e.variants
                    .iter()
                    .flat_map(|v| v.fields.iter().flat_map(edge))
                    .collect()
            }))
            .chain(p.ifaces.iter().map(|d| {
                let iface = Ty::iface_named(&d.name.name);
                let owners = p
                    .structs
                    .iter()
                    .map(|s| &s.implements)
                    .chain(p.enums.iter().map(|e| &e.implements));
                let mut out = Vec::new();
                for (u, list) in owners.enumerate() {
                    // A lambda holds only values made before it, so it never contains itself.
                    if p.structs.get(u).is_some_and(lambdas::is_lambda) {
                        continue;
                    }
                    for &(i, at) in list {
                        if i.generic_args().map_or(i, |(b, _)| b) == iface {
                            out.push((u, at, false));
                        }
                    }
                }
                out
            }))
            .collect();
        let comp = components(&all);
        let done: HashSet<usize> = reported.iter().map(|&u| comp[u]).collect();
        // The last mutable edge inside each component, in declaration order.
        let mut last: HashMap<usize, (usize, Span)> = HashMap::new();
        for (u, es) in all.iter().enumerate() {
            for &(v, span, mutable) in es {
                if mutable && comp[u] == comp[v] && !done.contains(&comp[u]) {
                    last.insert(comp[u], (u, span));
                }
            }
        }
        let mut found: Vec<(usize, Span)> = last.into_values().collect();
        found.sort_by_key(|&(_, s)| s.start);
        for (u, span) in found {
            let message = match p.structs.get(u) {
                Some(s) => msg::recursive_struct(&s.name.name),
                None => msg::recursive_shared(&p.enums[u - ns].name.name),
            };
            self.err(Code::BadFieldType, span, message);
        }
    }

    // Returns the nodes whose field closed a reported cycle.
    fn default_cycles(&mut self, p: &Program, edges: &[Vec<(usize, Span)>]) -> Vec<usize> {
        let ns = p.structs.len();
        let mut reported = Vec::new();
        // 0: not visited, 1: on the current path, 2: done.
        let mut color = vec![0u8; edges.len()];
        for start in 0..edges.len() {
            if color[start] != 0 {
                continue;
            }
            color[start] = 1;
            let mut stack = vec![(start, 0usize)];
            while let Some(top) = stack.last_mut() {
                let (u, k) = *top;
                let Some(&(v, span)) = edges[u].get(k) else {
                    color[u] = 2;
                    stack.pop();
                    continue;
                };
                top.1 += 1;
                match color[v] {
                    0 => {
                        color[v] = 1;
                        stack.push((v, 0));
                    }
                    1 => {
                        let message = match p.structs.get(u) {
                            Some(s) => msg::recursive_struct(&s.name.name),
                            None => msg::recursive_enum(&p.enums[u - ns].name.name),
                        };
                        self.err(Code::BadFieldType, span, message);
                        reported.push(u);
                    }
                    _ => {}
                }
            }
        }
        reported
    }

    pub(super) fn signatures(&mut self, p: &Program, require_main: bool) {
        let type_names: HashSet<&str> = p
            .structs
            .iter()
            .map(|s| s.name.name.as_str())
            .chain(p.enums.iter().map(|e| e.name.name.as_str()))
            .chain(p.ifaces.iter().map(|i| i.name.name.as_str()))
            .collect();
        let mut main = None;
        for f in &p.fns {
            let name = &f.name.name;
            // Functions of imported modules carry qualified names such as `bell_utils.prepare`.
            let base = name.rsplit('.').next().unwrap_or(name);
            // Methods are named through their receiver, so any method name is free.
            let method = f.method.is_some();
            if !method && BUILTINS.contains(&base) {
                self.err(
                    Code::BuiltinRedefined,
                    f.name.span,
                    msg::builtin_redefined(base),
                );
                continue;
            }
            if !method && constant(base).is_some() {
                self.err(
                    Code::BuiltinRedefined,
                    f.name.span,
                    msg::constant_redefined(base),
                )
                .help = Some(msg::help_constant_redefined());
                continue;
            }
            if self.fns.contains_key(name) {
                self.err(Code::Duplicate, f.name.span, msg::duplicate_def(name));
                continue;
            }
            if let (Some(m), Some(this)) = (&f.method, f.params.first()) {
                // A method and a field of one struct cannot share a name.
                if self.field_named(this.ty, m).is_some() {
                    self.err(Code::Duplicate, f.name.span, msg::duplicate_def(m));
                }
                self.method_fns
                    .entry(m.clone())
                    .or_default()
                    .push(name.clone());
            }
            let mut bounds = Vec::with_capacity(f.tparams.len());
            for b in &f.bounds {
                bounds.push(match *b {
                    Some((t, at)) if !matches!(t, Ty::Iface(_)) => {
                        self.err(Code::Interface, at, msg::not_an_interface(t.name()));
                        None
                    }
                    Some((t, at)) => self.generic_ok(t, at).then_some(t),
                    None => None,
                });
            }
            for p in &f.params {
                if let Some(at) = p.consume {
                    if !p.ty.is_quantum() && !features::value_semantics() {
                        self.err(
                            Code::ConsumeNonQuantum,
                            at,
                            msg::consume_non_quantum(p.ty.name()),
                        );
                    }
                }
            }
            if name == "main" {
                main = Some(f);
            }
            // The first type parameter of a default method is `this`; a call always knows them.
            let of_iface =
                f.method.is_some() && matches!(f.params.first().map(|q| q.ty), Some(Ty::Param(_)));
            let tparams = if of_iface {
                let all = f.tparams.iter().map(|p| Ty::param_named(&p.name));
                all.collect()
            } else {
                self.type_params(&f.tparams, &type_names)
            };
            // Type arguments are inferred from the arguments only.
            for (p, t) in f.tparams.iter().zip(&tparams).filter(|_| !of_iface) {
                if !f.params.iter().any(|q| mentions(q.ty, *t)) {
                    self.err(
                        Code::TypeArgs,
                        p.span,
                        msg::unused_type_param(&p.name, base),
                    );
                }
            }
            self.fns.insert(
                name.clone(),
                Sig {
                    params: f
                        .params
                        .iter()
                        .map(|p| (p.ty, p.consume.is_some() && p.ty.is_quantum()))
                        .collect(),
                    ret: f.ret,
                    tparams,
                    bounds,
                },
            );
        }
        match main {
            None if !require_main => {}
            None => {
                let at = p.fns.first().map_or(Span::default(), |f| f.name.span);
                self.err(Code::BadMain, at, msg::missing_main());
            }
            // `void main()`, `int main()` (the exit code), optionally with `String[] args`.
            Some(f)
                if f.ret != Ty::Void && !f.ret.is_int()
                    || f.params.len() > 1
                    || f.params.first().is_some_and(|p| {
                        p.ty != Ty::array_of(Ty::String) || p.consume.is_some()
                    }) =>
            {
                self.err(Code::BadMain, f.name.span, msg::main_signature());
            }
            Some(_) => {}
        }
    }

    pub(super) fn expect_ty(&mut self, at: Span, want: Ty, found: Ty) {
        // The first edition has only `int` (64 bits) and `double`, so what it gives to a function,
        // field or collection of a package in the 2026 edition is converted there: a `double` is
        // rounded to a `float`, and an integer that does not fit is `Q0401`.
        let old = !self.modern
            && ((want.is_int() && found.is_int() && found.widens_from(want))
                || (want == Ty::F32 && found == Ty::Double));
        if (old || (want == Ty::F32 && found.is_int())) && !self.trying {
            let convert = &mut self.inferred.numbers.convert;
            convert.insert((at.start, at.end), want);
        }
        if old {
            return;
        }
        // Java-style widening: an `int` is accepted where a `double` is expected.
        if want == found
            || want == Ty::Error
            || found == Ty::Error
            || want.widens_from(found)
            || (self.modern && found == Ty::I32 && self.const_fits(at, want))
            || (matches!(want, Ty::Iface(_) | Ty::Struct(_)) && self.implements(found, want))
            || self.fits_nullable(want, found)
        {
            return;
        }
        if found.is_shot_time() && !want.is_shot_time() {
            self.err(
                Code::BitAtBuildTime,
                at,
                msg::bit_at_build_time(found.name()),
            );
        } else {
            self.err(
                Code::TypeMismatch,
                at,
                msg::type_mismatch(want.name(), found.name()),
            );
            if self.modern && want.is_numeric() && found.is_numeric() {
                if let Some(d) = self.errors.last_mut() {
                    d.help = Some(match (want, found) {
                        (Ty::F32, Ty::Double) => msg::help_float_literal(),
                        _ => msg::help_narrow(want.name()),
                    });
                }
            }
        }
    }

    // `T?` takes `null` and what `T` takes.
    fn fits_nullable(&self, want: Ty, found: Ty) -> bool {
        let Some(w) = want.opt() else { return false };
        let f = found.opt().unwrap_or(found);
        f == w
            || f == Ty::Error
            || (matches!(w, Ty::Iface(_) | Ty::Struct(_)) && self.implements(f, w))
    }

    // Whether the expression at `at` is an `int` constant that a `short` or `byte` can hold.
    fn const_fits(&self, at: Span, want: Ty) -> bool {
        let Some(&n) = self.ints.get(&(at.start, at.end)) else {
            return false;
        };
        match want {
            Ty::I16 => i16::try_from(n).is_ok(),
            Ty::I8 => i8::try_from(n).is_ok(),
            _ => false,
        }
    }

    // `slot op= v` converts a result of type `found` back to the type of `slot` (2026 edition).
    // A real number is not cut down to an integer silently.
    pub(super) fn narrows(&self, slot: Ty, found: Ty) -> bool {
        self.modern
            && ((slot.is_int() && found.is_int())
                || (slot == Ty::F32 && matches!(found, Ty::F32 | Ty::Double)))
    }

    // The first type inside `t` that `.copy()` cannot copy yet (`values::lower` writes the
    // copy): qubits, interfaces, `Random`, and enums holding values that can change. `None` if
    // all of `t` can be copied. A type parameter passes: each instance is checked again after
    // monomorphization with its own type.
    pub(super) fn uncopyable(&self, t: Ty, seen: &mut Vec<Ty>) -> Option<Ty> {
        if seen.contains(&t) {
            return None;
        }
        seen.push(t);
        let found = match t {
            Ty::Boolean | Ty::String | Ty::Param(_) => None,
            t if t.is_numeric() => None,
            Ty::Array(_) => t.elem().and_then(|e| self.uncopyable(e, seen)),
            Ty::Struct(_) => self
                .field_types(t)
                .unwrap_or_default()
                .into_iter()
                .find_map(|f| self.uncopyable(f, seen)),
            Ty::Enum(_) => (!self.frozen_enum(t, &mut Vec::new())).then_some(t),
            Ty::Native(_) => match native::kind(t) {
                Some(("List" | "Map", args)) => {
                    args.into_iter().find_map(|a| self.uncopyable(a, seen))
                }
                Some(("Json", _)) => None,
                _ => Some(t),
            },
            _ => Some(t),
        };
        seen.pop();
        found
    }

    // An enum whose payloads never change (numbers, `boolean`, `String`, `Json` and enums of
    // such values): `.copy()` shares it (`values::Decls::frozen` agrees).
    fn frozen_enum(&self, t: Ty, seen: &mut Vec<Ty>) -> bool {
        if seen.contains(&t) {
            return true;
        }
        seen.push(t);
        let payload: Vec<Ty> = self
            .variants_of(t)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|(_, tys)| tys)
            .collect();
        let ok = payload.into_iter().all(|p| match p {
            Ty::Boolean | Ty::String => true,
            p if p.is_numeric() => true,
            Ty::Enum(_) => self.frozen_enum(p, seen),
            Ty::Native(_) => native::kind(p).is_some_and(|(k, _)| k == "Json"),
            _ => false,
        });
        seen.pop();
        ok
    }

    // The right operand of `&&`/`||` may be skipped at run time, like a one-armed `if`.
    // Arrays hold build-time classical values only (`Q0225`); reported once at the type.
    pub(super) fn array_ty_ok(&mut self, t: Ty, span: Span) -> bool {
        let e = t.innermost();
        if t.elem().is_some() && !e.is_element() {
            self.err(
                Code::BadArrayElement,
                span,
                msg::bad_array_element(e.name()),
            );
            return false;
        }
        self.generic_ok(t, span)
    }

    // Whether `k` can be a `Map` key: a value that compares by value, an enum without payloads or a
    // struct of them.
    pub(super) fn key_ok(&self, k: Ty) -> bool {
        let Some(structs) = &self.key_structs else {
            return native::key_ok(k);
        };
        let mut seen = HashSet::new();
        let mut stack = vec![k];
        while let Some(t) = stack.pop() {
            if native::key_ok(t) || !seen.insert(t) {
                continue;
            }
            // `Pair<int, Pair<...>>` of a wrong recursive type would grow forever.
            if t.size() > 64 {
                return false;
            }
            let (base, args) = t.generic_args().unwrap_or((t, Vec::new()));
            let Some((params, fields)) = structs.get(&base) else {
                return false;
            };
            let map: HashMap<Ty, Ty> = params.iter().copied().zip(args).collect();
            stack.extend(fields.iter().map(|f| f.subst(&|p| map.get(&p).copied())));
        }
        true
    }

    // Field types of a struct (or struct instance) in declaration order.
    pub(super) fn field_types(&self, t: Ty) -> Option<Vec<Ty>> {
        if let Some((order, _)) = self.structs.get(&t) {
            return Some(order.clone());
        }
        let (base, map) = self.inst(t)?;
        let (order, _) = self.structs.get(&base)?;
        Some(
            order
                .iter()
                .map(|f| f.subst(&|p| map.get(&p).copied()))
                .collect(),
        )
    }

    pub(super) fn field_named(&self, t: Ty, name: &str) -> Option<Ty> {
        if let Some((_, by_name)) = self.structs.get(&t) {
            return by_name.get(name).copied();
        }
        let (base, map) = self.inst(t)?;
        let f = *self.structs.get(&base)?.1.get(name)?;
        Some(f.subst(&|p| map.get(&p).copied()))
    }

    // Variants of an enum (or enum instance): (name, payload types).
    // An enum none of whose variants holds values.
    pub(super) fn plain_enum(&self, t: Ty) -> bool {
        let variants = self.variants_of(t);
        variants.is_some_and(|v| v.iter().all(|(_, tys)| tys.is_empty()))
    }

    pub(super) fn variants_of(&self, t: Ty) -> Option<Vec<(String, Vec<Ty>)>> {
        if let Some(vs) = self.enums.get(&t) {
            return Some(vs.clone());
        }
        let (base, map) = self.inst(t)?;
        let vs = self.enums.get(&base)?;
        Some(
            vs.iter()
                .map(|(n, tys)| {
                    let tys = tys.iter().map(|f| f.subst(&|p| map.get(&p).copied()));
                    (n.clone(), tys.collect())
                })
                .collect(),
        )
    }

    // The type `p.f` has, or `Q0226`.
    pub(super) fn field_ty(&mut self, t: Ty, name: &Ident) -> Ty {
        if t == Ty::Error {
            return Ty::Error;
        }
        let found = self.field_named(t, &name.name);
        found.unwrap_or_else(|| {
            self.err(
                Code::UnknownField,
                name.span,
                msg::unknown_field(&name.name, t.name()),
            );
            Ty::Error
        })
    }
}

// Strongly connected component of every node (Kosaraju, iterative: chains may be long).
fn components(edges: &[Vec<(usize, Span, bool)>]) -> Vec<usize> {
    let n = edges.len();
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for start in 0..n {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (u, k) = *top;
            match edges[u].get(k) {
                Some(&(v, _, _)) => {
                    top.1 += 1;
                    if !seen[v] {
                        seen[v] = true;
                        stack.push((v, 0));
                    }
                }
                None => {
                    order.push(u);
                    stack.pop();
                }
            }
        }
    }
    let mut rev = vec![Vec::new(); n];
    for (u, es) in edges.iter().enumerate() {
        for &(v, _, _) in es {
            rev[v].push(u);
        }
    }
    let mut comp = vec![usize::MAX; n];
    for (c, &start) in order.iter().rev().enumerate() {
        if comp[start] != usize::MAX {
            continue;
        }
        comp[start] = c;
        let mut stack = vec![start];
        while let Some(u) = stack.pop() {
            for &v in &rev[u] {
                if comp[v] == usize::MAX {
                    comp[v] = c;
                    stack.push(v);
                }
            }
        }
    }
    comp
}
