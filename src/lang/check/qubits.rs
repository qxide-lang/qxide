// Qubits: the built-in names, who owns a qubit and where it is used, and what may run inside an
// `if` on a measured `Bit`.

use super::*;
use qxide::StandardGate;

pub const BUILTINS: &[&str] = &[
    "qubit", "qreg", "h", "x", "z", "s", "sdg", "t", "tdg", "reset", "rx", "ry", "rz", "cx", "ccx",
    "measure", "discard", "len", "println",
];

pub const ONE_QUBIT_OPS: &[&str] = &["h", "x", "z", "s", "sdg", "t", "tdg", "reset"];

pub const ROTATIONS: &[&str] = &["rx", "ry", "rz"];

/// The standard gate that the hidden name `#cz` stands for. The checker gives a call that name
/// when the program has no function `cz` of its own (`Checker::call`).
pub fn std_gate(name: &str) -> Option<StandardGate> {
    StandardGate::from_name(name.strip_prefix('#')?)
}

/// A built-in function, also under a name no program can write: `#cz`, and `#adjoint` and
/// `#control`, whose last argument is the call they change (`Parser::modified`).
pub fn is_builtin(name: &str) -> bool {
    BUILTINS.contains(&name) || matches!(name, "#adjoint" | "#control") || std_gate(name).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Idx {
    Whole,
    Lit(i64),
    Dynamic,
}

// Why a function cannot be called inside an `if` on a `Bit`: its body would run conditionally,
// and qxide's conditional blocks only record gates and `reset`.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Unconditional {
    Consume(String),
    ReturnsQuantum(Ty),
    Op(String),
    Calls(String),
}

impl Unconditional {
    pub(super) fn note(&self) -> String {
        match self {
            Unconditional::Consume(param) => msg::note_cond_consume(param),
            Unconditional::ReturnsQuantum(ty) => msg::note_cond_returns(ty.name()),
            Unconditional::Op(op) => msg::note_cond_op(op),
            Unconditional::Calls(callee) => msg::note_cond_calls(callee),
        }
    }
}

impl Unconditional {
    // Why `adjoint` and `control` cannot run the function.
    fn note_reversible(&self) -> String {
        match self {
            Unconditional::Consume(param) => msg::note_rev_consume(param),
            Unconditional::ReturnsQuantum(ty) => msg::note_rev_returns(ty.name()),
            Unconditional::Op(op) => msg::note_rev_op(op),
            Unconditional::Calls(callee) => msg::note_rev_calls(callee),
        }
    }
}

// Built-ins that have no inverse.
const NOT_REVERSIBLE: &[&str] = &["qubit", "qreg", "measure", "discard", "reset"];

// Built-ins that cannot run inside a conditional block.
const NOT_CONDITIONAL: &[&str] = &["qubit", "qreg", "measure", "discard", "println"];

#[derive(Default)]
struct Scan {
    op: Option<(Span, String)>,
    // The first built-in without an inverse.
    one_way: Option<(Span, String)>,
    calls: Vec<(String, Span)>,
    // The bodies of the lambdas written here, which run only when called.
    lambdas: Vec<Scan>,
}

fn scan_block(b: &Block, out: &mut Scan) {
    for s in &b.stmts {
        match s {
            Stmt::Decl { init, .. } => scan_expr(init, out),
            Stmt::Assign { value, .. } => scan_expr(value, out),
            Stmt::If(i) => scan_if(i, out),
            Stmt::For {
                start, end, body, ..
            } => {
                scan_expr(start, out);
                scan_expr(end, out);
                scan_block(body, out);
            }
            Stmt::Checked(b) => scan_block(b, out),
            Stmt::While { cond, body, .. } => {
                scan_expr(cond, out);
                scan_block(body, out);
            }
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    scan_expr(e, out);
                }
            }
            // Arrays are shared references, so a store may change the caller's data: a function
            // that stores into an array cannot run inside an `if` on a measured bit.
            Stmt::SetIndex {
                base,
                index,
                value,
                span,
                ..
            } => {
                if out.op.is_none() {
                    out.op = Some((*span, ARRAY_STORE.to_string()));
                }
                scan_expr(base, out);
                scan_expr(index, out);
                scan_expr(value, out);
            }
            // Structs are shared references too.
            Stmt::SetField {
                base, value, span, ..
            } => {
                if out.op.is_none() {
                    out.op = Some((*span, FIELD_STORE.to_string()));
                }
                scan_expr(base, out);
                scan_expr(value, out);
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                scan_expr(scrutinee, out);
                for a in arms {
                    scan_block(&a.body, out);
                }
            }
            Stmt::Expr(e) => scan_expr(e, out),
        }
    }
}

