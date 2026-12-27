// Elaboration: a tree-walking interpreter that runs `main` once and records one qxide Circuit.
// Assumes the program passed `check`; anything the checker rules out is still reported as a
// diagnostic here instead of panicking.

use std::collections::HashMap;
use std::rc::Rc;

use qxide::{Bit, Circuit, StandardGate};

use super::ast::*;
use super::diag::{Code, Diagnostic, Span};
use super::machine::{self, coerce, internal, Gate1, Machine, Rot, R};
use super::stdlib::Host;
use super::{msg, Limits};

// How a `BitReg` is printed: `{}` gives an array, `.toBinary()` and `.asInt()` give numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitsFmt {
    Array,
    Binary,
    Int,
}

#[derive(Debug, Clone)]
pub enum OutPiece {
    Text(String),
    Bit(Bit),
    Bits(Rc<[Bit]>, BitsFmt),
}

/// Bytes `piece` prints in any shot (bits print as single digits).
pub fn piece_bytes(piece: &OutPiece) -> u64 {
    match piece {
        OutPiece::Text(t) => t.len() as u64,
        OutPiece::Bit(_) => 1,
        OutPiece::Bits(v, fmt) => bits_bytes(v.len(), *fmt),
    }
}

fn bits_bytes(n: usize, fmt: BitsFmt) -> u64 {
    let n = n as u64;
    match fmt {
        // `[0, 1, 1]`
        BitsFmt::Array => (3 * n).max(2),
        // `0b110`
        BitsFmt::Binary => n.max(1) + 2,
        // Registers wider than 64 bits are rejected, so at most 20 digits.
        BitsFmt::Int => 20,
    }
}

/// Operation counts of the recorded circuit, for the simulation-work estimate in `sim_work`.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpCounts {
    // Gates, measurements and resets (what a state-vector shot applies to every amplitude).
    pub sim_ops: u64,
    // Column passes over the stabilizer tableau: one per Clifford gate, three per `sdg`, one per reset.
    pub row_passes: u64,
    // Measurements and resets (row reductions on the tableau).
    pub measures: u64,
}

pub struct Elaborated {
    pub circuit: Circuit,
    // What `int main()` returned: the process exit code of `qxide run` (0 for `void main()`).
    pub exit_code: u8,
    pub output: Vec<OutPiece>,
    // Every measurement result in order, i.e. the circuit's classical register `c[0..]`.
    pub measured: Vec<Bit>,
    // Physical qubit slots of `circuit` (the library reuses slots freed by `measure`).
    pub slots: usize,
    pub counts: OpCounts,
    // Upper bound of the length of `circuit.to_qasm()`, so `qxide qasm` can refuse before building it.
    pub qasm_bytes: u64,
    // What the run used of `Limits`, for measuring the defaults.
    #[cfg_attr(not(test), allow(dead_code))]
    pub usage: Usage,
}

/// Budgets an elaboration used, for measuring the defaults (src/lang/app_limits_tests.rs).
#[derive(Debug, Clone, Copy, Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct Usage {
    pub steps: u64,
    pub ops: u64,
    pub out_bytes: u64,
    pub cond_depth: usize,
}

// Registers share their storage, so reading a variable or indexing `r[i]` copies no qubit list (B-09).
//
// `repr(u8)` fixes the layout (the tag byte, then the payload at its alignment), which native code
// relies on to read values in place (src/lang/jit/layout.rs). The size is part of the step budget
// (`array::elem_bytes`), so it must not change.
#[derive(Debug, Clone)]
#[repr(u8)]
pub enum Value {
    Int(i64) = value_tag::INT,
    Double(f64) = value_tag::DOUBLE,
    Bool(bool) = value_tag::BOOL,
    Str(Rc<str>),
    Bit(Bit),
    Bits(Rc<[Bit]>),
    ShotView(BitsFmt, Rc<[Bit]>),
    Qubit(usize),
    QReg(Rc<[usize]>),
    // Shared and mutable, like a Java array reference (src/lang/array.rs).
    Array(super::array::ArrayRef) = value_tag::ARRAY,
    // Shared and mutable, like a Java object reference (src/lang/record.rs).
    Struct(Rc<super::record::StructVal>) = value_tag::STRUCT,
    // `List`, `Map` and `Random`: shared references (src/lang/native.rs).
    Native(Rc<super::native::NativeVal>) = value_tag::NATIVE,
    // Immutable: a variant tag and its payload (src/lang/record.rs).
    Enum(Rc<super::record::EnumVal>) = value_tag::ENUM,
    Unit = value_tag::UNIT,
    // An object of the traced heap (src/lang/heap), only in the frames of the `ir` engine.
    Obj(super::heap::Ref) = value_tag::OBJ,
    // A value struct inside an array of that heap, only there too.
    Part(super::heap::Part),
}

