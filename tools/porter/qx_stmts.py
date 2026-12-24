"""Statements: loops, jumps and `switch` in the few forms that Qxide has.

Qxide has `while`, `for` over a range or a collection, `match`, and `break`/`continue` of the
innermost loop. A jump further out sets a flag that each loop on the way checks.
"""

from java_front import N, walk
from java_types import INT, STR, VOID, Unported, prim, true_const
from qx_code import ADD, OR, WORDS, Code, ends, fixed, made, quote
from qx_exprs import bare

THROWN = {"java.util": "NoSuchElementException ConcurrentModificationException InputMismatchException EmptyStackException",
          "java.io": "IOException UncheckedIOException FileNotFoundException EOFException"}  # fmt: skip


class Frame:
    """A loop or `switch` around a statement. `loop`: it is a loop in the output."""

    def __init__(self, node, update=(), loop=True):
        self.node, self.update, self.loop, self.leaves = node, update, loop, {}


def block(stmts, line):
    return N("block", line, stmts=stmts, comments=[], completes=True)


def jumps(node, s):
    """Whether something in `node` leaves the switch `s`."""
    if node.k in ("lambda", "switch_expr"):
        return False
    if (node.k == "break" and node.goal is s) or (node.k == "yield" and s.k == "switch_expr"):
        return True
    return any(jumps(n, s) for n in node.nodes())


def tail(stmts, s):
    """The statements of a case without the jumps out of `s` that only skip what follows them."""
    out = []
    for k, x in enumerate(stmts):
        rest = stmts[k + 1 :]
        if x.k == "break" and x.goal is s:
            return out
        if x.k == "yield" and s.k == "switch_expr":
            return [*out, x]
        if x.k == "block" and jumps(x, s):
            return [*out, *tail([*x.stmts, *rest], s)]
        if x.k == "if" and jumps(x, s):
            a, b = [x.then], [x.els] if x.els else []
            if not x.then.completes:
                b, rest = b + rest, []
            elif x.els is not None and not x.els.completes:
                a, rest = a + rest, []
            if rest:
                return [*out, *stmts[k:]]
            els = block(tail(b, s), x.line) if b else None
            both = N("if", x.line, cond=x.cond, then=block(tail(a, s), x.line), els=els, comments=x.comments)
            return [*out, both]
        out.append(x)
    return out


