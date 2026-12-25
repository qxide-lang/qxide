// `Q0804` in the 2026 edition: where a value struct is copied and the program would print something
// else if it were shared, as an object is in Java (docs/design/classes.md, "복사 경고").
//
//   Vec p = e.pos; p.x = 1;               // `e.pos` stays as it was
//   list.add(v); v.x = 1;                 // so does the one in the list
//   Vec old = e.pos; e.pos.x = 1; f(old); // `old` still has the first value
//
// The analysis follows the variables of one function. It only knows places it can name (`e.pos`,
// `ps[i]`), and of other functions only whether a method changes its `this` and whether a function
// returns something stored. It may miss a case, never changes the program, and runs after the check
// found no error.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::ast::*;
use super::diag::{Code, Diagnostic, Note, Span};
use super::{copies, msg, native, numbers};

pub fn check(
    p: &Program,
    exprs: &HashMap<numbers::Key, Ty>,
    c: &copies::Copies,
) -> Vec<Diagnostic> {
    let named = |s: &StructDecl| Ty::struct_named(&s.name.name);
    let values: HashSet<Ty> = p.structs.iter().filter(|s| s.value).map(named).collect();
    if values.is_empty() || !p.fns.iter().any(|f| f.modern) {
        return Vec::new();
    }
    let mut w = Walk {
        exprs,
        binds: &c.binds,
        values,
        above: p.ancestors(),
        defaults: p.defaults(),
        changes: HashSet::new(),
        gives: HashSet::new(),
        vars: Some(Vars::new()),
        loops: Vec::new(),
        depth: 0,
        found: BTreeMap::new(),
        changed_this: false,
        gave: false,
    };
    // What functions do depends on what the ones they call do.
    loop {
        let before = w.changes.len() + w.gives.len();
        for f in p.fns.iter().filter(|f| f.modern) {
            w.function(f);
            let of = f.params.first().filter(|_| f.method.is_some());
            let of = of.map(|p| base(p.ty));
            let name = f.method.as_ref().unwrap_or(&f.name.name);
            if w.changed_this {
                w.changes.insert((of, name.clone()));
            }
            if w.gave {
                w.gives.insert((of, name.clone()));
            }
        }
        if w.changes.len() + w.gives.len() == before {
            break;
        }
        w.found.clear();
    }
    w.found.into_values().collect()
}

fn base(t: Ty) -> Ty {
    t.generic_args().map_or(t, |(b, _)| b)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    // The variable is a copy of the place.
    From,
    // The place holds a copy of the variable.
    Into,
    // The variable is a parameter: a copy of the caller's value.
    Param,
}

// Another place that would be the same object if structs were shared.
#[derive(Clone, PartialEq)]
struct Link {
    kind: Kind,
    // The place, if this function can name it and the name still means the same place.
    key: Option<String>,
    text: String,
    at: Span,
}

#[derive(Clone, Default)]
struct Var {
    links: Vec<Link>,
    // Changes of the variable that did not reach the linked place yet.
    changed: Vec<(Span, Link)>,
    // Changes of a linked place, and its text: reading the variable shows the difference.
    stale: Vec<(Span, String, Link)>,
}

type Vars = HashMap<String, Var>;

struct Walk<'a> {
    exprs: &'a HashMap<numbers::Key, Ty>,
    binds: &'a HashMap<(usize, usize), Ty>,
    values: HashSet<Ty>,
    above: HashMap<Ty, Vec<Ty>>,
    defaults: Defaults,
    // Methods that change their `this`, and functions that return something stored.
    changes: HashSet<(Option<Ty>, String)>,
    gives: HashSet<(Option<Ty>, String)>,
    // `None` where the program does not get to.
    vars: Option<Vars>,
    // The variables at the `break` and `continue` statements of the loops around.
    loops: Vec<Option<Vars>>,
    depth: usize,
    found: BTreeMap<(usize, usize), Diagnostic>,
    changed_this: bool,
    gave: bool,
}

fn add<T: PartialEq>(to: &mut Vec<T>, x: T) {
    if !to.contains(&x) {
        to.push(x);
    }
}

