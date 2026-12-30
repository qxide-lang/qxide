// Statements: blocks, declarations, assignments, `if`, loops, `match` and its patterns.

use super::*;

impl Parser {
    // `while cond stmt;` without braces: Qxide bodies are always blocks.
    pub(super) fn body(&mut self, keyword: &str, example: &str) -> PResult<Block> {
        if self.peek() != &Tok::LBrace {
            return Err(Diagnostic::new(
                Code::CStyleSyntax,
                self.span(),
                msg::body_needs_braces(keyword),
            )
            .with_help(msg::help_body_braces(example)));
        }
        self.block()
    }

    // `for (int i = 0; i < n; i++)` or `for (int x : xs)`: the `(` after `for`. The help names the
    // loop variable when the header has the usual shape.
    fn c_style_for(&self) -> Diagnostic {
        let mut depth = 0usize;
        let mut each = false;
        let mut n = 0;
        loop {
            match self.peek_at(n) {
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                Tok::Colon if depth == 1 => {
                    each = true;
                    break;
                }
                Tok::Semi if depth == 1 => break,
                Tok::Eof => break,
                _ => {}
            }
            n += 1;
        }
        // The name just before `=` (counted loop) or `:` (for-each).
        let var = match (n >= 2, self.peek_at(n.saturating_sub(1))) {
            (true, Tok::Ident(v)) if each => Some(v.clone()),
            _ => match (self.peek_at(2), self.peek_at(3), self.peek_at(1)) {
                (Tok::Ident(v), Tok::Eq, _) => Some(v.clone()),
                (Tok::Eq, _, Tok::Ident(v)) => Some(v.clone()),
                _ => None,
            },
        };
        let var = var.unwrap_or_else(|| if each { "x" } else { "i" }.to_string());
        let help = if each {
            msg::help_c_for_each(&var)
        } else {
            msg::help_c_for(&var)
        };
        Diagnostic::new(Code::CStyleSyntax, self.span(), msg::c_style_for()).with_help(help)
    }

    // `match e { pattern => { ... } ... }` (a comma after an arm is allowed).
    fn match_stmt(&mut self) -> PResult<Stmt> {
        self.enter()?;
        let span = self.bump().span;
        let scrutinee = self.expr()?;
        self.expect(Tok::LBrace)?;
        let mut arms = Vec::new();
        while self.peek() != &Tok::RBrace {
            let pat = self.patterns()?;
            self.expect(Tok::FatArrow)?;
            let body = self.block()?;
            arms.push(Arm { pat, body });
            self.eat(&Tok::Comma);
        }
        self.expect(Tok::RBrace)?;
        self.depth -= 1;
        Ok(Stmt::Match {
            scrutinee,
            arms,
            span,
        })
    }

    // A pattern, or in the 2026 edition several for one arm: `1 | 2`.
    fn patterns(&mut self) -> PResult<Pattern> {
        let first = self.pattern()?;
        if !features::modern() || self.peek() != &Tok::Pipe {
            return Ok(first);
        }
        let start = first.span;
        let mut all = vec![first];
        while self.eat(&Tok::Pipe) {
            all.push(self.pattern()?);
        }
        Ok(Pattern {
            kind: PatKind::Or(all),
            span: start.to(self.prev_span()),
        })
    }

    // `_`, a literal (`-1`, `"a"`, `true`), or a variant with bindings: `Shape.Rect(w, _)`.
    fn pattern(&mut self) -> PResult<Pattern> {
        let start = self.span();
        let kind =
            match self.peek().clone() {
                Tok::Ident(n) if n == "_" => {
                    self.bump();
                    PatKind::Wild
                }
                Tok::Int(n) | Tok::Long(n) => {
                    self.bump();
                    PatKind::Int(n)
                }
                Tok::Minus if matches!(self.peek_at(1), Tok::Int(_) | Tok::Long(_)) => {
                    self.bump();
                    let (Tok::Int(n) | Tok::Long(n)) = self.bump().tok else {
                        unreachable!("checked above")
                    };
                    PatKind::Int(-n)
                }
                Tok::Minus if matches!(self.peek_at(1), Tok::IntMinAbs) => {
                    self.bump();
                    self.bump();
                    PatKind::Int(i64::MIN)
                }
                Tok::IntMinAbs => return Err(int_min_abs(start)),
                Tok::True | Tok::False => PatKind::Bool(self.bump().tok == Tok::True),
                Tok::Str(text) => {
                    self.bump();
                    PatKind::Str(parse_format(&text).ok_or_else(|| {
                        Diagnostic::new(Code::BadFormat, start, msg::bad_format())
                    })?)
                }
                Tok::Ident(_) => {
                    let first = self.ident()?;
                    let (qual, name) = if self.eat(&Tok::Dot) {
                        (Some(first), self.ident()?)
                    } else {
                        (None, first)
                    };
                    let mut binds = Vec::new();
                    if self.eat(&Tok::LParen) {
                        while self.peek() != &Tok::RParen {
                            binds.push(self.name()?);
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                        }
                        self.expect(Tok::RParen)?;
                    }
                    PatKind::Variant { qual, name, binds }
                }
                t => return Err(self.unexpected(msg::expected_pattern(&t.describe()))),
            };
        Ok(Pattern {
            kind,
            span: start.to(self.prev_span()),
        })
    }

