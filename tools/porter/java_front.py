"""Reads Java source into a syntax tree. Standard library only.

A stand-in for the javac front end (docs/design/porter.md): it covers the subset the prototype
ports, plus enough of the rest to name what it cannot port and where.
"""

import re


class JavaError(Exception):
    def __init__(self, message, line):
        super().__init__(f"line {line}: {message}")
        self.line = line


class N:
    """A tree node: a kind, the line it starts on, and named children."""

    def __init__(self, k, line, **fields):
        self.k, self.line = k, line
        self.__dict__.update(fields)

    def __repr__(self):
        rest = {k: v for k, v in self.__dict__.items() if k not in ("k", "line")}
        return f"{self.k}@{self.line}{rest}"

    def nodes(self):
        """The child nodes, in source order. `goal`, the statement a jump leaves, is not a child."""
        for k, v in self.__dict__.items():
            for x in v if isinstance(v, list) else [v]:
                if isinstance(x, N) and k != "goal":
                    yield x


def walk(node):
    yield node
    for c in node.nodes():
        yield from walk(c)


class T:
    def __init__(self, kind, text, line, value=None):
        self.kind, self.text, self.line, self.value = kind, text, line, value
        self.comments = []


KEYWORDS = set(
    "abstract assert boolean break byte case catch char class const continue default do double else "
    "enum extends final finally float for goto if implements import instanceof int interface long "
    "native new package private protected public return short static strictfp super switch "
    "synchronized this throw throws transient try void volatile while true false null".split()
)
PRIMS = {"boolean", "byte", "short", "char", "int", "long", "float", "double"}
MODIFIERS = set(
    "public private protected static final abstract native synchronized transient volatile "
    "strictfp default sealed non-sealed".split()
)
OPS = sorted(
    ">>>= <<= >>= >>> ... -> :: ++ -- && || == != <= >= += -= *= /= &= |= ^= %= << >> "
    "( ) { } [ ] ; , . @ = > < ! ~ ? : + - * / & | ^ %".split(),
    key=len,
    reverse=True,
)
TOKEN = re.compile(
    r"(?P<ws>\s+)|(?P<line>//[^\n]*)|(?P<block>/\*.*?\*/)"
    r'|(?P<text>""")'
    r'|(?P<str>"(?:\\.|[^"\\\n])*")'
    r"|(?P<char>'(?:\\u+[0-9a-fA-F]{4}|\\[0-7]{1,3}|\\.|[^'\\\n])')"
    r"|(?P<num>0[xX][0-9a-fA-F_]+[lL]?|0[bB][01_]+[lL]?"
    r"|(?:\d[\d_]*\.(?!\.)[\d_]*|\.\d[\d_]*|\d[\d_]*)(?:[eE][+-]?\d+)?[fFdDlL]?)"
    r"|(?P<id>[^\W\d][\w$]*|\$[\w$]*)"
    r"|(?P<op>" + "|".join(re.escape(o) for o in OPS) + ")",
    re.S,
)
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "b": "\b", "f": "\f", "s": " ", "0": "\0"}


def unescape(s, line):
    def one(m):
        e = m.group(1)
        if e[0] == "u":
            return chr(int(e.lstrip("u"), 16))
        if e[0] in "01234567":
            return chr(int(e, 8))
        return ESCAPES.get(e, e)

    out = re.sub(r"\\(u+[0-9a-fA-F]{4}|[0-7]{1,3}|.)", one, s, flags=re.S)
    # `\\uD83D\\uDE00` names one character.
    return out.encode("utf-16", "surrogatepass").decode("utf-16", "surrogatepass")


def text_block(raw):
    lines = raw.split("\n")[1:]
    used = [x for x in lines[:-1] if x.strip()] + [lines[-1]]
    cut = min((len(x) - len(x.lstrip()) for x in used), default=0)
    return "\n".join(x[cut:].rstrip() for x in lines[:-1]) + "\n" + lines[-1][cut:]