/// The tag bytes native code compares with.
pub mod value_tag {
    pub const INT: u8 = 0;
    pub const DOUBLE: u8 = 1;
    pub const BOOL: u8 = 2;
    pub const ARRAY: u8 = 32;
    pub const STRUCT: u8 = 33;
    pub const NATIVE: u8 = 34;
    pub const ENUM: u8 = 35;
    pub const UNIT: u8 = 36;
    pub const OBJ: u8 = 37;
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Value>() == 24);

enum Flow {
    Next,
    Return(Value),
    Break,
    Continue,
}

// Names borrow from the AST, so binding a variable or starting a loop iteration allocates nothing.
struct Frame<'p> {
    // (name, value, declared type)
    scopes: Vec<Vec<(&'p str, Value, Ty)>>,
    // The function's return type: what a failing `?` wraps its `Err` or `None` in.
    ret: Ty,
}

impl<'p> Frame<'p> {
    // Also returns how many variables were compared, which the step budget charges.
    fn get(&self, name: &str, at: Span) -> R<(Value, u64)> {
        let mut scanned = 0;
        for (n, v, _) in self.scopes.iter().rev().flat_map(|s| s.iter().rev()) {
            scanned += 1;
            if *n == name {
                return Ok((v.clone(), scanned));
            }
        }
        Err(Diagnostic::new(
            Code::UnknownVar,
            at,
            msg::unknown_var(name),
        ))
    }

    fn set(&mut self, name: &str, value: Value) -> u64 {
        let mut scanned = 0;
        for slot in self
            .scopes
            .iter_mut()
            .rev()
            .flat_map(|s| s.iter_mut().rev())
        {
            scanned += 1;
            if slot.0 == name {
                slot.1 = coerce(value, slot.2);
                break;
            }
        }
        scanned
    }

    fn bind(&mut self, name: &'p str, value: Value, ty: Ty) {
        self.scopes
            .last_mut()
            .expect("frame has a scope")
            .push((name, coerce(value, ty), ty));
    }
}

struct Interp<'p, 'h> {
    fns: HashMap<&'p str, &'p FnDecl>,
    // Method functions by (receiver type, method name), for calls on interface values.
    methods: HashMap<(Ty, &'p str), &'p FnDecl>,
    m: Machine<'h>,
    // The value a failing `?` returns: it unwinds to `call_fn` as an error, which returns it.
    unwind: Option<Value>,
}

/// Runs `main` once, recording its circuit. Std calls go to `host`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn elaborate(p: &Program, host: &mut dyn Host, limits: &Limits) -> R<Elaborated> {
    elaborate_call(p, "main", Vec::new(), host, limits).map(|(e, _)| e)
}

/// Runs the function `name` once with `args` and returns its circuit and return value, whose
/// `Bit`s refer to the circuit's measurements.
pub fn elaborate_call(
    p: &Program,
    name: &str,
    args: Vec<Value>,
    host: &mut dyn Host,
    limits: &Limits,
) -> R<(Elaborated, Value)> {
    let mut it = Interp {
        fns: p.fns.iter().map(|f| (f.name.name.as_str(), f)).collect(),
        methods: method_table(p),
        m: Machine::new(host, limits, super::record::Layouts::of(p)),
        unwind: None,
    };
    let f = *it.fns.get(name).ok_or_else(|| internal(Span::default()))?;
    let mut c = Circuit::new();
    // `main(String[] args)` receives the host's arguments.
    let args = if name == "main" && args.is_empty() && f.params.len() == 1 {
        vec![it.m.main_args(f.name.span)?]
    } else {
        args
    };
    let ret = it
        .call_fn(&mut c, f, args, f.name.span)
        .map_err(|d| it.m.stopped(d))?;
    Ok((it.m.finish(c), ret))
}

/// Method functions by (receiver type, method name): a method's first parameter is `this`.
pub fn method_table(p: &Program) -> HashMap<(Ty, &str), &FnDecl> {
    let table = p.dispatch();
    table.into_iter().map(|(k, i)| (k, &p.fns[i])).collect()
}

/// The run-time type of a struct or enum value, which picks the method an interface call runs.
pub fn dyn_type(v: &Value) -> Option<Ty> {
    match v {
        Value::Struct(s) => Some(Ty::Struct(s.ty)),
        Value::Enum(e) => Some(Ty::Enum(e.ty)),
        _ => None,
    }
}