fn merge(a: Option<Vars>, b: Option<Vars>) -> Option<Vars> {
    let (Some(mut a), Some(b)) = (a.clone(), b.clone()) else {
        return a.or(b);
    };
    for (name, v) in b {
        let to = a.entry(name).or_default();
        v.links.into_iter().for_each(|x| add(&mut to.links, x));
        v.changed.into_iter().for_each(|x| add(&mut to.changed, x));
        v.stale.into_iter().for_each(|x| add(&mut to.stale, x));
    }
    Some(a)
}

// Whether the place `key` is `of` or a part of it.
fn within(key: &str, of: &str) -> bool {
    let rest = key.strip_prefix(of);
    rest.is_some_and(|r| r.is_empty() || r.starts_with(['.', '[', '#']))
}

// Whether the name of a place uses the variable `n`.
fn mentions(key: &str, n: &str) -> bool {
    key.split(['[', ']']).any(|part| within(part, n))
}

// The name of what `xs.get(i)` reads and `xs.set(i, v)` writes, also of a `Map`.
fn slot(of: &Expr, name: &str, args: &[Expr]) -> Option<String> {
    if !matches!(name, "get" | "getOrDefault" | "set" | "put") {
        return None;
    }
    let i = args.first()?;
    let i = match &i.kind {
        ExprKind::Str(s) => match s.as_slice() {
            [FmtPiece::Lit(s)] => format!("{s:?}"),
            _ => return None,
        },
        _ => place(i).0?,
    };
    Some(format!("{}#[{i}]", place(of).0?))
}

// The name of a place, and how to show it.
fn place(e: &Expr) -> (Option<String>, String) {
    let of = |e: &Expr| place(e);
    match &e.kind {
        ExprKind::Var(n) if n.starts_with('#') => (None, "xs".to_string()),
        ExprKind::Var(n) => (Some(n.clone()), n.clone()),
        ExprKind::Int(n) => (Some(n.to_string()), n.to_string()),
        ExprKind::Field { recv, name } => {
            let (key, text) = of(recv);
            let key = key.map(|k| format!("{k}.{}", name.name));
            (key, format!("{text}.{}", name.name))
        }
        ExprKind::Index { base, index } => {
            let (b, text) = of(base);
            let (i, at) = of(index);
            let simple = matches!(index.kind, ExprKind::Var(_) | ExprKind::Int(_));
            let key = b.zip(i.filter(|_| simple));
            (
                key.map(|(b, i)| format!("{b}[{i}]")),
                format!("{text}[{at}]"),
            )
        }
        ExprKind::NonNull { expr } => {
            let (key, text) = of(expr);
            (key, text + "!")
        }
        ExprKind::Call { name, .. } => (None, format!("{}(...)", name.name)),
        ExprKind::Method { recv, name, args } => {
            let dots = if args.is_empty() { "" } else { "..." };
            let shown = match args.as_slice() {
                [i] => place(i).1,
                _ => dots.to_string(),
            };
            let key = slot(recv, &name.name, args);
            (key, format!("{}.{}({shown})", of(recv).1, name.name))
        }
        ExprKind::Cast { expr, .. } | ExprKind::Try { expr, .. } => of(expr),
        _ => (None, "...".to_string()),
    }
}

