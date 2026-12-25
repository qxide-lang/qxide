// Static checker: names, types, linear qubit ownership, and `if`-on-`Bit` restrictions.
// Flow-sensitive over the AST; reports every error it finds instead of stopping at the first.

use std::collections::{HashMap, HashSet};

use super::ast::*;
use super::diag::{Code, Diagnostic, Span};
use super::msg;
use super::names;
use super::native;
use super::pure;
use super::{aliases, constants, features, lambdas, numbers, values};

pub const BUILTINS: &[&str] = &[
    "qubit", "qreg", "h", "x", "z", "s", "sdg", "t", "tdg", "reset", "rx", "ry", "rz", "cx", "ccx",
    "measure", "discard", "len", "println",
];

pub const ONE_QUBIT_OPS: &[&str] = &["h", "x", "z", "s", "sdg", "t", "tdg", "reset"];

pub const ROTATIONS: &[&str] = &["rx", "ry", "rz"];

// Built-in `double` constants; their names cannot be declared or assigned.
pub const CONSTANTS: &[(&str, f64)] = &[("PI", std::f64::consts::PI)];

pub fn constant(name: &str) -> Option<f64> {
    CONSTANTS.iter().find(|(n, _)| *n == name).map(|&(_, v)| v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Live,
    Consumed(Span),
}

struct Var {
    name: String,
    ty: Ty,
    mutable: bool,
    decl: Span,
    state: State,
    // Number of enclosing `if`-on-`Bit` bodies at the declaration.
    bit_if_depth: usize,
    // A quantum parameter without `consume`: usable by gates, never consumed by the callee.
    borrowed: Option<Span>,
}

struct Sig {
    // (type, `consume`)
    params: Vec<(Ty, bool)>,
    ret: Ty,
    // Type parameters of a generic function (inferred from the arguments at each call).
    tparams: Vec<Ty>,
    // The interface each type parameter must implement (`<T extends Shape>`).
    bounds: Vec<Option<Ty>>,
}

// A method an interface requires: name, parameter types with `consume`, return type.
#[derive(Clone)]
struct IfaceMethod {
    name: String,
    params: Vec<(Ty, bool)>,
    ret: Ty,
    // It has a body in this interface or one above it.
    default: bool,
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

/// How the checker resolved a method call `v.m(...)` on a struct, enum, interface or bounded
/// type parameter, for monomorphization.
#[derive(Debug, Clone)]
pub enum MethodCall {
    /// The method function `Type.m` of a struct or enum (a generic one takes the receiver's type
    /// arguments, recorded in `Inferred::calls`).
    Static(String),
    /// On a value of this bounded type parameter: static or dynamic once the type is known.
    Bound(Ty),
    /// On an interface value: dispatched on the run-time type.
    Dynamic,
}

/// What type inference chose for generic code, keyed by expression span (`start`, `end`), for
/// monomorphization (src/lang/mono.rs): the instance a `new`/variant expression creates, and the
/// type arguments of each call of a generic function, in the callee's parameter order. Types may
/// mention the type parameters of the enclosing generic function.
#[derive(Debug, Default)]
pub struct Inferred {
    pub types: HashMap<(usize, usize), Ty>,
    pub calls: HashMap<(usize, usize), Vec<Ty>>,
    pub methods: HashMap<(usize, usize), MethodCall>,
    /// Calls and method calls written with a deprecated alias (src/lang/names.rs): the span of
    /// the called name and its canonical name, for `names::rename`.
    pub renames: HashMap<(usize, usize), String>,
    /// `Q0801` warnings for those aliases, one per call site.
    pub warnings: Vec<Diagnostic>,
    /// With `--experimental value-semantics`: the type of every checked expression (by span)
    /// and of every declared variable (by the span of its name), for `values::check`.
    pub values: Option<values::Types>,
    /// Types in the functions of the 2026 edition, for `numbers::lower`.
    pub numbers: numbers::Types,
    /// Names that stand for a constant: the `Program::consts` no variable hides.
    pub consts: constants::Uses,
    pub lambdas: lambdas::Lambdas,
    /// Uses of `T?` variables that cannot be `null` there, by span.
    pub nonnull: HashSet<(usize, usize)>,
    /// Reads of stored values that a value struct may need a copy of.
    pub copies: super::copies::Copies,
}

type LambdaKey = ((usize, usize), Vec<Ty>);
type LambdaResult = (Option<Ty>, Vec<Diagnostic>);

fn key(s: Span) -> (usize, usize) {
    (s.start, s.end)
}

// A classical type, possibly inside arrays (what a type argument must be).
fn shape_ok(mut t: Ty) -> bool {
    while let Some(e) = t.elem() {
        t = e;
    }
    t.is_element()
}

// The type a lambda `x -> new T(...)` returns.
fn made_by(e: &Expr) -> Option<Ty> {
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

// Does type parameter `p` occur in `t`?
fn mentions(t: Ty, p: Ty) -> bool {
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
fn unify(pat: Ty, act: Ty, map: &mut HashMap<Ty, Ty>) {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Idx {
    Whole,
    Lit(i64),
    Dynamic,
}

// Why a function cannot be called inside an `if` on a `Bit`: its body would run conditionally,
// and qxide's conditional blocks only record gates and `reset`.
#[derive(Clone, Debug, PartialEq)]
enum Unconditional {
    Consume(String),
    ReturnsQuantum(Ty),
    Op(String),
    Calls(String),
}

impl Unconditional {
    fn note(&self) -> String {
        match self {
            Unconditional::Consume(param) => msg::note_cond_consume(param),
            Unconditional::ReturnsQuantum(ty) => msg::note_cond_returns(ty.name()),
            Unconditional::Op(op) => msg::note_cond_op(op),
            Unconditional::Calls(callee) => msg::note_cond_calls(callee),
        }
    }
}

// What `call_sig` needs to know about the function being called.
struct Callee {
    params: Vec<(Ty, bool)>,
    ret: Ty,
    tparams: Vec<Ty>,
    bounds: Vec<Option<Ty>>,
    // Why it cannot run inside an `if` on a `Bit`, if it cannot.
    uncond: Option<(Span, Unconditional)>,
}

// Built-ins that cannot run inside a conditional block.
const NOT_CONDITIONAL: &[&str] = &["qubit", "qreg", "measure", "discard", "println"];

// The type parameters and the field types of a struct.
type StructShape = (Vec<Ty>, Vec<Ty>);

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

#[derive(Default)]
struct Scan {
    op: Option<(Span, String)>,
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
const ARRAY_STORE: &str = "a[i] = v";
const FIELD_STORE: &str = "p.f = v";

// An enclosing `for` or `while`, for `break` and `continue`.
struct Loop {
    // Variable states when the loop was entered.
    before: Vec<State>,
    // `bit_ifs.len()` and `scopes.len()` at the loop.
    bit_ifs: usize,
    scopes: usize,
    // Some `break` leaves this loop.
    breaks: bool,
}

struct Checker {
    fns: HashMap<String, Sig>,
    // Fields of every struct: types in declaration order, and by name.
    structs: HashMap<Ty, (Vec<Ty>, HashMap<String, Ty>)>,
    // Variants of every enum in declaration order: (name, payload types).
    enums: HashMap<Ty, Vec<(String, Vec<Ty>)>>,
    // Type parameters of each generic struct and enum, keyed by the generic (base) type; the
    // tables above hold their fields with these parameters, substituted per instance.
    gparams: HashMap<Ty, Vec<Ty>>,
    // Every declared struct and enum type.
    declared: HashSet<Ty>,
    // The methods of every interface (keyed by the generic base; its parameters are in
    // `gparams`).
    ifaces: HashMap<Ty, Vec<IfaceMethod>>,
    // The interfaces each struct and enum implements (keyed by the generic base; they may
    // mention its type parameters).
    impls: HashMap<Ty, Vec<Ty>>,
    // The interfaces above each interface (keyed by the base; they may mention its parameters).
    iface_above: HashMap<Ty, Vec<Ty>>,
    // The methods each type takes from its interfaces, and those of two it cannot choose from.
    defaults: Defaults,
    unclear: HashSet<(Ty, String)>,
    // Bounds of the type parameters of the function being checked.
    bounds: HashMap<Ty, Ty>,
    // Method functions by method name: `len` -> [`Vec2.len`, ...].
    method_fns: HashMap<String, Vec<String>>,
    // The type the next expression is expected to have (a declaration, assignment, return,
    // argument or store), so `Option.None` can take its type arguments from it.
    hint: Option<Ty>,
    inferred: Inferred,
    // Functions that cannot run inside an `if` on a `Bit`, with the first reason found.
    unconditional: HashMap<String, (Span, Unconditional)>,
    vars: Vec<Var>,
    scopes: Vec<Vec<usize>>,
    // Condition spans of the enclosing `if`-on-`Bit` statements.
    bit_ifs: Vec<Span>,
    // The prelude's `Result` and `Option` (not a program's own types of those names).
    prelude: HashSet<Ty>,
    // Collections of `for x in xs` loops already reported as not iterable (by span start).
    for_each_bad: HashSet<usize>,
    // Qubits lent to calls whose arguments are still being checked, as (variable, use site).
    held: Vec<(usize, Span)>,
    loops: Vec<Loop>,
    ret: Ty,
    errors: Vec<Diagnostic>,
    // The function being checked is written in the 2026 edition.
    modern: bool,
    // The lambdas around the current expression: the first variable that is their own, their
    // span. Variables captured (with a use) and assigned in the function, by index.
    in_lambdas: Vec<(usize, (usize, usize))>,
    // Type parameters and field types of every struct, where structs can be `Map` keys.
    key_structs: Option<HashMap<Ty, StructShape>>,
    // `T?` variables known not to be `null` here.
    narrow: HashSet<usize>,
    // `class` types (generic ones by their base).
    classes: HashSet<Ty>,
    // Value structs (generic ones by their base).
    values: HashSet<Ty>,
    // The classes above each class, nearest first.
    above: HashMap<Ty, Vec<Ty>>,
    // Variables an `instanceof` declares.
    patterns: HashSet<usize>,
    // The variables of `for x in xs`.
    each: HashSet<usize>,
    // The type expected of the call being checked.
    ret_hint: Option<Ty>,
    captured: Vec<(usize, Span)>,
    assigned: HashSet<usize>,
    // `Program::consts`, and the qualified names of the constants, which are no functions to call.
    consts: constants::Uses,
    constant_fns: HashSet<String>,
    // Values of the `int` literals of its body, by span: they may initialize a `short` or `byte`.
    ints: HashMap<(usize, usize), i64>,
    // The next lambda is checked only to learn what it returns (`lambda_result`).
    asked: bool,
    // Inside such a lambda: nothing found there is final.
    trying: bool,
    // The types returned so far by the innermost lambda, if it was asked for them.
    returned: Option<Vec<Ty>>,
    // What asked lambdas return, by span and parameter types, and the errors in them. Without
    // it, each level of nested lambdas would double the work.
    results: HashMap<LambdaKey, LambdaResult>,
}

/// `require_main: false` checks a library module, which has no `main`.
// Only the debug-build re-check of the monomorphized program calls it.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub fn check_with(p: &Program, require_main: bool) -> Vec<Diagnostic> {
    check_infer(p, require_main).0
}

/// The recursion rules for declared types (`Q0227`) on a monomorphized program, whose instances
/// are ordinary declarations: `Wrap<Shape>` may contain itself where `Wrap<T>` does not.
pub fn type_cycles(p: &Program) -> Vec<Diagnostic> {
    let mut c = Checker::new();
    c.struct_decls(p);
    c.errors.retain(|d| d.code == Code::BadFieldType);
    c.errors.sort_by_key(|d| (d.span.start, d.code.as_str()));
    c.errors
}

/// Checks the program and returns what inference chose for its generic code.
pub fn check_infer(p: &Program, require_main: bool) -> (Vec<Diagnostic>, Inferred) {
    let mut c = Checker::new();
    if features::value_semantics() {
        c.inferred.values = Some(values::Types::default());
    }
    c.prelude = p
        .enums
        .iter()
        .filter(|e| e.prelude)
        .map(|e| Ty::enum_named(&e.name.name))
        .collect();
    c.consts = p.consts.clone();
    let constants = p.fns.iter().filter(|f| f.constant);
    c.constant_fns = constants.map(|f| f.name.name.clone()).collect();
    c.above = p.ancestors();
    c.defaults = p.defaults();
    c.struct_decls(p);
    c.signatures(p, require_main);
    c.inheritance(p);
    c.conformance(p);
    c.conditional_safety(p);
    for (i, f) in p.fns.iter().enumerate() {
        if let Some(v) = &mut c.inferred.values {
            v.current = i;
        }
        c.function(f);
    }
    // The ownership rules of value semantics need a well-typed program.
    if let Some(types) = &c.inferred.values {
        if c.errors.is_empty() {
            let (errors, warnings) = values::check(p, types);
            c.errors = errors;
            c.inferred.warnings.extend(warnings);
        }
    }
    if c.errors.is_empty() {
        let found = aliases::check(p, &c.inferred.numbers.exprs, &c.inferred.copies);
        c.inferred.warnings.extend(found);
    }
    c.errors.sort_by_key(|d| (d.span.start, d.code.as_str()));
    (c.errors, c.inferred)
}

impl Checker {
    fn new() -> Self {
        Checker {
            fns: HashMap::new(),
            structs: HashMap::new(),
            enums: HashMap::new(),
            gparams: HashMap::new(),
            declared: HashSet::new(),
            ifaces: HashMap::new(),
            impls: HashMap::new(),
            iface_above: HashMap::new(),
            defaults: Defaults::default(),
            unclear: HashSet::new(),
            bounds: HashMap::new(),
            method_fns: HashMap::new(),
            hint: None,
            inferred: Inferred::default(),
            unconditional: HashMap::new(),
            vars: Vec::new(),
            scopes: Vec::new(),
            bit_ifs: Vec::new(),
            prelude: HashSet::new(),
            for_each_bad: HashSet::new(),
            held: Vec::new(),
            loops: Vec::new(),
            ret: Ty::Void,
            errors: Vec::new(),
            modern: false,
            consts: HashMap::new(),
            constant_fns: HashSet::new(),
            in_lambdas: Vec::new(),
            key_structs: None,
            narrow: HashSet::new(),
            classes: HashSet::new(),
            values: HashSet::new(),
            above: HashMap::new(),
            patterns: HashSet::new(),
            each: HashSet::new(),
            ret_hint: None,
            captured: Vec::new(),
            assigned: HashSet::new(),
            ints: HashMap::new(),
            asked: false,
            trying: false,
            returned: None,
            results: HashMap::new(),
        }
    }

    fn err(&mut self, code: Code, span: Span, message: String) -> &mut Diagnostic {
        self.errors.push(Diagnostic::new(code, span, message));
        self.errors.last_mut().unwrap()
    }

    // `name` is a deprecated alias of `new` (`qualified` for a standard function): warns once
    // per call site and returns the name to check the call as.
    fn deprecated(&mut self, name: &Ident, new: &str, qualified: Option<String>) -> Ident {
        let k = key(name.span);
        let target = qualified.unwrap_or_else(|| new.to_string());
        if self.inferred.renames.insert(k, target).is_none() {
            let old = name.name.rsplit('.').next().unwrap_or(&name.name);
            self.inferred.warnings.push(Diagnostic::new(
                Code::Deprecated,
                name.span,
                msg::deprecated_name(old, new),
            ));
        }
        Ident {
            name: new.to_string(),
            span: name.span,
        }
    }

    // Struct names are unique, fields are unique and of build-time classical types, and no
    // struct contains itself (directly or through arrays): there is no `null` to end a chain.
    fn struct_decls(&mut self, p: &Program) {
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

    // Interface names share the namespace of struct and enum names; each interface's methods
    // are distinct and of valid types. Then the interfaces each struct and enum claims to
    // implement (`Q0232` for a type that is not an interface).
    fn iface_decls<'p>(&mut self, p: &'p Program, mut names: HashSet<&'p str>) {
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
    fn iface_methods(&self, t: Ty) -> Option<Vec<IfaceMethod>> {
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
    fn open_methods(&self, t: Ty) -> Option<Vec<IfaceMethod>> {
        let mut all = self.iface_methods(t)?;
        all.retain(|m| !m.default);
        Some(all)
    }

    // Whether a value of type `t` may be used where the interface `want` is expected: `t` is
    // that interface, a struct or enum that implements it, or a type parameter bounded by it.
    fn implements(&self, t: Ty, want: Ty) -> bool {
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
    fn seen_as(&self, t: Ty, want: Ty) -> Ty {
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

    // Whether `l == r` compares references: two that can be the same object, or `null`.
    fn references(&self, l: Ty, r: Ty) -> bool {
        if !features::classes() || (l.opt().is_none() && r.opt().is_none()) {
            let object = |t| self.is_class(t) || matches!(t, Ty::Iface(_));
            if !features::classes() || !object(l) || !object(r) {
                return false;
            }
        }
        let (a, b) = (l.opt().unwrap_or(l), r.opt().unwrap_or(r));
        a == Ty::Error || b == Ty::Error || self.implements(a, b) || self.implements(b, a)
    }

    fn is_value(&self, t: Ty) -> bool {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        matches!(t, Ty::Struct(_)) && self.values.contains(&base)
    }

    // Records that `e`, of type `ty`, reads something stored, if `t` may be a value struct.
    fn copied(&mut self, e: &Expr, t: Ty, ty: Ty) {
        if features::classes() && (matches!(t, Ty::Param(_)) || self.is_value(t)) {
            self.inferred.copies.exprs.insert(numbers::key(e), ty);
        }
    }

    // Whether storing to a field of `e` changes only a copy: `f().x = 1`, `xs.get(0).pos.x = 1`,
    // `for x in xs { x.y = 1; }`.
    fn is_copy(&self, e: &Expr) -> bool {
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

    fn is_class(&self, t: Ty) -> bool {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        matches!(t, Ty::Struct(_)) && self.classes.contains(&base)
    }

    // The type of a value that is used: a `T?` must be tested first (`Q0236`).
    fn used(&mut self, at: Span, t: Ty) -> Ty {
        if t.opt().is_none() {
            return t;
        }
        self.err(Code::NullableUse, at, msg::maybe_null(t.name()))
            .help = Some(msg::help_maybe_null());
        Ty::Error
    }

    // The variables a condition shows not to be `null`: where it is true, and where it is false.
    fn null_facts(&self, cond: &Expr) -> (Vec<usize>, Vec<usize>) {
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

    // Whether `new T[n]` can fill elements of type `t`: interface values have no default, and
    // neither has a struct with such a field or an enum whose first variant holds one.
    fn has_default(&self, t: Ty, depth: usize) -> bool {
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
    fn method_fn(&self, t: Ty, name: &str) -> Option<String> {
        let base = t.generic_args().map_or(t, |(b, _)| b);
        let above = self.above.get(&base).into_iter().flatten().copied();
        std::iter::once(base)
            .chain(above)
            .map(|c| format!("{}.{name}", c.name()))
            .find(|f| self.fns.contains_key(f))
    }

    // Whether a class below `t` replaces the method `name`, or takes another default for it.
    fn replaced(&self, t: Ty, name: &str) -> bool {
        let of = |t: Ty| self.defaults.get(t, name).map(|m| (&m.func, m.iface));
        self.above.iter().any(|(c, above)| {
            above.contains(&t)
                && (self.fns.contains_key(&format!("{}.{name}", c.name())) || of(*c) != of(t))
        })
    }

    // `extends`: a class above, without cycles, whose replaced methods keep their signatures.
    fn inheritance(&mut self, p: &Program) {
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
    fn may_be(&mut self, at: Span, from: Ty, to: Ty) -> bool {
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

    // Every struct and enum has each method of the interfaces it implements, with the same
    // parameter types, `consume` markers and return type (`Q0232`).
    fn conformance(&mut self, p: &Program) {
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

    fn signatures(&mut self, p: &Program, require_main: bool) {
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

    // A greatest fixpoint over the call graph: a function is unconditional if it has a direct
    // reason or calls an unconditional function.
    fn conditional_safety(&mut self, p: &Program) {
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
    }

    fn function(&mut self, f: &FnDecl) {
        self.modern = f.modern;
        self.narrow.clear();
        self.patterns.clear();
        self.each.clear();
        self.ints.clear();
        self.results.clear();
        features::with_edition(f.modern, || {
            if f.constant {
                self.constant_decl(f);
            }
            self.function_body(f)
        });
    }

    // `final T NAME = value;` at the top level: a number, `boolean` or `String` made of literals,
    // operators and other constants.
    fn constant_decl(&mut self, f: &FnDecl) {
        if !f.ret.is_numeric() && !matches!(f.ret, Ty::Boolean | Ty::String) {
            let text = msg::constant_type(f.ret.name());
            self.err(Code::BadConst, f.ret_span, text);
        }
        if f.name.name == "main" {
            self.err(Code::BadConst, f.name.span, msg::constant_main());
        }
        if let Some(at) = constants::init(f).and_then(|e| self.not_constant(e)) {
            self.err(Code::BadConst, at, msg::not_constant());
        }
    }

    // The first part of `e` that is not constant.
    fn not_constant(&self, e: &Expr) -> Option<Span> {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Double(_) | ExprKind::Bool(_) | ExprKind::Str(_) => None,
            // Anything else named here is reported as unknown.
            ExprKind::Var(_) => None,
            ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => self.not_constant(expr),
            ExprKind::Binary { lhs, rhs, .. } => {
                self.not_constant(lhs).or_else(|| self.not_constant(rhs))
            }
            _ => Some(e.span),
        }
    }

    // The type of lengths and positions: `int` in either edition.
    fn length_ty(&self) -> Ty {
        if self.modern {
            Ty::I32
        } else {
            Ty::Int
        }
    }

    // The type arithmetic on `l` and `r` is done in. The first edition knows only 64-bit numbers.
    fn promoted(&self, l: Ty, r: Ty) -> Ty {
        match numbers::promote(l, r) {
            t if self.modern => t,
            Ty::F32 | Ty::Double => Ty::Double,
            _ => Ty::Int,
        }
    }

    fn function_body(&mut self, f: &FnDecl) {
        self.vars.clear();
        self.loops.clear();
        self.scopes = vec![Vec::new()];
        self.ret = f.ret;
        self.bounds.clear();
        if let Some(sig) = self.fns.get(&f.name.name) {
            for (p, b) in sig.tparams.iter().zip(&sig.bounds) {
                if let Some(b) = b {
                    self.bounds.insert(*p, *b);
                }
            }
        }
        for (i, p) in f.params.iter().enumerate() {
            if self.scopes[0]
                .iter()
                .any(|&id| self.vars[id].name == p.name.name)
            {
                self.err(
                    Code::Duplicate,
                    p.name.span,
                    msg::duplicate_def(&p.name.name),
                );
            }
            if p.ty == Ty::Void {
                self.err(Code::TypeMismatch, p.ty_span, msg::void_variable());
            }
            let ty = if p.ty == Ty::Void || !self.array_ty_ok(p.ty, p.ty_span) {
                Ty::Error
            } else {
                p.ty
            };
            // A method's `this` cannot be reassigned.
            self.declare(&p.name, ty, i > 0 || f.method.is_none());
            if ty.is_quantum() && p.consume.is_none() {
                self.vars.last_mut().unwrap().borrowed = Some(p.name.span);
            }
        }
        self.array_ty_ok(f.ret, f.ret_span);
        let diverges = self.block(&f.body);
        if !diverges {
            // `consume` parameters live in the outermost scope, which `block` does not check.
            let leaked: Vec<usize> = self.scopes[0]
                .iter()
                .copied()
                .filter(|&id| self.owned_live(id))
                .collect();
            for id in leaked {
                let (decl, name) = (self.vars[id].decl, self.vars[id].name.clone());
                self.err(Code::NeverConsumed, decl, msg::never_consumed(&name))
                    .notes
                    .push(note(f.body.close, msg::note_scope_ends()));
            }
        }
        for (id, at) in std::mem::take(&mut self.captured) {
            if self.assigned.contains(&id) {
                let text = msg::lambda_reassigned(&self.vars[id].name);
                self.err(Code::BadLambda, at, text);
            }
        }
        self.assigned.clear();
        if !diverges && !matches!(f.ret, Ty::Void | Ty::Error) {
            self.err(
                Code::MissingReturn,
                f.body.close,
                msg::missing_return(&f.name.name, f.ret.name()),
            );
        }
    }

    // A quantum variable this function (or the lambda being checked) owns and has not consumed
    // yet.
    fn owned_live(&self, id: usize) -> bool {
        let v = &self.vars[id];
        let own = self.in_lambdas.last().is_none_or(|(first, _)| id >= *first);
        own && v.ty.is_quantum() && v.state == State::Live && v.borrowed.is_none()
    }

    // Reports consuming a borrowed parameter; the variable stays live so errors do not cascade.
    fn borrowed_consumed(&mut self, id: usize, at: Span) -> bool {
        let Some(param) = self.vars[id].borrowed else {
            return false;
        };
        let name = self.vars[id].name.clone();
        self.err(Code::BorrowedConsume, at, msg::borrowed_consume(&name))
            .notes
            .push(note(param, msg::note_borrowed_here()));
        true
    }

    fn declare(&mut self, name: &Ident, ty: Ty, mutable: bool) {
        if constant(&name.name).is_some() {
            self.err(
                Code::BuiltinRedefined,
                name.span,
                msg::constant_redefined(&name.name),
            )
            .help = Some(msg::help_constant_redefined());
        }
        if let Some(v) = &mut self.inferred.values {
            v.vars
                .insert((v.current, name.span.start, name.span.end), ty);
        }
        if features::classes() && (matches!(ty, Ty::Param(_)) || self.is_value(ty)) {
            let key = (name.span.start, name.span.end);
            self.inferred.copies.binds.insert(key, ty);
        }
        self.vars.push(Var {
            name: name.name.clone(),
            ty,
            mutable,
            decl: name.span,
            state: State::Live,
            bit_if_depth: self.bit_ifs.len(),
            borrowed: None,
        });
        let id = self.vars.len() - 1;
        self.scopes.last_mut().unwrap().push(id);
    }

    // Records a use of the variable `id` in every lambda it is outside of.
    fn capture(&mut self, id: usize, name: &str, at: Span) {
        let ty = self.vars[id].ty;
        for (first, key) in &self.in_lambdas {
            if id >= *first {
                continue;
            }
            let l = self.inferred.lambdas.entry(*key).or_default();
            if !l.captures.iter().any(|(n, ..)| n == name) {
                l.captures.push((name.to_string(), ty, at));
            }
            l.uses.insert((at.start, at.end));
            self.captured.push((id, at));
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
    fn lambda_result(&mut self, e: &Expr, iface: Ty, params: Vec<Ty>) -> LambdaResult {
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

    // The type that holds every value of the types `all`, one of which it is, or its `T?`.
    fn common_type(&self, all: &[Ty]) -> Option<Ty> {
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

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .copied()
            .find(|&id| self.vars[id].name == name)
    }

    fn states(&self) -> Vec<State> {
        self.vars.iter().map(|v| v.state).collect()
    }

    fn restore(&mut self, states: &[State]) {
        for (v, s) in self.vars.iter_mut().zip(states) {
            v.state = *s;
        }
    }

    /// Returns true when every path through the block ends in `return`.
    fn block(&mut self, b: &Block) -> bool {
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

    // Outer qubits consumed since the loop began (`Q0305`); reported once per use site.
    fn consumed_in_loop(&mut self, before: &[State]) {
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

    fn is_qreg_var(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(n) => self
                .lookup(n)
                .is_some_and(|id| self.vars[id].ty == Ty::QReg),
            _ => false,
        }
    }

    fn use_var(&mut self, id: usize, at: Span) {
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
    fn release(&mut self, mark: usize) {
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

    fn expect_ty(&mut self, at: Span, want: Ty, found: Ty) {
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
    fn narrows(&self, slot: Ty, found: Ty) -> bool {
        self.modern
            && ((slot.is_int() && found.is_int())
                || (slot == Ty::F32 && matches!(found, Ty::F32 | Ty::Double)))
    }

    // A quantum value that is only read (indexed, `len`) must live in a variable, or it is lost.
    fn forbid_temp(&mut self, e: &Expr, ty: Ty) {
        if ty.is_quantum() && !matches!(e.kind, ExprKind::Var(_)) {
            self.err(Code::TempDropped, e.span, msg::temp_dropped());
        }
    }

    // Operand of arithmetic or an ordering comparison; reports and returns false otherwise.
    fn numeric(&mut self, at: Span, t: Ty) -> bool {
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

    fn forbid_in_bit_if(&mut self, at: Span, op: &str) {
        if let Some(&cond) = self.bit_ifs.last() {
            self.err(Code::ForbiddenInBitIf, at, msg::forbidden_in_bit_if(op))
                .notes
                .push(note(cond, msg::note_bit_if_here()));
        }
    }

    // `expr` with an expected type (only the outermost expression sees it).
    fn expr_hint(&mut self, e: &Expr, hint: Ty) -> Ty {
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

    // The first type inside `t` that `.copy()` cannot copy yet (`values::lower` writes the
    // copy): qubits, interfaces, `Random`, and enums holding values that can change. `None` if
    // all of `t` can be copied. A type parameter passes: each instance is checked again after
    // monomorphization with its own type.
    fn uncopyable(&self, t: Ty, seen: &mut Vec<Ty>) -> Option<Ty> {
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

    // A value of a type parameter can only be moved; any other operation is `Q0230`.
    fn param_op(&mut self, at: Span, tys: &[Ty]) -> bool {
        let Some(p) = tys.iter().find(|t| matches!(t, Ty::Param(_))) else {
            return false;
        };
        self.err(Code::TypeArgs, at, msg::type_param_op(p.name()));
        true
    }

    fn expr(&mut self, e: &Expr) -> Ty {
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

    // `a == b & c` on `boolean`: `&`, `|` and `^` bind tighter than `==` here and looser in Java, so
    // the same text would quietly mean something else. Parentheses are part of an operand's span.
    fn bits_beside_equality(&mut self, e: &Expr, lhs: &Expr, rhs: &Expr) {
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

    // The right operand of `&&`/`||` may be skipped at run time, like a one-armed `if`.
    // Arrays hold build-time classical values only (`Q0225`); reported once at the type.
    fn array_ty_ok(&mut self, t: Ty, span: Span) -> bool {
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

    // Type arguments of a generic type (the right number, of classical types), and no generic
    // type without them; reported once at the type (`Q0230`).
    fn generic_ok(&mut self, t: Ty, span: Span) -> bool {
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

    fn type_arg_ok(&mut self, a: Ty, span: Span) -> bool {
        let inner = a.innermost();
        if !inner.is_element() || a == Ty::null() {
            self.err(Code::TypeArgs, span, msg::bad_type_arg(a.name()));
            return false;
        }
        self.generic_ok(a, span)
    }

    // The type parameters of a generic declaration: distinct, and not named like a type.
    fn type_params(&mut self, params: &[Ident], types: &HashSet<&str>) -> Vec<Ty> {
        let mut seen = HashSet::new();
        for p in params {
            if !seen.insert(p.name.as_str()) || types.contains(p.name.as_str()) {
                self.err(Code::Duplicate, p.span, msg::duplicate_def(&p.name));
            }
        }
        params.iter().map(|p| Ty::param_named(&p.name)).collect()
    }

    // An instance's generic type and the substitution of its type arguments.
    fn inst(&self, t: Ty) -> Option<(Ty, HashMap<Ty, Ty>)> {
        let (base, args) = t.generic_args()?;
        let params = self.gparams.get(&base)?;
        Some((base, params.iter().copied().zip(args).collect()))
    }

    // Whether `k` can be a `Map` key: a value that compares by value, an enum without payloads or a
    // struct of them.
    fn key_ok(&self, k: Ty) -> bool {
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
    fn field_types(&self, t: Ty) -> Option<Vec<Ty>> {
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

    fn field_named(&self, t: Ty, name: &str) -> Option<Ty> {
        if let Some((_, by_name)) = self.structs.get(&t) {
            return by_name.get(name).copied();
        }
        let (base, map) = self.inst(t)?;
        let f = *self.structs.get(&base)?.1.get(name)?;
        Some(f.subst(&|p| map.get(&p).copied()))
    }

    // Variants of an enum (or enum instance): (name, payload types).
    // An enum none of whose variants holds values.
    fn plain_enum(&self, t: Ty) -> bool {
        let variants = self.variants_of(t);
        variants.is_some_and(|v| v.iter().all(|(_, tys)| tys.is_empty()))
    }

    fn variants_of(&self, t: Ty) -> Option<Vec<(String, Vec<Ty>)>> {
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

    // `new Pair(1, "a")` or `Option.Some(5)` of a generic type `base`: the type arguments come
    // from the expected type, then from the values in order (`fields` mention the parameters).
    // A value whose field type is already known gets it as its own expected type, so
    // `Tree.Node(Tree.Leaf, 1, Tree.Leaf)` works inside out.
    fn infer(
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

    // The type `p.f` has, or `Q0226`.
    fn field_ty(&mut self, t: Ty, name: &Ident) -> Ty {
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
    fn try_shape(&self, t: Ty) -> Option<(&'static str, Ty, Option<Ty>)> {
        let (base, _) = t.generic_args()?;
        let vs = self.variants_of(t)?;
        let shape: Vec<(&str, usize)> = vs.iter().map(|(n, f)| (n.as_str(), f.len())).collect();
        match (base.name(), shape.as_slice()) {
            ("Result", [("Ok", 1), ("Err", 1)]) => Some(("Result", vs[0].1[0], Some(vs[1].1[0]))),
            ("Option", [("None", 0), ("Some", 1)]) => Some(("Option", vs[1].1[0], None)),
            _ => None,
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

    // `xs.add(1)`, `m.get("a")`, `rng.nextInt(6)`: methods of the built-in types.
    fn native_method(&mut self, t: Ty, name: &Ident, args: &[Expr], span: Span) -> Ty {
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
    fn string_method(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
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

    fn arity(&mut self, name: &Ident, args: &[Expr], want: usize, span: Span) -> bool {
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
    fn user_method(&mut self, t: Ty, at: Span, name: &Ident, args: &[Expr], span: Span) -> Ty {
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
    fn iface_method(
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

    fn call(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
        let n = name.name.as_str();
        if BUILTINS.contains(&n) {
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

    fn builtin(&mut self, name: &Ident, args: &[Expr], span: Span) -> Ty {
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
                    let places: Vec<_> = args.iter().map(|a| self.place(a)).collect();
                    for j in 0..places.len() {
                        for i in 0..j {
                            if let (Some(a), Some(b)) = (places[i], places[j]) {
                                if overlaps(a, b) {
                                    self.err(
                                        Code::DuplicateQubit,
                                        args[j].span,
                                        msg::duplicate_qubit(n),
                                    )
                                    .notes
                                    .push(note(args[i].span, msg::note_first_use()));
                                }
                            }
                        }
                    }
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
    fn borrow(&mut self, e: &Expr, want: Ty) {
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
    fn place_key(&self, e: &Expr) -> Option<(usize, Idx)> {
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
    fn consume(&mut self, e: &Expr, call: Span, want: Ty) -> Ty {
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

fn overlaps(a: (usize, Idx), b: (usize, Idx)) -> bool {
    a.0 == b.0
        && match (a.1, b.1) {
            (Idx::Whole, _) | (_, Idx::Whole) => true,
            (Idx::Lit(x), Idx::Lit(y)) => x == y,
            _ => false,
        }
}

fn note(span: Span, message: String) -> super::diag::Note {
    super::diag::Note {
        span: Some(span),
        message,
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
