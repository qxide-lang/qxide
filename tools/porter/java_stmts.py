"""Statements: scopes, jumps, and which variables are known not to be null at each point."""

from java_const import convert
from java_front import walk
from java_types import BOOL, STR, UNBOX, VOID, Field, Q, Ty, Unported, Var, flow, poly, prim, true_const

LOOPS = ("while", "do", "for", "foreach")
CHANGES = ("add", "remove", "clear", "addAll", "removeIf", "put", "push", "poll", "pop")


class Stmts:
    """The part of the type checker (java_typer.py) that goes through statements."""

    def enter(self, i, m, static):
        self.i, self.m, self.static, self.depth = i, m, static, 0
        self.scopes, self.nonnull, self.jumps, self.results = [{}], set(), [], None
        self.ret = m.ret if m else None

    def env(self):
        return self.m.env if self.m else self.i.env

    def run_method(self, m):
        self.enter(m.owner, m, m.static)
        self.scopes[0].update((v.name, v) for v in m.vars)
        m.completes = self.block(m.body.stmts)

    def run_inits(self, i):
        for f in i.inits:
            self.enter(i, None, f.static)
            if not isinstance(f, Field):
                self.block(f.body.stmts)
            elif f.init is not None:
                self.value(f)
                self.guard(lambda f=f: self.to(f.init, f.q), f.init)
        for c in i.cls.node.constants if i.kind == "enum" else []:
            self.enter(i, None, True)
            c.ctor = None
            if i.ctors:
                self.guard(lambda c=c: self.enum_constant(i, c), c)

    def enum_constant(self, i, c):
        c.ctor, _, many = self.pick(i.ctors, c.args, c, c.name)
        self.pass_args(c, c.args, c.ctor.params, many)

    # Scopes and what is known

    def block(self, stmts):
        self.scopes.append({})
        done = True
        for s in stmts:
            done = self.stmt(s)
        self.scopes.pop()
        return done

    def stmt(self, s):
        """Checks a statement; returns whether the one after it can be reached."""
        depth = len(self.scopes)
        out = self.guard(lambda: getattr(self, "s_" + s.k)(s), s)
        del self.scopes[depth:]
        s.completes = out is not False
        return s.completes

    def var(self, name, q, kind):
        v = self.scopes[-1][name] = Var(name, q, kind, self.depth)
        return v

    def lookup(self, name):
        for scope in reversed(self.scopes):
            if name in scope:
                return scope[name]

    def note_value(self, v, e):
        """After `v = e`: is `v` known not to be null?"""
        while e.k == "paren":
            e = e.expr
        good = e.k in ("new", "new_array", "array_lit", "lambda") or (e.k == "lit" and e.type != "null")
        good = good or getattr(e, "concat", False) or getattr(e, "sure", False)
        (self.nonnull.add if good else self.nonnull.discard)(v)

    def facts(self, e, truth):
        """The variables that are not null when the condition `e` is `truth`."""
        if e.k == "paren":
            return self.facts(e.expr, truth)
        if e.k == "unary" and e.op == "!":
            return self.facts(e.expr, not truth)
        if e.k == "binary" and e.op in ("&&", "||"):
            a, b = self.facts(e.l, truth), self.facts(e.r, truth)
            return a | b if (e.op == "&&") == truth else a & b
        if e.k == "binary" and e.op in ("==", "!=") and (e.op == "!=") == truth:
            for x, y in ((e.l, e.r), (e.r, e.l)):
                if x.k == "lit" and x.type == "null" and getattr(y, "var", None):
                    return {y.var}
        if e.k == "instanceof" and truth and getattr(e.expr, "var", None):
            return {e.expr.var}
        return set()

    def under(self, facts, f):
        """Runs `f` with more variables known; returns its result and what is known after it."""
        old = self.nonnull
        self.nonnull = old | facts
        out = f()
        after, self.nonnull = self.nonnull, old
        return out, after

    # Statements

    def s_block(self, s):
        return self.block(s.stmts)

    def s_expr(self, s):
        self.x(s.expr)

    def s_local(self, s):
        try:
            if s.type.name == "var":
                q = Q(self.x(s.init).ty)
            else:
                q = Q(self.ty(s.type, self.i.cls, self.env()))
        except Unported:
            # Later uses of the name must not find another variable or a field.
            self.var(s.name, Q(VOID), "bad")
            raise
        # An initializer can name the variable only inside a lambda, which Java forbids too.
        if s.init is not None:
            try:
                self.to(s.init, q)
            finally:
                s.var = self.var(s.name, q, "local")
            if s.final and (prim(q.ty) or q.ty == STR):
                c = self.const(s.init)
                s.var.value = convert(c, q.ty.name) if c else None
            self.note_value(s.var, s.init)
        else:
            s.var = self.var(s.name, q, "local")

    def s_if(self, s):
        self.to(s.cond, Q(BOOL))
        yes, no = self.facts(s.cond, True), self.facts(s.cond, False)
        a, after_a = self.under(yes, lambda: self.block([s.then]))
        b, after_b = self.under(no, lambda: self.block([s.els])) if s.els else (True, self.nonnull | no)
        self.nonnull = after_a & after_b if a and b else after_a if a else after_b
        return a or b

    def raise_unported(self, stmts):
        """Fails as a whole when a statement inside could not be ported."""
        for s in stmts:
            for n in walk(s):
                if hasattr(n, "unported"):
                    raise Unported(n.unported.code, n.unported.detail, n.unported.line)

    def forget(self, *parts):
        """Before a loop: what it assigns can be null again in the next round and after it."""
        written = {n.target.name for p in parts for n in walk(p) if n.k == "assign" and n.target.k == "name"}
        self.nonnull = {v for v in self.nonnull if v.name not in written}

    def loop(self, s, cond, body, update=()):
        self.forget(*[p for p in [cond, body, *update] if p])
        s.breaks = s.continues = 0
        yes = set()
        if cond is not None and s.k != "do":
            self.to(cond, Q(BOOL))
            yes = self.facts(cond, True)
        self.jumps.append(s)
        self.under(yes, lambda: self.block([body]))
        self.jumps.pop()
        for u in update:
            self.x(u.expr)
        if s.k == "do":
            self.to(cond, Q(BOOL))
        if not s.breaks and cond is not None:
            self.nonnull = self.nonnull | self.facts(cond, False)
        return bool(s.breaks) or not true_const(cond)

    def s_while(self, s):
        return self.loop(s, s.cond, s.body)

    s_do = s_while

    def s_for(self, s):
        self.scopes.append({})
        for x in s.init:
            if x.k == "local":
                self.s_local(x)
            else:
                self.x(x.expr)
        return self.loop(s, s.cond, s.body, s.update)

    def s_foreach(self, s):
        q = self.x(s.iter)
        s.iter.deref = True
        if q.ty.name == "[]":
            item = q.args[0]
        elif q.ty.name in self.lib and self.up(q, "Collection"):
            item = self.up(q, "Collection").args[0]
        else:
            raise Unported("J0201", f"a loop over `{q.ty}`", s.line)
        self.scopes.append({})
        own = Q(item.ty if s.type.name == "var" else self.ty(s.type, self.i.cls, self.env()))
        if not self.fits(item.ty, own.ty):
            raise Unported("J0202", f"{item.ty} to {own.ty}", s.line)
        s.var, s.item = self.var(s.name, own, "local"), item
        flow(item, own)
        base = getattr(s.iter.recv if self.view(s.iter) and s.iter.k == "call" else s.iter, "var", None)
        for n in walk(s.body):
            if n.k == "call" and base and n.recv is not None and n.recv.k == "name" and n.recv.name == base.name:
                # Java allows `put` for a key that the map has.
                if n.name in CHANGES and n.name != "put":
                    self.report("J0407", base.name, n.line)
        self.forget(s.body)
        s.breaks = s.continues = 0
        self.jumps.append(s)
        self.under(set(), lambda: self.block([s.body]))
        self.jumps.pop()

    def s_labeled(self, s):
        inner = s.body[0]
        inner.label = s.label
        out = self.stmt(inner)
        if hasattr(inner, "unported"):
            raise Unported(inner.unported.code, inner.unported.detail, inner.unported.line)
        return out

    def jump(self, s, kinds):
        for t in reversed(self.jumps):
            if getattr(t, "label", None) == s.label if s.label else t.k in kinds:
                s.goal = t
                return t
        raise Unported("J0201", f"`{s.k}{' ' + s.label if s.label else ''}` here", s.line)

    def s_break(self, s):
        self.jump(s, (*LOOPS, "switch")).breaks += 1
        return False

    def s_continue(self, s):
        self.jump(s, LOOPS).continues += 1
        return False

    def s_return(self, s):
        if s.expr is not None and self.results is not None:
            if not poly(s.expr):
                self.x(s.expr)
            self.results.append(s.expr)
        elif s.expr is not None:
            self.to(s.expr, self.ret)
        return False

    def s_throw(self, s):
        e = s.expr
        if e.k != "new" or e.body or len(e.args) > 1:
            raise Unported("J0201", "`throw` of anything but a new exception with one message", s.line)
        for a in e.args:
            if self.x(a).ty != STR:
                raise Unported("J0201", "an exception without a text message", s.line)
        return False

    def s_switch(self, s):
        s.breaks = 0
        self.switch_parts(s)
        self.jumps.append(s)
        before, done = self.nonnull, True
        for c in s.cases:
            self.nonnull = set(before)
            c.completes = done = self.case_body(c)
        self.jumps.pop()
        self.nonnull = {v for v in before if not v.writes}
        some = s.arrow and any(c.completes for c in s.cases)
        return bool(s.breaks) or done or some or not any(c.default for c in s.cases)

    def case_body(self, c):
        """Checks the statements of a case, which share one scope."""
        out = self.block(c.body)
        return out

    def switch_parts(self, s):
        """Checks the selector and the labels of a `switch` statement or expression."""
        q = self.x(s.value)
        s.value.deref = True
        inner = Ty(UNBOX.get(q.ty.name, q.ty.name))
        for c in s.cases:
            if c.guard is not None or any(x.k == "type_pattern" for x in c.labels):
                raise Unported("J0201", "patterns in `switch`", c.line)
            for x in c.labels:
                if q.ty.name in self.classes and x.k == "name":
                    x.constant, x.q = self.constant(self.inst(q.ty), x), Q(q.ty)
                elif x.k == "lit" and x.type == "null":
                    raise Unported("J0201", "`case null`", c.line)
                else:
                    place = Q(inner)
                    self.to(x, place)
                    if inner.name == "char":
                        q.k.join(place.k)
        if not (prim(inner) or inner.name == "String" or q.ty.name in self.classes):
            raise Unported("J0201", f"`switch` on `{q.ty}`", s.line)

    def s_yield(self, s):
        if getattr(s, "implicit", False) and self.results is None:
            # `case 1 -> f();` in a statement.
            self.x(s.expr)
            return True
        if self.results is None:
            raise Unported("J0201", "`yield` here", s.line)
        if not poly(s.expr):
            self.x(s.expr)
        self.results.append(s.expr)
        return False

    def s_unported(self, s):
        name = {"local_class": "a class inside a method"}.get(s.k, f"`{s.k}`")
        raise Unported("J0201", name, s.line)

    s_try = s_synchronized = s_local_class = s_assert = s_unported
