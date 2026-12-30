// Recursive-descent parser; stops at the first syntax error.

use super::ast::*;
use super::diag::{Code, Diagnostic, Span};
use super::lexer::{Tok, Token};
use super::msg;
use super::{features, ffi, native};

use std::collections::HashSet;

mod decls;
mod exprs;
mod stmts;

use decls::INTERFACE;
use exprs::int_min_abs;
pub use exprs::parse_format;

// Bounds recursion on hostile input (deeply nested parentheses or blocks).
pub const MAX_DEPTH: usize = 128;

/// Types of the prelude (`std/prelude.qx`), usable in every file without an import.
pub const PRELUDE_TYPES: &[&str] = &["Result", "Option"];

/// The prelude struct of `--experimental value-semantics`, if it is on: the explicit sharing
/// handle `Shared<T>` (docs/design/memory-model.md §2 rule 5).
pub fn values_prelude_struct() -> Option<&'static str> {
    features::value_semantics().then_some(super::values::SHARED)
}

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    depth: usize,
    // Names of the structs and enums this file declares (found before parsing, so types may be
    // used before their declaration).
    structs: HashSet<String>,
    enums: HashSet<String>,
    ifaces: HashSet<String>,
    // The structs, enums and interfaces declared with type parameters: only after one of these names is `<`
    // a list of type arguments (`Pair<int, String>`), so `a < b` stays a comparison.
    generics: HashSet<String>,
    // Type parameters in scope (of the generic declaration being parsed).
    tparams: Vec<String>,
    // Numbers the hidden variables of `for x in xs` loops.
    fresh: usize,
    // The `p` of each `x instanceof T p` in the statement being parsed.
    binds: Vec<(Ty, Ident)>,
}

type PResult<T> = Result<T, Diagnostic>;

// `extends I` of one type parameter, with the span of `I`.
type Bound = Option<(Ty, Span)>;

pub fn parse(toks: Vec<Token>) -> PResult<Program> {
    let mut structs = HashSet::new();
    let mut enums = HashSet::new();
    let mut ifaces = HashSet::new();
    let mut generics = HashSet::new();
    let mut depth = 0usize;
    for (i, w) in toks.windows(2).enumerate() {
        let set = match &w[0].tok {
            Tok::LBrace => {
                depth += 1;
                continue;
            }
            Tok::RBrace => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Tok::Struct | Tok::Class if depth == 0 => &mut structs,
            Tok::Enum if depth == 0 => &mut enums,
            Tok::Ident(w) if depth == 0 && w == INTERFACE => &mut ifaces,
            _ => continue,
        };
        if let Tok::Ident(n) = &w[1].tok {
            set.insert(n.clone());
            if toks.get(i + 2).is_some_and(|t| t.tok == Tok::Lt) {
                generics.insert(n.clone());
            }
        }
    }
    // The prelude's generic enums are known in every file that does not declare its own type of
    // that name (the linker adds their declarations, `link::add_prelude`).
    for name in PRELUDE_TYPES {
        if !structs.contains(*name) && !enums.contains(*name) && !ifaces.contains(*name) {
            enums.insert(name.to_string());
            generics.insert(name.to_string());
        }
    }
    // `Shared<T>` of `--experimental value-semantics` likewise (`link::add_prelude`).
    let shared = values_prelude_struct();
    if let Some(name) = shared {
        if !structs.contains(name) && !enums.contains(name) && !ifaces.contains(name) {
            structs.insert(name.to_string());
            generics.insert(name.to_string());
        }
    }
    // Built-in `List<T>`, `Map<K, V>` and `Random` (src/lang/native.rs), unless the file
    // declares its own type of that name.
    for name in native::GENERIC {
        if !structs.contains(*name) && !enums.contains(*name) && !ifaces.contains(*name) {
            generics.insert(name.to_string());
        }
    }
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
        structs,
        enums,
        ifaces,
        generics,
        tparams: Vec::new(),
        fresh: 0,
        binds: Vec::new(),
    };
    let mut imports = Vec::new();
    while p.peek() == &Tok::Import {
        imports.push(p.import()?);
    }
    let mut fns = Vec::new();
    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut ifaces = Vec::new();
    while p.peek() != &Tok::Eof {
        if p.peek() == &Tok::Import {
            return Err(Diagnostic::new(
                Code::MisplacedImport,
                p.span(),
                msg::misplaced_import(),
            ));
        }
        if matches!(p.peek(), Tok::Struct | Tok::Class) {
            structs.push(p.struct_decl()?);
        } else if p.peek() == &Tok::Enum {
            enums.push(p.enum_decl()?);
        } else if p.at_interface() {
            ifaces.push(p.iface_decl()?);
        } else if p.at_constant() {
            fns.push(p.constant()?);
        } else if p.at_extern() {
            let (wrapper, stub) = p.extern_decl()?;
            fns.push(wrapper);
            fns.push(stub);
        } else {
            fns.push(p.fn_decl()?);
        }
    }
    Ok(Program {
        imports,
        structs,
        enums,
        ifaces,
        fns,
        consts: Default::default(),
    })
}