fn scan_if(i: &IfStmt, out: &mut Scan) {
    scan_expr(&i.cond, out);
    scan_block(&i.then, out);
    match &i.els {
        Some(Else::Block(b)) => scan_block(b, out),
        Some(Else::If(inner)) => scan_if(inner, out),
        None => {}
    }
}

fn scan_expr(e: &Expr, out: &mut Scan) {
    match &e.kind {
        ExprKind::Call { name, args } => {
            let n = name.name.as_str();
            if NOT_REVERSIBLE.contains(&n) && out.one_way.is_none() {
                out.one_way = Some((e.span, n.to_string()));
            }
            if NOT_CONDITIONAL.contains(&n) {
                if out.op.is_none() {
                    out.op = Some((e.span, n.to_string()));
                }
            } else if !BUILTINS.contains(&n) {
                out.calls.push((n.to_string(), e.span));
            }
            for a in args {
                scan_expr(a, out);
            }
        }
        ExprKind::Index { base, index } => {
            scan_expr(base, out);
            scan_expr(index, out);
        }
        ExprKind::Method { recv, args, name } => {
            // `List`, `Map` and `Random` are shared references: a method that changes one may
            // change the caller's data (any method of such a name counts, as types are unknown).
            if native::is_mutator(&name.name) && out.op.is_none() {
                out.op = Some((e.span, format!("x.{}(...)", name.name)));
            }
            // Resolved per method name by `conditional_safety`: the call may run any method
            // of that name (its receiver's type is not known here).
            out.calls.push((format!(".{}", name.name), e.span));
            scan_expr(recv, out);
            for a in args {
                scan_expr(a, out);
            }
        }
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => scan_expr(expr, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, out);
            scan_expr(rhs, out);
        }
        ExprKind::NewArray { dims: items, .. }
        | ExprKind::ArrayLit { elems: items, .. }
        | ExprKind::NewStruct { args: items, .. }
        | ExprKind::Variant { args: items, .. } => {
            for a in items {
                scan_expr(a, out);
            }
        }
        ExprKind::Field { recv, .. }
        | ExprKind::Try { expr: recv, .. }
        | ExprKind::NonNull { expr: recv }
        | ExprKind::Is { expr: recv, .. }
        | ExprKind::Copy { expr: recv, .. }
        | ExprKind::Inout { expr: recv } => scan_expr(recv, out),
        ExprKind::Null => {}
        ExprKind::Lambda { body, .. } => {
            let mut inner = Scan::default();
            scan_block(body, &mut inner);
            out.lambdas.push(inner);
        }
        ExprKind::Int(_)
        | ExprKind::Double(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Var(_) => {}
    }
}

// How array element and struct field stores are named in diagnostics.
pub(super) const ARRAY_STORE: &str = "a[i] = v";
pub(super) const FIELD_STORE: &str = "p.f = v";

