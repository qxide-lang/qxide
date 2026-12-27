// Declarations: imports, functions, structs, enums, interfaces, constants and `extern`.

use super::*;

// Contextual keywords: ordinary identifiers everywhere else, so existing names keep working.
pub(super) const INTERFACE: &str = "interface";

// `extern "lib" ...` at the top level: an identifier followed by a string is no other item.
const EXTERN: &str = "extern";
const IMPLEMENTS: &str = "implements";

// Before an interface method with a body (2026 edition).
const DEFAULT: &str = "default";

impl Parser {
    // `<A, B>`: the type parameters of a generic declaration (none without a `<`).
    fn type_params(&mut self) -> PResult<Vec<Ident>> {
        let mut params = Vec::new();
        if self.eat(&Tok::Lt) {
            params.push(self.name()?);
            while self.eat(&Tok::Comma) {
                params.push(self.name()?);
            }
            self.expect(Tok::Gt)?;
        }
        Ok(params)
    }

    // `<T, U extends Shape>`: the type parameters of a generic function and their bounds. Each
    // parameter is in scope from its own bound on (`<T extends Ordered<T>>`).
    fn bounded_type_params(&mut self) -> PResult<(Vec<Ident>, Vec<Bound>)> {
        let (mut params, mut bounds) = (Vec::new(), Vec::new());
        if self.eat(&Tok::Lt) {
            loop {
                let p = self.name()?;
                self.tparams.push(p.name.clone());
                params.push(p);
                bounds.push(if self.eat_word(EXTENDS) {
                    Some(self.ty()?)
                } else {
                    None
                });
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::Gt)?;
        }
        Ok((params, bounds))
    }

    // `interface Name` at the start of a top-level item.
    pub(super) fn at_interface(&self) -> bool {
        matches!(self.peek(), Tok::Ident(w) if w == INTERFACE)
            && matches!(self.peek_at(1), Tok::Ident(_))
    }

    // `implements A, B<int>` after the name of a struct or enum (none without the word).
    fn implements(&mut self) -> PResult<Vec<(Ty, Span)>> {
        let mut out = Vec::new();
        if self.eat_word(IMPLEMENTS) {
            out.push(self.ty()?);
            while self.eat(&Tok::Comma) {
                out.push(self.ty()?);
            }
        }
        Ok(out)
    }

    // `interface Name<T> { Ret method(Type a); ... }`; in the 2026 edition also `extends A, B` and
    // `default Ret method(Type a) { ... }`.
    pub(super) fn iface_decl(&mut self) -> PResult<IfaceDecl> {
        self.bump();
        let name = self.name()?;
        let params = self.type_params()?;
        self.tparams = params.iter().map(|p| p.name.clone()).collect();
        let mut extends = Vec::new();
        if features::modern() && self.eat_word(EXTENDS) {
            extends.push(self.ty()?);
            while self.eat(&Tok::Comma) {
                extends.push(self.ty()?);
            }
        }
        self.expect(Tok::LBrace)?;
        let (mut methods, mut defaults) = (Vec::new(), Vec::new());
        while self.peek() != &Tok::RBrace {
            // `default` is an ordinary name elsewhere, even of a type.
            let default = features::modern()
                && matches!(self.peek_at(1), Tok::Ident(_))
                && !matches!(self.peek_at(2), Tok::LParen)
                && self.eat_word(DEFAULT);
            let (ret, ret_span) = self.ty()?;
            let name = self.name()?;
            if default {
                let f = self.method(None, ret, ret_span, name.clone())?;
                methods.push(MethodSig {
                    name,
                    params: f.params.clone(),
                    ret,
                    ret_span,
                    default,
                    from: None,
                });
                defaults.push(f);
                continue;
            }
            let params = self.params()?;
            if features::modern() && self.peek() == &Tok::LBrace {
                let e = self.unexpected(msg::expected_token("`;`", "`{`"));
                return Err(e.with_help(msg::help_default_method()));
            }
            self.expect(Tok::Semi)?;
            methods.push(MethodSig {
                name,
                params,
                ret,
                ret_span,
                default,
                from: None,
            });
        }
        self.expect(Tok::RBrace)?;
        self.tparams.clear();
        Ok(IfaceDecl {
            name,
            params,
            methods,
            extends,
            above: Vec::new(),
            defaults,
        })
    }

    // `final` or `public final` between declarations of the 2026 edition.
    pub(super) fn at_constant(&self) -> bool {
        features::modern()
            && (self.peek() == &Tok::Final
                || (self.peek() == &Tok::Public && self.peek_at(1) == &Tok::Final))
    }

