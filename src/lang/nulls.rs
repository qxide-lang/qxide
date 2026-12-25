// `T?` of the 2026 edition (docs/design/classes.md) for the engines: a variable the
// checker knows is not `null` there becomes `x!`, whose type is `T`, and `==` between references
// compares objects.

use std::collections::HashSet;

use super::ast::*;
use super::check::Inferred;
use super::{features, names, numbers};

pub fn lower(p: &mut Program, inferred: &Inferred) {
    if !features::classes() {
        return;
    }
    let reference = |e: &Expr| {
        let t = inferred.numbers.exprs.get(&numbers::key(e));
        matches!(
            t,
            // Of enums the checker allows only those without payloads.
            Some(
                Ty::Opt(_)
                    | Ty::Struct(_)
                    | Ty::Enum(_)
                    | Ty::Iface(_)
                    | Ty::Array(_)
                    | Ty::Native(_)
            )
        )
    };
    // `visit` goes on into what was wrapped.
    let mut done = HashSet::new();
    for f in &mut p.fns {
        names::visit(&mut f.body, &mut |e| match &mut e.kind {
            ExprKind::Binary { op, lhs, rhs } if reference(lhs) || reference(rhs) => match op {
                BinOp::Eq => *op = BinOp::Same,
                BinOp::Ne => *op = BinOp::NotSame,
                _ => {}
            },
            ExprKind::Var(_)
                if inferred.nonnull.contains(&(e.span.start, e.span.end))
                    && done.insert((e.span.start, e.span.end)) =>
            {
                let inner = Expr {
                    kind: std::mem::replace(&mut e.kind, ExprKind::Null),
                    span: e.span,
                };
                e.kind = ExprKind::NonNull {
                    expr: Box::new(inner),
                };
            }
            _ => {}
        });
    }
}