impl Checker {
    // A greatest fixpoint over the call graph: a function is unconditional if it has a direct
    // reason or calls an unconditional function.
    pub(super) fn conditional_safety(&mut self, p: &Program) {
        let mut edges = Vec::new();
        // The lambdas of the program, as functions of made-up names.
        let mut bodies: Vec<String> = Vec::new();
        for f in &p.fns {
            let mut scan = Scan::default();
            scan_block(&f.body, &mut scan);
            let consume = f
                .params
                .iter()
                .find(|p| p.ty.is_quantum() && p.consume.is_some());
            let one_way = if let Some(p) = consume {
                Some((p.name.span, Unconditional::Consume(p.name.name.clone())))
            } else if f.ret.is_quantum() {
                Some((f.ret_span, Unconditional::ReturnsQuantum(f.ret)))
            } else {
                scan.one_way.map(|(at, op)| (at, Unconditional::Op(op)))
            };
            if let Some(d) = one_way {
                let name = f.name.name.clone();
                self.irreversible.entry(name).or_insert(d);
            }
            // Pure std functions (`std.math`) are plain build-time arithmetic.
            let direct =
                if f.name.name.starts_with("std.") && !pure::allowed_in_bit_if(&f.name.name) {
                    Some((f.name.span, Unconditional::Op(f.name.name.clone())))
                } else if let Some(p) = consume {
                    Some((p.name.span, Unconditional::Consume(p.name.name.clone())))
                } else if f.ret.is_quantum() {
                    Some((f.ret_span, Unconditional::ReturnsQuantum(f.ret)))
                } else {
                    scan.op.map(|(at, op)| (at, Unconditional::Op(op)))
                };
            if let Some(d) = direct {
                self.unconditional.entry(f.name.name.clone()).or_insert(d);
            }
            edges.push((f.name.name.clone(), scan.calls));
            let mut found = scan.lambdas;
            while let Some(mut l) = found.pop() {
                let name = format!("lambda:{}", bodies.len());
                if let Some((at, op)) = l.op {
                    let d = (at, Unconditional::Op(op));
                    self.unconditional.insert(name.clone(), d);
                }
                if let Some((at, op)) = l.one_way {
                    let d = (at, Unconditional::Op(op));
                    self.irreversible.insert(name.clone(), d);
                }
                found.append(&mut l.lambdas);
                edges.push((name.clone(), l.calls));
                bodies.push(name);
            }
        }
        // A method call `.m` stands for a call of every method named `m`.
        let mut by_method: HashMap<&str, Vec<&str>> = HashMap::new();
        for f in &p.fns {
            if let Some(m) = &f.method {
                by_method.entry(m).or_default().push(&f.name.name);
            }
        }
        // Which interface a lambda implements is not known yet: it may be any with one method.
        for i in &p.ifaces {
            let t = Ty::iface_named(&i.name.name);
            let own = |m: &&MethodSig| self.defaults.get(t, &m.name.name).is_none();
            let open: Vec<&MethodSig> = i.methods.iter().filter(own).collect();
            if let [m] = open.as_slice() {
                let all = by_method.entry(&m.name.name).or_default();
                all.extend(bodies.iter().map(String::as_str));
                // A call written in a measured `if` looks here (`iface_method`).
                let fns = self.method_fns.entry(m.name.name.clone()).or_default();
                fns.extend(bodies.iter().cloned());
            }
        }
        for (_, calls) in &mut edges {
            let all = std::mem::take(calls);
            for (callee, at) in all {
                match callee.strip_prefix('.') {
                    Some(m) => {
                        for f in by_method.get(m).into_iter().flatten() {
                            calls.push((f.to_string(), at));
                        }
                    }
                    None => calls.push((callee, at)),
                }
            }
        }
        propagate(&edges, &mut self.unconditional);
        propagate(&edges, &mut self.irreversible);
    }

    // A quantum variable this function (or the lambda being checked) owns and has not consumed
    // yet.
    pub(super) fn owned_live(&self, id: usize) -> bool {
        let v = &self.vars[id];
        let own = self.in_lambdas.last().is_none_or(|(first, _)| id >= *first);
        own && v.ty.is_quantum() && v.state == State::Live && v.borrowed.is_none()
    }

    // Reports consuming a borrowed parameter; the variable stays live so errors do not cascade.
    pub(super) fn borrowed_consumed(&mut self, id: usize, at: Span) -> bool {
        let Some(param) = self.vars[id].borrowed else {
            return false;
        };
        let name = self.vars[id].name.clone();
        self.err(Code::BorrowedConsume, at, msg::borrowed_consume(&name))
            .notes
            .push(note(param, msg::note_borrowed_here()));
        true
    }

    pub(super) fn states(&self) -> Vec<State> {
        self.vars.iter().map(|v| v.state).collect()
    }

    pub(super) fn restore(&mut self, states: &[State]) {
        for (v, s) in self.vars.iter_mut().zip(states) {
            v.state = *s;
        }
    }