// A contextual word (`docs/design/memory-model.md`), not a keyword.
const INOUT: &str = "inout";

const EXTENDS: &str = "extends";

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }

    fn span(&self) -> Span {
        self.toks[self.pos].span
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    fn span_at(&self, n: usize) -> Span {
        self.toks[(self.pos + n).min(self.toks.len() - 1)].span
    }

    // Java/C `++` or `--` at token `n`: two `+` or two `-` written together.
    fn incdec_at(&self, n: usize) -> Option<&'static str> {
        let op = match (self.peek_at(n), self.peek_at(n + 1)) {
            (Tok::Plus, Tok::Plus) => "++",
            (Tok::Minus, Tok::Minus) => "--",
            _ => return None,
        };
        (self.span_at(n).end == self.span_at(n + 1).start).then_some(op)
    }

    // `i++` / `i--` written after `target`; `i--1` (`i - -1`) is not one, since an operand follows.
    fn postfix_incdec(&self, target: &Expr) -> Option<Diagnostic> {
        let op = self.incdec_at(0)?;
        if !matches!(
            self.peek_at(2),
            Tok::Semi | Tok::RParen | Tok::RBracket | Tok::RBrace | Tok::Comma | Tok::Eof
        ) {
            return None;
        }
        let name = match &target.kind {
            ExprKind::Var(n) => n.clone(),
            _ => "x".to_string(),
        };
        Some(self.incdec_error(op, &name))
    }

    fn incdec_error(&self, op: &str, target: &str) -> Diagnostic {
        let span = self.span().to(self.span_at(1));
        let compound = if op == "++" { "+=" } else { "-=" };
        Diagnostic::new(Code::CStyleSyntax, span, msg::no_incdec(op))
            .with_help(msg::help_incdec(target, compound))
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }

    fn unexpected(&self, message: String) -> Diagnostic {
        Diagnostic::new(Code::UnexpectedToken, self.span(), message)
    }

    fn expect(&mut self, t: Tok) -> PResult<Span> {
        if self.peek() == &t {
            Ok(self.bump().span)
        } else {
            let want = format!("`{}`", t.symbol().unwrap_or_default());
            Err(self.unexpected(msg::expected_token(&want, &self.peek().describe())))
        }
    }

    fn ident(&mut self) -> PResult<Ident> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                let span = self.bump().span;
                Ok(Ident { name, span })
            }
            t => Err(self.unexpected(msg::expected_ident(&t.describe()))),
        }
    }

    // Declared names: type names are rejected so that `(int) x` is always a cast.
    fn name(&mut self) -> PResult<Ident> {
        let id = self.ident()?;
        if Ty::from_name(&id.name).is_some() {
            return Err(Diagnostic::new(
                Code::TypeNameAsIdent,
                id.span,
                msg::type_name_as_ident(&id.name),
            ));
        }
        Ok(id)
    }

    fn ty(&mut self) -> PResult<(Ty, Span)> {
        match self.peek().clone() {
            // Local declarations handle `var` before calling `ty`.
            Tok::Var => Err(Diagnostic::new(
                Code::VarNotAllowed,
                self.span(),
                msg::var_not_allowed(),
            )),
            Tok::Ident(name) => {
                let span = self.bump().span;
                let Some(mut t) = self.named_ty(&name) else {
                    return Err(Diagnostic::new(
                        Code::UnknownType,
                        span,
                        msg::unknown_type(&name),
                    ));
                };
                let mut end = span;
                // `Pair<int, String>`: the arguments of a generic type.
                if self.generics.contains(&name)
                    && !self.tparams.contains(&name)
                    && self.peek() == &Tok::Lt
                {
                    let (args, close) = self.type_args()?;
                    t = Ty::instance(t, &args);
                    end = close;
                }
                // `int[]`, `double[][]`: each `[]` wraps the type in an array.
                // `Body?`: or `null`.
                let mut wraps = 0;
                loop {
                    if self.peek() == &Tok::LBracket && self.peek_at(1) == &Tok::RBracket {
                        self.enter()?;
                        self.bump();
                        end = self.bump().span;
                        t = Ty::array_of(t);
                    } else if self.at_nullable() {
                        self.enter()?;
                        end = self.bump().span;
                        t = Ty::opt_of(t);
                    } else {
                        break;
                    }
                    wraps += 1;
                }
                self.depth -= wraps;
                Ok((t, span.to(end)))
            }
            t => Err(self.unexpected(msg::expected_type(&t.describe()))),
        }
    }

    // A word of the 2026 edition that is a name elsewhere.
    fn at_word(&self, word: &str) -> bool {
        features::modern() && matches!(self.peek(), Tok::Ident(n) if n == word)
    }

    // The `?` of a type in the 2026 edition.
    fn at_nullable(&self) -> bool {
        self.peek() == &Tok::Question && features::modern()
    }

    // `<int, String>`: type arguments, through the closing `>`.
    fn type_args(&mut self) -> PResult<(Vec<Ty>, Span)> {
        self.enter()?;
        self.expect(Tok::Lt)?;
        let mut args = vec![self.ty()?.0];
        while self.eat(&Tok::Comma) {
            args.push(self.ty()?.0);
        }
        let end = self.expect(Tok::Gt)?;
        self.depth -= 1;
        Ok((args, end))
    }

    fn eat_word(&mut self, word: &str) -> bool {
        if matches!(self.peek(), Tok::Ident(w) if w == word) {
            self.bump();
            true
        } else {
            false
        }
    }

    // `inout` before a parameter's type or a method's return type, with
    // `--experimental value-semantics` (docs/design/memory-model.md). It is a contextual word:
    // `inout` followed by a name and then `,`, `)` or `(` is a type named `inout`, and without
    // the feature `inout` is always an ordinary name. The one place that decides this syntax.
    fn inout_word(&mut self) -> Option<Span> {
        let word = matches!(self.peek(), Tok::Ident(n) if n == INOUT)
            && matches!(self.peek_at(1), Tok::Ident(_));
        let typed = !matches!(
            self.peek_at(2),
            Tok::Comma | Tok::RParen | Tok::LParen | Tok::Semi | Tok::Eq
        );
        if word && typed && features::value_semantics() {
            Some(self.bump().span)
        } else {
            None
        }
    }

    fn enter(&mut self) -> PResult<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diagnostic::new(
                Code::TooDeep,
                self.span(),
                msg::too_deep(MAX_DEPTH),
            ));
        }
        Ok(())
    }

    // A built-in type name, a type parameter in scope, or a struct, enum or interface of this
    // file.
    fn named_ty(&self, name: &str) -> Option<Ty> {
        if self.tparams.iter().any(|p| p == name) {
            return Some(Ty::param_named(name));
        }
        Ty::from_name(name)
            .or_else(|| self.structs.contains(name).then(|| Ty::struct_named(name)))
            .or_else(|| self.enums.contains(name).then(|| Ty::enum_named(name)))
            .or_else(|| self.ifaces.contains(name).then(|| Ty::iface_named(name)))
            .or_else(|| native::TYPES.contains(&name).then(|| Ty::native(name)))
    }

    fn is_type_name(&self, name: &str) -> bool {
        Ty::from_name(name).is_some()
            || self.structs.contains(name)
            || self.enums.contains(name)
            || self.ifaces.contains(name)
            || self.tparams.iter().any(|p| p == name)
            || native::TYPES.contains(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::lexer::lex;
    use super::*;

    fn parse_src(src: &str) -> PResult<Program> {
        parse(lex(src)?)
    }

    #[test]
    fn parses_precedence_and_statements() {
        let p = parse_src(
            "boolean f(int n) { int x = 1 + 2 * 3; x = -x; for i in 0..n { if x < 0 || i == 1 && true { x = x % 2; } else if false {} else {} } return n != x; }",
        )
        .unwrap();
        let f = &p.fns[0];
        assert_eq!(f.ret, Ty::Boolean);
        assert_eq!(f.params[0].ty, Ty::Int);
        assert_eq!(f.body.stmts.len(), 4);
        let Stmt::Decl {
            init, is_final, ty, ..
        } = &f.body.stmts[0]
        else {
            panic!()
        };
        assert!(!is_final);
        assert_eq!(*ty, Some(Ty::Int));
        let ExprKind::Binary { op, rhs, .. } = &init.kind else {
            panic!()
        };
        assert_eq!(*op, BinOp::Add);
        assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::Mul, .. }));
    }

    #[test]
    fn java_style_declarations_and_methods() {
        let p = parse_src(
            "void main() { final double t = 0.5; Qubit q = qubit(); BitReg m = measure(qreg(2)); println(\"{}\", m.asInt()); }",
        )
        .unwrap();
        let f = &p.fns[0];
        assert_eq!(f.ret, Ty::Void);
        assert!(matches!(
            f.body.stmts[0],
            Stmt::Decl {
                is_final: true,
                ty: Some(Ty::Double),
                ..
            }
        ));
        assert!(matches!(
            f.body.stmts[1],
            Stmt::Decl {
                ty: Some(Ty::Qubit),
                ..
            }
        ));
        let Stmt::Expr(call) = &f.body.stmts[3] else {
            panic!()
        };
        let ExprKind::Call { args, .. } = &call.kind else {
            panic!()
        };
        assert!(matches!(&args[1].kind, ExprKind::Method { name, .. } if name.name == "asInt"));
    }

    #[test]
    fn no_tail_expressions() {
        let e = parse_src("int f() { 1 + 2 }").unwrap_err();
        assert_eq!(e.code, Code::UnexpectedToken);
    }

    #[test]
    fn syntax_errors_have_codes() {
        assert_eq!(
            parse_src("void main() { int x = ; }").unwrap_err().code,
            Code::UnexpectedToken
        );
        assert_eq!(
            parse_src("void main() { long x = 1; }").unwrap_err().code,
            Code::UnknownType
        );
        assert_eq!(
            parse_src("void main() { int x; }").unwrap_err().code,
            Code::UnexpectedToken
        );
        assert_eq!(
            parse_src("void main() { a < b < c; }").unwrap_err().code,
            Code::UnexpectedToken
        );
        assert_eq!(
            parse_src(r#"void main() { println("{x}"); }"#)
                .unwrap_err()
                .code,
            Code::BadFormat
        );
        let deep = format!(
            "void main() {{ int x = {}1{}; }}",
            "(".repeat(500),
            ")".repeat(500)
        );
        assert_eq!(parse_src(&deep).unwrap_err().code, Code::TooDeep);
        // Spaced: `--` written together is the Java decrement (`Q0113`).
        let neg = format!("void main() {{ int x = {}1; }}", "- ".repeat(500));
        assert_eq!(parse_src(&neg).unwrap_err().code, Code::TooDeep);
    }

    #[test]
    fn format_strings() {
        assert_eq!(
            parse_format("a={} {{b}}").unwrap(),
            vec![
                FmtPiece::Lit("a=".into()),
                FmtPiece::Hole,
                FmtPiece::Lit(" {b}".into())
            ]
        );
        assert!(parse_format("{").is_none());
        assert!(parse_format("}").is_none());
    }
}
