// Makes the number rules of the 2026 edition explicit (docs/design/edition-2026.md). After the
// check, every operation of a function written in that edition becomes a `BinOp::In` of a given
// width, or a cast, so the engines run programs of mixed editions with one meaning each: they
// never ask where a function came from. The first edition's functions are left alone.

use std::collections::HashMap;
use std::mem::Discriminant;

use super::ast::*;

/// Identifies an expression of a source: its span, and its kind, since an expression and its
/// first operand may start and end together.
pub type Key = (usize, usize, Discriminant<ExprKind>);

pub fn key(e: &Expr) -> Key {
    (e.span.start, e.span.end, std::mem::discriminant(&e.kind))
}

/// What the checker found out about the functions of the 2026 edition.
#[derive(Debug, Default)]
pub struct Types {
    pub exprs: HashMap<Key, Ty>,
    /// Values converted where they are used, by span: integers to `float`, and what the first
    /// edition passes to a narrower type of the 2026 edition.
    pub convert: HashMap<(usize, usize), Ty>,
}

/// The type arithmetic on `a` and `b` is done in (Java's binary numeric promotion).
pub fn promote(a: Ty, b: Ty) -> Ty {
    for t in [Ty::Double, Ty::F32, Ty::Int] {
        if a == t || b == t {
            return t;
        }
    }
    Ty::I32
}

/// Rewrites the functions of the 2026 edition, and the first edition's calls into them; whether
/// there were any.
pub fn lower(p: &mut Program, types: &mut Types) -> bool {
    let mut convert = std::mem::take(&mut types.convert);
    let mut any = !convert.is_empty();
    for f in &mut p.fns {
        let modern = std::mem::take(&mut f.modern);
        any |= modern;
        if !modern && convert.is_empty() {
            continue;
        }
        let mut l = Lower {
            types,
            convert: &mut convert,
            checked: false,
            modern,
        };
        l.block(&mut f.body);
    }
    any
}

struct Lower<'a> {
    types: &'a Types,
    // Conversions not made yet. The outermost of the expressions with a span takes its own.
    convert: &'a mut HashMap<(usize, usize), Ty>,
    // In the 2026 edition. The first edition's expressions have no recorded types, so nothing of
    // them changes but the conversions.
    modern: bool,
    // Inside `checked { }`.
    checked: bool,
}

fn boxed(e: &mut Expr) -> Box<Expr> {
    let span = e.span;
    Box::new(std::mem::replace(
        e,
        Expr {
            kind: ExprKind::Int(0),
            span,
        },
    ))
}

fn cast(e: &mut Expr, ty: Ty) {
    let expr = boxed(e);
    e.kind = ExprKind::Cast { ty, expr };
}

// Puts `x` in the place of `e` as the operand of an operation that reports errors at `e`. The
// operand keeps its own span: later passes find uses of constants, method calls, inferred types
// and lambdas by it.
fn replace(e: &mut Expr, x: Expr, op: impl FnOnce(&mut Expr)) {
    let span = e.span;
    *e = x;
    op(e);
    if matches!(
        e.kind,
        ExprKind::Binary { .. } | ExprKind::Unary { .. } | ExprKind::Cast { .. }
    ) {
        e.span = span;
    }
}

// `e` as an operand of `op` with the constant `n`: `0 - e` or `e + 0`.
fn with_const(e: &mut Expr, op: BinOp, n: i64, first: bool) {
    let span = e.span;
    let k = Box::new(Expr {
        kind: ExprKind::Int(n),
        span,
    });
    let x = boxed(e);
    let (lhs, rhs) = if first { (k, x) } else { (x, k) };
    e.kind = ExprKind::Binary { op, lhs, rhs };
}

