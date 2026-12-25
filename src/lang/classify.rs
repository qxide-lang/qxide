// `qxide fix --classes`: a file whose structs are shared, as in the first edition, as
// one of the 2026 edition where they are classes, which behaves the same. Every `struct`
// becomes a `class`, and `new Body[n]`, whose elements a class does not have, a `fill` that makes
// each one with the default values.

use std::collections::{HashMap, HashSet};

use super::ast::*;
use super::diag::{Diagnostic, Span};
use super::lexer::{self, Tok};
use super::{features, names, native, parser};

/// The converted source and the 1-based lines of `new T[n]` that need a hand: a default value
/// this file cannot write, or an array nested in a way `fill` does not cover.
pub fn convert(src: &str) -> Result<(String, Vec<usize>), Vec<Diagnostic>> {
    features::with_edition(true, || {
        let mut out = src.to_string();
        let mut skipped = HashSet::new();
        // One array at a time: a length may hold another.
        loop {
            let program = parse(&out)?;
            let types = Types::of(&program);
            let Some((span, text)) = next_array(program, &types, &out, &mut skipped) else {
                break;
            };
            out.replace_range(span.start..span.end, &text);
            // What was skipped after the edit has moved; it is found again.
            skipped.retain(|at| *at < span.start);
        }
        let lines = skipped
            .iter()
            .map(|at| out[..*at].matches('\n').count() + 1);
        let mut lines: Vec<usize> = lines.collect();
        lines.sort_unstable();
        lines.dedup();
        let toks = lexer::lex(&out).map_err(|d| vec![d])?;
        for t in toks.iter().rev().filter(|t| t.tok == Tok::Struct) {
            out.replace_range(t.span.start..t.span.end, "class");
        }
        Ok((out, lines))
    })
}

fn parse(src: &str) -> Result<Program, Vec<Diagnostic>> {
    let toks = lexer::lex(src).map_err(|d| vec![d])?;
    parser::parse(toks).map_err(|d| vec![d])
}

struct Types {
    structs: HashMap<Ty, StructDecl>,
    enums: HashMap<Ty, EnumDecl>,
}

impl Types {
    fn of(p: &Program) -> Types {
        let structs = p.structs.iter();
        let enums = p.enums.iter();
        Types {
            structs: structs
                .map(|s| (Ty::struct_named(&s.name.name), s.clone()))
                .collect(),
            enums: enums
                .map(|e| (Ty::enum_named(&e.name.name), e.clone()))
                .collect(),
        }
    }

    // The value `new T[n]` gives its elements, as an expression.
    fn default(&self, t: Ty, depth: usize) -> Option<String> {
        if depth > 32 {
            return None;
        }
        Some(match t {
            Ty::Int | Ty::I32 | Ty::I16 | Ty::I8 => "0".into(),
            Ty::Double => "0.0".into(),
            Ty::F32 => "0.0f".into(),
            Ty::Boolean => "false".into(),
            Ty::String => "\"\"".into(),
            Ty::Array(_) => {
                let e = t.elem()?;
                // `new int[0][]` for `int[][]`.
                let (mut inner, mut more) = (e, String::new());
                while let Some(x) = inner.elem() {
                    inner = x;
                    more.push_str("[]");
                }
                format!("new {}[0]{more}", inner.name())
            }
            Ty::Native(_) if matches!(native::kind(t)?.0, "List" | "Map") => {
                format!("new {}()", t.name())
            }
            Ty::Struct(_) => {
                let s = self.structs.get(&t).filter(|s| s.params.is_empty())?;
                let args = s.fields.iter().map(|f| self.default(f.ty, depth + 1));
                let args: Option<Vec<String>> = args.collect();
                format!("new {}({})", t.name(), args?.join(", "))
            }
            Ty::Enum(_) => {
                let e = self.enums.get(&t).filter(|e| e.params.is_empty())?;
                let v = e.variants.first()?;
                let args = v.fields.iter().map(|f| self.default(f.ty, depth + 1));
                let args: Option<Vec<String>> = args.collect();
                let args = args?;
                if args.is_empty() {
                    format!("{}.{}", t.name(), v.name.name)
                } else {
                    format!("{}.{}({})", t.name(), v.name.name, args.join(", "))
                }
            }
            _ => return None,
        })
    }

    // Whether the default value of `t` has a struct in it, which a class does not have.
    fn has_struct(&self, t: Ty, depth: usize) -> bool {
        match t {
            _ if depth > 32 => true,
            Ty::Struct(_) => true,
            Ty::Enum(_) => self
                .enums
                .get(&t)
                .and_then(|e| e.variants.first())
                .is_some_and(|v| v.fields.iter().any(|f| self.has_struct(f.ty, depth + 1))),
            _ => false,
        }
    }
}

// The first `new T[n]` to change and its replacement; the start of one that cannot be changed
// goes to `skipped`.
fn next_array(
    mut p: Program,
    types: &Types,
    src: &str,
    skipped: &mut HashSet<usize>,
) -> Option<(Span, String)> {
    let mut found = None;
    let methods = p.structs.iter_mut().flat_map(|s| &mut s.methods);
    let methods = methods.chain(p.enums.iter_mut().flat_map(|e| &mut e.methods));
    let methods = methods.chain(p.ifaces.iter_mut().flat_map(|i| &mut i.defaults));
    for f in methods.chain(&mut p.fns) {
        names::visit(&mut f.body, &mut |e| {
            let ExprKind::NewArray { ty, dims } = &e.kind else {
                return;
            };
            let mut elem = *ty;
            for _ in dims {
                elem = elem.elem().unwrap_or(Ty::Error);
            }
            if found.is_some() || skipped.contains(&e.span.start) || !types.has_struct(elem, 0) {
                return;
            }
            let Some(mut text) = types.default(elem, 0) else {
                skipped.insert(e.span.start);
                return;
            };
            // Every length is evaluated once by `new`, and `fill` would repeat the inner ones.
            let plain = |d: &Expr| matches!(d.kind, ExprKind::Int(_) | ExprKind::Var(_));
            if !dims[1..].iter().all(plain) {
                skipped.insert(e.span.start);
                return;
            }
            for (k, d) in dims.iter().enumerate().rev() {
                let var = if k == 0 { "i".into() } else { format!("i{k}") };
                let len = &src[d.span.start..d.span.end];
                text = format!("fill({len}, {var} -> {text})");
            }
            found = Some((e.span, text));
        });
    }
    found
}