impl Walk<'_> {
    fn ty(&self, e: &Expr) -> Option<Ty> {
        self.exprs.get(&numbers::key(e)).copied()
    }

    fn is_value(&self, t: Option<Ty>) -> bool {
        t.is_some_and(|t| matches!(t, Ty::Struct(_)) && self.values.contains(&base(t)))
    }

    fn holds_value(&self, e: &Expr) -> bool {
        self.is_value(self.ty(e))
    }

    // Whether `known` has the method `name` for a receiver of type `t`.
    fn known(&self, known: &HashSet<(Option<Ty>, String)>, t: Ty, name: &str) -> bool {
        let t = base(t.opt().unwrap_or(t));
        let has = |t: Ty| known.contains(&(Some(t), name.to_string()));
        match t {
            Ty::Struct(_) | Ty::Enum(_) => {
                has(t)
                    || self
                        .above
                        .get(&t)
                        .is_some_and(|a| a.iter().any(|t| has(*t)))
                    // The `this` of a default method is a type parameter.
                    || self
                        .defaults
                        .get(t, name)
                        .is_some_and(|m| has(Ty::param_named(base(m.iface).name())))
            }
            // Objects are shared in any case: a value struct matters, and so does a default
            // method, which one may have.
            Ty::Iface(_) | Ty::Param(_) => known.iter().any(|(of, n)| {
                let value = |t: Ty| self.values.contains(&t) || matches!(t, Ty::Param(_));
                n == name && of.is_some_and(value)
            }),
            _ => false,
        }
    }

    fn function(&mut self, f: &FnDecl) {
        self.changed_this = false;
        self.gave = false;
        self.vars = Some(Vars::new());
        self.params(f.params.iter().map(|p| &p.name));
        self.block(&f.body);
        self.end();
    }

    fn params<'p>(&mut self, params: impl Iterator<Item = &'p Ident>) {
        for n in params.filter(|n| n.name != "this") {
            let ty = self.binds.get(&(n.span.start, n.span.end)).copied();
            if self.is_value(ty) {
                let link = Link {
                    kind: Kind::Param,
                    key: None,
                    text: String::new(),
                    at: n.span,
                };
                self.set(&n.name, vec![link]);
            }
        }
    }

    // --- Variables ---

    fn set(&mut self, n: &str, links: Vec<Link>) {
        self.drop_var(n);
        if let Some(vars) = &mut self.vars {
            let var = Var {
                links,
                ..Var::default()
            };
            vars.insert(n.to_string(), var);
        }
    }

    // The variable gets another value or goes away: what was only changed in it is lost.
    fn drop_var(&mut self, n: &str) {
        let Some(v) = self.vars.as_mut().and_then(|v| v.remove(n)) else {
            return;
        };
        for (span, link) in v.changed {
            self.only_the_copy(span, n, &link);
        }
    }

    // `n` now means something else in the names of places.
    fn renamed(&mut self, n: &str, value: bool) {
        for v in self.vars.iter_mut().flat_map(|v| v.values_mut()) {
            if value {
                // The old struct is gone, and with it the difference.
                let gone = |l: &Link| l.key.as_deref().is_some_and(|k| within(k, n));
                v.links.retain(|l| !gone(l));
                v.changed.retain(|(_, l)| !gone(l));
            }
            let links = v.links.iter_mut();
            for l in links.chain(v.changed.iter_mut().map(|(_, l)| l)) {
                if l.key.as_deref().is_some_and(|k| mentions(k, n)) {
                    l.key = None;
                }
            }
        }
    }

    // The end of the function.
    fn end(&mut self) {
        let names: Vec<String> = self.vars.iter().flat_map(|v| v.keys().cloned()).collect();
        names.iter().for_each(|n| self.drop_var(n));
        self.vars = None;
    }

    fn only_the_copy(&mut self, span: Span, n: &str, l: &Link) {
        let mut d = match l.kind {
            Kind::Param => Diagnostic::new(Code::CopyOnly, span, msg::copy_of_argument(n)),
            Kind::From => Diagnostic::new(Code::CopyOnly, span, msg::copy_changed(n, &l.text)),
            Kind::Into => Diagnostic::new(Code::CopyOnly, span, msg::copied_away(n, &l.text)),
        };
        d.notes.push(Note {
            span: Some(l.at),
            message: msg::note_copied(l.kind == Kind::Param),
        });
        let place = l.key.is_some() && l.kind == Kind::From && !l.text.ends_with(')');
        let back = place.then(|| format!("{} = {n};", l.text));
        d.help = Some(msg::help_copy_only(back));
        self.report(d);
    }

    fn report(&mut self, d: Diagnostic) {
        let key = (d.span.start, d.span.end);
        self.found.entry(key).or_insert(d);
    }

    fn read(&mut self, n: &str) {
        let var = self.vars.as_mut().and_then(|v| v.get_mut(n));
        for (span, text, link) in var.map_or(Vec::new(), |v| std::mem::take(&mut v.stale)) {
            let text = msg::copy_not_changed(&text, n);
            let mut d = Diagnostic::new(Code::CopyOnly, span, text);
            d.notes.push(Note {
                span: Some(link.at),
                message: msg::note_copied(false),
            });
            d.help = Some(msg::help_copy_only(None));
            self.report(d);
        }
    }

    // --- Places ---

    // What a value read from `e` would be the same object as.
    fn source(&self, e: &Expr) -> Vec<Link> {
        if !self.holds_value(e) {
            return Vec::new();
        }
        match &e.kind {
            ExprKind::Cast { expr, .. }
            | ExprKind::NonNull { expr }
            | ExprKind::Try { expr, .. } => return self.stored(expr, e.span),
            _ => {}
        }
        self.stored(e, e.span)
    }

    fn stored(&self, e: &Expr, at: Span) -> Vec<Link> {
        let stored = match &e.kind {
            ExprKind::Var(_) | ExprKind::Field { .. } | ExprKind::Index { .. } => true,
            ExprKind::Call { name, .. } => self.gives.contains(&(None, name.name.clone())),
            ExprKind::Method { recv, name, .. } => match self.ty(recv) {
                Some(t) if native::kind(t).is_some() => {
                    matches!(name.name.as_str(), "get" | "getOrDefault")
                }
                Some(t) => self.known(&self.gives, t, &name.name),
                None => false,
            },
            _ => false,
        };
        let (key, text) = place(e);
        let link = Link {
            kind: Kind::From,
            key,
            text,
            at,
        };
        stored.then_some(link).into_iter().collect()
    }

    // The struct in `e` changes, by `x.f = v` or a method.
    fn change(&mut self, e: &Expr, at: Span) {
        let mut root = e;
        while let ExprKind::Field { recv, .. } = &root.kind {
            if !self.holds_value(recv) {
                break;
            }
            root = recv;
        }
        match &root.kind {
            ExprKind::Var(n) if n == "this" => self.changed_this = true,
            ExprKind::Var(n) => {
                if let Some(v) = self.vars.as_mut().and_then(|v| v.get_mut(n)) {
                    if let Some(l) = v.links.first().cloned() {
                        add(&mut v.changed, (at, l));
                    }
                }
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } => {}
            _ => {
                if !self.source(root).is_empty() {
                    let text = msg::copy_dropped(&place(root).1);
                    let mut d = Diagnostic::new(Code::CopyOnly, at, text);
                    d.help = Some(msg::help_copy_dropped());
                    self.report(d);
                }
            }
        }
        let (Some(key), text) = place(e) else {
            return;
        };
        for v in self.vars.iter_mut().flat_map(|v| v.values_mut()) {
            let of = |l: &&Link| l.key.as_deref().is_some_and(|k| within(&key, k));
            if let Some(l) = v.links.iter().find(of).cloned() {
                add(&mut v.stale, (at, text.clone(), l));
            }
        }
    }

    // `value` goes to a second place, shown as `text`.
    fn stores(&mut self, value: &Expr, key: Option<String>, text: &str) {
        let ExprKind::Var(n) = &value.kind else {
            return;
        };
        if !self.holds_value(value) || n == "this" {
            return;
        }
        let link = Link {
            kind: Kind::Into,
            key,
            text: text.to_string(),
            at: value.span,
        };
        if let Some(vars) = &mut self.vars {
            add(&mut vars.entry(n.clone()).or_default().links, link);
        }
    }

    // `key = value;`: the struct that was there is replaced.
    fn replaced(&mut self, key: &Option<String>) {
        let Some(key) = key else {
            return;
        };
        for v in self.vars.iter_mut().flat_map(|v| v.values_mut()) {
            let gone = |l: &Link| l.key.as_deref().is_some_and(|k| within(k, key));
            v.links.retain(|l| !gone(l));
            v.changed.retain(|(_, l)| !gone(l));
        }
    }

    // --- Statements ---

    fn block(&mut self, b: &Block) {
        let mut declared = Vec::new();
        for s in &b.stmts {
            if self.vars.is_none() {
                break;
            }
            if let Stmt::Decl { name, .. } = s {
                declared.push(name.name.clone());
            }
            self.stmt(s);
        }
        declared.iter().for_each(|n| self.drop_var(n));
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl { name, init, .. } => {
                self.expr(init);
                let links = self.source(init);
                self.renamed(&name.name, false);
                self.set(&name.name, links);
            }
            Stmt::Assign { name, value } => {
                self.expr(value);
                let links = self.source(value);
                let known = self.vars.as_ref().and_then(|v| v.get(&name.name));
                self.renamed(&name.name, known.is_some() && self.holds_value(value));
                self.set(&name.name, links);
            }
            Stmt::Expr(e) => self.expr(e),
            Stmt::If(i) => self.if_stmt(i),
            Stmt::Checked(b) => self.block(b),
            Stmt::For {
                var,
                start,
                end,
                body,
            } => {
                self.expr(start);
                self.expr(end);
                self.repeat(|w| {
                    w.renamed(&var.name, false);
                    w.block(body);
                });
            }
            Stmt::While { cond, body, .. } => self.repeat(|w| {
                w.expr(cond);
                w.block(body);
            }),
            Stmt::Break { .. } | Stmt::Continue { .. } => {
                let now = self.vars.take();
                if let Some(l) = self.loops.last_mut() {
                    *l = merge(l.take(), now);
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    self.expr(e);
                    self.gave |= match &e.kind {
                        ExprKind::Var(n) if n != "this" => {
                            let var = self.vars.as_ref().and_then(|v| v.get(n));
                            self.holds_value(e) && var.is_some_and(|v| !v.links.is_empty())
                        }
                        _ => !self.source(e).is_empty(),
                    };
                }
                self.end();
            }
            Stmt::SetField {
                base,
                name,
                op,
                value,
                span,
            } => {
                self.path(base);
                self.expr(value);
                if op.is_none() {
                    let (key, text) = place(base);
                    let key = key.map(|k| format!("{k}.{}", name.name));
                    self.replaced(&key);
                    self.stores(value, key, &format!("{text}.{}", name.name));
                }
                if self.holds_value(base) {
                    self.change(base, *span);
                }
            }
            Stmt::SetIndex {
                base,
                index,
                op,
                value,
                ..
            } => {
                self.path(base);
                self.expr(index);
                self.expr(value);
                if op.is_none() {
                    let at = Expr {
                        span: base.span,
                        kind: ExprKind::Index {
                            base: Box::new(base.clone()),
                            index: Box::new(index.clone()),
                        },
                    };
                    let (key, text) = place(&at);
                    self.replaced(&key);
                    self.stores(value, key, &text);
                }
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                self.expr(scrutinee);
                let got = match &scrutinee.kind {
                    ExprKind::Var(_) => Vec::new(),
                    _ => self.stored(scrutinee, scrutinee.span),
                };
                let before = self.vars.clone();
                let mut after = None;
                for a in arms {
                    self.vars = before.clone();
                    let binds = match &a.pat.kind {
                        PatKind::Variant { binds, .. } => binds.as_slice(),
                        _ => &[],
                    };
                    for n in binds {
                        let ty = self.binds.get(&(n.span.start, n.span.end)).copied();
                        if self.is_value(ty) {
                            self.set(&n.name, got.clone());
                        }
                    }
                    self.block(&a.body);
                    binds.iter().for_each(|n| self.drop_var(&n.name));
                    after = merge(after, self.vars.take());
                }
                self.vars = after;
            }
        }
    }

    fn if_stmt(&mut self, i: &IfStmt) {
        self.expr(&i.cond);
        let before = self.vars.clone();
        self.block(&i.then);
        let then = std::mem::replace(&mut self.vars, before);
        match &i.els {
            Some(Else::Block(b)) => self.block(b),
            Some(Else::If(i)) => self.if_stmt(i),
            None => {}
        }
        self.vars = merge(then, self.vars.take());
    }

    // A loop: its second round sees what the first one left. Deep ones run once, or the time
    // would double with every level.
    fn repeat(&mut self, mut round: impl FnMut(&mut Self)) {
        self.depth += 1;
        for _ in 0..if self.depth > 5 { 1 } else { 2 } {
            let before = self.vars.clone();
            self.loops.push(None);
            round(self);
            let left = self.loops.pop().flatten();
            self.vars = merge(before, merge(self.vars.take(), left));
        }
        self.depth -= 1;
    }

    // --- Expressions ---

    // The parts of a place something is stored in: the variable itself is not read.
    fn path(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Var(_) => {}
            ExprKind::Field { recv, .. } => self.path(recv),
            ExprKind::NonNull { expr } => self.path(expr),
            ExprKind::Index { base, index } => {
                self.path(base);
                self.expr(index);
            }
            _ => self.expr(e),
        }
    }

    fn exprs(&mut self, es: &[Expr]) {
        es.iter().for_each(|e| self.expr(e));
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Var(n) => self.read(n),
            ExprKind::Call { args, .. } => self.exprs(args),
            ExprKind::Method { recv, name, args } => {
                let Some(t) = self.ty(recv) else {
                    // A module or enum name.
                    self.exprs(args);
                    return;
                };
                let linked = || match (&recv.kind, &self.vars) {
                    (ExprKind::Var(n), Some(v)) => v.contains_key(n),
                    _ => false,
                };
                let object = matches!(t, Ty::Iface(_)) && linked();
                let own =
                    matches!((t, &recv.kind), (Ty::Param(_), ExprKind::Var(n)) if n == "this");
                let changes = (object || own || self.is_value(Some(t)))
                    && self.known(&self.changes, t, &name.name);
                if changes {
                    self.path(recv);
                } else {
                    self.expr(recv);
                }
                self.exprs(args);
                if changes {
                    self.change(recv, e.span);
                }
                if native::kind(t).is_some()
                    && matches!(name.name.as_str(), "add" | "set" | "insert" | "put")
                {
                    let (text, key) = (place(recv).1, slot(recv, &name.name, args));
                    self.replaced(&key);
                    let last = args.last();
                    last.into_iter()
                        .for_each(|a| self.stores(a, key.clone(), &text));
                }
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::NewArray { dims, .. } => self.exprs(dims),
            ExprKind::ArrayLit { elems, .. } => {
                self.exprs(elems);
                elems.iter().for_each(|a| self.stores(a, None, "{...}"));
            }
            ExprKind::NewStruct { ty, args } | ExprKind::Variant { ty, args, .. } => {
                self.exprs(args);
                let text = format!("new {}(...)", ty.name());
                args.iter().for_each(|a| self.stores(a, None, &text));
            }
            ExprKind::Lambda { params, body, .. } => self.lambda(params, body),
            ExprKind::Unary { expr: x, .. }
            | ExprKind::Cast { expr: x, .. }
            | ExprKind::Field { recv: x, .. }
            | ExprKind::Try { expr: x, .. }
            | ExprKind::NonNull { expr: x }
            | ExprKind::Is { expr: x, .. }
            | ExprKind::Copy { expr: x, .. }
            | ExprKind::Inout { expr: x } => self.expr(x),
            ExprKind::Null
            | ExprKind::Int(_)
            | ExprKind::Double(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_) => {}
        }
    }

    // The body runs later, with copies of the variables it uses.
    fn lambda(&mut self, params: &[Ident], body: &Block) {
        let mut used = HashSet::new();
        // `names::visit` can change what it visits.
        super::names::visit(&mut body.clone(), &mut |e| {
            if let ExprKind::Var(n) = &e.kind {
                if self.is_value(self.exprs.get(&numbers::key(e)).copied()) {
                    used.insert((n.clone(), (e.span.start, e.span.end)));
                }
            }
        });
        let inner = |n: &str| params.iter().any(|p| p.name == n);
        let mut captured: Vec<(String, (usize, usize))> = used.into_iter().collect();
        captured.sort_by_key(|(_, at)| *at);
        let mut vars = Vars::new();
        for (n, at) in captured {
            let known = self.vars.as_ref().is_some_and(|v| v.contains_key(&n));
            if !known || inner(&n) || vars.contains_key(&n) {
                continue;
            }
            let at = Span::new(at.0, at.1);
            let link = |kind, text: &str| Link {
                kind,
                key: None,
                text: text.to_string(),
                at,
            };
            let var = Var {
                links: vec![link(Kind::From, &n)],
                ..Var::default()
            };
            vars.insert(n.clone(), var);
            if let Some(v) = self.vars.as_mut().and_then(|v| v.get_mut(&n)) {
                add(&mut v.links, link(Kind::Into, "the lambda"));
            }
        }
        let outer = self.vars.replace(vars);
        let loops = std::mem::take(&mut self.loops);
        let (this, gave) = (self.changed_this, self.gave);
        self.params(params.iter());
        self.block(body);
        self.end();
        (self.changed_this, self.gave) = (this, gave);
        self.loops = loops;
        self.vars = outer;
    }
}