class Stmts:
    """The part of the lowering (qx_lower.py) for statements."""

    def stmts(self, stmts):
        for s in stmts:
            self.stmt(s)

    def comments(self, node):
        for _, c in getattr(node, "comments", []):
            rows = c[2:].splitlines() if c.startswith("//") else c[2:-2].strip("*").splitlines()
            rows = [r.strip().removeprefix("*").strip() for r in rows]
            for r in rows if len(rows) == 1 else [r for k, r in enumerate(rows) if r or 0 < k < len(rows) - 1]:
                self.f.out.append(Code(f"// {r}".rstrip(), line=node.line))

    def stmt(self, s):
        self.comments(s)
        at, notes, self.f.notes, self.line = len(self.f.out), self.f.notes, [], s.line
        try:
            if hasattr(s, "unported"):
                raise Unported(s.unported.code, s.unported.detail, s.unported.line)
            getattr(self, "s_" + s.k)(s)
        except Unported as e:
            del self.f.out[at:]
            self.marker(e.diag)
        for c in self.f.out[at:]:
            c.line = c.line or s.line
        if self.f.out[at:]:
            self.f.out[-1].notes += self.f.notes
        self.f.notes = notes

    def marker(self, d):
        """A place that was not ported: a call of a function that does not exist, so `check` fails."""
        self.t.report(d.code, d.detail, d.line)
        self.f.out.append(Code(f"// {d}"))
        self.add(f"notPorted({quote(f'{self.file}:{d.line}')});")

    def declare(self, v):
        name = v.name + "_" if v.name in WORDS or v.name in self.not_local else v.name
        if self.f.inlined and name in self.f.used:
            name = self.fresh(name)
        self.f.used.add(name)
        self.f.names[v] = name
        return name

    def s_block(self, s):
        self.stmts(s.stmts)

    def s_expr(self, s):
        self.effect(s.expr)

    def effect(self, e):
        """An expression whose value is not used."""
        e = bare(e)
        if e.k in ("assign", "incdec"):
            t = bare(e.target)
            if e.k == "assign" and not e.op and bare(e.value).k in ("ternary", "switch_expr") and getattr(t, "var", None):
                pre, v = self.sub(lambda: self.place(e.value))
                if pre:
                    self.into(e.value, lambda v: self.store(t, self.f.names[t.var], v))
                    return
            getattr(self, "x_" + e.k)(e, used=False)
        else:
            e.alone = True
            v = self.x(e)
            # `Integer.parseInt(s);` changes nothing, but it can throw.
            if v.calls or not v.safe or e.k == "new":
                self.add(f"{(v.raw or v).text};")

    def s_local(self, s):
        v, q = s.var, s.var.q
        kind, zero = self.type_text(q), self.zero(q)
        if s.init is None:
            if zero is None:
                self.f.late.add(v)
            name = self.declare(v)
            self.add(f"{kind} {name} = {zero.text};" if zero else f"{kind}? {name} = null;")
            return
        pre, x = self.sub(lambda: self.place(s.init))
        if pre and zero and not v.captured and bare(s.init).k in ("ternary", "switch_expr"):
            name = self.declare(v)
            self.add(f"{kind} {name} = {zero.text};")
            self.into(s.init, lambda x: self.add(f"{name} = {x.text};"), q)
            return
        self.f.out += pre
        self.add(f"{kind} {self.declare(v)} = {x.text};")

    def s_if(self, s):
        c = self.place(s.cond)
        yes = self.sub(lambda: self.stmt(s.then))[0]
        no = self.sub(lambda: self.stmt(s.els))[0] if s.els else []
        if no and not yes:
            c, yes, no = self.opposite(c), no, []
        self.f.out.append(Code(f"if {c.text}", yes, no))

    # Loops

    def loop_body(self, frame, *stmts):
        self.f.frames.append(frame)
        body = self.sub(lambda: self.stmts(stmts))[0]
        self.f.frames.pop()
        return body

    def loop_done(self, frame, code):
        """Adds a loop, and the jumps out of it that go further."""
        outer = next((f for f in reversed(self.f.frames) if f.loop), None)
        after = []
        for (to, word), flag in frame.leaves.items():
            if to is outer:
                self.add(f"boolean {flag} = false;")
                after.append(Code(f"if {flag}", self.sub(lambda: self.leave(to, word))[0]))
            elif (to, word) in outer.leaves:
                # The loop outside already has a flag for this jump.
                self.add(f"boolean {flag} = false;")
                after.append(Code(f"if {flag}", [Code(f"{outer.leaves[to, word]} = true;"), Code("break;")]))
            else:
                outer.leaves[to, word] = flag
                after.append(Code(f"if {flag}", [Code("break;")]))
        self.f.out += [code, *after]

    def leave(self, frame, word):
        if word == "continue":
            for u in frame.update:
                self.effect(u.expr)
        self.add(f"{word};")

    def jump(self, s):
        frame = next(f for f in reversed(self.f.frames) if f.node is s.goal)
        inner = next(f for f in reversed(self.f.frames) if f.loop)
        if inner is frame:
            self.leave(frame, s.k)
            return
        flag = inner.leaves.setdefault((frame, s.k), None) or self.fresh("stop" if s.k == "break" else "next")
        inner.leaves[frame, s.k] = flag
        self.add(f"{flag} = true;")
        self.add("break;")

    s_break = s_continue = jump

    def s_labeled(self, s):
        self.stmt(s.body[0])

    def s_while(self, s):
        frame = Frame(s)
        pre, c = self.sub(lambda: self.place(s.cond))
        body = self.loop_body(frame, s.body)
        if pre:
            body = [*pre, Code(f"if {self.opposite(c).text}", [Code("break;")]), *body]
        self.loop_done(frame, Code("while true" if pre else f"while {c.text}", body))

    def s_do(self, s):
        frame = Frame(s)
        body = self.loop_body(frame, s.body)
        pre, c = self.sub(lambda: self.place(s.cond))
        leave = Code(f"if {self.opposite(c).text}", [Code("break;")])
        if not s.continues:
            code = Code("while true", [*body, *pre, *([] if true_const(s.cond) else [leave])])
        else:
            again = self.fresh("again")
            self.add(f"boolean {again} = false;")
            if pre:
                code = Code("while true", [Code(f"if {again}", [*pre, leave]), Code(f"{again} = true;"), *body])
            else:
                code = Code(f"while !{again} || {c.at(OR + 1)}", [Code(f"{again} = true;"), *body])
        self.loop_done(frame, code)

    def s_for(self, s):
        bounds = self.counted(s)
        if bounds:
            first, last = bounds
            frame = Frame(s)
            a = self.place(s.init[0].init)
            b = last if isinstance(last, str) else self.place(last).at(ADD)
            name = self.declare(s.init[0].var)
            self.loop_done(frame, Code(f"for {name} in {a.at(ADD)}..{b}", self.loop_body(frame, s.body)))
            return
        self.stmts(s.init)
        frame = Frame(s, s.update)
        pre, c = self.sub(lambda: self.place(s.cond)) if s.cond else ([], fixed("true"))
        body = self.loop_body(frame, s.body)
        if not ends(body):
            body += self.sub(lambda: [self.effect(u.expr) for u in s.update])[0]
        if pre:
            body = [*pre, Code(f"if {self.opposite(c).text}", [Code("break;")]), *body]
        self.loop_done(frame, Code("while true" if pre else f"while {c.text}", body))

    def counted(self, s):
        """The bounds of a loop that only counts up by one to an end that stays the same."""
        if len(s.init) != 1 or s.init[0].k != "local" or s.init[0].init is None or len(s.update) != 1 or not s.cond:
            return None
        v, c, u = s.init[0].var, bare(s.cond), bare(s.update[0].expr)
        if v.q.ty != INT or c.k != "binary" or c.op not in ("<", "<=") or getattr(bare(c.l), "var", None) is not v:
            return None
        if u.k != "incdec" or u.op != "+" or getattr(bare(u.target), "var", None) is not v or v.writes > 1:
            return None
        end = bare(c.r)
        if c.op == "<=":
            return (s.init[0].init, str(end.value + 1)) if end.k == "lit" and end.value < 2**31 - 1 else None
        return (s.init[0].init, end) if end.q.ty == INT and self.steady(end, s.body) else None

    def steady(self, e, body):
        """Whether an expression keeps its value while `body` runs."""
        e = bare(e)
        if e.k == "lit" or hasattr(e, "lib_const"):
            return True
        if getattr(e, "var", None):
            return not any(n.k in ("assign", "incdec") and getattr(bare(n.target), "var", None) is e.var for n in walk(body))
        if getattr(e, "length", False):
            return self.steady(e.expr, body)
        if e.k == "call" and e.name == "length" and e.recv is not None and e.recv.q.ty == STR:
            return self.steady(e.recv, body)
        if e.k == "binary" and prim(e.q.ty):
            return self.steady(e.l, body) and self.steady(e.r, body)
        f = getattr(e, "field", None)
        return bool(f and f.final and (f.static or e.k == "name" or e.expr.k == "this" or self.steady(e.expr, body)))

    def s_foreach(self, s):
        v, frame = s.var, Frame(s)
        items = self.value(s.iter)
        if s.iter.q.ty.name != "[]":
            items = made(self.items(items.at(ADD), s.iter.q), items.prec, items)
        name = self.declare(v)
        q = s.item
        same = self.type_text(q) == self.type_text(v.q)
        self.f.frames.append(frame)
        body = []
        if not same:
            name = self.fresh(v.name)
            x = self.fit(fixed(name), q, v.q, None)
            body.append(Code(f"{self.type_text(v.q)} {self.f.names[v]} = {x.text};"))
        body += self.sub(lambda: self.stmt(s.body))[0]
        self.f.frames.pop()
        self.loop_done(frame, Code(f"for {name} in {items.text}", body))

    # Leaving a method

    def s_return(self, s):
        if s.expr is None:
            self.add(f"return {self.f.this};" if self.f.maker else "return;")
        else:
            self.into(s.expr, lambda v: self.add(f"return {v.text};"))

    def s_throw(self, s):
        e = s.expr
        name = e.type.name
        if name not in self.t.classes:
            name = next((f"{p}.{name}" for p, names in THROWN.items() if name in names.split()), f"java.lang.{name}")
        if e.args and e.args[0].k == "lit":
            message = quote(f"{name}: {e.args[0].value}")
        elif e.args:
            message = f"{quote(name + ': ')} + {self.as_text(self.x(e.args[0]), e.args[0].q).at(ADD + 1)}"
        else:
            message = quote(name)
        self.add(f"stop({message});")
        self.stopped()

    def stopped(self):
        """Tells Qxide that the program does not go on here."""
        if self.f.maker or (self.f.ret and self.f.ret.ty != VOID):
            self.f.out.append(Code("while true", []))
        else:
            self.add("return;")

    # switch

    def s_switch(self, s):
        self.switch(s, None)

    def s_yield(self, s):
        sink = self.f.sinks[-1] if self.f.sinks else None
        if sink is None:
            self.effect(s.expr)
            return
        self.into(s.expr, sink)
        if self.f.frames and self.f.frames[-1].loop and self.f.frames[-1].node.k == "switch_expr" and not ends(self.f.out):
            self.add("break;")

    def switch(self, s, sink):
        """A `switch`; the one that is an expression sends its value to `sink`."""
        q = s.value.q.sure()
        groups = []
        for c in s.cases:
            if groups and not s.arrow and not groups[-1][2]:
                groups[-1][0] += c.labels
                groups[-1][1] |= c.default
                groups[-1][2], groups[-1][3] = c.body, c.completes
            else:
                groups.append([list(c.labels), c.default, c.body, c.completes])
        falls = not s.arrow and any(g[3] and g[2] for g in groups[:-1])
        # Where the next case follows, a `break` has to skip more than the rest of its own case.
        bodies = [g[2] if falls and g[3] and g is not groups[-1] else tail(g[2], s) for g in groups]
        frame = Frame(s, loop=any(jumps(x, s) and x.k != "yield" for b in bodies for x in b))
        old, self.f.out = self.f.out, []
        v = self.value(s.value)
        self.f.sinks.append(sink)
        self.f.frames.append(frame)
        blocks = [self.sub(lambda b=b: self.stmts(b))[0] for b in bodies]
        self.f.frames.pop()
        self.f.sinks.pop()
        simple = all(len(g[0]) + g[1] == 1 and all(self.pattern(x) for x in g[0]) for g in groups)
        if falls:
            self.falling(v, q, groups, blocks)
        elif simple:
            arms = [Code(f"{self.pattern(g[0][0])} =>", b) for g, b in zip(groups, blocks) if not g[1]]
            rest = [Code("_ =>", b) for g, b in zip(groups, blocks) if g[1]]
            whole = self.kind(q) == "enum" and len(arms) == len(self.t.classes[q.ty.name].node.constants)
            if not whole or rest:
                arms += rest or [Code("_ =>", [])]
            self.f.out.append(Code(f"match {v.text}", arms))
        else:
            v = v if v.still else self.keep(v)
            self.f.out += self.chain([(self.matches(v, q, g[0]), b) for g, b in zip(groups, blocks) if not g[1]],
                                     next((b for g, b in zip(groups, blocks) if g[1]), []))  # fmt: skip
        codes, self.f.out = self.f.out, old
        if frame.loop:
            self.loop_done(frame, Code("while true", codes if ends(codes) else [*codes, Code("break;")]))
        else:
            self.f.out += codes

    def pattern(self, x):
        """A label as a pattern of `match`, or None."""
        if hasattr(x, "constant"):
            return x.name
        return self.place(x).text if bare(x).k == "lit" else None

    def matches(self, v, q, labels):
        tests = [self.same(v, q, fixed(f"{self.class_names[q.ty]}.{x.name}"), q) if hasattr(x, "constant")
                 else self.compared("==", v, self.place(x)) for x in labels]  # fmt: skip
        return tests[0].text if len(tests) == 1 else " || ".join(t.text for t in tests)

    def chain(self, arms, last):
        """`if … else if … else`"""
        for test, body in reversed(arms):
            last = [Code(f"if {test}", body, last)]
        return last

    def falling(self, v, q, groups, blocks):
        """A `switch` in which one case goes on to the next: `at` is the case to start from."""
        v = v if v.still else self.keep(v)
        at, end = self.fresh("at"), len(groups)
        default = next((k for k, g in enumerate(groups) if g[1]), end)
        self.add(f"int {at} = {default};")
        self.f.out += self.chain([(self.matches(v, q, g[0]), [Code(f"{at} = {k};")]) for k, g in enumerate(groups) if g[0]], [])
        for k, (g, b) in enumerate(zip(groups, blocks)):
            leave = [] if g[3] or ends(b) or k == end - 1 else [Code(f"{at} = {end};")]
            self.f.out.append(Code(f"if {at} <= {k}", [*b, *leave]))