impl<'p> Interp<'p, '_> {
    fn var(&mut self, f: &Frame<'p>, name: &str, at: Span) -> R<Value> {
        if let Some(v) = super::check::constant(name) {
            return Ok(Value::Double(v));
        }
        let (v, scanned) = f.get(name, at)?;
        self.m.charge(scanned, at)?;
        Ok(v)
    }

    fn call_fn(&mut self, c: &mut Circuit, f: &'p FnDecl, args: Vec<Value>, at: Span) -> R<Value> {
        self.m.enter_call(at)?;
        let mut frame = Frame {
            scopes: vec![f
                .params
                .iter()
                .zip(args)
                .map(|(p, v)| (p.name.name.as_str(), coerce(v, p.ty), p.ty))
                .collect()],
            ret: f.ret,
        };
        let flow = self.block(c, &mut frame, &f.body);
        self.m.leave_call();
        let flow = match (flow, self.unwind.take()) {
            (Err(_), Some(v)) => Flow::Return(v),
            (flow, _) => flow?,
        };
        match flow {
            Flow::Return(v) => Ok(coerce(v, f.ret)),
            Flow::Next if f.ret == Ty::Void => Ok(Value::Unit),
            Flow::Next => Err(Diagnostic::new(
                Code::NoReturn,
                f.body.close,
                msg::no_return(&f.name.name),
            )),
            // The checker only accepts `break` and `continue` inside a loop.
            Flow::Break | Flow::Continue => Err(internal(f.body.close)),
        }
    }

    fn block(&mut self, c: &mut Circuit, f: &mut Frame<'p>, b: &'p Block) -> R<Flow> {
        f.scopes.push(Vec::new());
        let r = self.block_inner(c, f, b);
        f.scopes.pop();
        r
    }

    fn block_inner(&mut self, c: &mut Circuit, f: &mut Frame<'p>, b: &'p Block) -> R<Flow> {
        for s in &b.stmts {
            match self.stmt(c, f, s)? {
                Flow::Next => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Next)
    }

    // Stack: a dispatcher like `expr`, so nested blocks only pay for the statement kind they use.
    fn stmt(&mut self, c: &mut Circuit, f: &mut Frame<'p>, s: &'p Stmt) -> R<Flow> {
        match s {
            Stmt::Decl { name, init, ty, .. } => self.decl(c, f, name, init, *ty),
            Stmt::Assign { name, value } => self.assign(c, f, name, value),
            Stmt::If(i) => self.if_stmt(c, f, i),
            Stmt::For {
                var,
                start,
                end,
                body,
            } => self.for_stmt(c, f, var, start, end, body),
            Stmt::Checked(b) => self.block(c, f, b),
            Stmt::While { cond, body, span } => self.while_stmt(c, f, cond, body, *span),
            Stmt::SetIndex {
                base,
                index,
                op,
                value,
                index_first,
                span,
            } => {
                let first = *index_first;
                self.set_index(c, f, (base, index, first), *op, value, *span)
            }
            Stmt::SetField {
                base,
                name,
                op,
                value,
                span,
            } => self.set_field(c, f, base, name, *op, value, *span),
            Stmt::Match {
                scrutinee,
                arms,
                span,
            } => self.match_stmt(c, f, scrutinee, arms, *span),
            Stmt::Break { .. } => Ok(Flow::Break),
            Stmt::Continue { .. } => Ok(Flow::Continue),
            Stmt::Return { value, .. } => self.return_stmt(c, f, value.as_ref()),
            Stmt::Expr(e) => self.expr(c, f, e).map(|_| Flow::Next),
        }
    }

    fn decl(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        name: &'p Ident,
        init: &'p Expr,
        ty: Option<Ty>,
    ) -> R<Flow> {
        let v = self.expr(c, f, init)?;
        // `var` is classical only, so the runtime value determines the slot type.
        let ty = ty.unwrap_or(match v {
            Value::Double(_) => Ty::Double,
            Value::Bool(_) => Ty::Boolean,
            Value::Str(_) => Ty::String,
            _ => Ty::Int,
        });
        f.bind(&name.name, v, ty);
        Ok(Flow::Next)
    }

    fn assign(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        name: &'p Ident,
        value: &'p Expr,
    ) -> R<Flow> {
        let v = self.expr(c, f, value)?;
        let scanned = f.set(&name.name, v);
        self.m.charge(scanned, name.span)?;
        Ok(Flow::Next)
    }

    fn for_stmt(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        var: &'p Ident,
        start: &'p Expr,
        end: &'p Expr,
        body: &'p Block,
    ) -> R<Flow> {
        let a = self.int(c, f, start)?;
        let b = self.int(c, f, end)?;
        for k in a..b {
            // An empty body still costs a step per iteration (B-01).
            self.m.charge(1, var.span)?;
            f.scopes
                .push(vec![(var.name.as_str(), Value::Int(k), Ty::Int)]);
            let r = self.block(c, f, body);
            f.scopes.pop();
            match r? {
                Flow::Next | Flow::Continue => {}
                Flow::Break => break,
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
        Ok(Flow::Next)
    }

    // `while cond { body }`: the condition is evaluated before every iteration; each iteration
    // that runs the body costs one step at the `while` keyword, like a `for` iteration.
    fn while_stmt(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        cond: &'p Expr,
        body: &'p Block,
        span: Span,
    ) -> R<Flow> {
        loop {
            match self.expr(c, f, cond)? {
                Value::Bool(true) => {}
                Value::Bool(false) => return Ok(Flow::Next),
                _ => return Err(internal(cond.span)),
            }
            self.m.charge(1, span)?;
            match self.block(c, f, body)? {
                Flow::Next | Flow::Continue => {}
                Flow::Break => return Ok(Flow::Next),
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
    }

    fn return_stmt(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        value: Option<&'p Expr>,
    ) -> R<Flow> {
        match value {
            Some(e) => self.expr(c, f, e).map(Flow::Return),
            None => Ok(Flow::Return(Value::Unit)),
        }
    }

    fn if_stmt(&mut self, c: &mut Circuit, f: &mut Frame<'p>, i: &'p IfStmt) -> R<Flow> {
        match self.expr(c, f, &i.cond)? {
            Value::Bool(true) => self.block(c, f, &i.then),
            Value::Bool(false) => match &i.els {
                Some(Else::Block(b)) => self.block(c, f, b),
                Some(Else::If(inner)) => self.if_stmt(c, f, inner),
                None => Ok(Flow::Next),
            },
            Value::Bit(bit) => self.if_bit(c, f, i, bit),
            _ => Err(internal(i.cond.span)),
        }
    }

    fn if_bit(&mut self, c: &mut Circuit, f: &mut Frame<'p>, i: &'p IfStmt, bit: Bit) -> R<Flow> {
        // Checker forbids `return` here, so the bodies always fall through.
        self.m.enter_bit_if(i.cond.span)?;
        let mut res = Ok(Flow::Next);
        c.if_one(bit, |c| res = self.block(c, f, &i.then));
        self.m.leave_bit_if();
        res?;
        if let Some(els) = &i.els {
            self.m.enter_bit_else(i.cond.span)?;
            let mut res = Ok(Flow::Next);
            c.if_zero(bit, |c| {
                res = match els {
                    Else::Block(b) => self.block(c, f, b),
                    Else::If(inner) => self.if_stmt(c, f, inner),
                }
            });
            self.m.leave_bit_if();
            res?;
        }
        Ok(Flow::Next)
    }

    fn int(&mut self, c: &mut Circuit, f: &mut Frame<'p>, e: &'p Expr) -> R<i64> {
        match self.expr(c, f, e)? {
            Value::Int(n) => Ok(n),
            _ => Err(internal(e.span)),
        }
    }

    // Stack: one small frame per nesting level (arms live in helpers) so 200 calls x 128 levels
    // fit in `STACK_SIZE` even unoptimized; an inline match here cost ~7 KiB per level at
    // opt-level 0.
    fn expr(&mut self, c: &mut Circuit, f: &mut Frame<'p>, e: &'p Expr) -> R<Value> {
        self.m.charge(1, e.span)?;
        match &e.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Double(v) => Ok(Value::Double(*v)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Str(pieces) => self.m.str_lit(pieces, e.span),
            ExprKind::Var(name) => self.var(f, name, e.span),
            ExprKind::Call { name, args } => self.call(c, f, name, args, e.span),
            ExprKind::Index { base, index } => self.index(c, f, base, index, e.span),
            ExprKind::Method { recv, name, args } => self.method(c, f, recv, name, args, e.span),
            ExprKind::Cast { ty, expr } => self.cast(c, f, ty, expr, e.span),
            ExprKind::Unary { op, expr } => self.unary(c, f, op, expr, e.span),
            ExprKind::Binary { op, lhs, rhs } => self.binary_expr(c, f, op, lhs, rhs, e.span),
            ExprKind::NewArray { ty, dims } => self.new_array(c, f, *ty, dims, e.span),
            ExprKind::ArrayLit { ty, elems } => self.array_lit(c, f, *ty, elems, e.span),
            ExprKind::NewStruct { ty, args } => self.new_struct(c, f, *ty, args, e.span),
            ExprKind::Variant { ty, name, args } => self.variant(c, f, *ty, name, args, e.span),
            ExprKind::Field { recv, name } => self.field(c, f, recv, name, e.span),
            ExprKind::Try { expr, .. } => self.try_expr(c, f, expr, e.span),
            // `values::lower` removes `inout` markers; an argument is its place.
            ExprKind::Inout { expr } => self.expr(c, f, expr),
            ExprKind::Lambda { .. } => Err(machine::internal(e.span)),
            ExprKind::Null => Ok(Value::Unit),
            // `mono` makes calls of these.
            ExprKind::Copy { .. } => Err(machine::internal(e.span)),
            ExprKind::Is { expr, ty, bind } => {
                let v = self.expr(c, f, expr)?;
                let yes = self.m.layouts().is(&v, *ty);
                if let Some(p) = bind {
                    let scanned = f.set(&p.name, if yes { v } else { Value::Unit });
                    self.m.charge(scanned, p.span)?;
                }
                Ok(Value::Bool(yes))
            }
            ExprKind::NonNull { expr } => machine::non_null(self.expr(c, f, expr)?, e.span),
        }
    }

    // `e?`: the `Ok`/`Some` payload, or the function returns `Err(error)`/`None` of its own
    // return type (through `unwind`; the checker rejects `?` inside an `if` on a measured bit).
    fn try_expr(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        inner: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, inner)?;
        let Value::Enum(e) = &v else {
            return Err(internal(span));
        };
        let layouts = self.m.layouts();
        let (ok, fail) = super::record::try_tags(&layouts, Ty::Enum(e.ty), f.ret)
            .ok_or_else(|| internal(span))?;
        let payload = e.fields.first().cloned();
        if e.tag == ok {
            return payload.ok_or_else(|| internal(span));
        }
        let out = self
            .m
            .new_enum(f.ret, fail, payload.into_iter().collect(), span)?;
        self.unwind = Some(out);
        Err(internal(span))
    }

    fn variant(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        ty: Ty,
        name: &'p Ident,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.expr(c, f, a)?);
        }
        let (tag, _) = self
            .m
            .layouts()
            .variant(ty, &name.name)
            .ok_or_else(|| internal(span))?;
        self.m.new_enum(ty, tag, vals, span)
    }

    // `match v { ... }`: the value once, then one step per arm tried (at its pattern) until one
    // matches; its bindings live in a scope around the arm's block.
    fn match_stmt(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        scrutinee: &'p Expr,
        arms: &'p [Arm],
        span: Span,
    ) -> R<Flow> {
        let v = self.expr(c, f, scrutinee)?;
        for arm in arms {
            let mut found = false;
            for p in arm.pat.choices() {
                self.m.charge(1, p.span)?;
                if self.pat_matches(&v, p)? {
                    found = true;
                    break;
                }
            }
            if !found {
                continue;
            }
            f.scopes.push(Vec::new());
            if let (PatKind::Variant { binds, .. }, Value::Enum(e)) = (&arm.pat.kind, &v) {
                let tys = self
                    .m
                    .layouts()
                    .payload(Ty::Enum(e.ty), e.tag)
                    .ok_or_else(|| internal(arm.pat.span))?;
                for (i, b) in binds.iter().enumerate() {
                    if b.name != "_" {
                        let field = e.fields.get(i).cloned();
                        let t = tys.get(i).copied();
                        let (Some(field), Some(t)) = (field, t) else {
                            f.scopes.pop();
                            return Err(internal(b.span));
                        };
                        f.bind(&b.name, field, t);
                    }
                }
            }
            let r = self.block(c, f, &arm.body);
            f.scopes.pop();
            return r;
        }
        Err(internal(span))
    }

    fn pat_matches(&mut self, v: &Value, p: &Pattern) -> R<bool> {
        Ok(match (&p.kind, v) {
            (PatKind::Wild, _) => true,
            (PatKind::Int(n), Value::Int(x)) => n == x,
            (PatKind::Bool(b), Value::Bool(x)) => b == x,
            (PatKind::Str(pieces), Value::Str(_)) => {
                let lit = self.m.str_lit(pieces, p.span)?;
                let eq = self.m.str_binary(BinOp::Eq, v.clone(), lit, p.span)?;
                matches!(eq, Value::Bool(true))
            }
            (PatKind::Variant { name, .. }, Value::Enum(e)) => {
                let (tag, _) = self
                    .m
                    .layouts()
                    .variant(Ty::Enum(e.ty), &name.name)
                    .ok_or_else(|| internal(p.span))?;
                tag == e.tag
            }
            _ => return Err(internal(p.span)),
        })
    }

    fn new_struct(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        ty: Ty,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.expr(c, f, a)?);
        }
        if let Ty::Native(_) = ty {
            return self.m.new_native(ty, vals, span);
        }
        self.m.new_struct(ty, vals, span)
    }

    fn field(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        recv: &'p Expr,
        name: &'p Ident,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, recv)?;
        let i = self.m.field_index(&v, &name.name, span)?;
        super::record::get_field(&v, i, span)
    }

    // `p.x = v`: the struct, then the value (like Java).
    #[allow(clippy::too_many_arguments)]
    fn set_field(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        base: &'p Expr,
        name: &'p Ident,
        op: Option<BinOp>,
        value: &'p Expr,
        span: Span,
    ) -> R<Flow> {
        let s = self.expr(c, f, base)?;
        let v = self.expr(c, f, value)?;
        let i = self.m.field_index(&s, &name.name, span)?;
        self.m.set_field(s, i, op, v, span)?;
        Ok(Flow::Next)
    }

    fn new_array(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        ty: Ty,
        dims: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let mut lens = Vec::with_capacity(dims.len());
        for d in dims {
            lens.push(self.int(c, f, d)?);
        }
        self.m.new_array(ty, &lens, span)
    }

    fn array_lit(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        ty: Option<Ty>,
        elems: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let ty = ty.ok_or_else(|| internal(span))?;
        let mut vals = Vec::with_capacity(elems.len());
        for e in elems {
            vals.push(self.expr(c, f, e)?);
        }
        self.m.array_lit(ty, vals, span)
    }

    // `a[i] = v`: the array, the index and the value are evaluated in that order (like Java).
    #[allow(clippy::too_many_arguments)]
    fn set_index(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        (base, index, index_first): (&'p Expr, &'p Expr, bool),
        op: Option<BinOp>,
        value: &'p Expr,
        span: Span,
    ) -> R<Flow> {
        let a = self.expr(c, f, base)?;
        let i = self.int(c, f, index)?;
        // `a[i] op= v` reads `a[i]` before it evaluates `v` (JLS 15.26.2). `v` calls nothing that
        // could change the element (`compound::lower`), so only the error of the read shows.
        if let (true, Value::Array(a)) = (index_first, &a) {
            machine::checked_index(i, a.borrow().len(), span)?;
        }
        let v = self.expr(c, f, value)?;
        self.m.set_index(a, i, op, v, span)?;
        Ok(Flow::Next)
    }

    fn index(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        base: &'p Expr,
        index: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let b = self.expr(c, f, base)?;
        let i = self.int(c, f, index)?;
        machine::index(b, i, span)
    }

    fn method(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        recv: &'p Expr,
        name: &'p Ident,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, recv)?;
        if let Value::Str(_) = v {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(self.expr(c, f, a)?);
            }
            return self.m.str_method(&name.name, v, vals, span);
        }
        if let Value::Native(_) = v {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(self.expr(c, f, a)?);
            }
            return self.m.native_method(&name.name, v, vals, span);
        }
        // A call on an interface value: the method of the value's own type.
        if let Some(t) = dyn_type(&v) {
            let func = *self
                .methods
                .get(&(t, name.name.as_str()))
                .ok_or_else(|| internal(span))?;
            let mut vals = Vec::with_capacity(args.len() + 1);
            vals.push(v);
            vals.extend(self.args(c, f, args)?);
            return self.call_user(c, func, vals, span);
        }
        machine::method(v, &name.name, span)
    }

    fn cast(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        ty: &Ty,
        expr: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, expr)?;
        self.m.cast(*ty, v, span)
    }

    fn unary(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        op: &UnOp,
        expr: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, expr)?;
        machine::unary(*op, v, span)
    }

    fn binary_expr(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        op: &BinOp,
        lhs: &'p Expr,
        rhs: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let l = self.expr(c, f, lhs)?;
        // Short-circuit like Rust.
        match (op, &l) {
            (BinOp::And, Value::Bool(false)) => return Ok(Value::Bool(false)),
            (BinOp::Or, Value::Bool(true)) => return Ok(Value::Bool(true)),
            _ => {}
        }
        let r = self.expr(c, f, rhs)?;
        if matches!(op, BinOp::Same | BinOp::NotSame) {
            return Ok(machine::same(*op, &l, &r));
        }
        if matches!(l, Value::Str(_)) || matches!(r, Value::Str(_)) {
            return self.m.str_binary(*op, l, r, span);
        }
        machine::binary(*op, l, r, span)
    }

    fn call(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        name: &'p Ident,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        if let Some(v) = self.builtin(c, f, name, args, span)? {
            return Ok(v);
        }
        let func = self.user_fn(name)?;
        let vals = self.args(c, f, args)?;
        self.call_user(c, func, vals, span)
    }

    fn user_fn(&self, name: &'p Ident) -> R<&'p FnDecl> {
        let n = name.name.as_str();
        self.fns
            .get(n)
            .copied()
            .ok_or_else(|| Diagnostic::new(Code::UnknownFn, name.span, msg::unknown_fn(n)))
    }

    fn args(&mut self, c: &mut Circuit, f: &mut Frame<'p>, args: &'p [Expr]) -> R<Vec<Value>> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.expr(c, f, a)?);
        }
        Ok(vals)
    }

    fn call_user(
        &mut self,
        c: &mut Circuit,
        func: &'p FnDecl,
        vals: Vec<Value>,
        span: Span,
    ) -> R<Value> {
        self.m.check_aliasing(&vals, &func.name.name, span)?;
        self.call_fn(c, func, vals, span)
    }

    // Stack: a dispatcher like `expr`; builtins nest (`len(measure(qreg(..)))`), so each one's
    // temporaries live in its own helper instead of one large frame per nesting level.
    #[inline(never)]
    fn builtin(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        name: &'p Ident,
        args: &'p [Expr],
        span: Span,
    ) -> R<Option<Value>> {
        let n = name.name.as_str();
        let v = match n {
            "qubit" => self.m.qubit(c, span),
            "qreg" => self.qreg(c, f, &args[0], span),
            "cx" => self.cx(c, f, args, span),
            "ccx" => self.ccx(c, f, args, span),
            "measure" => self.measure(c, f, &args[0], span),
            "discard" => self.discard(c, f, &args[0], span),
            "len" => self.len(c, f, &args[0], span),
            "println" => self.println(c, f, args, span),
            "#adjoint" | "#control" => self.modified(c, f, n, args, span),
            _ if super::check::ROTATIONS.contains(&n) => self.rotation(c, f, n, args, span),
            _ if super::check::ONE_QUBIT_OPS.contains(&n) => self.one_qubit(c, f, n, args, span),
            _ if n.starts_with("std.") => self.std_call(c, f, n, args, span),
            _ => match super::check::std_gate(n) {
                Some(g) => self.std_gate(c, f, g, args, span),
                None => return Ok(None),
            },
        };
        v.map(Some)
    }

    fn qreg(&mut self, c: &mut Circuit, f: &mut Frame<'p>, size: &'p Expr, span: Span) -> R<Value> {
        let k = self.int(c, f, size)?;
        self.m.qreg(c, k, size.span, span)
    }

    fn cx(&mut self, c: &mut Circuit, f: &mut Frame<'p>, args: &'p [Expr], span: Span) -> R<Value> {
        let [a, b] = [self.place(c, f, &args[0])?, self.place(c, f, &args[1])?];
        self.m.cx(c, a, b, span)
    }

    fn ccx(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let idx = [
            self.place(c, f, &args[0])?,
            self.place(c, f, &args[1])?,
            self.place(c, f, &args[2])?,
        ];
        self.m.ccx(c, idx, span)
    }

    fn measure(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        arg: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, arg)?;
        self.m.measure(c, v, span)
    }

    fn discard(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        arg: &'p Expr,
        span: Span,
    ) -> R<Value> {
        let v = self.expr(c, f, arg)?;
        self.m.discard(v, span)
    }

    fn len(&mut self, c: &mut Circuit, f: &mut Frame<'p>, arg: &'p Expr, span: Span) -> R<Value> {
        let v = self.expr(c, f, arg)?;
        self.m.len(v, span)
    }

    fn println(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let ExprKind::Str(pieces) = &args[0].kind else {
            return Err(internal(span));
        };
        let values = self.args(c, f, &args[1..])?;
        self.m.print(pieces, values, span)
    }

    fn rotation(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        n: &str,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let i = self.place(c, f, &args[0])?;
        let angle = self.expr(c, f, &args[1])?;
        let rot = Rot::from_name(n).ok_or_else(|| internal(span))?;
        self.m.rotation(c, rot, i, angle, args[1].span, span)
    }

    fn one_qubit(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        n: &str,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let i = self.place(c, f, &args[0])?;
        let g = Gate1::from_name(n).ok_or_else(|| internal(span))?;
        self.m.one_qubit(c, g, i, span)
    }

    fn std_gate(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        g: StandardGate,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let (qubits, angles) = args.split_at(g.num_qubits());
        let mut idx = Vec::with_capacity(qubits.len());
        for q in qubits {
            idx.push(self.place(c, f, q)?);
        }
        let mut vals = Vec::with_capacity(angles.len());
        for a in angles {
            vals.push((self.expr(c, f, a)?, a.span));
        }
        self.m.std_gate(c, g, &idx, &vals, span)
    }

    // `adjoint f(q)`, `control(c) f(q)`: the controls, then the call.
    fn modified(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        n: &str,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let planned = self.plan_modified(c, f, n, args, span)?;
        self.perform(c, planned)
    }

    fn plan_modified(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        n: &str,
        args: &'p [Expr],
        span: Span,
    ) -> R<Planned<'p>> {
        let (call, controls) = args.split_last().ok_or_else(|| internal(span))?;
        let controls = self.args(c, f, controls)?;
        Ok(Planned::Modified {
            adjoint: n == "#adjoint",
            controls,
            call: Box::new(self.plan(c, f, call)?),
            span,
        })
    }

    // Evaluates the arguments of the call `e`. They run outside the inverted or controlled part.
    fn plan(&mut self, c: &mut Circuit, f: &mut Frame<'p>, e: &'p Expr) -> R<Planned<'p>> {
        self.m.charge(1, e.span)?;
        let span = e.span;
        let (name, args) = match &e.kind {
            ExprKind::Call { name, args } => (name, args),
            ExprKind::Method { recv, name, args } => {
                let v = self.expr(c, f, recv)?;
                let func = dyn_type(&v)
                    .and_then(|t| self.methods.get(&(t, name.name.as_str())).copied())
                    .ok_or_else(|| internal(span))?;
                let mut vals = vec![v];
                vals.extend(self.args(c, f, args)?);
                return Ok(Planned::User { func, vals, span });
            }
            _ => return Err(internal(span)),
        };
        let n = name.name.as_str();
        if matches!(n, "#adjoint" | "#control") {
            return self.plan_modified(c, f, n, args, span);
        }
        let gate = super::check::std_gate(n).or_else(|| {
            let old = super::check::BUILTINS.contains(&n);
            StandardGate::from_name(n).filter(|_| old)
        });
        let Some(gate) = gate else {
            let func = self.user_fn(name)?;
            let vals = self.args(c, f, args)?;
            return Ok(Planned::User { func, vals, span });
        };
        let (qubits, angles) = args.split_at(gate.num_qubits());
        let mut idx = Vec::with_capacity(qubits.len());
        for q in qubits {
            idx.push(self.place(c, f, q)?);
        }
        let mut vals = Vec::with_capacity(angles.len());
        for a in angles {
            vals.push((self.expr(c, f, a)?, a.span));
        }
        Ok(Planned::Gate {
            gate,
            idx,
            angles: vals,
            span,
        })
    }

    fn perform(&mut self, c: &mut Circuit, p: Planned<'p>) -> R<Value> {
        match p {
            Planned::User { func, vals, span } => self.call_user(c, func, vals, span),
            Planned::Gate {
                gate,
                idx,
                mut angles,
                span,
            } => match (gate.name(), &idx[..]) {
                ("cx", &[a, b]) => self.m.cx(c, a, b, span),
                ("ccx", &[a, b, t]) => self.m.ccx(c, [a, b, t], span),
                (n, &[q]) => {
                    if let Some(g) = Gate1::from_name(n) {
                        return self.m.one_qubit(c, g, q, span);
                    }
                    match (Rot::from_name(n), angles.pop()) {
                        (Some(rot), Some((v, at))) => self.m.rotation(c, rot, q, v, at, span),
                        (_, last) => {
                            angles.extend(last);
                            self.m.std_gate(c, gate, &idx, &angles, span)
                        }
                    }
                }
                _ => self.m.std_gate(c, gate, &idx, &angles, span),
            },
            Planned::Modified {
                adjoint,
                controls,
                call,
                span,
            } => {
                let region = self.m.open_region(&controls, span)?;
                let mut res = Ok(());
                region.record(c, adjoint, |c| {
                    let done = self.perform(c, *call);
                    res = done.and_then(|_| self.m.charge_region(&region, span));
                });
                self.m.close_region(region);
                res.map(|()| Value::Unit)
            }
        }
    }

    // `std.fs.readString(p)`: evaluates the arguments and lets the host run the effect.
    fn std_call(
        &mut self,
        c: &mut Circuit,
        f: &mut Frame<'p>,
        n: &str,
        args: &'p [Expr],
        span: Span,
    ) -> R<Value> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            let v = self.expr(c, f, a)?;
            vals.push(self.m.std_arg(v, a.span)?);
        }
        self.m.std_call(n, vals, span)
    }

    fn place(&mut self, c: &mut Circuit, f: &mut Frame<'p>, e: &'p Expr) -> R<usize> {
        match self.expr(c, f, e)? {
            Value::Qubit(i) => Ok(i),
            _ => Err(internal(e.span)),
        }
    }
}

// A call under `adjoint` or `control` whose arguments are evaluated.
enum Planned<'p> {
    Gate {
        gate: StandardGate,
        idx: Vec<usize>,
        angles: Vec<(Value, Span)>,
        span: Span,
    },
    User {
        func: &'p FnDecl,
        vals: Vec<Value>,
        span: Span,
    },
    Modified {
        adjoint: bool,
        controls: Vec<Value>,
        call: Box<Planned<'p>>,
        span: Span,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    // A checker/interpreter mismatch must not masquerade as a user error such as Q0311.
    #[test]
    fn internal_errors_have_their_own_code() {
        let d = internal(Span::default());
        assert_eq!(d.code, Code::Internal);
        assert_eq!(d.code.as_str(), "Q0412");
    }
}
