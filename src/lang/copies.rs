// Value structs of `--experimental classes` (docs/design/classes.md). The engines share structs, so
// a read of a stored one that goes to a second place (a variable, field, element, argument or
// result) is copied. This pass marks those reads (`ExprKind::Copy`) where the checker saw a struct
// or a type parameter; `mono` knows the type and calls a function that makes the copy, or drops
// the mark. `p.pos.x`, `ps[i].move()` and `p.pos.x = v` only pass through a struct: no copy.

use std::collections::{HashMap, HashSet};

use super::ast::*;
use super::diag::Span;
use super::{features, names, numbers};

/// Types of the expressions and pattern variables that may hold a stored value struct.
#[derive(Debug, Default)]
pub struct Copies {
    pub exprs: HashMap<numbers::Key, Ty>,
    pub binds: HashMap<(usize, usize), Ty>,
}

pub fn mark(p: &mut Program, copies: &Copies) {
    if !features::classes() {
        return;
    }
    let mut m = Mark {
        copies,
        through: HashSet::new(),
    };
    for f in &mut p.fns {
        m.stores(&mut f.body);
        names::visit(&mut f.body, &mut |e| m.expr(e));
    }
}

/// `e` as a copy, if `ty` may be a value struct.
pub fn copy(e: Expr, ty: Ty) -> Expr {
    if !features::classes() || !matches!(ty, Ty::Struct(_) | Ty::Param(_)) {
        return e;
    }
    Expr {
        span: e.span,
        kind: ExprKind::Copy {
            ty,
            elems: false,
            expr: Box::new(e),
        },
    }
}

struct Mark<'a> {
    copies: &'a Copies,
    // Expressions a longer path goes through, and marked ones.
    through: HashSet<numbers::Key>,
}

impl Mark<'_> {
    // `names::visit` comes to an expression before its parts.
    fn expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Field { recv: x, .. }
            | ExprKind::Method { recv: x, .. }
            | ExprKind::Index { base: x, .. } => {
                self.through.insert(numbers::key(x));
            }
            ExprKind::Lambda { body, .. } => self.stores(body),
            _ => {}
        }
        let key = numbers::key(e);
        let Some(&ty) = self.copies.exprs.get(&key) else {
            return;
        };
        if self.through.insert(key) {
            let span = e.span;
            let inner = std::mem::replace(&mut e.kind, ExprKind::Null);
            let inner = Expr { kind: inner, span };
            e.kind = ExprKind::Copy {
                ty,
                // The checker records arrays only where they are new.
                elems: matches!(ty, Ty::Array(_)),
                expr: Box::new(inner),
            };
        }
    }

    // The places statements store through, and the copies of what patterns bind.
    fn stores(&mut self, b: &mut Block) {
        for s in &mut b.stmts {
            match s {
                Stmt::If(i) => self.if_stmt(i),
                Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Checked(body) => {
                    self.stores(body)
                }
                Stmt::Match { arms, .. } => {
                    for a in arms {
                        self.stores(&mut a.body);
                        let PatKind::Variant { binds, .. } = &a.pat.kind else {
                            continue;
                        };
                        let copied = binds.iter().filter_map(|n| self.bind(n));
                        let copied: Vec<Stmt> = copied.collect();
                        a.body.stmts.splice(0..0, copied);
                    }
                }
                Stmt::SetIndex { base, .. } | Stmt::SetField { base, .. } => {
                    self.through.insert(numbers::key(base));
                }
                _ => {}
            }
        }
    }

    fn if_stmt(&mut self, i: &mut IfStmt) {
        self.stores(&mut i.then);
        match &mut i.els {
            Some(Else::Block(b)) => self.stores(b),
            Some(Else::If(i)) => self.if_stmt(i),
            None => {}
        }
    }

    fn bind(&self, n: &Ident) -> Option<Stmt> {
        let ty = *self.copies.binds.get(&(n.span.start, n.span.end))?;
        // An empty span: the checker did not see this use.
        let var = Expr {
            kind: ExprKind::Var(n.name.clone()),
            span: Span::new(n.span.start, n.span.start),
        };
        Some(Stmt::Decl {
            ty: Some(ty),
            ty_span: n.span,
            name: n.clone(),
            is_final: false,
            init: copy(var, ty),
        })
    }
}

/// `#copy:S`, which makes a struct with the same fields, and `#copies:S`, which does it for every
/// element of a new array. The names cannot be written in a program.
pub fn function(ty: Ty, structs: &HashMap<Ty, StructDecl>, more: &mut Vec<Ty>) -> Option<FnDecl> {
    let span = Span::default();
    let ident = |n: &str| Ident {
        name: n.to_string(),
        span,
    };
    let e = |kind| Expr { kind, span };
    let var = |n: &str| e(ExprKind::Var(n.to_string()));
    let mut copied = |x: Expr, t: Ty| {
        if structs.get(&t).is_none_or(|s| !s.value) {
            return x;
        }
        more.push(t);
        e(ExprKind::Call {
            name: ident(&name(t)),
            args: vec![x],
        })
    };
    let ret = |value: Expr| Stmt::Return {
        value: Some(value),
        span,
    };
    let stmts = match ty.elem() {
        Some(t) => {
            let at = |base: Expr| {
                e(ExprKind::Index {
                    base: Box::new(base),
                    index: Box::new(var("i")),
                })
            };
            let set = Stmt::SetIndex {
                base: var("v"),
                index: var("i"),
                op: None,
                value: copied(at(var("v")), t),
                span,
            };
            let len = e(ExprKind::Call {
                name: ident("len"),
                args: vec![var("v")],
            });
            let each = Stmt::For {
                var: ident("i"),
                start: e(ExprKind::Int(0)),
                end: len,
                body: Block {
                    stmts: vec![set],
                    close: span,
                },
            };
            vec![each, ret(var("v"))]
        }
        None => {
            let fields = &structs.get(&ty)?.fields;
            let args = fields.iter().map(|f| {
                let read = e(ExprKind::Field {
                    recv: Box::new(var("v")),
                    name: ident(&f.name.name),
                });
                copied(read, f.ty)
            });
            let args = args.collect();
            vec![ret(e(ExprKind::NewStruct { ty, args }))]
        }
    };
    Some(FnDecl {
        public: None,
        tparams: Vec::new(),
        bounds: Vec::new(),
        name: ident(&name(ty)),
        params: vec![Param {
            consume: None,
            inout: None,
            name: ident("v"),
            ty,
            ty_span: span,
        }],
        ret: ty,
        ret_span: span,
        body: Block { stmts, close: span },
        method: None,
        mutating: None,
        modern: false,
        constant: false,
    })
}

pub fn name(ty: Ty) -> String {
    format!("#copy:{}", ty.key_name())
}
