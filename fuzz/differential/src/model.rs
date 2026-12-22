//! The programs the generator makes, their source text, and a second implementation of what they
//! mean: Java's rules for numbers and evaluation order (JLS 5 and 15), value structs as in C#.
//! It shares no code with `src/lang`, so it also finds mistakes that all engines have in common.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Bool,
    /// The struct or class with this index.
    Rec(usize),
    Arr(Box<Ty>),
}

impl Ty {
    pub fn is_int(&self) -> bool {
        matches!(self, Ty::I8 | Ty::I16 | Ty::I32 | Ty::I64)
    }

    pub fn is_num(&self) -> bool {
        self.is_int() || matches!(self, Ty::F32 | Ty::F64)
    }

    fn bits(&self) -> u32 {
        match self {
            Ty::I8 => 8,
            Ty::I16 => 16,
            Ty::I32 => 32,
            _ => 64,
        }
    }
}

/// Java's binary numeric promotion.
pub fn promote(a: &Ty, b: &Ty) -> Ty {
    for t in [Ty::F64, Ty::F32, Ty::I64] {
        if *a == t || *b == t {
            return t;
        }
    }
    Ty::I32
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    UShr,
    And,
    Or,
    Xor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
}

impl Op {
    pub const ARITH: [Op; 5] = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Rem];
    pub const BITS: [Op; 3] = [Op::And, Op::Or, Op::Xor];
    pub const SHIFTS: [Op; 3] = [Op::Shl, Op::Shr, Op::UShr];
    pub const COMPARE: [Op; 6] = [Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge];

    pub fn is_shift(self) -> bool {
        Op::SHIFTS.contains(&self)
    }

    fn text(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::Rem => "%",
            Op::Shl => "<<",
            Op::Shr => ">>",
            Op::UShr => ">>>",
            Op::And => "&",
            Op::Or => "|",
            Op::Xor => "^",
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::AndAnd => "&&",
            Op::OrOr => "||",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub ty: Ty,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Var(String),
    Neg(Box<Expr>),
    BitNot(Box<Expr>),
    Not(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
    Cast(Box<Expr>),
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Len(Box<Expr>),
    /// The function by its index; a method's receiver is the first argument.
    Call(usize, Vec<Expr>),
    New(Vec<Expr>),
    /// `new T[n]`
    NewArr(usize),
    ArrLit(Vec<Expr>),
    /// `fill(n, i -> e)`; `e` uses no variables.
    Fill(usize, Box<Expr>),
    /// `std.math` on `double`s (and `wrapping*` on `long`s).
    Math(&'static str, Vec<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Decl(String, Expr, Ty),
    /// The place is a `Var`, `Field` or `Index`.
    Set(Expr, Option<Op>, Expr),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    /// `for v in 0..n`
    For(String, Expr, Vec<Stmt>),
    /// `for v in xs`
    Each(String, Expr, Vec<Stmt>),
    Checked(Vec<Stmt>),
    Expr(Expr),
    Return(Expr),
    Break,
    Continue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fun {
    pub name: String,
    /// The struct or class it is a method of; `this` is then the first parameter.
    pub owner: Option<usize>,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub name: String,
    pub class: bool,
    pub parent: Option<usize>,
    /// The parent's first.
    pub fields: Vec<(String, Ty)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub recs: Vec<Rec>,
    pub funs: Vec<Fun>,
    /// `println` of these calls, each made `rounds` times with `r` as the round.
    pub main: Vec<Expr>,
    pub rounds: i64,
}

// ---- text ----

impl Program {
    pub fn ty(&self, t: &Ty) -> String {
        match t {
            Ty::I8 => "byte".into(),
            Ty::I16 => "short".into(),
            Ty::I32 => "int".into(),
            Ty::I64 => "long".into(),
            Ty::F32 => "float".into(),
            Ty::F64 => "double".into(),
            Ty::Bool => "boolean".into(),
            Ty::Rec(r) => self.recs[*r].name.clone(),
            Ty::Arr(e) => format!("{}[]", self.ty(e)),
        }
    }

    pub fn source(&self) -> String {
        let mut s = String::from("import std.math;\n");
        for (i, r) in self.recs.iter().enumerate() {
            let kind = if r.class { "class" } else { "struct" };
            let _ = write!(s, "{kind} {}", r.name);
            let mut own = 0;
            if let Some(p) = r.parent {
                let _ = write!(s, " extends {}", self.recs[p].name);
                own = self.recs[p].fields.len();
            }
            s.push_str(" {\n");
            for (n, t) in &r.fields[own..] {
                let _ = writeln!(s, "    {} {n};", self.ty(t));
            }
            for f in self.funs.iter().filter(|f| f.owner == Some(i)) {
                self.fun(&mut s, f, 1);
            }
            s.push_str("}\n");
        }
        for f in self.funs.iter().filter(|f| f.owner.is_none()) {
            self.fun(&mut s, f, 0);
        }
        let _ = writeln!(s, "void main() {{\n    for r in 0..{} {{", self.rounds);
        for e in &self.main {
            let _ = writeln!(s, "        println(\"{{}}\", {});", self.expr(e));
        }
        s.push_str("    }\n}\n");
        s
    }

    fn fun(&self, s: &mut String, f: &Fun, depth: usize) {
        let pad = "    ".repeat(depth);
        let ps = &f.params[usize::from(f.owner.is_some())..];
        let ps: Vec<String> = ps
            .iter()
            .map(|(n, t)| format!("{} {n}", self.ty(t)))
            .collect();
        let (ret, ps) = (self.ty(&f.ret), ps.join(", "));
        let _ = writeln!(s, "{pad}{ret} {}({ps}) {{", f.name);
        self.block(s, &f.body, depth + 1);
        let _ = writeln!(s, "{pad}}}");
    }

    fn block(&self, s: &mut String, b: &[Stmt], depth: usize) {
        let pad = "    ".repeat(depth);
        let inner = |s: &mut String, head: String, b: &[Stmt]| {
            let _ = writeln!(s, "{pad}{head} {{");
            self.block(s, b, depth + 1);
            let _ = writeln!(s, "{pad}}}");
        };
        for x in b {
            let line = match x {
                Stmt::Decl(n, e, t) => format!("{} {n} = {};", self.ty(t), self.expr(e)),
                Stmt::Set(p, op, e) => {
                    let op = op.map_or("", Op::text);
                    format!("{} {op}= {};", self.expr(p), self.expr(e))
                }
                Stmt::Expr(e) => format!("{};", self.expr(e)),
                Stmt::Return(e) => format!("return {};", self.expr(e)),
                Stmt::Break => "break;".into(),
                Stmt::Continue => "continue;".into(),
                Stmt::If(c, t, e) => {
                    inner(s, format!("if {}", self.expr(c)), t);
                    if !e.is_empty() {
                        s.truncate(s.trim_end().len());
                        s.push_str(" else {\n");
                        self.block(s, e, depth + 1);
                        let _ = writeln!(s, "{pad}}}");
                    }
                    continue;
                }
                Stmt::For(v, n, b) => {
                    inner(s, format!("for {v} in 0..{}", self.expr(n)), b);
                    continue;
                }
                Stmt::Each(v, xs, b) => {
                    inner(s, format!("for {v} in {}", self.expr(xs)), b);
                    continue;
                }
                Stmt::Checked(b) => {
                    inner(s, "checked".into(), b);
                    continue;
                }
            };
            let _ = writeln!(s, "{pad}{line}");
        }
    }

    pub fn expr(&self, e: &Expr) -> String {
        let list = |xs: &[Expr]| {
            let xs: Vec<String> = xs.iter().map(|x| self.expr(x)).collect();
            xs.join(", ")
        };
        match &e.kind {
            Kind::Int(n) => {
                let l = if e.ty == Ty::I64 { "L" } else { "" };
                let text = if *n < 0 {
                    format!("(-{}{l})", n.unsigned_abs())
                } else {
                    format!("{n}{l}")
                };
                match e.ty {
                    Ty::I8 | Ty::I16 => format!("(({}) {text})", self.ty(&e.ty)),
                    _ => text,
                }
            }
            Kind::Float(x) => {
                let f = if e.ty == Ty::F32 { "f" } else { "" };
                let text = match e.ty {
                    _ if x.is_nan() => return format!("(0.0{f} / 0.0{f})"),
                    _ if x.is_infinite() => {
                        let sign = if *x < 0.0 { "-" } else { "" };
                        return format!("({sign}1.0{f} / 0.0{f})");
                    }
                    Ty::F32 => format!("{:?}{f}", x.abs() as f32),
                    _ => format!("{:?}", x.abs()),
                };
                if x.is_sign_negative() {
                    format!("(-{text})")
                } else {
                    text
                }
            }
            Kind::Bool(b) => b.to_string(),
            Kind::Var(n) => n.clone(),
            Kind::Neg(x) => format!("(-{})", self.expr(x)),
            Kind::BitNot(x) => format!("(~{})", self.expr(x)),
            Kind::Not(x) => format!("(!{})", self.expr(x)),
            Kind::Bin(op, a, b) => {
                format!("({} {} {})", self.expr(a), op.text(), self.expr(b))
            }
            Kind::Cast(x) => format!("(({}) {})", self.ty(&e.ty), self.expr(x)),
            Kind::Field(x, n) => format!("{}.{n}", self.expr(x)),
            Kind::Index(x, i) => format!("{}[{}]", self.expr(x), self.expr(i)),
            Kind::Len(x) => format!("len({})", self.expr(x)),
            Kind::Call(f, args) => {
                let f = &self.funs[*f];
                match f.owner {
                    Some(_) => format!("{}.{}({})", self.expr(&args[0]), f.name, list(&args[1..])),
                    None => format!("{}({})", f.name, list(args)),
                }
            }
            Kind::New(args) => format!("new {}({})", self.ty(&e.ty), list(args)),
            Kind::NewArr(n) => match &e.ty {
                Ty::Arr(t) => format!("new {}[{n}]", self.ty(t)),
                _ => "?".into(),
            },
            // Typed by the declaration it is written in.
            Kind::ArrLit(xs) => format!("{{{}}}", list(xs)),
            Kind::Fill(n, x) => format!("fill({n}, i -> {})", self.expr(x)),
            Kind::Math(f, args) => format!("math.{f}({})", list(args)),
        }
    }
}

// ---- meaning ----

#[derive(Debug)]
pub struct Obj {
    rec: usize,
    fields: RefCell<Vec<V>>,
}

/// A value; a value struct is its fields.
#[derive(Debug, Clone)]
pub enum V {
    Int(i64),
    F32(f32),
    F64(f64),
    Bool(bool),
    Val(Vec<V>),
    Obj(Rc<Obj>),
    Arr(Rc<RefCell<Vec<V>>>),
}

/// Why a program stops.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// The error code Qxide reports.
    Code(&'static str),
    /// Too long to compare, or no valid program.
    Skip(&'static str),
}

type R<T> = Result<T, Stop>;

enum Flow {
    Next,
    Break,
    Continue,
    Return(V),
}

#[derive(Clone)]
enum Root {
    Local(Rc<RefCell<V>>),
    Obj(Rc<Obj>, usize),
    Elem(Rc<RefCell<Vec<V>>>, usize),
}

// Where a value is: a variable, a field of an object or an element, then fields of value structs.
#[derive(Clone)]
struct Place(Root, Vec<usize>);

impl Place {
    fn with<T>(&self, f: impl FnOnce(&mut V) -> T) -> T {
        fn walk<'v>(mut v: &'v mut V, path: &[usize]) -> &'v mut V {
            for &k in path {
                v = match v {
                    V::Val(fs) => &mut fs[k],
                    other => other,
                };
            }
            v
        }
        match &self.0 {
            Root::Local(v) => f(walk(&mut v.borrow_mut(), &self.1)),
            Root::Obj(o, k) => f(walk(&mut o.fields.borrow_mut()[*k], &self.1)),
            Root::Elem(a, k) => f(walk(&mut a.borrow_mut()[*k], &self.1)),
        }
    }

    fn get(&self) -> V {
        self.with(|v| v.clone())
    }
}

/// Differences from the model that are reported and not fixed yet. `Known::default()` is the model.
#[derive(Debug, Clone, Copy, Default)]
pub struct Known {
    /// `a[i] op= v` without a call in `v` evaluates `v` before it checks `i`.
    pub late_index: bool,
    /// In `checked`, `a[i] op= v` and `p.x op= v` cut the result of a shift or bitwise operation
    /// where `x op= v` reports `Q0401`.
    pub unchecked_bits: bool,
}

type Scope = Vec<HashMap<String, Place>>;

struct Eval<'p> {
    p: &'p Program,
    fuel: u64,
    depth: usize,
    known: Known,
}

const OVERFLOW: Stop = Stop::Code("Q0401");

/// What `main` prints, or why it stops.
pub fn eval(p: &Program, known: Known) -> R<String> {
    let mut e = Eval {
        p,
        fuel: 400_000,
        depth: 0,
        known,
    };
    let mut out = String::new();
    for r in 0..p.rounds {
        let var = Place(Root::Local(Rc::new(RefCell::new(V::Int(r)))), Vec::new());
        let mut env: Scope = vec![HashMap::from([("r".to_string(), var)])];
        for x in &p.main {
            let text = match e.expr(x, &mut env, false)? {
                V::Int(n) => n.to_string(),
                V::F32(x) => format!("{x:?}"),
                V::F64(x) => format!("{x:?}"),
                V::Bool(b) => b.to_string(),
                _ => return Err(Stop::Skip("prints a reference")),
            };
            out.push_str(&text);
            out.push('\n');
        }
    }
    Ok(out)
}

fn wrap(n: i64, t: &Ty) -> i64 {
    match t {
        Ty::I8 => i64::from(n as i8),
        Ty::I16 => i64::from(n as i16),
        Ty::I32 => i64::from(n as i32),
        _ => n,
    }
}

// The exact integer `n` as a `t`, which must hold it in `checked`.
fn fit(n: i128, t: &Ty, checked: bool) -> R<V> {
    let half = 1i128 << (t.bits() - 1);
    if checked && !(-half..half).contains(&n) {
        return Err(OVERFLOW);
    }
    Ok(V::Int(wrap(n as i64, t)))
}

// A number as a `t`: Java's widening and narrowing (JLS 5.1.2, 5.1.3).
fn convert(v: V, t: &Ty, checked: bool) -> R<V> {
    Ok(match (v, t) {
        (V::Int(n), Ty::F32) => V::F32(n as f32),
        (V::Int(n), Ty::F64) => V::F64(n as f64),
        (V::Int(n), t) if t.is_int() => fit(n.into(), t, checked)?,
        (V::F32(x), Ty::F64) => V::F64(x.into()),
        (V::F64(x), Ty::F32) => V::F32(x as f32),
        (V::F32(x), Ty::I64) => V::Int(x as i64),
        (V::F64(x), Ty::I64) => V::Int(x as i64),
        (V::F32(x), t) if t.is_int() => V::Int(wrap((x as i32).into(), t)),
        (V::F64(x), t) if t.is_int() => V::Int(wrap((x as i32).into(), t)),
        (v, _) => v,
    })
}

// `a op b`, both already of type `t`.
fn arith(op: Op, a: V, b: V, t: &Ty, checked: bool) -> R<V> {
    let real = |x: f64, y: f64| match op {
        Op::Add => x + y,
        Op::Sub => x - y,
        Op::Mul => x * y,
        Op::Div => x / y,
        _ => x % y,
    };
    Ok(match (a, b) {
        (V::F32(x), V::F32(y)) => V::F32(match op {
            Op::Add => x + y,
            Op::Sub => x - y,
            Op::Mul => x * y,
            Op::Div => x / y,
            _ => x % y,
        }),
        (V::F64(x), V::F64(y)) => V::F64(real(x, y)),
        (V::Int(x), V::Int(y)) => {
            let (m, n) = (i128::from(x), i128::from(y));
            match op {
                Op::Div | Op::Rem if n == 0 => return Err(Stop::Code("Q0402")),
                Op::Add => fit(m + n, t, checked)?,
                Op::Sub => fit(m - n, t, checked)?,
                Op::Mul => fit(m * n, t, checked)?,
                Op::Div => fit(m / n, t, checked)?,
                Op::Rem => fit(m % n, t, false)?,
                Op::And => V::Int(x & y),
                Op::Or => V::Int(x | y),
                Op::Xor => V::Int(x ^ y),
                _ => return Err(Stop::Skip("operator")),
            }
        }
        _ => return Err(Stop::Skip("operands")),
    })
}

fn shift(op: Op, x: i64, k: i64, t: &Ty) -> V {
    let long = *t == Ty::I64;
    let k = (k & if long { 63 } else { 31 }) as u32;
    V::Int(match op {
        Op::Shl => wrap(x << k, t),
        Op::Shr => x >> k,
        _ if long => (x as u64 >> k) as i64,
        _ => i64::from((x as u32 >> k) as i32),
    })
}

fn has_call(e: &Expr) -> bool {
    match &e.kind {
        Kind::Call(..) => true,
        Kind::Neg(x) | Kind::BitNot(x) | Kind::Not(x) | Kind::Cast(x) => has_call(x),
        Kind::Field(x, _) | Kind::Len(x) | Kind::Fill(_, x) => has_call(x),
        Kind::Bin(_, a, b) | Kind::Index(a, b) => has_call(a) || has_call(b),
        Kind::New(xs) | Kind::ArrLit(xs) | Kind::Math(_, xs) => xs.iter().any(has_call),
        _ => false,
    }
}

impl Eval<'_> {
    fn tick(&mut self) -> R<()> {
        self.fuel = self.fuel.checked_sub(1).ok_or(Stop::Skip("too long"))?;
        Ok(())
    }

    fn default(&self, t: &Ty) -> R<V> {
        Ok(match t {
            Ty::F32 => V::F32(0.0),
            Ty::F64 => V::F64(0.0),
            Ty::Bool => V::Bool(false),
            Ty::Arr(_) => V::Arr(Rc::default()),
            Ty::Rec(r) if self.p.recs[*r].class => return Err(Stop::Skip("class default")),
            Ty::Rec(r) => {
                let fs = self.p.recs[*r].fields.iter();
                V::Val(fs.map(|(_, t)| self.default(t)).collect::<R<_>>()?)
            }
            _ => V::Int(0),
        })
    }

    fn field(&self, t: &Ty, name: &str) -> R<usize> {
        let Ty::Rec(r) = t else {
            return Err(Stop::Skip("field of no record"));
        };
        let mut fs = self.p.recs[*r].fields.iter();
        fs.position(|(n, _)| n == name)
            .ok_or(Stop::Skip("no such field"))
    }

    fn index(&mut self, a: &Expr, i: &Expr, env: &mut Scope, ck: bool) -> R<(Root, bool)> {
        let V::Arr(xs) = self.expr(a, env, ck)? else {
            return Err(Stop::Skip("index of no array"));
        };
        let V::Int(k) = self.expr(i, env, ck)? else {
            return Err(Stop::Skip("index"));
        };
        let inside = usize::try_from(k).is_ok_and(|k| k < xs.borrow().len());
        Ok((Root::Elem(xs, k as usize), inside))
    }

    // The place `e` names, and whether its last index is in range: a plain store reports that
    // only after its value.
    fn place(&mut self, e: &Expr, env: &mut Scope, ck: bool) -> R<(Place, bool)> {
        match &e.kind {
            Kind::Var(n) => {
                let mut scopes = env.iter().rev();
                let p = scopes.find_map(|s| s.get(n)).cloned();
                Ok((p.ok_or(Stop::Skip("unknown variable"))?, true))
            }
            Kind::Index(a, i) => {
                let (root, inside) = self.index(a, i, env, ck)?;
                Ok((Place(root, Vec::new()), inside))
            }
            Kind::Field(x, n) => {
                let k = self.field(&x.ty, n)?;
                if let Ty::Rec(r) = &x.ty {
                    if !self.p.recs[*r].class {
                        let mut p = self.value_place(x, env, ck)?;
                        p.1.push(k);
                        return Ok((p, true));
                    }
                }
                let V::Obj(o) = self.expr(x, env, ck)? else {
                    return Err(Stop::Skip("field"));
                };
                Ok((Place(Root::Obj(o, k), Vec::new()), true))
            }
            _ => Err(Stop::Skip("no place")),
        }
    }

    // The place of the value struct `e`, or a new one for a temporary.
    fn value_place(&mut self, e: &Expr, env: &mut Scope, ck: bool) -> R<Place> {
        if matches!(e.kind, Kind::Var(_) | Kind::Index(..) | Kind::Field(..)) {
            let (p, inside) = self.place(e, env, ck)?;
            return if inside {
                Ok(p)
            } else {
                Err(Stop::Code("Q0403"))
            };
        }
        let v = self.expr(e, env, ck)?;
        Ok(Place(Root::Local(Rc::new(RefCell::new(v))), Vec::new()))
    }

    // `e` where a `t` is expected.
    fn expr_as(&mut self, e: &Expr, t: &Ty, env: &mut Scope, ck: bool) -> R<V> {
        let v = self.expr(e, env, ck)?;
        convert(v, t, false)
    }

    fn args(&mut self, xs: &[Expr], ts: &[Ty], env: &mut Scope, ck: bool) -> R<Vec<V>> {
        let both = xs.iter().zip(ts);
        both.map(|(x, t)| self.expr_as(x, t, env, ck)).collect()
    }

    fn expr(&mut self, e: &Expr, env: &mut Scope, ck: bool) -> R<V> {
        self.tick()?;
        Ok(match &e.kind {
            Kind::Int(n) => V::Int(*n),
            Kind::Float(x) if e.ty == Ty::F32 => V::F32(*x as f32),
            Kind::Float(x) => V::F64(*x),
            Kind::Bool(b) => V::Bool(*b),
            Kind::Var(_) | Kind::Field(..) | Kind::Index(..) => {
                let (p, inside) = self.place(e, env, ck)?;
                if !inside {
                    return Err(Stop::Code("Q0403"));
                }
                p.get()
            }
            Kind::Neg(x) => match self.expr_as(x, &e.ty, env, ck)? {
                V::Int(n) => fit(-i128::from(n), &e.ty, ck)?,
                V::F32(x) => V::F32(-x),
                V::F64(x) => V::F64(-x),
                _ => return Err(Stop::Skip("-")),
            },
            Kind::BitNot(x) => match self.expr(x, env, ck)? {
                V::Int(n) => V::Int(!n),
                _ => return Err(Stop::Skip("~")),
            },
            Kind::Not(x) => match self.expr(x, env, ck)? {
                V::Bool(b) => V::Bool(!b),
                _ => return Err(Stop::Skip("!")),
            },
            Kind::Bin(op, a, b) => return self.binary(*op, a, b, env, ck),
            Kind::Cast(x) => {
                let v = self.expr(x, env, ck)?;
                match (&v, &e.ty) {
                    (V::Obj(o), Ty::Rec(r)) => {
                        if !self.is(o.rec, *r) {
                            return Err(Stop::Code("Q0424"));
                        }
                        v
                    }
                    _ => convert(v, &e.ty, ck)?,
                }
            }
            Kind::Len(x) => match self.expr(x, env, ck)? {
                V::Arr(a) => V::Int(a.borrow().len() as i64),
                _ => return Err(Stop::Skip("len")),
            },
            Kind::New(xs) => {
                let Ty::Rec(rec) = e.ty else {
                    return Err(Stop::Skip("new"));
                };
                let r = &self.p.recs[rec];
                let ts: Vec<Ty> = r.fields.iter().map(|(_, t)| t.clone()).collect();
                let vs = self.args(xs, &ts, env, ck)?;
                if r.class {
                    let fields = RefCell::new(vs);
                    V::Obj(Rc::new(Obj { rec, fields }))
                } else {
                    V::Val(vs)
                }
            }
            Kind::NewArr(n) => {
                let Ty::Arr(t) = &e.ty else {
                    return Err(Stop::Skip("new[]"));
                };
                let vs: R<Vec<V>> = (0..*n).map(|_| self.default(t)).collect();
                V::Arr(Rc::new(RefCell::new(vs?)))
            }
            Kind::ArrLit(xs) => {
                let Ty::Arr(t) = &e.ty else {
                    return Err(Stop::Skip("{}"));
                };
                let ts = vec![(**t).clone(); xs.len()];
                V::Arr(Rc::new(RefCell::new(self.args(xs, &ts, env, ck)?)))
            }
            Kind::Fill(n, x) => {
                let vs: R<Vec<V>> = (0..*n).map(|_| self.expr(x, env, false)).collect();
                V::Arr(Rc::new(RefCell::new(vs?)))
            }
            Kind::Math(f, xs) => {
                let wrapping = f.starts_with("wrapping");
                let t = if wrapping { Ty::I64 } else { Ty::F64 };
                let vs = self.args(xs, &[t.clone(), t], env, ck)?;
                match (*f, vs.as_slice()) {
                    ("wrappingAdd", [V::Int(a), V::Int(b)]) => V::Int(a.wrapping_add(*b)),
                    ("wrappingSub", [V::Int(a), V::Int(b)]) => V::Int(a.wrapping_sub(*b)),
                    ("wrappingMul", [V::Int(a), V::Int(b)]) => V::Int(a.wrapping_mul(*b)),
                    ("abs", [V::F64(a)]) => V::F64(a.abs()),
                    ("sqrt", [V::F64(a)]) => V::F64(a.sqrt()),
                    ("min" | "max", [V::F64(a), V::F64(b)]) => {
                        // -0.0 is below 0.0, and NaN is catching.
                        let low = a < b || (a == b && a.is_sign_negative());
                        V::F64(match (a.is_nan() || b.is_nan(), low == (*f == "min")) {
                            (true, _) => f64::NAN,
                            (_, true) => *a,
                            _ => *b,
                        })
                    }
                    _ => return Err(Stop::Skip("math")),
                }
            }
            Kind::Call(k, xs) => return self.call(*k, xs, env, ck),
        })
    }

    fn is(&self, mut r: usize, want: usize) -> bool {
        while r != want {
            match self.p.recs[r].parent {
                Some(p) => r = p,
                None => return false,
            }
        }
        true
    }

    fn call(&mut self, k: usize, xs: &[Expr], env: &mut Scope, ck: bool) -> R<V> {
        let p = self.p;
        let mut f = &p.funs[k];
        let ts: Vec<Ty> = f.params.iter().map(|(_, t)| t.clone()).collect();
        let local = |v: V| Place(Root::Local(Rc::new(RefCell::new(v))), Vec::new());
        let mut places = Vec::new();
        let mut rest = 0;
        if let Some(o) = f.owner {
            rest = 1;
            if p.recs[o].class {
                let v = self.expr(&xs[0], env, ck)?;
                // The object's own class or the nearest above it decides.
                if let V::Obj(obj) = &v {
                    let mut at = Some(obj.rec);
                    while let Some(r) = at {
                        let own = |g: &&Fun| g.owner == Some(r) && g.name == f.name;
                        if let Some(g) = p.funs.iter().find(own) {
                            f = g;
                            break;
                        }
                        at = p.recs[r].parent;
                    }
                }
                places.push(local(v));
            } else {
                places.push(self.value_place(&xs[0], env, ck)?);
            }
        }
        let vs = self.args(&xs[rest..], &ts[rest..], env, ck)?;
        places.extend(vs.into_iter().map(local));
        self.depth += 1;
        if self.depth > 60 {
            return Err(Stop::Skip("too deep"));
        }
        let names = f.params.iter().map(|(n, _)| n.clone());
        let mut inner: Scope = vec![names.zip(places).collect()];
        let flow = self.block(&f.body, &mut inner, false, &f.ret)?;
        self.depth -= 1;
        match flow {
            Flow::Return(v) => Ok(v),
            _ => Err(Stop::Skip("no result")),
        }
    }

    fn binary(&mut self, op: Op, a: &Expr, b: &Expr, env: &mut Scope, ck: bool) -> R<V> {
        let l = self.expr(a, env, ck)?;
        if let (Op::AndAnd | Op::OrOr, V::Bool(x)) = (op, &l) {
            return if *x == (op == Op::OrOr) {
                Ok(l)
            } else {
                self.expr(b, env, ck)
            };
        }
        let r = self.expr(b, env, ck)?;
        if op.is_shift() {
            let (V::Int(x), V::Int(k)) = (l, r) else {
                return Err(Stop::Skip("shift"));
            };
            return Ok(shift(op, x, k, &promote(&a.ty, &a.ty)));
        }
        if !Op::COMPARE.contains(&op) {
            let t = promote(&a.ty, &b.ty);
            let (l, r) = (convert(l, &t, false)?, convert(r, &t, false)?);
            return arith(op, l, r, &t, ck);
        }
        let order = match (&l, &r) {
            (V::Bool(x), V::Bool(y)) => Some(x.cmp(y)),
            (V::Obj(x), V::Obj(y)) => {
                let same = Rc::ptr_eq(x, y);
                return Ok(V::Bool(same == (op == Op::Eq)));
            }
            _ => {
                let t = promote(&a.ty, &b.ty);
                match (convert(l, &t, false)?, convert(r, &t, false)?) {
                    (V::Int(x), V::Int(y)) => Some(x.cmp(&y)),
                    (V::F32(x), V::F32(y)) => x.partial_cmp(&y),
                    (V::F64(x), V::F64(y)) => x.partial_cmp(&y),
                    _ => return Err(Stop::Skip("compare")),
                }
            }
        };
        Ok(V::Bool(match op {
            Op::Eq => order.is_some_and(|o| o.is_eq()),
            Op::Ne => order.is_none_or(|o| o.is_ne()),
            Op::Lt => order.is_some_and(|o| o.is_lt()),
            Op::Le => order.is_some_and(|o| o.is_le()),
            Op::Gt => order.is_some_and(|o| o.is_gt()),
            _ => order.is_some_and(|o| o.is_ge()),
        }))
    }

    fn set(&mut self, p: &Expr, op: Option<Op>, e: &Expr, env: &mut Scope, ck: bool) -> R<()> {
        let (at, inside) = self.place(p, env, ck)?;
        let check = |inside: bool| {
            if inside {
                Ok(())
            } else {
                Err(Stop::Code("Q0403"))
            }
        };
        let Some(op) = op else {
            let v = self.expr_as(e, &p.ty, env, ck)?;
            check(inside)?;
            at.with(|x| *x = v);
            return Ok(());
        };
        // JLS 15.26.2: the old value is read before the right side runs.
        let late = self.known.late_index && !has_call(e);
        if !late {
            check(inside)?;
        }
        let old = if inside { at.get() } else { V::Int(0) };
        let r = self.expr(e, env, ck)?;
        check(inside)?;
        let (t, v) = if op.is_shift() {
            let t = promote(&p.ty, &p.ty);
            let (V::Int(x), V::Int(k)) = (old, r) else {
                return Err(Stop::Skip("shift"));
            };
            let v = shift(op, x, k, &t);
            (t, v)
        } else {
            let t = promote(&p.ty, &e.ty);
            let (l, r) = (convert(old, &t, false)?, convert(r, &t, false)?);
            let v = arith(op, l, r, &t, ck)?;
            (t, v)
        };
        let bits = op.is_shift() || Op::BITS.contains(&op);
        let loose = self.known.unchecked_bits && bits && !matches!(p.kind, Kind::Var(_));
        let v = if p.ty.is_num() && t != p.ty {
            convert(v, &p.ty, ck && !loose)?
        } else {
            v
        };
        at.with(|x| *x = v);
        Ok(())
    }

    fn block(&mut self, b: &[Stmt], env: &mut Scope, ck: bool, ret: &Ty) -> R<Flow> {
        env.push(HashMap::new());
        let out = self.stmts(b, env, ck, ret);
        env.pop();
        out
    }

    fn declare(env: &mut Scope, n: &str, v: V) {
        let p = Place(Root::Local(Rc::new(RefCell::new(v))), Vec::new());
        if let Some(s) = env.last_mut() {
            s.insert(n.to_string(), p);
        }
    }

    fn stmts(&mut self, b: &[Stmt], env: &mut Scope, ck: bool, ret: &Ty) -> R<Flow> {
        for s in b {
            self.tick()?;
            let flow = match s {
                Stmt::Decl(n, e, t) => {
                    let v = self.expr_as(e, t, env, ck)?;
                    Self::declare(env, n, v);
                    Flow::Next
                }
                Stmt::Set(p, op, e) => {
                    self.set(p, *op, e, env, ck)?;
                    Flow::Next
                }
                Stmt::Expr(e) => {
                    self.expr(e, env, ck)?;
                    Flow::Next
                }
                Stmt::Return(e) => Flow::Return(self.expr_as(e, ret, env, ck)?),
                Stmt::Break => Flow::Break,
                Stmt::Continue => Flow::Continue,
                Stmt::Checked(b) => self.block(b, env, true, ret)?,
                Stmt::If(c, t, e) => match self.expr(c, env, ck)? {
                    V::Bool(true) => self.block(t, env, ck, ret)?,
                    _ => self.block(e, env, ck, ret)?,
                },
                Stmt::For(v, n, b) => {
                    let V::Int(n) = self.expr(n, env, ck)? else {
                        return Err(Stop::Skip("for"));
                    };
                    self.repeat(v, (0..n).map(V::Int), b, env, ck, ret)?
                }
                Stmt::Each(v, xs, b) => {
                    let V::Arr(a) = self.expr(xs, env, ck)? else {
                        return Err(Stop::Skip("for in"));
                    };
                    let n = a.borrow().len();
                    // Each element is read when its turn comes.
                    let items = (0..n).map(|k| a.borrow()[k].clone());
                    self.repeat(v, items, b, env, ck, ret)?
                }
            };
            if !matches!(flow, Flow::Next) {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }

    fn repeat(
        &mut self,
        v: &str,
        items: impl Iterator<Item = V>,
        b: &[Stmt],
        env: &mut Scope,
        ck: bool,
        ret: &Ty,
    ) -> R<Flow> {
        for x in items {
            self.tick()?;
            env.push(HashMap::new());
            Self::declare(env, v, x);
            let flow = self.block(b, env, ck, ret);
            env.pop();
            match flow? {
                Flow::Break => break,
                Flow::Return(v) => return Ok(Flow::Return(v)),
                _ => {}
            }
        }
        Ok(Flow::Next)
    }
}
