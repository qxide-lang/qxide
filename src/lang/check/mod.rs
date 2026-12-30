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

mod calls;
mod exprs;
mod generics;
mod qubits;
mod stmts;
mod types;

use exprs::made_by;
use generics::{mentions, unify, IfaceMethod};
pub use qubits::{is_builtin, std_gate, BUILTINS, ONE_QUBIT_OPS, ROTATIONS};
use qubits::{overlaps, Idx, Unconditional, ARRAY_STORE, FIELD_STORE};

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

// What `call_sig` needs to know about the function being called.
struct Callee {
    params: Vec<(Ty, bool)>,
    ret: Ty,
    tparams: Vec<Ty>,
    bounds: Vec<Option<Ty>>,
    // Why it cannot run inside an `if` on a `Bit`, if it cannot.
    uncond: Option<(Span, Unconditional)>,
}

// The type parameters and the field types of a struct.
type StructShape = (Vec<Ty>, Vec<Ty>);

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
    // Functions `adjoint` and `control` cannot run, and why.
    irreversible: HashMap<String, (Span, Unconditional)>,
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
            irreversible: HashMap::new(),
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

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .copied()
            .find(|&id| self.vars[id].name == name)
    }
}

fn note(span: Span, message: String) -> super::diag::Note {
    super::diag::Note {
        span: Some(span),
        message,
    }
}