    // Outer qubits consumed since the loop began (`Q0305`); reported once per use site.
    pub(super) fn consumed_in_loop(&mut self, before: &[State]) {
        let mut moved = Vec::new();
        for (id, s) in before.iter().enumerate() {
            let v = &self.vars[id];
            if let (State::Live, State::Consumed(at)) = (s, v.state) {
                if v.ty.is_quantum() {
                    moved.push((at, v.name.clone(), v.decl));
                }
            }
        }
        for (at, name, decl) in moved {
            let seen = self
                .errors
                .iter()
                .any(|d| d.code == Code::ConsumedInLoop && d.span == at);
            if !seen {
                self.err(Code::ConsumedInLoop, at, msg::consumed_in_loop(&name))
                    .notes
                    .push(note(decl, msg::note_declared_here()));
            }
        }
    }

    pub(super) fn is_qreg_var(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(n) => self
                .lookup(n)
                .is_some_and(|id| self.vars[id].ty == Ty::QReg),
            _ => false,
        }
    }

    pub(super) fn use_var(&mut self, id: usize, at: Span) {
        if let State::Consumed(where_) = self.vars[id].state {
            let name = self.vars[id].name.clone();
            self.err(Code::UseAfterConsume, at, msg::use_after_consume(&name))
                .notes
                .push(note(where_, msg::note_consumed_here()));
        }
    }

    // A gate or call operand stays in use until every argument has been evaluated.
    fn hold(&mut self, id: usize, at: Span) {
        if self.vars[id].state == State::Live {
            self.held.push((id, at));
        }
    }

    // Ends the holds taken since `mark`; an operand consumed meanwhile (by a later argument or
    // its own index) would reach the gate already measured.
    pub(super) fn release(&mut self, mark: usize) {
        let held: Vec<(usize, Span)> = self.held.drain(mark..).collect();
        let mut reported = Vec::new();
        for (id, at) in held {
            if let State::Consumed(where_) = self.vars[id].state {
                if reported.contains(&id) {
                    continue;
                }
                reported.push(id);
                let name = self.vars[id].name.clone();
                self.err(Code::UseAfterConsume, at, msg::use_after_consume(&name))
                    .notes
                    .push(note(where_, msg::note_consumed_here()));
            }
        }
    }

    // A quantum value that is only read (indexed, `len`) must live in a variable, or it is lost.
    pub(super) fn forbid_temp(&mut self, e: &Expr, ty: Ty) {
        if ty.is_quantum() && !matches!(e.kind, ExprKind::Var(_)) {
            self.err(Code::TempDropped, e.span, msg::temp_dropped());
        }
    }

    fn forbid_in_bit_if(&mut self, at: Span, op: &str) {
        if let Some(&cond) = self.bit_ifs.last() {
            self.err(Code::ForbiddenInBitIf, at, msg::forbidden_in_bit_if(op))
                .notes
                .push(note(cond, msg::note_bit_if_here()));
        }
    }

    // `a == b & c` on `boolean`: `&`, `|` and `^` bind tighter than `==` here and looser in Java, so
    // the same text would quietly mean something else. Parentheses are part of an operand's span.
    pub(super) fn bits_beside_equality(&mut self, e: &Expr, lhs: &Expr, rhs: &Expr) {
        let bare = |x: &Expr| match &x.kind {
            ExprKind::Binary { op, lhs: a, rhs: b } => {
                let bits = matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor);
                bits && x.span.start == a.span.start && x.span.end == b.span.end
            }
            _ => false,
        };
        if self.modern && (bare(lhs) || bare(rhs)) {
            self.err(Code::TypeMismatch, e.span, msg::bits_beside_equality())
                .help = Some(msg::help_bits_beside_equality());
        }
    }

    pub(super) fn builtin(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
        let n = name.name.as_str();
        match n {
            "qubit" => {
                self.forbid_in_bit_if(span, "qubit()");
                self.arity(name, args, 0, span);
                Ty::Qubit
            }
            "qreg" => {
                self.forbid_in_bit_if(span, "qreg()");
                if self.arity(name, args, 1, span) {
                    let t = self.expr(&args[0]);
                    self.expect_ty(args[0].span, Ty::Int, t);
                }
                Ty::QReg
            }
            "cx" | "ccx" => {
                let want = if n == "cx" { 2 } else { 3 };
                let mark = self.held.len();
                if self.arity(name, args, want, span) {
                    self.distinct_places(n, args);
                }
                self.release(mark);
                Ty::Void
            }
            "measure" | "discard" => {
                self.forbid_in_bit_if(span, n);
                if !self.arity(name, args, 1, span) {
                    return if n == "measure" { Ty::Error } else { Ty::Void };
                }
                let t = self.consume(&args[0], span, Ty::Qubit);
                match (n, t) {
                    ("discard", _) => Ty::Void,
                    (_, Ty::Qubit) => Ty::Bit,
                    (_, Ty::QReg) => Ty::BitReg,
                    _ => Ty::Error,
                }
            }
            "len" => {
                if self.arity(name, args, 1, span) {
                    let t = self.expr(&args[0]);
                    let t = self.used(args[0].span, t);
                    self.forbid_temp(&args[0], t);
                    let list = native::kind(t).is_some_and(|(k, _)| k == "List");
                    // `for x in xs` reads `len(#it)` of a hidden variable (`parser::for_stmt`).
                    let for_each = matches!(&args[0].kind, ExprKind::Var(n) if n.starts_with('#'));
                    if for_each && !list && !matches!(t, Ty::Array(_) | Ty::Error) {
                        self.err(
                            Code::TypeMismatch,
                            args[0].span,
                            msg::for_each_needs_collection(t.name()),
                        );
                        self.for_each_bad.insert(args[0].span.start);
                    } else if !list
                        && !matches!(
                            t,
                            Ty::QReg | Ty::BitReg | Ty::String | Ty::Array(_) | Ty::Error
                        )
                    {
                        self.err(
                            Code::TypeMismatch,
                            args[0].span,
                            msg::type_mismatch("QReg", t.name()),
                        );
                    }
                }
                self.length_ty()
            }
            "println" => {
                self.forbid_in_bit_if(span, "println");
                let Some(first) = args.first() else {
                    self.err(Code::PrintlnFormat, span, msg::println_format());
                    return Ty::Void;
                };
                let ExprKind::Str(pieces) = &first.kind else {
                    self.err(Code::PrintlnFormat, first.span, msg::println_format());
                    for a in args {
                        self.expr(a);
                    }
                    return Ty::Void;
                };
                let holes = pieces.iter().filter(|p| **p == FmtPiece::Hole).count();
                if holes != args.len() - 1 {
                    self.err(
                        Code::FormatArgCount,
                        first.span,
                        msg::format_arg_count(holes, args.len() - 1),
                    );
                }
                for a in &args[1..] {
                    let t = self.expr(a);
                    if self.param_op(a.span, &[t]) {
                        continue;
                    }
                    if !matches!(
                        t,
                        Ty::Int
                            | Ty::I32
                            | Ty::I16
                            | Ty::I8
                            | Ty::F32
                            | Ty::Double
                            | Ty::Boolean
                            | Ty::String
                            | Ty::Bit
                            | Ty::BitReg
                            | Ty::ShotInt
                            | Ty::ShotBinary
                            | Ty::Error
                    ) {
                        self.err(Code::NotPrintable, a.span, msg::not_printable(t.name()));
                    }
                }
                Ty::Void
            }
            "#adjoint" | "#control" => self.modified(args),
            _ if n.starts_with('#') => match std_gate(n) {
                Some(g) => self.gate(g, name, args, span),
                None => Ty::Error,
            },
            _ if ROTATIONS.contains(&n) => {
                let mark = self.held.len();
                if self.arity(name, args, 2, span) {
                    self.place(&args[0]);
                    let t = self.expr(&args[1]);
                    self.numeric(args[1].span, t);
                }
                self.release(mark);
                Ty::Void
            }
            _ => {
                debug_assert!(ONE_QUBIT_OPS.contains(&n));
                let mark = self.held.len();
                if self.arity(name, args, 1, span) {
                    self.place(&args[0]);
                }
                self.release(mark);
                Ty::Void
            }
        }
    }

    // The operands of a gate, which must be different qubits.
    fn distinct_places(&mut self, gate: &str, args: &[Expr]) {
        let places: Vec<_> = args.iter().map(|a| self.place(a)).collect();
        for j in 0..places.len() {
            for i in 0..j {
                if let (Some(a), Some(b)) = (places[i], places[j]) {
                    if overlaps(a, b) {
                        self.used_twice(gate, args[j].span, args[i].span);
                    }
                }
            }
        }
    }

    fn used_twice(&mut self, name: &str, at: Span, first: Span) {
        self.err(Code::DuplicateQubit, at, msg::duplicate_qubit(name))
            .notes
            .push(note(first, msg::note_first_use()));
    }

    // `cz(a, b)`, `cp(a, b, t)`: the qubits, then the angles.
    pub(super) fn gate(&mut self, g: StandardGate, name: &Ident, args: &[Expr], span: Span) -> Ty {
        let shown = Ident {
            name: g.name().to_string(),
            span: name.span,
        };
        let mark = self.held.len();
        if self.arity(&shown, args, g.num_qubits() + g.num_angles(), span) {
            let (qubits, angles) = args.split_at(g.num_qubits());
            self.distinct_places(g.name(), qubits);
            for a in angles {
                let t = self.expr(a);
                self.numeric(a.span, t);
            }
        }
        self.release(mark);
        Ty::Void
    }

    // `adjoint f(q)` and `control(c, r) f(q)`: the controls, then the call.
    fn modified(&mut self, args: &[Expr]) -> Ty {
        let Some((call, controls)) = args.split_last() else {
            return Ty::Error;
        };
        let mark = self.held.len();
        let mut passed = Vec::new();
        for c in controls {
            let whole = self.is_qreg_var(c);
            self.borrow(c, if whole { Ty::QReg } else { Ty::Qubit });
            self.not_passed(c, &passed);
            passed.extend(self.place_key(c).map(|k| (c.span, k)));
        }
        // The qubits of the call, also behind more modifiers, are not controls.
        let mut inner = call;
        while let ExprKind::Call { args, .. } | ExprKind::Method { args, .. } = &inner.kind {
            for a in args {
                self.not_passed(a, &passed);
            }
            match &inner.kind {
                ExprKind::Call { name, args } if name.name.starts_with('#') => match args.last() {
                    Some(e) => inner = e,
                    None => break,
                },
                _ => break,
            }
        }
        self.expr(call);
        self.release(mark);
        self.reversible(call);
        Ty::Void
    }

    fn not_passed(&mut self, e: &Expr, passed: &[(Span, (usize, Idx))]) {
        let Some(key) = self.place_key(e) else { return };
        if let Some(&(first, _)) = passed.iter().find(|(_, k)| overlaps(*k, key)) {
            self.used_twice("control", e.span, first);
        }
    }

    // Only gates, and functions that apply nothing else, can be inverted or controlled.
    fn reversible(&mut self, call: &Expr) {
        let (name, why) = match &call.kind {
            ExprKind::Call { name, .. } => {
                let n = name.name.as_str();
                let gate = is_builtin(n)
                    && !NOT_REVERSIBLE.contains(&n)
                    && !matches!(n, "len" | "println");
                if gate || self.inferred.renames.contains_key(&key(name.span)) {
                    return;
                }
                if !is_builtin(n) && !n.starts_with("std.") && !self.irreversible.contains_key(n) {
                    return;
                }
                (name, self.irreversible.get(n).cloned())
            }
            ExprKind::Method { name, .. } => {
                // The call may run any method of that name.
                let fns = self.method_fns.get(&name.name);
                let why = fns.and_then(|fs| fs.iter().find_map(|f| self.irreversible.get(f)));
                match why {
                    Some(w) => (name, Some(w.clone())),
                    None => return,
                }
            }
            _ => return,
        };
        let d = self.err(
            Code::NotReversible,
            call.span,
            msg::not_reversible(&name.name),
        );
        d.help = Some(msg::help_not_reversible());
        if let Some((at, why)) = why {
            d.notes.push(note(at, why.note_reversible()));
        }
    }

    // A borrowed gate operand: a `Qubit` variable or an element of a `QReg` variable.
    fn place(&mut self, e: &Expr) -> Option<(usize, Idx)> {
        match &e.kind {
            ExprKind::Var(name) => {
                if let Some(id) = self.lookup(name) {
                    if self.vars[id].ty == Ty::Qubit {
                        self.use_var(id, e.span);
                        self.hold(id, e.span);
                        return Some((id, Idx::Whole));
                    }
                }
            }
            ExprKind::Index { base, index } if self.is_qreg_var(base) => {
                let ExprKind::Var(name) = &base.kind else {
                    unreachable!()
                };
                let id = self.lookup(name)?;
                self.use_var(id, base.span);
                self.hold(id, base.span);
                let t = self.expr(index);
                self.expect_ty(index.span, Ty::Int, t);
                let idx = match index.kind {
                    ExprKind::Int(k) => Idx::Lit(k),
                    _ => Idx::Dynamic,
                };
                return Some((id, idx));
            }
            _ => {}
        }
        let t = self.expr(e);
        if t.is_quantum() {
            self.err(Code::PlaceRequired, e.span, msg::place_required());
        } else {
            self.expect_ty(e.span, Ty::Qubit, t);
        }
        None
    }

    // Argument for a borrowed parameter: a `Qubit`/`QReg` variable or a register element.
    pub(super) fn borrow(&mut self, e: &Expr, want: Ty) {
        match &e.kind {
            ExprKind::Var(name) => {
                if let Some(id) = self.lookup(name) {
                    let t = self.vars[id].ty;
                    if t.is_quantum() {
                        self.use_var(id, e.span);
                        self.hold(id, e.span);
                        self.expect_ty(e.span, want, t);
                        return;
                    }
                }
            }
            ExprKind::Index { base, .. } if want == Ty::Qubit && self.is_qreg_var(base) => {
                self.place(e);
                return;
            }
            _ => {}
        }
        let t = self.expr(e);
        if t == want {
            // A fresh qubit lent to a function would never be measured or discarded.
            self.err(Code::PlaceRequired, e.span, msg::borrow_place_required())
                .help = Some(msg::help_borrow_temp());
        } else {
            self.expect_ty(e.span, want, t);
        }
    }

    // The variable and element a quantum argument refers to, without side effects.
    pub(super) fn place_key(&self, e: &Expr) -> Option<(usize, Idx)> {
        match &e.kind {
            ExprKind::Var(n) => self
                .lookup(n)
                .filter(|&id| self.vars[id].ty.is_quantum())
                .map(|id| (id, Idx::Whole)),
            ExprKind::Index { base, index } => {
                let ExprKind::Var(n) = &base.kind else {
                    return None;
                };
                let id = self.lookup(n).filter(|&id| self.vars[id].ty == Ty::QReg)?;
                let idx = match index.kind {
                    ExprKind::Int(k) => Idx::Lit(k),
                    _ => Idx::Dynamic,
                };
                Some((id, idx))
            }
            _ => None,
        }
    }

    // A consumed operand of `measure`/`discard` or a `consume` argument: a whole `Qubit`/`QReg`
    // variable or a fresh value. `want` is the type reported for a classical operand.
    pub(super) fn consume(&mut self, e: &Expr, call: Span, want: Ty) -> Ty {
        match &e.kind {
            ExprKind::Var(name) => {
                if let Some(id) = self.lookup(name) {
                    if self.vars[id].ty.is_quantum() {
                        self.use_var(id, e.span);
                        if !self.borrowed_consumed(id, e.span) {
                            self.vars[id].state = State::Consumed(call);
                        }
                        return self.vars[id].ty;
                    }
                }
            }
            ExprKind::Index { base, .. } if self.is_qreg_var(base) => {
                self.expr(e);
                self.err(Code::PartialMove, e.span, msg::partial_move());
                return Ty::Error;
            }
            _ => {}
        }
        let t = self.expr(e);
        if !t.is_quantum() && t != Ty::Error {
            self.expect_ty(e.span, want, t);
            return Ty::Error;
        }
        t
    }
}