    // `new Point(1, 2).show();`. Only `new Point =` declares a variable, of a type named `new`.
    fn at_new(&self) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n == "new")
            && matches!(self.peek_at(1), Tok::Ident(t) if self.is_type_name(t))
            && self.peek_at(2) != &Tok::Eq
    }

    // `Body? x =` or `Body?[] xs =`: `e?` as a statement never goes on like that.
    fn at_nullable_decl(&self) -> bool {
        features::modern()
            && self.peek_at(1) == &Tok::Question
            && matches!(self.peek_at(2), Tok::Ident(_) | Tok::LBracket)
    }

    // `adjoint f(q);`, `control(c) f(q);`: both words stay ordinary names elsewhere, since two
    // names before a `(` or `.`, and a call followed by a name, are nothing else.
    fn at_modifier(&self) -> bool {
        match self.peek() {
            Tok::Ident(n) if n == "adjoint" => {
                matches!(self.peek_at(1), Tok::Ident(_))
                    && matches!(self.peek_at(2), Tok::LParen | Tok::Dot | Tok::Ident(_))
            }
            Tok::Ident(n) if n == "control" && self.peek_at(1) == &Tok::LParen => {
                let (mut depth, mut i) = (1usize, 2);
                while depth > 0 {
                    match self.peek_at(i) {
                        Tok::LParen => depth += 1,
                        Tok::RParen => depth -= 1,
                        Tok::Eof | Tok::Semi => return false,
                        _ => {}
                    }
                    i += 1;
                }
                matches!(self.peek_at(i), Tok::Ident(_))
            }
            _ => false,
        }
    }

    // The call is the last argument of a hidden built-in, `#adjoint` or `#control`, after the
    // controls, so every pass over the tree treats it as a call with arguments.
    fn modified(&mut self) -> PResult<Expr> {
        self.enter()?;
        let word = self.ident()?;
        let mut args = Vec::new();
        if word.name == "control" {
            self.expect(Tok::LParen)?;
            let (controls, end) = self.call_args()?;
            if controls.is_empty() {
                let at = word.span.to(end);
                return Err(Diagnostic::new(
                    Code::BadModifier,
                    at,
                    msg::control_needs_qubits(),
                ));
            }
            args = controls;
        }
        let call = if self.at_modifier() {
            self.modified()?
        } else {
            self.postfix()?
        };
        if !matches!(call.kind, ExprKind::Call { .. } | ExprKind::Method { .. }) {
            let text = msg::bad_modifier(&word.name);
            return Err(Diagnostic::new(Code::BadModifier, call.span, text)
                .with_help(msg::help_bad_modifier()));
        }
        self.depth -= 1;
        let span = word.span.to(call.span);
        args.push(call);
        Ok(Expr {
            kind: ExprKind::Call {
                name: Ident {
                    name: format!("#{}", word.name),
                    span: word.span,
                },
                args,
            },
            span,
        })
    }

    // The declarations of the `instanceof` variables read since the last call.
    pub(super) fn bind_decls(&mut self) -> Vec<Stmt> {
        let decl = |(ty, name): (Ty, Ident)| Stmt::Decl {
            ty: Some(Ty::opt_of(ty)),
            ty_span: name.span,
            is_final: false,
            init: Expr {
                kind: ExprKind::Null,
                span: name.span,
            },
            name,
        };
        self.binds.drain(..).map(decl).collect()
    }

    pub(super) fn block(&mut self) -> PResult<Block> {
        self.enter()?;
        self.expect(Tok::LBrace)?;
        let mut stmts = Vec::new();
        let outer = std::mem::take(&mut self.binds);
        let mut at = 0;
        loop {
            let binds = self.bind_decls();
            stmts.splice(at..at, binds);
            at = stmts.len();
            match self.peek() {
                Tok::RBrace => break,
                Tok::Final | Tok::Var => stmts.push(self.decl()?),
                Tok::Ident(_) if self.at_modifier() => {
                    let e = self.modified()?;
                    self.expect(Tok::Semi)?;
                    stmts.push(Stmt::Expr(e));
                }
                // `Type name = ...`: two identifiers in a row start a declaration, as does
                // `Type[]`.
                Tok::Ident(n)
                    if (matches!(self.peek_at(1), Tok::Ident(_)) && !self.at_new())
                        || self.at_nullable_decl()
                        || (self.peek_at(1) == &Tok::LBracket
                            && self.peek_at(2) == &Tok::RBracket)
                        || (self.peek_at(1) == &Tok::Lt
                            && self.generics.contains(n)
                            && !self.tparams.contains(n)) =>
                {
                    stmts.push(self.decl()?)
                }
                Tok::If => stmts.push(Stmt::If(self.if_stmt()?)),
                Tok::Match => stmts.push(self.match_stmt()?),
                Tok::For => stmts.extend(self.for_stmt()?),
                // `do { } while (c);` is not a Qxide loop (D1).
                Tok::Ident(n) if n == "do" && self.peek_at(1) == &Tok::LBrace => {
                    return Err(Diagnostic::new(
                        Code::CStyleSyntax,
                        self.span(),
                        msg::no_do_while(),
                    )
                    .with_help(msg::help_do_while()));
                }
                Tok::Ident(n)
                    if n == "checked" && self.peek_at(1) == &Tok::LBrace && features::modern() =>
                {
                    self.bump();
                    let body = self.body("checked", "checked { total += n; }")?;
                    stmts.push(Stmt::Checked(body));
                }
                Tok::While => {
                    let span = self.bump().span;
                    let cond = self.expr()?;
                    let body = self.body("while", "while i < n { i += 1; }")?;
                    stmts.push(Stmt::While { cond, body, span });
                }
                Tok::Break | Tok::Continue => {
                    let t = self.bump();
                    let span = t.span.to(self.expect(Tok::Semi)?);
                    stmts.push(if t.tok == Tok::Break {
                        Stmt::Break { span }
                    } else {
                        Stmt::Continue { span }
                    });
                }
                Tok::Return => {
                    let start = self.bump().span;
                    let value = if self.peek() == &Tok::Semi {
                        None
                    } else {
                        Some(self.expr()?)
                    };
                    let end = self.expect(Tok::Semi)?;
                    stmts.push(Stmt::Return {
                        value,
                        span: start.to(end),
                    });
                }
                Tok::Ident(_) if self.peek_at(1) == &Tok::Eq => {
                    let name = self.ident()?;
                    self.bump();
                    let value = self.expr()?;
                    self.expect(Tok::Semi)?;
                    stmts.push(Stmt::Assign { name, value });
                }
                // `x += e` is `x = x + e` (the target is evaluated as a variable read).
                Tok::Ident(_) if compound_op(self.peek_at(1)).is_some() => {
                    let name = self.ident()?;
                    let op = compound_op(&self.bump().tok).expect("checked above");
                    let rhs = self.expr()?;
                    self.expect(Tok::Semi)?;
                    let lhs = Expr {
                        kind: ExprKind::Var(name.name.clone()),
                        span: name.span,
                    };
                    let value = Expr {
                        span: name.span.to(rhs.span),
                        kind: ExprKind::Binary {
                            op,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                    };
                    stmts.push(Stmt::Assign { name, value });
                }
                _ => {
                    let e = self.expr()?;
                    // `a[i] = v;` and `a[i] += v;`
                    let op = match self.peek() {
                        Tok::Eq => Some(None),
                        t => compound_op(t).map(Some),
                    };
                    match (op, e.kind) {
                        (Some(op), ExprKind::Field { recv, name }) => {
                            self.bump();
                            let value = self.expr()?;
                            let end = self.expect(Tok::Semi)?;
                            stmts.push(Stmt::SetField {
                                base: *recv,
                                name,
                                op,
                                value,
                                span: e.span.to(end),
                            });
                        }
                        (Some(op), ExprKind::Index { base, index }) => {
                            self.bump();
                            let value = self.expr()?;
                            let end = self.expect(Tok::Semi)?;
                            stmts.push(Stmt::SetIndex {
                                base: *base,
                                index: *index,
                                op,
                                value,
                                index_first: false,
                                span: e.span.to(end),
                            });
                        }
                        (_, kind) => {
                            self.expect(Tok::Semi)?;
                            stmts.push(Stmt::Expr(Expr { kind, span: e.span }));
                        }
                    }
                }
            }
        }
        let close = self.expect(Tok::RBrace)?;
        self.binds = outer;
        self.depth -= 1;
        Ok(Block { stmts, close })
    }

    // `[final] Type name = init;` or `[final] var name = init;`
    fn decl(&mut self) -> PResult<Stmt> {
        let is_final = self.eat(&Tok::Final);
        let (ty, ty_span) = if self.peek() == &Tok::Var {
            (None, self.bump().span)
        } else {
            let (t, s) = self.ty()?;
            (Some(t), s)
        };
        let name = self.name()?;
        self.expect(Tok::Eq)?;
        // `int[] a = {1, 2};`: an initializer takes the declared array type.
        let init = if self.peek() == &Tok::LBrace {
            self.array_lit(ty.filter(|t| matches!(t, Ty::Array(_))))?
        } else {
            self.expr()?
        };
        self.expect(Tok::Semi)?;
        Ok(Stmt::Decl {
            is_final,
            ty,
            ty_span,
            name,
            init,
        })
    }

    fn if_stmt(&mut self) -> PResult<IfStmt> {
        self.enter()?;
        self.bump();
        let cond = self.expr()?;
        let then = self.body("if", "if x > 0 { println(\"positive\"); }")?;
        let els = if self.eat(&Tok::Else) {
            if self.peek() == &Tok::If {
                // `else if x instanceof Cat c`: a `c` of its own, inside the `else`.
                let outer = std::mem::take(&mut self.binds);
                let inner = self.if_stmt()?;
                let mut stmts = self.bind_decls();
                self.binds = outer;
                if stmts.is_empty() {
                    Some(Else::If(Box::new(inner)))
                } else {
                    let close = inner.then.close;
                    stmts.push(Stmt::If(inner));
                    Some(Else::Block(Block { stmts, close }))
                }
            } else {
                Some(Else::Block(self.block()?))
            }
        } else {
            None
        };
        self.depth -= 1;
        Ok(IfStmt { cond, then, els })
    }

    // `for i in a..b { }`, or `for x in xs { }` over the elements of an array or `List`, which is
    // read as `var #it = xs; for #i in 0..len(#it) { var x = #it[#i]; ... }` (hidden names no
    // program can write): the collection is evaluated once, and so is its length.
    fn for_stmt(&mut self) -> PResult<Vec<Stmt>> {
        self.bump();
        if self.peek() == &Tok::LParen {
            return Err(self.c_style_for());
        }
        let var = self.name()?;
        self.expect(Tok::In)?;
        let start = self.expr()?;
        if self.peek() != &Tok::DotDot {
            let mut body = self.body("for", "for x in xs { println(\"{}\", x); }")?;
            let at = start.span;
            let n = self.fresh;
            self.fresh += 1;
            let it = format!("#it{n}");
            let idx = format!("#i{n}");
            let var_expr = |name: &str| Expr {
                kind: ExprKind::Var(name.to_string()),
                span: at,
            };
            let ident = |name: &str| Ident {
                name: name.to_string(),
                span: at,
            };
            let elem = Stmt::Decl {
                is_final: false,
                ty: None,
                ty_span: var.span,
                name: var,
                init: Expr {
                    kind: ExprKind::Index {
                        base: Box::new(var_expr(&it)),
                        index: Box::new(var_expr(&idx)),
                    },
                    span: at,
                },
            };
            body.stmts.insert(0, elem);
            let len = Expr {
                kind: ExprKind::Call {
                    name: ident("len"),
                    args: vec![var_expr(&it)],
                },
                span: at,
            };
            return Ok(vec![
                Stmt::Decl {
                    is_final: true,
                    ty: None,
                    ty_span: at,
                    name: ident(&it),
                    init: start,
                },
                Stmt::For {
                    var: ident(&idx),
                    start: Expr {
                        kind: ExprKind::Int(0),
                        span: at,
                    },
                    end: len,
                    body,
                },
            ]);
        }
        self.expect(Tok::DotDot)?;
        let end = self.expr()?;
        let body = self.body("for", "for i in 0..n { println(\"{}\", i); }")?;
        Ok(vec![Stmt::For {
            var,
            start,
            end,
            body,
        }])
    }
}

fn compound_op(t: &Tok) -> Option<BinOp> {
    Some(match t {
        Tok::PlusEq => BinOp::Add,
        Tok::MinusEq => BinOp::Sub,
        Tok::StarEq => BinOp::Mul,
        Tok::SlashEq => BinOp::Div,
        Tok::PercentEq => BinOp::Rem,
        Tok::AmpEq => BinOp::BitAnd,
        Tok::PipeEq => BinOp::BitOr,
        Tok::CaretEq => BinOp::BitXor,
        Tok::ShlEq => BinOp::Shl,
        Tok::ShrEq => BinOp::Shr,
        Tok::UShrEq => BinOp::UShr,
        _ => return None,
    })
}