def number(text, line):
    t = text.replace("_", "")
    low = t.lower()
    if low.startswith(("0x", "0b")):
        long = low.endswith("l")
        n = int(low.rstrip("l"), 0)
        bits = 64 if long else 32
        if n >= 1 << bits:
            raise JavaError(f"the number `{text}` is too large", line)
        return ("long" if long else "int", n - (1 << bits) if n >> (bits - 1) else n)
    if low[-1] == "f":
        return "float", low[:-1]
    if low[-1] == "d" or "." in low or "e" in low:
        return "double", low.rstrip("d")
    long = low.endswith("l")
    digits = low.rstrip("l")
    # `017` is octal.
    return ("long" if long else "int", int(digits, 8 if len(digits) > 1 and digits[0] == "0" else 10))


def lex(src):
    toks, i, line, comments = [], 0, 1, []
    while i < len(src):
        m = TOKEN.match(src, i)
        if not m:
            raise JavaError(f"unexpected character {src[i]!r}", line)
        kind, text = m.lastgroup, m.group()
        value = None
        if kind == "text":
            end = src.find('"""', i + 3)
            while end > 0 and src[end - 1] == "\\":
                end = src.find('"""', end + 1)
            if end < 0:
                raise JavaError("a text block does not end", line)
            text = src[i : end + 3]
            kind, value = "str", unescape(text_block(text[3:-3]), line)
        elif kind in ("line", "block"):
            comments.append((line, text))
        elif kind == "str":
            value = unescape(text[1:-1], line)
        elif kind == "char":
            value = ord(unescape(text[1:-1], line))
        elif kind == "num":
            value = number(text, line)
        elif kind == "id" and text in KEYWORDS:
            kind = "kw"
        if kind not in ("ws", "line", "block"):
            t = T(kind, text, line, value)
            t.comments, comments = comments, []
            toks.append(t)
        line += text.count("\n")
        i += len(text)
    end = T("eof", "end of file", line)
    end.comments = comments
    return toks + [end]


BINARY = [
    ["||"], ["&&"], ["|"], ["^"], ["&"], ["==", "!="], ["<", ">", "<=", ">=", "instanceof"],
    ["<<", ">>", ">>>"], ["+", "-"], ["*", "/", "%"],
]
ASSIGN = {"=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=", ">>>="}


