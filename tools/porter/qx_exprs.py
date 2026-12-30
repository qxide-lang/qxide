"""Expressions. What Qxide has no expression for becomes statements before the current one.

`self.f.out` takes these statements. Java evaluates operands from left to right, so when an operand
needs statements, `seq` first puts the operands before it into variables.
"""

from java_front import walk
from java_types import BOOL, NULL, STR, VOID, Unported, prim
from qx_code import ADD, AND, BITAND, BITOR, CMP, MUL, OR, POST, SHIFT, UNARY, XOR, Code, V, call, fixed, made
from qx_code import ends, numeral, quote, render, text

LEVEL = {"+": ADD, "-": ADD, "*": MUL, "/": MUL, "%": MUL, "<<": SHIFT, ">>": SHIFT, ">>>": SHIFT}
LEVEL.update({"&": BITAND, "^": XOR, "|": BITOR})
BITS = ("&", "|", "^", "<<", ">>", ">>>")
REAL = ("float", "double")
OWN = ("this", "super")


def bare(e):
    while e.k == "paren":
        e = e.expr
    return e


class Exprs:
    """The part of the lowering (qx_lower.py) for expressions other than calls."""

    # Values and their places

    def x(self, e):
        """An expression, as a value of the type `e.q`."""
        self.line = e.line
        return getattr(self, "x_" + e.k)(e)

    def place(self, e, q=None):
        """The value of `e` for the place it is in."""
        v = self.fit(self.x(e), e.q, q or getattr(e, "to", None) or e.q, e)
        # Java throws for a null before it reaches this place.
        return self.fit(v, e.to, e.place) if hasattr(e, "place") else v

    def value(self, e):
        """The value of `e` where Java throws when it is null."""
        return self.solid(self.x(e), e.q)

    def add(self, line):
        self.f.out.append(Code(line))

    def note(self, code):
        if 32 < code < 127:
            self.f.notes.append(f"'{chr(code)}'")

    def fresh(self, base="t"):
        """A new variable name."""
        n = 1
        while f"{base}{n}" in self.idents or f"{base}{n}" in self.f.used:
            n += 1
        self.f.used.add(f"{base}{n}")
        return f"{base}{n}"

    def keep(self, v, kind="var", name=None):
        """The value in a variable that is not assigned again."""
        if v.still and not v.vars:
            return v
        name = name or self.fresh()
        self.add(f"{kind} {name} = {v.text};")
        out = fixed(name)
        out.is_text = v.is_text
        return out

    def seq(self, *steps):
        """Computes the values in this order, whatever statements they need."""
        done = []
        for step in steps:
            at, seen = len(self.f.out), len(self.f.log)
            v = step()
            if len(self.f.out) > at:
                changed, late = set(self.f.log[seen:]), self.f.out[at:]
                del self.f.out[at:]
                done = [self.keep(u) if not u.still or u.vars & changed else u for u in done]
                self.f.out += late
            done.append(v)
        return done

    def sub(self, step):
        """Runs `step` and returns the statements it needs, and its value."""
        old, self.f.out = self.f.out, []
        try:
            v = step()
            return self.f.out, v
        finally:
            self.f.out = old

    # Names

    def x_lit(self, e):
        if e.type == "char":
            if "code" in e.q.k.flags:
                self.note(e.value)
                return fixed(str(e.value))
            return fixed(quote(chr(e.value)))
        if e.type == "String":
            return text(fixed(quote(e.value)))
        if e.type in ("boolean", "null"):
            return fixed({True: "true", False: "false", None: "null"}[e.value])
        return fixed(*numeral(e.type, e.value, getattr(e, "raw", None)))

    def x_paren(self, e):
        return self.x(e.expr)

    def x_this(self, e):
        return fixed(self.f.this)

    def x_name(self, e):
        if getattr(e, "var", None):
            return self.read(e.var, e)
        if hasattr(e, "constant"):
            return fixed(f"{self.class_names[e.q.ty]}.{e.name}")
        if e.field in self.const_names:
            return fixed(self.const_names[e.field])
        return self.field(None, e.field)

    def read(self, var, e=None):
        """The value of a local variable."""
        if var not in self.f.names and var not in self.f.alias:
            # Its declaration was not ported, and has a marker in the output.
            self.declare(var)
        if var in self.f.alias:
            v = self.f.alias[var]
        else:
            v = V(self.f.names[var], vars=[var] if var.writes else (), still=True, safe=True)
        if var in self.f.late:
            return made(v.at(POST) + "!", POST, v)
        if e is not None and getattr(e, "sure", False) and var.q.null:
            if self.optional(var.q):
                return call("unboxed", v)
            if var.tested or var in self.f.alias:
                return made(v.at(POST) + "!", POST, v)
        return v

    def field(self, base, f):
        """The value of a field; without `base`, of a static field or one of `this`."""
        if f.static and f.constant:
            return fixed(self.const_names[f])
        if base is None or f.static:
            maker = self.f.maker
            if maker and not maker.made and f in maker.fields:
                return maker.read(self, f)
            owner = self.f.g if f.static else self.f.this
            if self.kind_of(f) == "enum" and not f.static:
                return call(self.enum_field(f), fixed(owner))
            return self.untied(V(f"{owner}.{self.field_names[f]}", safe=True), f)
        b = self.value(base)
        if self.kind_of(f) == "enum":
            return call(self.enum_field(f), b)
        return self.untied(V(f"{b.at(POST)}.{self.field_names[f]}", vars=b.vars, safe=b.safe, calls=b.calls), f)

    def kind_of(self, f):
        return f.owner.kind

    def x_select(self, e):
        if hasattr(e, "lib_const"):
            return fixed(e.lib_const, UNARY if e.lib_const[0] == "-" else POST)
        if hasattr(e, "constant"):
            return fixed(f"{self.class_names[e.q.ty]}.{e.name}")
        if getattr(e, "length", False):
            v = self.value(e.expr)
            return made(f"len({v.text})", POST, v, still=False)
        return self.field(None if e.field.static or e.expr.k in OWN else e.expr, e.field)

    def x_index(self, e):
        b, i = self.seq(lambda: self.value(e.base), lambda: self.place(e.index))
        return made(f"{b.at(POST)}[{i.text}]", POST, b, i, safe=False, still=False)

    # Operators

    def x_unary(self, e):
        v = self.value(e.expr)
        if e.op == "!":
            return self.opposite(v)
        return v if e.op == "+" else made(e.op + v.at(UNARY + (v.text[0] == "-")), UNARY, v)

    def opposite(self, v):
        if v.no:
            out = V(v.no, UNARY if v.no[0] == "!" else CMP, v.vars, v.still, v.safe, v.calls)
            out.no = v.text
        else:
            out = made("!" + v.at(UNARY), UNARY, v)
            out.no = v.text if v.prec > AND else None
        return out

    def x_binary(self, e):
        if e.op in ("&&", "||"):
            return self.logic(e)
        if getattr(e, "concat", False):
            return self.concat(e)
        if getattr(e, "refs", False):
            return self.same_object(e)
        if e.q.ty == BOOL and e.l.q.ty.name in ("boolean", "Boolean"):
            a, b = self.seq(lambda: self.value(e.l), lambda: self.value(e.r))
            return self.both(e.op, a, b)
        a, b = self.seq(lambda: self.value(e.l), lambda: self.value(e.r))
        if e.op in ("==", "!=", "<", ">", "<=", ">="):
            exact = e.op in ("==", "!=") or not {self.plain(e.l.q), self.plain(e.r.q)} & set(REAL)
            return self.compared(e.op, a, b, exact)
        return self.arithmetic(e.op, a, b)

    def both(self, op, a, b):
        """`&`, `|`, `^` and `==` of two conditions, which Java always computes both."""
        if op in ("==", "!=", "^"):
            return self.compared("!=" if op == "^" else op, a, b)
        if not b.safe:
            a = self.keep(a)
            b = self.keep(b)
        sign, level = ("&&", AND) if op == "&" else ("||", OR)
        return made(f"{a.at(level)} {sign} {b.at(level + 1)}", level, a, b)

    def arithmetic(self, op, a, b):
        level = LEVEL[op]
        if op in BITS:
            # Mixed operators get parentheses, whatever the precedence.
            x = a.text if a.prec >= UNARY or (a.op == op and op in "&|^") else f"({a.text})"
            y = b.at(UNARY)
        else:
            x, y = a.at(level), b.at(level + 1)
        safe = op not in ("/", "%") or (b.text.rstrip("LfF").replace(".", "").isdigit() and b.text.strip("0.LfF") != "")
        out = made(f"{x} {op} {y}", level, a, b, safe=safe)
        out.op = op if op in BITS else None
        return out

    def logic(self, e):
        """`&&` and `||`: the right side runs only when it is needed."""
        a = self.place(e.l)
        pre, b = self.sub(lambda: self.place(e.r))
        level, sign = (AND, "&&") if e.op == "&&" else (OR, "||")
        if not pre:
            return made(f"{a.at(level)} {sign} {b.at(level + 1)}", level, a, b)
        out = self.fresh()
        self.add(f"boolean {out} = {'false' if e.op == '&&' else 'true'};")
        test = a if e.op == "&&" else self.opposite(a)
        self.f.out.append(Code(f"if {test.text}", [*pre, Code(f"{out} = {b.text};")]))
        return V(out, vars=[out], still=True, safe=True)

    def concat(self, e):
        parts = [e.r]
        left = e.l
        while left.k == "binary" and getattr(left, "concat", False):
            parts.append(left.r)
            left = left.l
        parts = [left, *reversed(parts)]
        vals = self.seq(*[lambda p=p: self.shown(self.x(p), p.q, p) for p in parts])
        out = vals[0].at(ADD) + "".join(" + " + v.at(ADD + 1) for v in vals[1:])
        return text(made(out, ADD, *vals))

    def same_object(self, e):
        """`==` between references."""
        l, r = bare(e.l), bare(e.r)
        for a, b in ((l, r), (r, l)):
            if b.q.ty == NULL:
                v = self.read(a.var) if getattr(a, "var", None) else self.x(a)
                q = a.var.q if getattr(a, "var", None) and a.var not in self.f.late else a.q
                out = self.is_null(v, q)
                break
        else:
            a, b = self.seq(lambda: self.x(l), lambda: self.x(r))
            if self.optional(l.q) or self.optional(r.q):
                out = self.same(a, l.q, b, r.q)
            elif self.kind(l.q) or l.q.ty == STR:
                out = self.compared("==", a, b)
            else:
                raise Unported("J0201", f"`{e.op}` between objects of the type `{l.q.ty}`", e.line)
        return out if e.op == "==" else self.opposite(out)

    # Assignments

    def target(self, t):
        """The place an assignment writes: the values it needs, and its text made from them."""
        t = bare(t)
        if t.k == "index":
            return [lambda: self.value(t.base), lambda: self.place(t.index)], lambda b, i: f"{b.at(POST)}[{i.text}]"
        if t.k == "select" and not t.field.static and t.expr.k not in OWN:
            return [lambda: self.value(t.expr)], lambda b: f"{b.at(POST)}.{self.field_names[t.field]}"
        if getattr(t, "var", None):
            return [], lambda: self.f.names[t.var]
        owner = self.f.g if t.field.static else self.f.this
        return [], lambda: f"{owner}.{self.field_names[t.field]}"

    def held(self, t):
        """The field that `t` names when its object is not made yet, so that the maker has its value."""
        f, maker = getattr(t, "field", None), self.f.maker
        own = f and (f.static or t.k == "name" or t.expr.k in OWN)
        return f if own and maker and not maker.made and f in maker.fields else None

    def store(self, t, place, v):
        """Assigns the value to the target `t`, whose text is `place`."""
        t = bare(t)
        f = self.held(t)
        if f:
            self.f.maker.store(self, f, v)
            return
        self.add(f"{place} = {v.text};")
        self.f.log.append(t.var if getattr(t, "var", None) else place)

    def x_assign(self, e, used=True):
        t = bare(e.target)
        parts, build = self.target(t)
        if e.op:
            return self.compound(e, t, parts, build, used)
        *base, v = self.seq(*parts, lambda: self.place(e.value))
        if used:
            v = self.keep(v, self.type_text(t.q))
        self.store(t, build(*base), v)
        return v

    def compound(self, e, t, parts, build, used):
        """`x op= y`, which also converts the result to the type of `x`."""
        base, q = self.seq(*parts), t.q
        concat = getattr(e, "concat", False)
        name = None if concat or e.work == BOOL else self.plain(q)
        pre, v = self.sub(lambda: self.shown(self.x(e.value), e.value.q) if concat else self.value(e.value))
        small = name in ("byte", "short") and e.op not in (">>>", ">>", "<<") and not concat and e.work.name in ("int", "long")
        short = not q.null and (concat or name not in (None, "char") and (e.work.name == name or small or name == "int" and e.work.name == "long"))
        # The place is in the text more than once if the value is used or needs a cast.
        if pre or v.calls or (used or not short) and any(b.calls for b in base):
            base = [self.keep(b) for b in base]
        place = build(*base)
        now = self.now(t, place, base)
        if pre or v.calls and not (now.still and getattr(t, "var", None)):
            now = self.keep(now)
        self.f.out += pre
        if concat:
            new = text(made(f"{self.shown(now, q).at(ADD)} + {v.at(ADD + 1)}", ADD, now, v))
        elif e.work == BOOL:
            new = self.both(e.op, self.solid(now, q), v)
        else:
            new = self.narrowed(self.arithmetic(e.op, self.solid(now, q), v), e.work.name, q)
        if short and now.text == place:
            self.add(f"{place} {e.op}= {v.text};")
            self.f.log.append(getattr(t, "var", None) or place)
        else:
            self.store(t, place, new)
        if not used:
            return new
        return V(place, vars=[getattr(t, "var", None) or place], still=bool(getattr(t, "var", None)))

    def now(self, t, place, base):
        """The value that the target of `op=` or `++` has before the change."""
        f = self.held(t)
        if f:
            return self.f.maker.read(self, f)
        return V(place, vars=[getattr(t, "var", None) or place], still=not base)

    def narrowed(self, v, name, q):
        """A number of the type `name` in a place of the type `q`."""
        to = self.plain(q)
        if to == "char":
            v = v if name == "int" else made(f"(int) {v.at(UNARY)}", UNARY, v)
            v = made(f"{v.at(UNARY)} & 0xFFFF", BITAND, v)
            v.op = "&"
        elif name != to:
            v = made(f"({to}) {v.at(UNARY)}", UNARY, v)
        return self.some(v) if q.null else v

    def x_incdec(self, e, used=True):
        t = bare(e.target)
        parts, build = self.target(t)
        base, q = self.seq(*parts), t.q
        name = self.plain(q)
        longer = name == "char" or q.null
        if used or longer and any(b.calls for b in base):
            base = [self.keep(b) for b in base]
        place = build(*base)
        now = self.now(t, place, base)
        old = self.keep(now) if used and not e.prefix else now
        if longer or now.text != place:
            work = "int" if name in ("char", "byte", "short") else name
            self.store(t, place, self.narrowed(self.arithmetic(e.op, self.solid(old, q), fixed("1")), work, q))
        else:
            self.add(f"{place} {e.op}= 1;")
            self.f.log.append(getattr(t, "var", None) or place)
        if used and e.prefix:
            return V(place, vars=[getattr(t, "var", None) or place], still=bool(getattr(t, "var", None)))
        return old

    # Choices

    def x_ternary(self, e):
        c = self.place(e.cond)
        pa, a = self.sub(lambda: self.place(e.a))
        pb, b = self.sub(lambda: self.place(e.b))
        # `pick` computes both values, so neither can need what the condition tells.
        told = self.t.facts(e.cond, True) | self.t.facts(e.cond, False)
        needs = any(getattr(n, "var", None) in told for x in (e.a, e.b) for n in walk(x))
        if not (pa or pb or needs or e.q.null) and a.safe and b.safe and "null" not in (a.text, b.text):
            a, b = self.alike(a, e.a, e.q), self.alike(b, e.b, e.q)
            out = made(f"pick({c.text}, {a.text}, {b.text})", POST, c, a, b)
            out.is_text = a.is_text and b.is_text
            return out
        return self.chosen(e, lambda sink: self.choose(e, sink, c))

    def alike(self, v, e, q):
        """The number `v` with exactly the type `q`, for a function that needs two of the same type."""
        name = self.plain(q)
        if not prim(q.ty) or name in ("char", "boolean") or self.plain(e.q) == name:
            return v
        return made(f"({name}) {v.at(UNARY)}", UNARY, v)

    def x_switch_expr(self, e):
        return self.chosen(e, lambda sink: self.switch(e, sink))

    def chosen(self, e, run):
        """A variable that `run` sets in each branch."""
        name, zero = self.fresh(), self.zero(e.q)
        self.add(f"{self.type_text(e.q)}{'' if zero else '?'} {name} = {(zero or fixed('null')).text};")
        run(lambda v: self.add(f"{name} = {v.text};"))
        out = V(name, vars=[name], still=True, safe=True)
        return out if zero else made(name + "!", POST, out)

    def choose(self, e, sink, c=None):
        """Sends the value of `a ? b : c` to `sink`, with an `if`."""
        c = c or self.place(e.cond)
        yes = self.sub(lambda: self.into(e.a, lambda v: sink(v)))[0]
        no = self.sub(lambda: self.into(e.b, lambda v: sink(v)))[0]
        if ends(yes):
            self.f.out += [Code(f"if {c.text}", yes), *no]
        else:
            self.f.out.append(Code(f"if {c.text}", yes, no))

    def into(self, e, sink, q=None):
        """Sends the value of `e`, for its place, to `sink`, in the branches that choose it."""
        x = bare(e)
        to = q or getattr(e, "to", None) or x.q
        if x.k == "ternary":
            self.choose(x, lambda v: sink(self.fit(v, x.q, to, x)))
        elif x.k == "switch_expr":
            self.switch(x, lambda v: sink(self.fit(v, x.q, to, x)))
        else:
            sink(self.fit(self.x(x), x.q, to, x))

    # Types in expressions

    def x_cast(self, e):
        a, b = e.expr.q, e.q
        if a is b:
            return self.x(e.expr)
        if prim(b.ty):
            v, name, to = self.value(e.expr), self.plain(a), self.plain(b)
            if to == "char":
                if name in ("char",) or bare(e.expr).k == "lit" and 0 <= (bare(e.expr).value or 0) < 65536:
                    return v
                return self.narrowed(v, "int" if name in ("byte", "short", "int") else name, b)
            if name == "char" and to == "int" or name == to:
                return v
            return made(f"({to}) {v.at(UNARY)}", UNARY, v)
        if prim(a.ty):
            return self.fit(self.x(e.expr), a, b, e.expr)
        v = self.x(e.expr)
        return v if self.t.sub(a.ty, b.ty) else self.down_cast(v, a, b)

    def x_instanceof(self, e):
        q, t = e.expr.q, e.is_type
        v = self.x(e.expr)
        if self.t.sub(q.ty, t.ty):
            if e.var is not None:
                self.f.alias[e.var] = v = self.keep(v) if not v.still or v.vars else v
                if q.null:
                    self.f.alias[e.var] = made(v.at(POST) + "!", POST, v)
            return self.opposite(self.is_null(v, q)) if q.null else fixed("true")
        name = self.type_text(t, sure=True)
        if getattr(bare(e.expr), "var", None):
            bare(e.expr).var.tested = True
        bind = f" {self.declare(e.var)}" if e.var is not None else ""
        out = made(f"{v.at(CMP + 1)} instanceof {name}{bind}", CMP, v)
        out.safe = not bind
        return out

    # Arrays

    def x_new_array(self, e):
        sizes = self.seq(*[lambda s=s: self.place(s) for s in e.sizes])
        q = e.q
        for _ in sizes:
            q = q.args[0]
        inner = f"new {self.type_text(q)}[{sizes[-1].text}]"
        for n in reversed(sizes[:-1]):
            inner = f"fill({n.text}, {self.fresh('i')} -> {inner})"
        return made(inner, POST, *sizes, safe=False, still=False)

    def x_array_lit(self, e):
        items = self.seq(*[lambda x=x: self.place(x) for x in e.items])
        return self.packed(items, e.q.args[0])

    def packed(self, items, q):
        """A new array of these values."""
        name = self.type_text(q)
        if not items:
            return V(f"new {name}[0]")
        return made(f"new {name}[]{{{', '.join(v.text for v in items)}}}", POST, *items, safe=False, still=False)

    # Lambdas

    def x_lambda(self, e):
        _, params, ret, method = self.t.functional(e.iface)
        if method is not None and any(m for ms in method.owner.methods.values() for m in ms if not m.abstract and not m.static):
            raise Unported("J0201", f"a lambda for `{method.owner.ty}`, which has default methods", e.line)
        # A lambda cannot use a variable that is assigned again, not even before.
        for n in walk(e.body):
            v = getattr(n, "var", None)
            if v and v not in e.vars and (v in self.f.names or v in self.f.alias) and (self.read(v).vars or v in self.f.late):
                self.f.alias[v] = self.keep(self.read(v), name=self.fresh(v.name))
                self.f.late.discard(v)
        names = [self.declare(v) for v in e.vars]
        if method is not None and self.statics.uses(method):
            names.insert(0, self.fresh("g"))
        head = names[0] if len(names) == 1 else f"({', '.join(names)})"
        codes = self.block_of(lambda: self.lambda_body(e, ret), ret)
        if len(codes) == 1 and codes[0].body is None and "\n" not in codes[0].text:
            line = codes[0].text.rstrip(";")
            line = line[7:] if line.startswith("return ") else line if e.body.k != "block" and line.endswith(")") else None
            if line:
                return fixed(f"{head} -> {line}", OR)
        body = "\n".join(row for row, _ in render(codes, 1))
        return fixed(f"{head} -> {{\n{body}\n}}", OR)

    def lambda_body(self, e, ret):
        if e.body.k == "block":
            self.stmts(e.body.stmts)
        elif ret.ty == VOID:
            self.effect(e.body)
        else:
            self.into(e.body, lambda v: self.add(f"return {v.text};"), ret)

    def x_type_name(self, e):
        raise Unported("J0202", e.type.name, e.line)