type Edges = [(String, Vec<(String, Span)>)];

// Marks every function that calls a marked one, recording the call that the sweep
// `until no change { for f in declaration order, if unmarked: mark at its first call to a
// marked function }` would record. Running that sweep takes one pass per link of a chain
// declared callers first, which is quadratic. Instead, each function's marking time
// (pass, declaration index) is computed with Dijkstra over reverse call edges: in pass q, the
// function at index e sees a callee marked at an earlier time, which is in pass q - 1 or
// before, or in pass q at a smaller index. Pass 0 holds the functions marked beforehand.
fn propagate(edges: &Edges, marked: &mut HashMap<String, (Span, Unconditional)>) {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let mut callers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (e, (_, calls)) in edges.iter().enumerate() {
        for (callee, _) in calls {
            callers.entry(callee.as_str()).or_default().push(e);
        }
    }
    let mut time: HashMap<&str, (usize, usize)> = HashMap::new();
    let mut heap = BinaryHeap::new();
    let reached = |name: &str, (pass, at): (usize, usize), heap: &mut BinaryHeap<_>| {
        for &e in callers.get(name).into_iter().flatten() {
            let q = match pass {
                0 => 1,
                _ if at < e => pass,
                _ => pass + 1,
            };
            heap.push(Reverse((q, e)));
        }
    };
    for (name, _) in edges {
        if marked.contains_key(name) && !time.contains_key(name.as_str()) {
            time.insert(name, (0, 0));
            reached(name, (0, 0), &mut heap);
        }
    }
    while let Some(Reverse(t)) = heap.pop() {
        let (name, calls) = &edges[t.1];
        if time.contains_key(name.as_str()) {
            continue;
        }
        let hit = calls
            .iter()
            .find(|(callee, _)| time.get(callee.as_str()).is_some_and(|&c| c < t));
        // The pushing callee was marked before `t`, so some call is always found.
        let Some((callee, at)) = hit else { continue };
        marked.insert(name.clone(), (*at, Unconditional::Calls(callee.clone())));
        time.insert(name, t);
        reached(name, t, &mut heap);
    }
}

