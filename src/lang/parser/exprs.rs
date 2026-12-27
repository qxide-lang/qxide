// Expressions: operators, calls, lambdas, literals, `new` and format strings.

use super::*;

impl Parser {
    // `x ->`, `() ->` or `(x, y) ->` in the 2026 edition.
    fn at_lambda(&self) -> bool {
        if !features::modern() {
            return false;
        }
        if matches!(self.peek(), Tok::Ident(_)) {
            return self.peek_at(1) == &Tok::Arrow;
        }
        let mut i = 1;
        while matches!(self.peek_at(i), Tok::Ident(_) | Tok::Comma) {
            i += 1;
        }
        self.peek_at(i) == &Tok::RParen && self.peek_at(i + 1) == &Tok::Arrow
    }

    fn lambda(&mut self) -> PResult<Expr> {
        let start = self.span();
        let mut params = Vec::new();
        if self.eat(&Tok::LParen) {
            while self.peek() != &Tok::RParen {
                params.push(self.name()?);
                if self.peek() != &Tok::RParen {
                    self.expect(Tok::Comma)?;
                }
            }
            self.expect(Tok::RParen)?;
        } else {
            params.push(self.name()?);
        }
        self.expect(Tok::Arrow)?;
        let value = self.peek() != &Tok::LBrace;
        let body = if value {
            let outer = std::mem::take(&mut self.binds);
            let e = self.expr()?;
            let span = e.span;
            let mut stmts = self.bind_decls();
            self.binds = outer;
            stmts.push(Stmt::Return {
                value: Some(e),
                span,
            });
            Block { stmts, close: span }
        } else {
            self.block()?
        };
        Ok(Expr {
            span: start.to(body.close),
            kind: ExprKind::Lambda {
                params,
                body,
                value,
            },
        })
    }

    // `new int[n][m]`, `new int[n][]` or `new int[]{1, 2}`, after the `new`.
    fn new_array(&mut self, start: Span) -> PResult<Expr> {
        let (elem, _) = match self.peek() {
            Tok::Ident(n) if self.is_type_name(n) => self.ty()?,
            t => return Err(self.unexpected(msg::expected_type(&t.describe()))),
        };
        // `new Point(1.0, 2.0)`
        if matches!(elem, Ty::Struct(_) | Ty::Native(_)) && self.peek() == &Tok::LParen {
            self.bump();
            let (args, end) = self.call_args()?;
            return Ok(Expr {
                kind: ExprKind::NewStruct { ty: elem, args },
                span: start.to(end),
            });
        }
        let mut ty = elem;
        let mut dims = Vec::new();
        let mut end = self.prev_span();
        let mut entered = 0;
        while self.peek() == &Tok::LBracket {
            self.enter()?;
            entered += 1;
            self.bump();
            if self.peek() == &Tok::RBracket {
                end = self.bump().span;
            } else if dims.len() + 1 == array_depth(ty) + 1 {
                dims.push(self.expr()?);
                end = self.expect(Tok::RBracket)?;
            } else {
                // Lengths come first: `new int[n][]`, never `new int[][n]`.
                return Err(self.unexpected(msg::expected_token("`]`", &self.peek().describe())));
            }
            ty = Ty::array_of(ty);
        }
        self.depth -= entered;
        if array_depth(ty) == 0 {
            return Err(self.unexpected(msg::expected_token("`[`", &self.peek().describe())));
        }
        if dims.is_empty() {
            if self.peek() != &Tok::LBrace {
                return Err(self.unexpected(msg::expected_token("`{`", &self.peek().describe())));
            }
            let lit = self.array_lit(Some(ty))?;
            return Ok(Expr {
                span: start.to(lit.span),
                kind: lit.kind,
            });
        }
        Ok(Expr {
            kind: ExprKind::NewArray { ty, dims },
            span: start.to(end),
        })
    }

