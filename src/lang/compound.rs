// `a[i] op= v` and `p.x op= v` where `v` calls something that may store to the same place. Java
// reads the old value before it evaluates `v` (JLS 15.26.2), so the engines get
// `{ var b = a; var i = i; var o = b[i]; b[i] = o op v; }`. Other values cannot change the
// element: the engines read it in the store, one instruction. If such a value may report an error,
// they check the index before it.
//
// In `checked`, `b[i] <<= v` on a `byte` is split too: into the shift of an `int` and the check that
// the result fits.

use super::ast::*;
use super::check::BUILTINS;
use super::diag::Span;
use super::names;

pub fn lower(p: &mut Program) {
    for f in &mut p.fns {
        block(&mut f.body);
    }
}

fn block(b: &mut Block) {
    for s in &mut b.stmts {
        if let Stmt::SetIndex {
            op: Some(_),
            value,
            index_first,
            ..
        } = s
        {
            *index_first = may_fail(value);
        }
        match s {
            Stmt::If(i) => if_stmt(i),
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Checked(body) => block(body),
            Stmt::Match { arms, .. } => arms.iter_mut().for_each(|a| block(&mut a.body)),
            Stmt::SetIndex {
                op: Some(op),
                value,
                ..
            }
            | Stmt::SetField {
                op: Some(op),
                value,
                ..
            } => {
                if bits(*op).is_some() || calls(value) {
                    split(s);
                }
            }
            _ => {}
        }
    }
}

fn if_stmt(i: &mut IfStmt) {
    block(&mut i.then);
    match &mut i.els {
        Some(Else::Block(b)) => block(b),
        Some(Else::If(i)) => if_stmt(i),
        None => {}
    }
}

// Whether evaluating `e` may report an error, other than running out of steps.
fn may_fail(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Double(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Field { recv, .. } => may_fail(recv),
        ExprKind::Cast {
            ty: Ty::Double | Ty::F32,
            expr,
        } => may_fail(expr),
        ExprKind::Binary {
            op: BinOp::In(num, a),
            lhs,
            rhs,
        } => {
            let wraps = match num {
                Num::F32 => true,
                Num::I64 | Num::I32 => !matches!(a, Arith::Div | Arith::Rem),
                Num::C32 | Num::C16 | Num::C8 => false,
            };
            !wraps || may_fail(lhs) || may_fail(rhs)
        }
        ExprKind::Binary {
            op: BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor,
            lhs,
            rhs,
        } => may_fail(lhs) || may_fail(rhs),
        _ => true,
    }
}

// Whether `e` runs code that may store: standard functions and built-in operations do not.
fn calls(e: &mut Expr) -> bool {
    let mut found = false;
    names::visit_expr(e, &mut |e| match &e.kind {
        ExprKind::Call { name, .. } => {
            let n = name.name.as_str();
            found |= !BUILTINS.contains(&n) && !n.starts_with("std.");
        }
        ExprKind::Method { .. } => found = true,
        _ => {}
    });
    found
}

// The operation of a shift or bit operation into a narrower slot, and the check of its result.
fn bits(op: BinOp) -> Option<(BinOp, BinOp)> {
    let BinOp::In(num @ (Num::C8 | Num::C16 | Num::C32), a) = op else {
        return None;
    };
    let plain = match a {
        // The slot is no `long`, so an `int` is shifted.
        Arith::Shl | Arith::Shr | Arith::UShr => BinOp::In(Num::I32, a),
        Arith::And => BinOp::BitAnd,
        Arith::Or => BinOp::BitOr,
        Arith::Xor => BinOp::BitXor,
        _ => return None,
    };
    Some((plain, BinOp::In(num, Arith::Add)))
}

fn split(s: &mut Stmt) {
    // The names cannot be written in a program.
    let (base, index, old) = ("#base", "#index", "#old");
    let var = |name: &str, span: Span| Expr {
        kind: ExprKind::Var(name.to_string()),
        span,
    };
    let decl = |name: &str, init: Expr| Stmt::Decl {
        ty: None,
        ty_span: init.span,
        name: Ident {
            name: name.to_string(),
            span: init.span,
        },
        is_final: true,
        init,
    };
    let take = |e: &mut Expr| {
        let span = e.span;
        std::mem::replace(e, var("", span))
    };
    let mut stmts = Vec::with_capacity(4);
    let (read, op, value, span) = match s {
        Stmt::SetIndex {
            base: b,
            index: i,
            op,
            value,
            span,
            ..
        } => {
            stmts.push(decl(base, take(b)));
            stmts.push(decl(index, take(i)));
            *b = var(base, b.span);
            *i = var(index, i.span);
            let read = ExprKind::Index {
                base: Box::new(b.clone()),
                index: Box::new(i.clone()),
            };
            (read, op, value, *span)
        }
        Stmt::SetField {
            base: b,
            name,
            op,
            value,
            span,
        } => {
            stmts.push(decl(base, take(b)));
            *b = var(base, b.span);
            let read = ExprKind::Field {
                recv: Box::new(b.clone()),
                name: name.clone(),
            };
            (read, op, value, *span)
        }
        _ => return,
    };
    let Some(op) = op.take() else { return };
    stmts.push(decl(old, Expr { kind: read, span }));
    let rhs = take(value);
    let binary = |op, lhs, rhs| Expr {
        kind: ExprKind::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        span,
    };
    *value = match bits(op) {
        Some((plain, check)) => {
            let zero = Expr {
                kind: ExprKind::Int(0),
                span,
            };
            binary(check, binary(plain, var(old, span), rhs), zero)
        }
        None => binary(op, var(old, span), rhs),
    };
    stmts.push(std::mem::replace(
        s,
        Stmt::Checked(Block {
            stmts: Vec::new(),
            close: span,
        }),
    ));
    *s = Stmt::Checked(Block { stmts, close: span });
}