impl Lower<'_> {
    fn ty(&self, e: &Expr) -> Ty {
        self.types.exprs.get(&key(e)).copied().unwrap_or(Ty::Error)
    }

    // `op` on numbers of type `t`, its result stored in a `slot` that may be narrower.
    fn op(&self, op: BinOp, t: Ty, slot: Ty) -> BinOp {
        let Some(a) = op.arith() else {
            return op;
        };
        let shift = matches!(a, Arith::Shl | Arith::Shr | Arith::UShr);
        let num = match t {
            Ty::Double => return op,
            Ty::F32 => Num::F32,
            _ if self.checked && !shift => match slot {
                Ty::I8 => Num::C8,
                Ty::I16 => Num::C16,
                Ty::I32 => Num::C32,
                // The first edition's rules.
                _ => return op,
            },
            Ty::Int => Num::I64,
            _ => Num::I32,
        };
        BinOp::In(num, a)
    }

    // The operation of `slot op= value` on an element or field, and the value's conversion.
    fn store_op(&self, op: &mut Option<BinOp>, slot: Ty, value: &mut Expr, v: Ty) {
        let Some(o) = op else {
            return;
        };
        if !slot.is_numeric() {
            if slot == Ty::String && v == Ty::F32 {
                cast(value, Ty::String);
            }
            return;
        }
        let shift = matches!(o, BinOp::Shl | BinOp::Shr | BinOp::UShr);
        let t = promote(slot, if shift { slot } else { v });
        if t == Ty::F32 && v.is_int() {
            cast(value, Ty::F32);
        }
        *op = Some(match self.bits_into(*o, t, slot) {
            Some(op) => op,
            None => self.op(*o, t, slot),
        });
    }

    // `o` on numbers of type `t` if it is a shift or a bit operation whose result a `checked`
    // block has to fit into a narrower `slot`, as `narrow` does for a variable.
    fn bits_into(&self, o: BinOp, t: Ty, slot: Ty) -> Option<BinOp> {
        let a = match o {
            BinOp::BitAnd => Arith::And,
            BinOp::BitOr => Arith::Or,
            BinOp::BitXor => Arith::Xor,
            BinOp::Shl => Arith::Shl,
            BinOp::Shr => Arith::Shr,
            BinOp::UShr => Arith::UShr,
            _ => return None,
        };
        let num = match slot {
            _ if !self.checked => return None,
            Ty::I8 => Num::C8,
            Ty::I16 => Num::C16,
            Ty::I32 if t == Ty::Int => Num::C32,
            _ => return None,
        };
        Some(BinOp::In(num, a))
    }

    fn block(&mut self, b: &mut Block) {
        for s in &mut b.stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Checked(b) => {
                let outer = std::mem::replace(&mut self.checked, true);
                self.block(b);
                self.checked = outer;
            }
            Stmt::Assign { name, value } => self.assign(name, value),
            Stmt::Decl { init: e, .. } | Stmt::Expr(e) => self.expr(e),
            Stmt::If(i) => self.if_stmt(i),
            Stmt::For {
                start, end, body, ..
            } => {
                self.expr(start);
                self.expr(end);
                self.block(body);
            }
            Stmt::While { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    self.expr(e);
                }
            }
            Stmt::SetIndex {
                base,
                index,
                op,
                value,
                ..
            } => {
                let (slot, v) = (self.ty(base).elem().unwrap_or(Ty::Error), self.ty(value));
                self.expr(base);
                self.expr(index);
                self.expr(value);
                self.store_op(op, slot, value, v);
            }
            Stmt::SetField {
                base,
                name,
                op,
                value,
                ..
            } => {
                // The checker records the field's type under the field's name.
                let slot = self.field(name);
                let v = self.ty(value);
                self.expr(base);
                self.expr(value);
                self.store_op(op, slot, value, v);
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                self.expr(scrutinee);
                for a in arms {
                    self.block(&mut a.body);
                }
            }
        }
    }

    fn field(&self, name: &Ident) -> Ty {
        self.types
            .exprs
            .get(&key(&slot_marker(name)))
            .copied()
            .unwrap_or(Ty::Error)
    }

    // `x = e`, or `x op= e` parsed as `x = x op e`, whose result is narrowed to the type of `x`.
    fn assign(&mut self, name: &Ident, value: &mut Expr) {
        let compound = is_compound(name, value);
        let t = self.ty(value);
        let slot = match &value.kind {
            ExprKind::Binary { lhs, .. } if compound => self.ty(lhs),
            _ => t,
        };
        self.expr(value);
        if compound && slot != t && slot.is_numeric() {
            self.narrow(value, slot, t);
        }
    }

    fn if_stmt(&mut self, i: &mut IfStmt) {
        self.expr(&mut i.cond);
        self.block(&mut i.then);
        match &mut i.els {
            Some(Else::Block(b)) => self.block(b),
            Some(Else::If(inner)) => self.if_stmt(inner),
            None => {}
        }
    }

    // `(to) e` for `e` of type `from`.
    fn narrow(&self, e: &mut Expr, to: Ty, from: Ty) {
        if from.is_int() && (to == from || to.widens_from(from)) && to.is_int() {
            return;
        }
        if self.checked && from.is_int() && to.is_int() {
            let num = match to {
                Ty::I8 => Num::C8,
                Ty::I16 => Num::C16,
                _ => Num::C32,
            };
            with_const(e, BinOp::In(num, Arith::Add), 0, false);
        } else {
            cast(e, to);
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        let t = self.ty(e);
        let to = self.convert.remove(&(e.span.start, e.span.end));
        self.kind(e, t);
        match to {
            Some(Ty::I32) => with_const(e, BinOp::In(Num::C32, Arith::Add), 0, false),
            Some(Ty::I16) => with_const(e, BinOp::In(Num::C16, Arith::Add), 0, false),
            Some(Ty::I8) => with_const(e, BinOp::In(Num::C8, Arith::Add), 0, false),
            Some(to) => cast(e, to),
            None => {}
        }
    }

    fn kind(&mut self, e: &mut Expr, t: Ty) {
        match &mut e.kind {
            ExprKind::Int(_)
            | ExprKind::Double(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Var(_) => {}
            ExprKind::Call { name, args } => {
                let print = name.name == "println";
                for a in args {
                    let float = print && self.ty(a) == Ty::F32;
                    self.expr(a);
                    if float {
                        cast(a, Ty::String);
                    }
                }
            }
            ExprKind::Method { recv, name, args } => {
                let parse = name.name == "parseInt" && t == Ty::I32;
                self.expr(recv);
                for a in args {
                    self.expr(a);
                }
                if parse {
                    with_const(e, BinOp::In(Num::C32, Arith::Add), 0, false);
                }
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
            ExprKind::Unary { op, expr } => {
                let neg = *op == UnOp::Neg && t.is_int();
                if let (true, ExprKind::Int(n)) = (neg, &expr.kind) {
                    // `-2147483648` is a literal too. Its negation is no `int`, so it is left to
                    // the operation below, which wraps or reports it.
                    let v = n.checked_neg();
                    let v = v.filter(|v| t != Ty::I32 || i32::try_from(*v).is_ok());
                    if let Some(v) = v {
                        e.kind = ExprKind::Int(v);
                        return;
                    }
                }
                self.expr(expr);
                if neg {
                    let op = self.op(BinOp::Sub, t, t);
                    let ExprKind::Unary { expr, .. } = &mut e.kind else {
                        return;
                    };
                    let x = *boxed(expr);
                    replace(e, x, |e| with_const(e, op, 0, true));
                }
            }
            ExprKind::Cast { ty, expr } => {
                let (to, from) = (*ty, self.ty(expr));
                self.expr(expr);
                if self.modern && to.is_numeric() {
                    let x = *boxed(expr);
                    replace(e, x, |e| self.narrow(e, to, from));
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let (l, r) = (self.ty(lhs), self.ty(rhs));
                self.expr(lhs);
                self.expr(rhs);
                if t == Ty::String {
                    for (x, side) in [(lhs, l), (rhs, r)] {
                        if side == Ty::F32 {
                            cast(x, Ty::String);
                        }
                    }
                    return;
                }
                if !l.is_numeric() || !r.is_numeric() {
                    return;
                }
                if matches!(op, BinOp::Shl | BinOp::Shr | BinOp::UShr) {
                    *op = self.op(*op, t, t);
                    return;
                }
                let p = promote(l, r);
                if p == Ty::F32 {
                    for (x, side) in [(lhs, l), (rhs, r)] {
                        if side.is_int() {
                            cast(x, Ty::F32);
                        }
                    }
                }
                *op = self.op(*op, p, p);
            }
            ExprKind::NewStruct { args, .. } | ExprKind::Variant { args, .. } => {
                for a in args {
                    self.expr(a);
                }
            }
            ExprKind::Field { recv: x, .. }
            | ExprKind::Try { expr: x, .. }
            | ExprKind::NonNull { expr: x }
            | ExprKind::Is { expr: x, .. }
            | ExprKind::Copy { expr: x, .. }
            | ExprKind::Inout { expr: x } => self.expr(x),
            ExprKind::Null => {}
            ExprKind::Lambda { body, .. } => self.block(body),
            ExprKind::NewArray { dims: xs, .. } | ExprKind::ArrayLit { elems: xs, .. } => {
                for x in xs {
                    self.expr(x);
                }
            }
        }
    }
}

/// Whether `name = value` was written `name op= ...`: only then do the target and the first
/// operand share their place.
pub fn is_compound(name: &Ident, value: &Expr) -> bool {
    matches!(&value.kind, ExprKind::Binary { lhs, .. }
        if lhs.span == name.span && matches!(&lhs.kind, ExprKind::Var(n) if *n == name.name))
}

/// The key under which the type of a stored field is recorded.
pub fn slot_marker(name: &Ident) -> Expr {
    Expr {
        kind: ExprKind::Bool(true),
        span: name.span,
    }
}