    // `{a, b, c}` for an array of type `ty` (`None` when the type is unknown); nested braces
    // are the inner arrays.
    pub(super) fn array_lit(&mut self, ty: Option<Ty>) -> PResult<Expr> {
        self.enter()?;
        let start = self.expect(Tok::LBrace)?;
        let inner = ty.and_then(Ty::elem);
        let mut elems = Vec::new();
        while self.peek() != &Tok::RBrace {
            elems.push(if self.peek() == &Tok::LBrace {
                self.array_lit(inner.filter(|t| matches!(t, Ty::Array(_))))?
            } else {
                self.expr()?
            });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let end = self.expect(Tok::RBrace)?;
        self.depth -= 1;
        Ok(Expr {
            kind: ExprKind::ArrayLit { ty, elems },
            span: start.to(end),
        })
    }

    pub fn expr(&mut self) -> PResult<Expr> {
        self.enter()?;
        let e = self.binary(0);
        self.depth -= 1;
        e
    }

    // `>>` and `>>>` are adjacent `>` tokens (they also close nested type arguments): the number
    // of `>` written together from the current token, at most 3.
    fn gt_run(&self) -> usize {
        let mut n = 0;
        while n < 3 && self.peek_at(n) == &Tok::Gt {
            let i = (self.pos + n).min(self.toks.len() - 1);
            if n > 0 && self.toks[i - 1].span.end != self.toks[i].span.start {
                break;
            }
            n += 1;
        }
        n
    }

    // Precedence climbing, loosest first: `||`, `&&`, comparisons, `|`, `^`, `&`, shifts,
    // `+ -`, `* / %`. Bitwise operators bind tighter than comparisons (as in Rust, unlike Java),
    // so `x & 1 == 0` compares the masked value.
    fn binary(&mut self, level: usize) -> PResult<Expr> {
        const LEVELS: usize = 9;
        if level == LEVELS {
            return self.unary();
        }
        let mut lhs = self.binary(level + 1)?;
        // Every operator in a chain nests the tree one level deeper, which the checker and the
        // interpreter recurse through, so it counts against the nesting limit too.
        let mut grown = 0;
        loop {
            if level == 2 && self.at_word("instanceof") {
                self.bump();
                let (ty, end) = self.ty()?;
                let bind = match self.peek() {
                    Tok::Ident(_) => Some(self.name()?),
                    _ => None,
                };
                self.binds.extend(bind.clone().map(|b| (ty, b)));
                lhs = Expr {
                    span: lhs.span.to(bind.as_ref().map_or(end, |b| b.span)),
                    kind: ExprKind::Is {
                        expr: Box::new(lhs),
                        ty,
                        bind,
                    },
                };
                continue;
            }
            let op = match (level, self.peek()) {
                (0, Tok::OrOr) => BinOp::Or,
                (1, Tok::AndAnd) => BinOp::And,
                (2, Tok::EqEq) => BinOp::Eq,
                (2, Tok::NotEq) => BinOp::Ne,
                (2, Tok::Lt) => BinOp::Lt,
                (2, Tok::Le) => BinOp::Le,
                (2, Tok::Gt) if self.gt_run() == 1 => BinOp::Gt,
                (2, Tok::Ge) => BinOp::Ge,
                (3, Tok::Pipe) => BinOp::BitOr,
                (4, Tok::Caret) => BinOp::BitXor,
                (5, Tok::Amp) => BinOp::BitAnd,
                (6, Tok::Shl) => BinOp::Shl,
                (6, Tok::Gt) if self.gt_run() == 2 => BinOp::Shr,
                (6, Tok::Gt) if self.gt_run() == 3 => BinOp::UShr,
                (7, Tok::Plus) => BinOp::Add,
                (7, Tok::Minus) => BinOp::Sub,
                (8, Tok::Star) => BinOp::Mul,
                (8, Tok::Slash) => BinOp::Div,
                (8, Tok::Percent) => BinOp::Rem,
                _ => {
                    self.depth -= grown;
                    return Ok(lhs);
                }
            };
            self.enter()?;
            grown += 1;
            let width = match op {
                BinOp::Shr => 2,
                BinOp::UShr => 3,
                _ => 1,
            };
            for _ in 0..width {
                self.bump();
            }
            let rhs = self.binary(level + 1)?;
            let span = lhs.span.to(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
            // Comparisons are non-associative: `a < b < c` is a syntax error.
            if level == 2 {
                if let Some(sym) = self.peek().symbol() {
                    if matches!(sym, "==" | "!=" | "<" | "<=" | ">" | ">=") {
                        return Err(self
                            .unexpected(msg::chained_comparison())
                            .with_help(msg::help_chained_comparison()));
                    }
                }
                self.depth -= grown;
                return Ok(lhs);
            }
        }
    }

    // `(Type) expr`: binds like a unary operator, as in Java.
    fn is_cast(&self) -> bool {
        // `(Player) x`: two operands in a row are nothing else.
        let object = |n: &String| {
            features::modern()
                && (self.structs.contains(n) || self.ifaces.contains(n))
                && matches!(self.peek_at(3), Tok::Ident(_) | Tok::LParen)
        };
        self.peek() == &Tok::LParen
            && matches!(self.peek_at(1), Tok::Ident(n) if Ty::from_name(n).is_some() || object(n))
            && self.peek_at(2) == &Tok::RParen
    }

    fn unary(&mut self) -> PResult<Expr> {
        if self.is_cast() {
            self.enter()?;
            let start = self.bump().span;
            let (ty, _) = self.ty()?;
            self.bump();
            let expr = self.unary()?;
            self.depth -= 1;
            let span = start.to(expr.span);
            return Ok(Expr {
                kind: ExprKind::Cast {
                    ty,
                    expr: Box::new(expr),
                },
                span,
            });
        }
        // `++i`: Java/C increment (Qxide has no unary `+`). `--i` stays double negation, which the
        // checker warns about (`Q0802`) since 0.8.0 accepted it.
        if let Some(op @ "++") = self.incdec_at(0) {
            let target = match self.peek_at(2) {
                Tok::Ident(n) => n.clone(),
                _ => "x".to_string(),
            };
            return Err(self.incdec_error(op, &target));
        }
        // `-9223372036854775808` is `i64::MIN`, unless a postfix `[i]` or `.m()` would apply to
        // the out-of-range literal first.
        if self.peek() == &Tok::Minus
            && self.peek_at(1) == &Tok::IntMinAbs
            && !matches!(self.peek_at(2), Tok::Dot | Tok::LBracket)
        {
            let start = self.bump().span;
            let span = start.to(self.bump().span);
            return Ok(int_expr(i64::MIN, span, features::modern()));
        }
        // `-2147483648` in the 2026 edition, likewise.
        if self.peek() == &Tok::Minus
            && self.peek_at(1) == &Tok::Int(INT32_MIN_ABS)
            && features::modern()
            && !matches!(self.peek_at(2), Tok::Dot | Tok::LBracket)
        {
            let start = self.bump().span;
            let span = start.to(self.bump().span);
            return Ok(int_expr(-INT32_MIN_ABS, span, false));
        }
        let op = match self.peek() {
            Tok::Minus => UnOp::Neg,
            Tok::Bang => UnOp::Not,
            Tok::Tilde => UnOp::BitNot,
            _ => return self.postfix(),
        };
        self.enter()?;
        let start = self.bump().span;
        let expr = self.unary()?;
        self.depth -= 1;
        let span = start.to(expr.span);
        Ok(Expr {
            kind: ExprKind::Unary {
                op,
                expr: Box::new(expr),
            },
            span,
        })
    }

    pub(super) fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        // Like operator chains, each `[i]` or `.m()` nests the tree one level deeper.
        let mut grown = 0;
        loop {
            if matches!(self.peek(), Tok::LBracket | Tok::Dot) {
                self.enter()?;
                grown += 1;
            }
            if self.eat(&Tok::LBracket) {
                let index = self.expr()?;
                let end = self.expect(Tok::RBracket)?;
                let span = e.span.to(end);
                e = Expr {
                    kind: ExprKind::Index {
                        base: Box::new(e),
                        index: Box::new(index),
                    },
                    span,
                };
            } else if self.eat(&Tok::Dot) {
                // `r.asInt()`, or a call through a module alias: `fs.readString(path)`.
                let name = self.ident()?;
                // `p.x`: a field.
                if self.peek() != &Tok::LParen {
                    let span = e.span.to(name.span);
                    e = Expr {
                        kind: ExprKind::Field {
                            recv: Box::new(e),
                            name,
                        },
                        span,
                    };
                    continue;
                }
                self.expect(Tok::LParen)?;
                let (args, end) = self.call_args()?;
                let span = e.span.to(end);
                e = Expr {
                    kind: ExprKind::Method {
                        recv: Box::new(e),
                        name,
                        args,
                    },
                    span,
                };
            } else if self.peek() == &Tok::Bang && features::modern() {
                self.enter()?;
                grown += 1;
                let span = e.span.to(self.bump().span);
                e = Expr {
                    kind: ExprKind::NonNull { expr: Box::new(e) },
                    span,
                };
            } else if self.peek() == &Tok::Question {
                let op = self.bump().span;
                let span = e.span.to(op);
                e = Expr {
                    kind: ExprKind::Try {
                        expr: Box::new(e),
                        op,
                    },
                    span,
                };
                self.enter()?;
                grown += 1;
            } else {
                if let Some(d) = self.postfix_incdec(&e) {
                    return Err(d);
                }
                self.depth -= grown;
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> PResult<Expr> {
        let span = self.span();
        // `super.tick()` is a call on `this` that starts at the class above.
        if self.at_word("super") && self.peek_at(1) == &Tok::Dot {
            if let (Tok::Ident(m), Tok::LParen) = (self.peek_at(2).clone(), self.peek_at(3)) {
                self.bump();
                self.toks[self.pos + 1].tok = Tok::Ident(format!("super.{m}"));
                return Ok(Expr {
                    kind: ExprKind::Var("this".to_string()),
                    span,
                });
            }
        }
        let kind = match self.peek().clone() {
            Tok::Int(INT32_MIN_ABS) if features::modern() => {
                return Err(Diagnostic::new(
                    Code::IntTooLarge,
                    span,
                    msg::int32_too_large(),
                ))
            }
            Tok::Int(n) => {
                self.bump();
                ExprKind::Int(n)
            }
            Tok::Long(n) => {
                self.bump();
                int_expr(n, span, true).kind
            }
            Tok::Float(bits) => {
                self.bump();
                ExprKind::Cast {
                    ty: Ty::F32,
                    expr: Box::new(Expr {
                        kind: ExprKind::Double(f64::from_bits(bits)),
                        span,
                    }),
                }
            }
            Tok::IntMinAbs => return Err(int_min_abs(span)),
            Tok::Double(bits) => {
                self.bump();
                ExprKind::Double(f64::from_bits(bits))
            }
            Tok::True => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::False => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Str(s) => {
                self.bump();
                ExprKind::Str(
                    parse_format(&s)
                        .ok_or_else(|| Diagnostic::new(Code::BadFormat, span, msg::bad_format()))?,
                )
            }
            Tok::LParen | Tok::Ident(_) if self.at_lambda() => return self.lambda(),
            Tok::Null => {
                self.bump();
                return Ok(Expr {
                    kind: ExprKind::Null,
                    span,
                });
            }
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                let end = self.expect(Tok::RParen)?;
                return Ok(Expr {
                    kind: e.kind,
                    span: span.to(end),
                });
            }
            // `new` is contextual (not a keyword): only `new` followed by a type name creates
            // an array, so variables and functions named `new` keep working.
            Tok::Ident(name)
                if name == "new"
                    && matches!(self.peek_at(1), Tok::Ident(t) if self.is_type_name(t)) =>
            {
                self.bump();
                return self.new_array(span);
            }
            // `Shape.Circle(2.0)` or `Shape.Empty`: a variant of an enum of this file;
            // `Option<int>.None` names the instance of a generic enum.
            Tok::Ident(name)
                if self.enums.contains(&name)
                    && !self.tparams.contains(&name)
                    && ((self.peek_at(1) == &Tok::Dot
                        && matches!(self.peek_at(2), Tok::Ident(_)))
                        || (self.peek_at(1) == &Tok::Lt && self.generics.contains(&name))) =>
            {
                self.bump();
                let mut ty = Ty::enum_named(&name);
                if self.peek() == &Tok::Lt {
                    let (args, _) = self.type_args()?;
                    ty = Ty::instance(ty, &args);
                }
                self.expect(Tok::Dot)?;
                let vname = self.ident()?;
                let (args, end) = if self.eat(&Tok::LParen) {
                    self.call_args()?
                } else {
                    (Vec::new(), vname.span)
                };
                return Ok(Expr {
                    kind: ExprKind::Variant {
                        ty,
                        name: vname,
                        args,
                    },
                    span: span.to(end),
                });
            }
            Tok::Ident(name) => {
                let name = Ident {
                    name,
                    span: self.bump().span,
                };
                if self.peek() != &Tok::LParen {
                    return Ok(Expr {
                        kind: ExprKind::Var(name.name),
                        span,
                    });
                }
                self.bump();
                let (args, end) = self.call_args()?;
                return Ok(Expr {
                    kind: ExprKind::Call { name, args },
                    span: span.to(end),
                });
            }
            t => return Err(self.unexpected(msg::expected_expr(&t.describe()))),
        };
        Ok(Expr {
            kind,
            span: span.to(self.prev_span()),
        })
    }

    // Comma-separated arguments after `(`, through the closing `)`; returns the `)` span.
    pub(super) fn call_args(&mut self) -> PResult<(Vec<Expr>, Span)> {
        let mut args = Vec::new();
        while self.peek() != &Tok::RParen {
            // `f(inout x)`: the argument of an `inout` parameter (`--experimental
            // value-semantics`). `inout` before a name or `this` marks it; `f(inout)` and
            // `f(inout + 1)` read a variable named `inout`.
            let marked = matches!(self.peek(), Tok::Ident(n) if n == INOUT)
                && matches!(self.peek_at(1), Tok::Ident(_))
                && features::value_semantics();
            if marked {
                let start = self.bump().span;
                let expr = self.expr()?;
                args.push(Expr {
                    span: start.to(expr.span),
                    kind: ExprKind::Inout {
                        expr: Box::new(expr),
                    },
                });
            } else {
                args.push(self.expr()?);
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let end = self.expect(Tok::RParen)?;
        Ok((args, end))
    }
}

/// `9223372036854775808` without the unary minus that would make it `i64::MIN`.
// 2^31, which the 2026 edition accepts as an `int` only after `-`.
const INT32_MIN_ABS: i64 = 1 << 31;

// An integer literal; `long` for one that is a `long` whatever its value (2026 edition).
fn int_expr(n: i64, span: Span, long: bool) -> Expr {
    let lit = Expr {
        kind: ExprKind::Int(n),
        span,
    };
    if !long {
        return lit;
    }
    Expr {
        kind: ExprKind::Cast {
            ty: Ty::Int,
            expr: Box::new(lit),
        },
        span,
    }
}

pub(super) fn int_min_abs(span: Span) -> Diagnostic {
    Diagnostic::new(Code::IntTooLarge, span, msg::int_too_large())
}

/// Splits a decoded string literal into text and `{}` holes; `{{`/`}}` are literal braces.
fn array_depth(mut t: Ty) -> usize {
    let mut n = 0;
    while let Some(e) = t.elem() {
        n += 1;
        t = e;
    }
    n
}

pub fn parse_format(s: &str) -> Option<Vec<FmtPiece>> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' if chars.peek() == Some(&'}') => {
                chars.next();
                if !lit.is_empty() {
                    out.push(FmtPiece::Lit(std::mem::take(&mut lit)));
                }
                out.push(FmtPiece::Hole);
            }
            '{' | '}' => return None,
            _ => lit.push(c),
        }
    }
    if !lit.is_empty() {
        out.push(FmtPiece::Lit(lit));
    }
    Some(out)
}