    // `public final int SEA = 63;`
    pub(super) fn constant(&mut self) -> PResult<FnDecl> {
        let public = (self.peek() == &Tok::Public).then(|| self.bump().span);
        let start = self.expect(Tok::Final)?;
        let (ret, ret_span) = self.ty()?;
        let name = self.name()?;
        self.expect(Tok::Eq)?;
        if self.peek() == &Tok::LBrace {
            return Err(Diagnostic::new(
                Code::BadConst,
                ret_span,
                msg::constant_type(ret.name()),
            ));
        }
        let value = self.expr()?;
        let close = self.expect(Tok::Semi)?;
        Ok(FnDecl {
            public,
            tparams: Vec::new(),
            bounds: Vec::new(),
            name,
            params: Vec::new(),
            ret,
            ret_span,
            body: Block {
                stmts: vec![Stmt::Return {
                    value: Some(value),
                    span: start.to(close),
                }],
                close,
            },
            method: None,
            mutating: None,
            modern: true,
            constant: true,
        })
    }

    pub(super) fn at_extern(&self) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n == EXTERN)
            && matches!(self.peek_at(1), Tok::Str(_))
    }

    // `extern "lib" double cos(double x);` (src/lang/ffi.rs): a function `cos` whose body calls
    // the std stub `std.ffi.lib@cos(d)d`, plus that stub. The linker checks the types and the
    // permission; the host loads the library.
    pub(super) fn extern_decl(&mut self) -> PResult<(FnDecl, FnDecl)> {
        let kw = self.bump().span;
        let t = self.bump();
        // `at_extern` saw the string.
        let lib = match t.tok {
            Tok::Str(s) => s,
            _ => String::new(),
        };
        let lib_span = t.span;
        let (ret, ret_span) = self.ty()?;
        let name = self.name()?;
        let params = self.params()?;
        let semi = self.expect(Tok::Semi)?;
        let span = kw.to(semi);
        let tys: Vec<Ty> = params.iter().map(|p| p.ty).collect();
        let stub_name = ffi::stub_name(&lib, &name.name, &tys, ret);
        let call = Expr {
            kind: ExprKind::Call {
                name: Ident {
                    name: stub_name.clone(),
                    span: name.span,
                },
                args: params
                    .iter()
                    .map(|p| Expr {
                        kind: ExprKind::Var(p.name.name.clone()),
                        span: p.name.span,
                    })
                    .collect(),
            },
            span,
        };
        let body = if ret == Ty::Void {
            vec![Stmt::Expr(call)]
        } else {
            vec![Stmt::Return {
                value: Some(call),
                span,
            }]
        };
        let default = match ret {
            t if t.is_int() => Some(ExprKind::Int(0)),
            Ty::Double => Some(ExprKind::Double(0.0)),
            _ => None,
        };
        let stub_body = default.map_or_else(Vec::new, |kind| {
            vec![Stmt::Return {
                value: Some(Expr { kind, span }),
                span,
            }]
        });
        let stub = FnDecl {
            public: None,
            tparams: Vec::new(),
            bounds: Vec::new(),
            name: Ident {
                name: stub_name,
                span: lib_span,
            },
            params: params.clone(),
            ret,
            ret_span,
            body: Block {
                stmts: stub_body,
                close: semi,
            },
            method: None,
            mutating: None,
            modern: features::modern(),
            constant: false,
        };
        let wrapper = FnDecl {
            public: None,
            tparams: Vec::new(),
            bounds: Vec::new(),
            name,
            params,
            ret,
            ret_span,
            body: Block {
                stmts: body,
                close: semi,
            },
            method: None,
            mutating: None,
            modern: features::modern(),
            constant: false,
        };
        Ok((wrapper, stub))
    }

    // `(Type a, consume Type b)`
    pub(super) fn params(&mut self) -> PResult<Vec<Param>> {
        self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        while self.peek() != &Tok::RParen {
            let consume = if self.peek() == &Tok::Consume {
                Some(self.bump().span)
            } else {
                None
            };
            let inout = self.inout_word();
            let (ty, ty_span) = self.ty()?;
            let pname = self.name()?;
            params.push(Param {
                consume,
                inout,
                name: pname,
                ty,
                ty_span,
            });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen)?;
        Ok(params)
    }

    // A method of a struct or enum, after its return type and name: `(params) { ... }`. The
    // type parameters of the declaring type stay in scope.
    fn method(
        &mut self,
        mutating: Option<Span>,
        ret: Ty,
        ret_span: Span,
        name: Ident,
    ) -> PResult<FnDecl> {
        let params = self.params()?;
        let body = self.block()?;
        Ok(FnDecl {
            modern: features::modern(),
            constant: false,
            public: None,
            tparams: Vec::new(),
            bounds: Vec::new(),
            name,
            params,
            ret,
            ret_span,
            body,
            method: None,
            mutating,
        })
    }

    // `import a.b.c;` or `import a.b.*;`: at least a module and an item.
    pub(super) fn import(&mut self) -> PResult<Import> {
        let start = self.bump().span;
        let mut module = vec![self.ident()?];
        let mut item = None;
        let mut wildcard = false;
        while self.eat(&Tok::Dot) {
            if self.peek() == &Tok::Star {
                self.bump();
                wildcard = true;
                break;
            }
            module.push(self.ident()?);
        }
        let end = self.expect(Tok::Semi)?;
        let span = start.to(end);
        if !wildcard {
            if module.len() < 2 {
                return Err(Diagnostic::new(
                    Code::BadImportPath,
                    span,
                    msg::bad_import_path(),
                ));
            }
            item = module.pop();
        }
        Ok(Import { module, item, span })
    }

    // `struct Name<A, B> implements I { Type field; ... Ret method(...) { ... } ... }`: fields
    // and methods, in any order.
    pub(super) fn struct_decl(&mut self) -> PResult<StructDecl> {
        let class = self.bump().tok == Tok::Class;
        let name = self.name()?;
        let params = self.type_params()?;
        self.tparams = params.iter().map(|p| p.name.clone()).collect();
        let parent = if class && self.eat_word("extends") {
            Some(self.ty()?)
        } else {
            None
        };
        let implements = self.implements()?;
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        while self.peek() != &Tok::RBrace {
            // `<U> List<U> map(Fn<T, U> f) { ... }` of the 2026 edition.
            if features::modern() && self.peek() == &Tok::Lt {
                let owner = self.tparams.len();
                let (tparams, bounds) = self.bounded_type_params()?;
                let (ty, ty_span) = self.ty()?;
                let name = self.name()?;
                let mut f = self.method(None, ty, ty_span, name)?;
                (f.tparams, f.bounds) = (tparams, bounds);
                methods.push(f);
                self.tparams.truncate(owner);
                continue;
            }
            let mutating = self.inout_word();
            let (ty, ty_span) = self.ty()?;
            let name = self.name()?;
            if self.peek() == &Tok::LParen || mutating.is_some() {
                methods.push(self.method(mutating, ty, ty_span, name)?);
                continue;
            }
            self.expect(Tok::Semi)?;
            fields.push(Field { ty, ty_span, name });
        }
        self.expect(Tok::RBrace)?;
        self.tparams.clear();
        Ok(StructDecl {
            name,
            class,
            value: !class && features::modern(),
            params,
            parent,
            implements,
            fields,
            methods,
            prelude: false,
        })
    }

    // `enum Name { A, B(Type x, Type y), ... }` (a trailing comma is allowed); methods follow the
    // variants after a `;`: `enum Name implements I { A, B; Ret method() { ... } }`.
    pub(super) fn enum_decl(&mut self) -> PResult<EnumDecl> {
        self.bump();
        let name = self.name()?;
        let params = self.type_params()?;
        self.tparams = params.iter().map(|p| p.name.clone()).collect();
        let implements = self.implements()?;
        self.expect(Tok::LBrace)?;
        let mut variants = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Semi) {
            let vname = self.name()?;
            let mut fields = Vec::new();
            if self.eat(&Tok::LParen) {
                while self.peek() != &Tok::RParen {
                    let (ty, ty_span) = self.ty()?;
                    let name = self.name()?;
                    fields.push(Field { ty, ty_span, name });
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.expect(Tok::RParen)?;
            }
            variants.push(Variant {
                name: vname,
                fields,
            });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        // An enum needs a first variant: it is the default value.
        if variants.is_empty() {
            return Err(self.unexpected(msg::expected_ident(&self.peek().describe())));
        }
        let mut methods = Vec::new();
        if self.eat(&Tok::Semi) {
            while self.peek() != &Tok::RBrace {
                let mutating = self.inout_word();
                let (ty, ty_span) = self.ty()?;
                let name = self.name()?;
                methods.push(self.method(mutating, ty, ty_span, name)?);
            }
        }
        self.expect(Tok::RBrace)?;
        self.tparams.clear();
        Ok(EnumDecl {
            name,
            params,
            implements,
            variants,
            methods,
            prelude: false,
        })
    }

    // `[public] [<T, U>] ReturnType name(Type a, consume Type b) { ... }`
    pub(super) fn fn_decl(&mut self) -> PResult<FnDecl> {
        let public = if self.peek() == &Tok::Public {
            Some(self.bump().span)
        } else {
            None
        };
        self.tparams.clear();
        let (tparams, bounds) = self.bounded_type_params()?;
        let (ret, ret_span) = self.ty()?;
        let name = self.name()?;
        let params = self.params()?;
        let body = self.block()?;
        self.tparams.clear();
        Ok(FnDecl {
            public,
            tparams,
            bounds,
            name,
            params,
            ret,
            ret_span,
            body,
            method: None,
            mutating: None,
            modern: features::modern(),
            constant: false,
        })
    }
}
