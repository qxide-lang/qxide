// Top-level constants of the 2026 edition: `public final int SEA = 63;`. The parser makes each a
// function without parameters (`FnDecl::constant`), so importing, `public` and duplicate names
// work as for functions. After the check their values are computed once, every use becomes the
// value, and the functions disappear: the engines never see a constant.

use std::collections::HashMap;

use super::ast::*;
use super::diag::{Code, Diagnostic, Span};
use super::interp::Value;
use super::{machine, msg, names};

/// Uses of constants: the span of the name and the constant's qualified name.
pub type Uses = HashMap<(usize, usize), String>;

/// The expression of a constant.
pub fn init(f: &FnDecl) -> Option<&Expr> {
    match f.body.stmts.first() {
        Some(Stmt::Return { value: Some(e), .. }) if f.constant => Some(e),
        _ => None,
    }
}

/// Replaces the uses of constants by their values and removes the constants.
pub fn inline(p: &mut Program, uses: &Uses) -> Result<(), Diagnostic> {
    let (consts, fns): (Vec<_>, Vec<_>) = std::mem::take(&mut p.fns)
        .into_iter()
        .partition(|f| f.constant);
    p.fns = fns;
    if consts.is_empty() {
        return Ok(());
    }
    let mut e = Eval {
        decls: consts.iter().map(|f| (f.name.name.as_str(), f)).collect(),
        uses,
        values: HashMap::new(),
    };
    for f in &consts {
        e.constant(&f.name.name, f.name.span)?;
    }
    let values = e.values;
    for f in &mut p.fns {
        names::visit(&mut f.body, &mut |e| {
            if !matches!(e.kind, ExprKind::Var(_)) {
                return;
            }
            let name = uses.get(&(e.span.start, e.span.end));
            if let Some(kind) = name.and_then(|n| values.get(n)?.as_ref().and_then(literal)) {
                e.kind = kind;
            }
        });
    }
    Ok(())
}

fn literal(v: &Value) -> Option<ExprKind> {
    Some(match v {
        Value::Int(n) => ExprKind::Int(*n),
        Value::Double(x) => ExprKind::Double(*x),
        Value::Bool(b) => ExprKind::Bool(*b),
        Value::Str(s) => ExprKind::Str(vec![FmtPiece::Lit(s.to_string())]),
        _ => return None,
    })
}

struct Eval<'a> {
    decls: HashMap<&'a str, &'a FnDecl>,
    uses: &'a Uses,
    // `None` while the value is being computed.
    values: HashMap<String, Option<Value>>,
}

fn bad(at: Span) -> Diagnostic {
    Diagnostic::new(Code::BadConst, at, msg::not_constant())
}

impl Eval<'_> {
    fn constant(&mut self, name: &str, at: Span) -> Result<Value, Diagnostic> {
        match self.values.get(name) {
            Some(Some(v)) => return Ok(v.clone()),
            Some(None) => {
                let text = msg::constant_cycle(name);
                return Err(Diagnostic::new(Code::BadConst, at, text));
            }
            None => {}
        }
        let f = *self.decls.get(name).ok_or_else(|| bad(at))?;
        self.values.insert(name.to_string(), None);
        let v = self.expr(init(f).ok_or_else(|| bad(at))?)?;
        let v = machine::coerce(v, f.ret);
        self.values.insert(name.to_string(), Some(v.clone()));
        Ok(v)
    }

    fn expr(&mut self, e: &Expr) -> Result<Value, Diagnostic> {
        Ok(match &e.kind {
            ExprKind::Int(n) => Value::Int(*n),
            ExprKind::Double(x) => Value::Double(*x),
            ExprKind::Bool(b) => Value::Bool(*b),
            ExprKind::Str(_) => Value::Str(text(e).ok_or_else(|| bad(e.span))?.into()),
            ExprKind::Var(_) => {
                let name = self.uses.get(&(e.span.start, e.span.end));
                self.constant(&name.ok_or_else(|| bad(e.span))?.clone(), e.span)?
            }
            ExprKind::Unary { op, expr } => machine::unary(*op, self.expr(expr)?, e.span)?,
            ExprKind::Cast { ty, expr } => machine::cast(*ty, self.expr(expr)?, e.span)?,
            ExprKind::Binary { op, lhs, rhs } => {
                let (l, r) = (self.expr(lhs)?, self.expr(rhs)?);
                match (op, &l, &r) {
                    (BinOp::And, Value::Bool(a), Value::Bool(b)) => Value::Bool(*a && *b),
                    (BinOp::Or, Value::Bool(a), Value::Bool(b)) => Value::Bool(*a || *b),
                    (BinOp::Add, Value::Str(a), Value::Str(b)) => {
                        Value::Str(format!("{a}{b}").into())
                    }
                    _ => machine::binary(*op, l, r, e.span)?,
                }
            }
            _ => return Err(bad(e.span)),
        })
    }
}

/// The text of a string literal without `{}` holes.
fn text(e: &Expr) -> Option<String> {
    let ExprKind::Str(pieces) = &e.kind else {
        return None;
    };
    let mut out = String::new();
    for p in pieces {
        match p {
            FmtPiece::Lit(t) => out.push_str(t),
            FmtPiece::Hole => return None,
        }
    }
    Some(out)
}