// Whether two operands can be the same qubit: a whole variable overlaps any of its elements;
// dynamic indices are left to the runtime check.
pub(super) fn overlaps(a: (usize, Idx), b: (usize, Idx)) -> bool {
    a.0 == b.0
        && match (a.1, b.1) {
            (Idx::Whole, _) | (_, Idx::Whole) => true,
            (Idx::Lit(x), Idx::Lit(y)) => x == y,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sweep `propagate` replaces, kept as the reference for the differential test.
    fn sweep(edges: &Edges, marked: &mut HashMap<String, (Span, Unconditional)>) {
        loop {
            let mut changed = false;
            for (name, calls) in edges {
                if marked.contains_key(name) {
                    continue;
                }
                let hit = calls.iter().find(|(callee, _)| marked.contains_key(callee));
                if let Some((callee, at)) = hit {
                    let why = Unconditional::Calls(callee.clone());
                    marked.insert(name.clone(), (*at, why));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    #[test]
    fn propagate_records_what_the_sweep_records() {
        // Random call graphs with several callees per function, cycles, self-calls, duplicate
        // names, calls to undefined names, and both declaration orders.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % m) as usize
        };
        for round in 0..3000 {
            let names = 1 + next(12);
            let fns = 1 + next(16);
            let mut span = 0;
            let mut edges = Vec::new();
            for _ in 0..fns {
                let calls = (0..next(5))
                    .map(|_| {
                        span += 1;
                        // Names past `names` are never defined.
                        let at = Span {
                            start: span,
                            end: span,
                        };
                        (format!("f{}", next(names as u64 + 2)), at)
                    })
                    .collect();
                edges.push((format!("f{}", next(names as u64)), calls));
            }
            let mut direct = HashMap::new();
            for (name, _) in &edges {
                if next(4) == 0 {
                    let why = (Span::default(), Unconditional::Op("println".into()));
                    direct.entry(name.clone()).or_insert(why);
                }
            }
            let (mut want, mut got) = (direct.clone(), direct);
            sweep(&edges, &mut want);
            propagate(&edges, &mut got);
            assert_eq!(got, want, "round {round}: {edges:?}");
        }
    }
}