class Parser:
    def __init__(self, src):
        self.toks, self.i = lex(src), 0

    @property
    def t(self):
        return self.toks[self.i]

    def at(self, *texts):
        return self.t.kind != "str" and self.t.kind != "char" and self.t.text in texts

    def peek(self, n):
        return self.toks[min(self.i + n, len(self.toks) - 1)]

    def next(self):
        t = self.t
        self.i = min(self.i + 1, len(self.toks) - 1)
        return t

    def eat(self, text):
        if self.at(text):
            return self.next()
        return None

    def expect(self, text):
        # `List<List<X>>` closes two lists with one token.
        if text == ">" and self.t.kind == "op" and self.t.text in (">>", ">>>"):
            t = self.t
            self.toks[self.i] = T("op", t.text[1:], t.line)
            return t
        if not self.at(text):
            raise JavaError(f"expected `{text}`, found `{self.t.text}`", self.t.line)
        return self.next()

    def ident(self):
        if self.t.kind != "id":
            raise JavaError(f"expected a name, found `{self.t.text}`", self.t.line)
        return self.next().text

    def attempt(self, f):
        """Runs `f`; on a syntax error goes back and returns None."""
        at, saved = self.i, self.toks[:]
        try:
            return f()
        except JavaError:
            self.i, self.toks = at, saved
            return None

    # Declarations

    def unit(self):
        line, package, imports, types = self.t.line, "", [], []
        while self.at("@") and self.peek(1).text != "interface":
            mark = self.i
            self.modifiers()
            if not self.at("package"):
                self.i = mark
                break
        if self.eat("package"):
            package = self.qualified()
            self.expect(";")
        while self.eat("import"):
            static = bool(self.eat("static"))
            name = self.qualified()
            if self.eat("."):
                self.expect("*")
                name += ".*"
            self.expect(";")
            imports.append(N("import", line, name=name, static=static))
        while self.t.kind != "eof":
            if not self.eat(";"):
                types.append(self.type_decl())
        return N("unit", line, package=package, imports=imports, types=types)

    def qualified(self):
        name = self.ident()
        while self.at(".") and self.peek(1).kind == "id":
            self.next()
            name += "." + self.ident()
        return name

    def modifiers(self):
        mods, notes = set(), []
        while True:
            if self.at("@") and self.peek(1).text != "interface":
                line = self.next().line
                name = self.qualified()
                if self.at("("):
                    self.skip_parens()
                notes.append((line, name))
            elif self.t.text in MODIFIERS and self.t.kind in ("kw", "id"):
                if self.t.text == "default" and self.peek(1).text in (":", "->"):
                    break
                if self.t.kind == "id" and self.peek(1).kind not in ("kw", "id"):
                    break
                mods.add(self.next().text)
            else:
                break
        return mods, notes

    def skip_parens(self):
        depth = 0
        while True:
            t = self.next()
            depth += (t.text == "(") - (t.text == ")") if t.kind == "op" else 0
            if depth == 0:
                return
            if t.kind == "eof":
                raise JavaError("a `(` is not closed", t.line)

    def type_params(self):
        out = []
        if self.eat("<"):
            while not self.at(">", ">>"):
                line, name = self.t.line, self.ident()
                bounds = []
                if self.eat("extends"):
                    bounds.append(self.type())
                    while self.eat("&"):
                        bounds.append(self.type())
                out.append(N("tparam", line, name=name, bounds=bounds))
                if not self.eat(","):
                    break
            self.expect(">")
        return out

    def at_type_decl(self):
        if self.at("class", "interface", "enum"):
            return True
        if self.at("@"):
            return self.peek(1).text == "interface"
        return self.at("record") and self.peek(1).kind == "id" and self.peek(2).text in ("(", "<")

    def type_decl(self, mods=None, notes=None):
        comments = self.t.comments
        if mods is None:
            mods, notes = self.modifiers()
        line = self.t.line
        if self.eat("@"):
            kind = "annotation"
            self.next()
        elif self.at_type_decl():
            kind = self.next().text
        else:
            raise JavaError(f"expected a type declaration, found `{self.t.text}`", line)
        d = N("type_decl", line, kind=kind, name=self.ident(), mods=mods, notes=notes, comments=comments)
        d.tparams = self.type_params()
        d.components = self.params() if kind == "record" else []
        d.parent, d.ifaces, d.constants, d.members = None, [], [], []
        if self.eat("extends"):
            if kind == "interface":
                d.ifaces = self.type_list()
            else:
                d.parent = self.type()
        if self.eat("implements"):
            d.ifaces = self.type_list()
        if self.at("permits"):
            self.next()
            self.type_list()
        self.expect("{")
        if kind == "enum":
            while self.t.kind == "id" or self.at("@"):
                self.modifiers()
                cl, cn = self.t.line, self.ident()
                args = self.args() if self.at("(") else []
                body = self.class_body(cn) if self.eat("{") else None
                d.constants.append(N("constant", cl, name=cn, args=args, body=body))
                if not self.eat(","):
                    break
            if not self.eat(";"):
                self.expect("}")
                return d
        d.members = self.class_body(d.name, kind)
        return d

    def type_list(self):
        out = [self.type()]
        while self.eat(","):
            out.append(self.type())
        return out

    def class_body(self, cls, kind="class"):
        out = []
        while not self.eat("}"):
            if self.eat(";"):
                continue
            comments = self.t.comments
            if self.at("{") or (self.at("static") and self.peek(1).text == "{"):
                line, static = self.t.line, bool(self.eat("static"))
                out.append(N("init", line, static=static, body=self.block(), comments=comments))
                continue
            mods, notes = self.modifiers()
            if self.at_type_decl():
                out.append(self.type_decl(mods, notes))
                continue
            line, tparams = self.t.line, self.type_params()
            info = dict(mods=mods, notes=notes, tparams=tparams, comments=comments)
            if self.t.text == cls and self.peek(1).text in ("(", "{"):
                self.next()
                params = self.params() if self.at("(") else None
                self.throws()
                out.append(N("ctor", line, params=params, body=self.block(), **info))
                continue
            ty = self.type(void=True)
            name = self.ident()
            if self.at("("):
                params = self.params()
                ty = self.dims(ty)
                self.throws()
                body = self.block() if self.at("{") else None
                if body is None:
                    if self.eat("default"):
                        self.expr()
                    self.expect(";")
                out.append(N("method", line, name=name, ret=ty, params=params, body=body, **info))
                continue
            while True:
                t = self.dims(ty)
                init = self.initializer() if self.eat("=") else None
                out.append(N("field", line, name=name, type=t, init=init, **info))
                info["comments"] = []
                if not self.eat(","):
                    break
                line, name = self.t.line, self.ident()
            self.expect(";")
        return out

    def throws(self):
        if self.eat("throws"):
            self.type_list()

    def params(self):
        self.expect("(")
        out = []
        while not self.at(")"):
            mods, notes = self.modifiers()
            line, ty = self.t.line, self.type()
            varargs = bool(self.eat("..."))
            if varargs:
                ty = N("type", ty.line, name=ty.name, args=ty.args, dims=ty.dims + 1)
            name = self.ident()
            out.append(N("param", line, name=name, type=self.dims(ty), varargs=varargs, notes=notes))
            if not self.eat(","):
                break
        self.expect(")")
        return out

    def dims(self, ty):
        n = 0
        while self.at("[") and self.peek(1).text == "]":
            self.next()
            self.next()
            n += 1
        return N("type", ty.line, name=ty.name, args=ty.args, dims=ty.dims + n) if n else ty

    def type(self, void=False):
        line = self.t.line
        while self.at("@"):
            self.next()
            self.qualified()
        if self.at("?"):
            self.next()
            if self.eat("extends") or self.eat("super"):
                self.type()
            return N("type", line, name="?", args=[], dims=0)
        if self.t.text in PRIMS or (void and self.at("void")):
            name, args = self.next().text, []
        else:
            name, args = self.ident(), self.type_args()
            while self.at(".") and self.peek(1).kind == "id":
                self.next()
                name += "." + self.ident()
                args = self.type_args() or args
        return self.dims(N("type", line, name=name, args=args, dims=0))

    def type_args(self):
        """`<A, B>`, `<>` (one `diamond` type) or nothing."""
        if not self.at("<"):
            return []
        self.next()
        if self.eat(">"):
            return [N("type", self.t.line, name="diamond", args=[], dims=0)]
        out = self.type_list()
        self.expect(">")
        return out

    # Statements

    def block(self):
        line = self.expect("{").line
        out = []
        while not self.at("}"):
            out.extend(self.stmt())
        end = self.next()
        return N("block", line, stmts=out, comments=end.comments)

    def one(self):
        """A statement in the place of a body, as a block."""
        line = self.t.line
        s = self.stmt()
        return s[0] if len(s) == 1 and s[0].k == "block" else N("block", line, stmts=s, comments=[])

    def stmt(self):
        comments = self.t.comments
        out = self.stmt_inner()
        if out:
            out[0].comments = comments + getattr(out[0], "comments", [])
        return out

    def local(self):
        mods, _ = self.modifiers()
        line, ty = self.t.line, self.type()
        name = self.ident()
        if not self.at("=", ";", ",", ":", "["):
            raise JavaError("not a declaration", line)
        return line, ty, name, "final" in mods

    def locals(self, first):
        line, ty, name, final = first
        out = []
        while True:
            t = self.dims(ty)
            init = self.initializer() if self.eat("=") else None
            out.append(N("local", line, name=name, type=t, init=init, final=final))
            if not self.eat(","):
                return out
            line, name = self.t.line, self.ident()

    def stmt_inner(self):
        line = self.t.line
        if self.at("{"):
            return [self.block()]
        if self.eat(";"):
            return []
        if self.eat("if"):
            cond = self.paren()
            then = self.one()
            return [N("if", line, cond=cond, then=then, els=self.one() if self.eat("else") else None)]
        if self.eat("while"):
            cond = self.paren()
            return [N("while", line, cond=cond, body=self.one())]
        if self.eat("do"):
            body = self.one()
            self.expect("while")
            cond = self.paren()
            self.expect(";")
            return [N("do", line, cond=cond, body=body)]
        if self.eat("for"):
            return [self.for_stmt(line)]
        if self.at("switch"):
            s = self.switch()
            self.eat(";")
            s.k = "switch"
            return [s]
        if self.eat("return"):
            e = None if self.at(";") else self.expr()
            self.expect(";")
            return [N("return", line, expr=e)]
        if self.at("break", "continue"):
            k = self.next().text
            label = self.ident() if self.t.kind == "id" else None
            self.expect(";")
            return [N(k, line, label=label)]
        if self.eat("throw"):
            e = self.expr()
            self.expect(";")
            return [N("throw", line, expr=e)]
        if self.eat("try"):
            return [self.try_stmt(line)]
        if self.at("synchronized"):
            self.next()
            lock = self.paren()
            return [N("synchronized", line, lock=lock, body=self.block())]
        if self.eat("assert"):
            cond = self.expr()
            text = self.expr() if self.eat(":") else None
            self.expect(";")
            return [N("assert", line, cond=cond, text=text)]
        if self.at("yield") and self.peek(1).text not in ("=", ".", "("):
            self.next()
            e = self.expr()
            self.expect(";")
            return [N("yield", line, expr=e)]
        if self.t.kind == "id" and self.peek(1).text == ":" and self.peek(1).kind == "op":
            label = self.ident()
            self.next()
            return [N("labeled", line, label=label, body=self.stmt())]
        if self.at_type_decl() or (self.at("final", "abstract") and self.peek(1).text == "class"):
            return [N("local_class", line, decl=self.type_decl())]
        first = self.attempt(self.local)
        if first:
            out = self.locals(first)
            self.expect(";")
            return out
        e = self.expr()
        self.expect(";")
        return [N("expr", line, expr=e)]

    def for_stmt(self, line):
        self.expect("(")
        first = self.attempt(self.local)
        if first and self.eat(":"):
            it = self.expr()
            self.expect(")")
            return N("foreach", line, name=first[2], type=first[1], iter=it, body=self.one())
        init = self.locals(first) if first else []
        if not first:
            while not self.at(";"):
                init.append(N("expr", line, expr=self.expr()))
                if not self.eat(","):
                    break
        self.expect(";")
        cond = None if self.at(";") else self.expr()
        self.expect(";")
        update = []
        while not self.at(")"):
            update.append(N("expr", self.t.line, expr=self.expr()))
            if not self.eat(","):
                break
        self.expect(")")
        return N("for", line, init=init, cond=cond, update=update, body=self.one())

    def try_stmt(self, line):
        res, catches, final = [], [], None
        if self.eat("("):
            while not self.at(")"):
                first = self.attempt(self.local)
                res.extend(self.locals(first) if first else [N("expr", line, expr=self.expr())])
                self.eat(";")
            self.next()
        body = self.block()
        while self.eat("catch"):
            self.expect("(")
            self.modifiers()
            types = [self.type()]
            while self.eat("|"):
                types.append(self.type())
            name = self.ident()
            self.expect(")")
            catches.append(N("catch", line, types=types, name=name, body=self.block()))
        if self.eat("finally"):
            final = self.block()
        return N("try", line, resources=res, body=body, catches=catches, final=final)

    def switch(self):
        """`switch` as a statement or an expression: cases with labels, a guard and a body."""
        line = self.expect("switch").line
        value = self.paren()
        self.expect("{")
        cases, arrow = [], False
        while not self.eat("}"):
            cl, labels, default = self.t.line, [], False
            if self.eat("default"):
                default = True
            else:
                self.expect("case")
                while True:
                    if self.eat("default"):
                        default = True
                    else:
                        pat = self.attempt(self.type_pattern)
                        labels.append(pat or self.ternary())
                    if not self.eat(","):
                        break
            guard = None
            if self.at("when"):
                self.next()
                guard = self.expr()
            if self.eat("->"):
                arrow = True
                if self.at("{"):
                    body = [self.block()]
                elif self.at("throw"):
                    body = self.stmt()
                else:
                    body = [N("yield", self.t.line, expr=self.expr(), implicit=True)]
                    self.expect(";")
            else:
                self.expect(":")
                body = []
                while not self.at("case", "default", "}"):
                    body.extend(self.stmt())
            cases.append(N("case", cl, labels=labels, default=default, guard=guard, body=body))
        return N("switch_expr", line, value=value, cases=cases, arrow=arrow)

    def type_pattern(self):
        line, ty, name = self.t.line, self.type(), self.ident()
        if not self.at("->", ":", "when", ","):
            raise JavaError("not a pattern", line)
        return N("type_pattern", line, type=ty, name=name)

    # Expressions

    def paren(self):
        self.expect("(")
        e = self.expr()
        self.expect(")")
        return e

    def args(self):
        self.expect("(")
        out = []
        while not self.at(")"):
            out.append(self.expr())
            if not self.eat(","):
                break
        self.expect(")")
        return out

    def initializer(self):
        if self.at("{"):
            line = self.next().line
            items = []
            while not self.at("}"):
                items.append(self.initializer())
                if not self.eat(","):
                    break
            self.expect("}")
            return N("array_lit", line, type=None, items=items)
        return self.expr()

    def at_lambda(self):
        if self.t.kind == "id":
            return self.peek(1).text == "->"
        if not self.at("("):
            return False
        depth, n = 0, 0
        while True:
            t = self.peek(n)
            if t.kind == "eof":
                return False
            depth += (t.text == "(") - (t.text == ")") if t.kind == "op" else 0
            n += 1
            if depth == 0:
                return self.peek(n).text == "->"

    def expr(self):
        if self.at_lambda():
            return self.lambda_()
        lhs = self.ternary()
        if self.t.kind == "op" and self.t.text in ASSIGN:
            op = self.next()
            return N("assign", op.line, op=op.text[:-1], target=lhs, value=self.expr())
        return lhs

    def lambda_(self):
        line, names, types = self.t.line, [], []
        if self.t.kind == "id":
            names.append(self.ident())
        else:
            self.expect("(")
            while not self.at(")"):
                self.modifiers()
                if self.t.kind == "id" and self.peek(1).text in (",", ")"):
                    names.append(self.ident())
                else:
                    types.append(self.type())
                    names.append(self.ident())
                if not self.eat(","):
                    break
            self.expect(")")
        self.expect("->")
        body = self.block() if self.at("{") else self.expr()
        types = types if types and types[0].name != "var" else []
        return N("lambda", line, names=names, types=types, body=body)

    def ternary(self):
        cond = self.binary(0)
        if not self.at("?"):
            return cond
        line = self.next().line
        a = self.expr()
        self.expect(":")
        b = self.lambda_() if self.at_lambda() else self.ternary()
        return N("ternary", line, cond=cond, a=a, b=b)

    def binary(self, level):
        if level == len(BINARY):
            return self.unary()
        lhs = self.binary(level + 1)
        while self.at(*BINARY[level]):
            op = self.next()
            if op.text == "instanceof":
                self.eat("final")
                ty = self.type()
                name = self.ident() if self.t.kind == "id" else None
                lhs = N("instanceof", op.line, expr=lhs, type=ty, name=name)
            else:
                lhs = N("binary", op.line, op=op.text, l=lhs, r=self.binary(level + 1))
        return lhs

    def cast(self):
        line = self.expect("(").line
        ty = self.type()
        while self.eat("&"):
            self.type()
        self.expect(")")
        prim = ty.name in PRIMS and not ty.dims
        starts = self.t.kind in ("id", "str", "char", "num") or self.at(
            "(", "!", "~", "this", "super", "new", "true", "false", "null", "switch", *PRIMS
        )
        if not (starts or (prim and self.at("+", "-", "++", "--"))):
            raise JavaError("not a cast", line)
        return N("cast", line, type=ty, expr=self.lambda_() if self.at_lambda() else self.unary())

    def unary(self):
        t = self.t
        if self.at("++", "--"):
            self.next()
            return N("incdec", t.line, op=t.text[0], prefix=True, target=self.unary())
        if self.at("-") and self.peek(1).kind == "num" and self.peek(1).value[0] in ("int", "long"):
            self.next()
            kind, v = self.t.value
            if not (self.peek(1).kind == "op" and self.peek(1).text in (".", "[")):
                self.next()
                return N("lit", t.line, type=kind, value=-v)
            return N("unary", t.line, op="-", expr=self.unary())
        if self.at("+", "-", "!", "~"):
            self.next()
            return N("unary", t.line, op=t.text, expr=self.unary())
        if self.at("("):
            c = self.attempt(self.cast)
            if c:
                return c
        return self.postfix(self.primary())

    def postfix(self, e):
        while True:
            line = self.t.line
            if self.eat("."):
                if self.eat("new"):
                    raise JavaError("creating an inner object with `outer.new` is not supported", line)
                if self.at("<"):
                    self.type_args()
                if self.eat("class"):
                    e = N("class_lit", line, expr=e)
                elif self.at("this"):
                    self.next()
                    e = N("outer_this", line, expr=e)
                else:
                    if self.at("super"):
                        raise JavaError("`Outer.super` is not supported", line)
                    name = self.ident()
                    if self.at("("):
                        e = N("call", line, recv=e, name=name, args=self.args())
                    else:
                        e = N("select", line, expr=e, name=name)
            elif self.at("[") and self.peek(1).text != "]":
                self.next()
                e = N("index", line, base=e, index=self.expr())
                self.expect("]")
            elif self.at("++", "--"):
                e = N("incdec", line, op=self.next().text[0], prefix=False, target=e)
            elif self.eat("::"):
                name = "new" if self.eat("new") else self.ident()
                e = N("method_ref", line, expr=e, name=name)
            else:
                return e

    def primary(self):
        t = self.t
        if t.kind == "num":
            self.next()
            return N("lit", t.line, type=t.value[0], value=t.value[1], raw=t.text)
        if t.kind in ("str", "char"):
            self.next()
            return N("lit", t.line, type="String" if t.kind == "str" else "char", value=t.value)
        if self.at("true", "false"):
            return N("lit", t.line, type="boolean", value=self.next().text == "true")
        if self.eat("null"):
            return N("lit", t.line, type="null", value=None)
        if self.at("("):
            return N("paren", t.line, expr=self.paren())
        if self.at("this", "super"):
            self.next()
            if self.at("("):
                return N("ctor_call", t.line, which=t.text, args=self.args())
            return N(t.text, t.line)
        if self.at("switch"):
            return self.switch()
        if self.eat("new"):
            return self.creation(t.line)
        if t.text in PRIMS or t.text == "void":
            ty = self.type(void=True)
            if self.at("::"):
                return N("type_name", t.line, type=ty)
            self.expect(".")
            self.expect("class")
            return N("class_lit", t.line, expr=N("type_name", t.line, type=ty))
        # `int[]::new`, `List<String>::new`
        ref = self.attempt(self.ref_type)
        if ref:
            return N("type_name", t.line, type=ref)
        name = self.ident()
        if self.at("("):
            return N("call", t.line, recv=None, name=name, args=self.args())
        return N("name", t.line, name=name)

    def ref_type(self):
        ty = self.type()
        if not (ty.dims or ty.args) or not self.at("::"):
            raise JavaError("not a type", ty.line)
        return ty

    def creation(self, line):
        if self.t.text in PRIMS:
            base = N("type", line, name=self.next().text, args=[], dims=0)
        else:
            name, args = self.ident(), self.type_args()
            while self.eat("."):
                name += "." + self.ident()
                args = self.type_args() or args
            base = N("type", line, name=name, args=args, dims=0)
        if self.at("["):
            sizes, dims = [], 0
            while self.at("["):
                self.next()
                if not self.at("]"):
                    sizes.append(self.expr())
                self.expect("]")
                dims += 1
            ty = N("type", line, name=base.name, args=base.args, dims=dims)
            if self.at("{"):
                lit = self.initializer()
                lit.type = ty
                return lit
            return N("new_array", line, type=ty, sizes=sizes)
        args = self.args()
        body = self.class_body(base.name) if self.eat("{") else None
        return N("new", line, type=base, args=args, body=body)


def parse(src):
    return Parser(src).unit()
