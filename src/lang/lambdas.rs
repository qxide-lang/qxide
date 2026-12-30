// Function values of the 2026 edition (docs/design/edition-2026.md): `(x, y) -> x * y` where an
// interface with one method is expected. The checker records what each lambda is and captures;
// this pass turns it into a hidden struct that holds the captured values and implements the
// interface, and the lambda into a `new` of it. The engines see only structs and interfaces.

use std::collections::{HashMap, HashSet};

use super::ast::*;
use super::diag::Span;
use super::names;

type At = (usize, usize);

// Names of the hidden structs; `:` cannot be written in a program.
const PREFIX: &str = "lambda:";

/// What the checker found out about a lambda.
#[derive(Debug, Default)]
pub struct Lambda {
    pub iface: Option<Ty>,
    pub method: String,
    pub params: Vec<Ty>,
    pub ret: Option<Ty>,
    /// The variables of the enclosing function it uses, in order of first use, with one use.
    pub captures: Vec<(String, Ty, Span)>,
    /// Every use of them in the body.
    pub uses: HashSet<At>,
}

/// Lambdas by span.
pub type Lambdas = HashMap<At, Lambda>;

fn at(s: Span) -> At {
    (s.start, s.end)
}

// The field that holds a captured variable. A method's `this` cannot name a field.
fn field(name: &str) -> String {
    match name {
        "this" => "this:outer".to_string(),
        n => n.to_string(),
    }
}

// What a lambda takes over from the function it is written in.
struct Home {
    tparams: Vec<Ident>,
    modern: bool,
    // In a default method, the type parameter of `this` and the interface.
    this: Option<(Ty, Ty)>,
}

impl Home {
    fn of(f: &FnDecl) -> Home {
        let this = f
            .params
            .first()
            .filter(|_| f.method.is_some())
            .map(|p| p.ty);
        let iface = f.bounds.first().copied().flatten();
        Home {
            tparams: f.tparams.clone(),
            modern: f.modern,
            this: this
                .filter(|t| matches!(t, Ty::Param(_)))
                .zip(iface.map(|(t, _)| t)),
        }
    }

    // The type arguments of the struct of a lambda with these captures. It holds the `this` of a
    // default method as an interface value: a struct for each type of `this` would implement the
    // interface too, and so need the method for itself, without end.
    fn args(&self, captures: &[(String, Ty, Span)]) -> Vec<Ty> {
        let params = self.tparams.iter().map(|p| Ty::param_named(&p.name));
        let plain = |t: Ty, this: Ty| {
            t.opt().unwrap_or(t) == this || t.subst(&|p| (p == this).then_some(Ty::Error)) == t
        };
        match self.this {
            Some((this, iface)) if captures.iter().all(|(_, t, _)| plain(*t, this)) => {
                params.map(|p| if p == this { iface } else { p }).collect()
            }
            _ => params.collect(),
        }
    }
}

/// Whether `s` is a struct `lift` made.
pub fn is_lambda(s: &StructDecl) -> bool {
    s.name.name.starts_with(PREFIX)
}

/// Lifts every lambda of `p` into a struct.
pub fn lift(p: &mut Program, lambdas: &Lambdas) {
    if lambdas.is_empty() {
        return;
    }
    let mut structs = Vec::new();
    for f in &mut p.fns {
        let home = Home::of(f);
        body(&mut f.body, lambdas, &home, &mut structs);
    }
    for s in &mut structs {
        if let Some(&(iface, at)) = s.implements.first() {
            let above = p.supers(iface).into_iter();
            s.implements.extend(above.map(|t| (t, at)));
        }
    }
    p.structs.extend(structs);
    p.lift_methods();
}

fn body(b: &mut Block, lambdas: &Lambdas, home: &Home, out: &mut Vec<StructDecl>) {
    names::visit(b, &mut |e| {
        if matches!(e.kind, ExprKind::Lambda { .. }) {
            lambda(e, lambdas, home, out);
        }
    });
}

fn lambda(e: &mut Expr, lambdas: &Lambdas, home: &Home, out: &mut Vec<StructDecl>) {
    let Some(l) = lambdas.get(&at(e.span)) else {
        return;
    };
    let ExprKind::Lambda {
        params,
        body: code,
        value,
    } = &mut e.kind
    else {
        return;
    };
    let (Some(iface), Some(ret)) = (l.iface, l.ret) else {
        return;
    };
    let mut code = std::mem::replace(
        code,
        Block {
            stmts: Vec::new(),
            close: e.span,
        },
    );
    // `() -> run()` for a method that returns nothing.
    if *value && ret == Ty::Void {
        for s in &mut code.stmts {
            if let Stmt::Return { value: Some(x), .. } = s {
                *s = Stmt::Expr(x.clone());
            }
        }
    }
    // Inner lambdas first: their `new` uses this lambda's captures like the rest of the body.
    body(&mut code, lambdas, home, out);
    names::visit(&mut code, &mut |x| {
        let ExprKind::Var(n) = &x.kind else {
            return;
        };
        // `for x in xs` keeps `xs` in a hidden variable with the same span.
        let captured = l.captures.iter().any(|(name, ..)| name == n);
        if captured && l.uses.contains(&at(x.span)) {
            let name = Ident {
                name: field(n),
                span: x.span,
            };
            // An empty span: this `this` is no use of a captured one.
            let this = Expr {
                kind: ExprKind::Var("this".to_string()),
                span: Span::new(x.span.start, x.span.start),
            };
            x.kind = ExprKind::Field {
                recv: Box::new(this),
                name,
            };
        }
    });
    // The name cannot be written in a program.
    let name = Ident {
        name: format!("{PREFIX}{}", e.span.start),
        span: e.span,
    };
    let base = Ty::struct_named(&name.name);
    let method = FnDecl {
        public: None,
        tparams: Vec::new(),
        bounds: Vec::new(),
        name: Ident {
            name: l.method.clone(),
            span: e.span,
        },
        params: std::mem::take(params)
            .into_iter()
            .zip(&l.params)
            .map(|(name, &ty)| Param {
                consume: None,
                inout: None,
                ty_span: name.span,
                name,
                ty,
            })
            .collect(),
        ret,
        ret_span: e.span,
        body: code,
        method: None,
        mutating: None,
        modern: home.modern,
        constant: false,
    };
    // A captured value struct is a copy.
    let args = l.captures.iter().map(|(n, ty, span)| {
        let var = Expr {
            kind: ExprKind::Var(n.clone()),
            span: *span,
        };
        super::copies::copy(var, *ty)
    });
    let args: Vec<Expr> = args.collect();
    out.push(StructDecl {
        value: false,
        parent: None,
        name,
        class: false,
        params: home.tparams.clone(),
        implements: vec![(iface, e.span)],
        fields: l
            .captures
            .iter()
            .map(|(n, ty, span)| Field {
                ty: *ty,
                ty_span: *span,
                name: Ident {
                    name: field(n),
                    span: *span,
                },
            })
            .collect(),
        methods: vec![method],
        prelude: false,
    });
    let ty = if home.tparams.is_empty() {
        base
    } else {
        Ty::instance(base, &home.args(&l.captures))
    };
    e.kind = ExprKind::NewStruct { ty, args };
}
