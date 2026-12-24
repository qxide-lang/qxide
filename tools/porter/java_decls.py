"""Declarations: which classes, fields and methods there are, and which method overrides which."""

import copy

from java_front import PRIMS, N
from java_types import SAME, STR, Cls, Field, Inst, Method, Q, Ty, Unported, Var, array, make_q, prim, same

# Types the table lists as supertypes only. Qxide has no type for a value of "any class".
HIDDEN = {"Object", "Number", "CharSequence", "Iterable", "Collection", "Iterator"}


class Decls:
    """The part of the type checker (java_typer.py) that reads declarations."""

    def declare(self, d, outer):
        name = d.name if d.name not in self.classes else f"{outer.name}.{d.name}"
        c = self.classes[name] = Cls(name, [t.name for t in d.tparams], d, outer, d.kind)
        if outer:
            outer.inner[d.name] = c
        for m in d.members:
            if m.k == "type_decl":
                self.declare(m, c)
        return c

    def find(self, name, cls):
        """The class a name stands for inside the class `cls`: one of the program or of the library."""
        c = cls
        while c:
            if name in c.inner:
                return c.inner[name]
            c = c.outer
        if name in self.classes:
            return self.classes[name]
        if "." in name:
            head, _, last = name.rpartition(".")
            c = self.find(head, cls)
            if c and last in c.inner:
                return c.inner[last]
            # `java.util.Map.Entry` is listed as `Map.Entry`.
            name = ".".join(p for p in name.split(".") if p[0].isupper())
        if name == "Entry":
            name = "Map.Entry"
        return self.lib.get(SAME.get(name, name))

    def ty(self, t, cls, env):
        """The type a type node names; `env` holds the type parameters in scope."""
        if t.name in env:
            base = env[t.name]
        elif t.name in PRIMS or t.name == "void":
            base = Ty(t.name)
        else:
            c = self.find(t.name, cls)
            if t.name == "?" or (c and c.name in HIDDEN):
                raise Unported("J0201", f"the type `{t.name}`", t.line)
            if c is None:
                raise Unported("J0301", t.name, t.line)
            diamond = any(a.name == "diamond" for a in t.args)
            args = [] if diamond else [self.ty(a, cls, env) for a in t.args]
            if len(args) != len(c.tparams) and not diamond:
                raise Unported("J0201", f"`{t.name}` without type arguments", t.line)
            base = Ty(c.name, args)
        for _ in range(t.dims):
            base = array(base)
        return base

    def inst(self, ty):
        """The class of the program that `ty` names, with its members."""
        if ty in self.insts:
            return self.insts[ty]
        cls = self.classes[ty.name]
        i = self.insts[ty] = Inst(cls, ty)
        d = cls.node
        if d.kind == "annotation":
            return i
        if d.parent:
            p = self.ty(d.parent, cls, i.env)
            if p.name not in self.classes:
                raise Unported("J0201", f"a class that extends `{p}`", d.line)
            i.parent = self.inst(p)
            i.parent.subs.append(i)
        for t in d.ifaces:
            p = self.ty(t, cls, i.env)
            if p.name in self.classes:
                i.ifaces.append(self.inst(p))
                i.ifaces[-1].subs.append(i)
            else:
                i.lib.append(Q(p))
        if d.kind == "enum" and (d.ifaces or any(c.body for c in d.constants)):
            raise Unported("J0201", "an enum with interfaces or with bodies for its constants", d.line)
        for m in d.members + (self.record_parts(d) if d.kind == "record" else []):
            self.guard(lambda m=m: self.member(i, m), m)
        if d.kind == "class" and not i.ctors:
            self.member(i, self.make_ctor(d, [], []))
        self.families(i)
        self.todo.append(lambda: self.run_inits(i))
        return i

    def make_ctor(self, d, params, stmts):
        body = N("block", d.line, stmts=stmts, comments=[])
        return N("ctor", d.line, params=params, body=body, mods=set(), tparams=[], comments=[])

    def record_parts(self, d):
        """The fields, accessors and constructor that a record has without writing them."""
        out = []
        written = {m.name for m in d.members if m.k == "method" and not m.params}
        for c in d.components:
            out.append(N("field", c.line, name=c.name, type=c.type, init=None, mods={"final"}, comments=[]))
            if c.name not in written:
                read = N("select", c.line, expr=N("this", c.line), name=c.name)
                body = N("block", c.line, stmts=[N("return", c.line, expr=read)], comments=[])
                m = N("method", c.line, name=c.name, ret=c.type, params=[], body=body, mods={"public"}, tparams=[])
                m.comments, m.accessor = [], c.name
                out.append(m)
        compact = [m for m in d.members if m.k == "ctor" and m.params is None]
        whole = [m for m in d.members if m.k == "ctor" and m.params is not None and len(m.params) == len(d.components)]
        if compact or not whole:
            stmts = list(compact[0].body.stmts) if compact else []
            for c in d.components:
                place = N("select", c.line, expr=N("this", c.line), name=c.name)
                e = N("assign", c.line, op="", target=place, value=N("name", c.line, name=c.name))
                stmts.append(N("expr", c.line, expr=e, comments=[]))
            out.append(self.make_ctor(d, d.components, stmts))
        return out

    def member(self, i, m):
        if m.k == "field":
            shared = "static" in m.mods or i.kind == "interface"
            f = i.fields[m.name] = Field(m.name, Q(self.ty(m.type, i.cls, i.env)), shared, m, i)
            f.final = "final" in m.mods or i.kind == "interface"
            f.constant = shared and f.final and (prim(f.q.ty) or f.q.ty == STR) and self.fixed(i, f.init)
            if f.constant and f.q.ty == STR:
                # Qxide 0.9 does not compute a text at the top level.
                value = self.constant_text(i, f.init)
                f.constant = value is not None
                f.init = N("lit", f.init.line, type="String", value=value) if f.constant else f.init
            i.inits.append(f)
        elif m.k == "init":
            i.inits.append(copy.deepcopy(m))
        elif m.k == "method" and m.tparams:
            i.generic.setdefault(m.name, []).append(m)
        elif m.k == "ctor" and m.params is not None:
            i.ctors.append(self.method(i, m, i.env))
        elif m.k == "method":
            i.methods.setdefault(m.name, []).append(self.method(i, m, i.env))

    def fixed(self, i, e):
        """Whether an initializer is a constant expression that Qxide takes at the top level."""
        if e is None:
            return False
        if e.k == "lit":
            return e.value is not None
        if e.k in ("paren", "unary"):
            return self.fixed(i, e.expr)
        if e.k == "binary":
            return self.fixed(i, e.l) and self.fixed(i, e.r)
        if e.k == "name":
            f = i.fields.get(e.name)
            return bool(f and f.constant)
        if e.k == "select" and e.expr.k == "name":
            c = self.find(e.expr.name, i.cls)
            if c and c.node is None:
                return e.name in c.consts
            f = self.insts[Ty(c.name)].fields.get(e.name) if c and Ty(c.name) in self.insts else None
            return bool(f and f.constant)
        return False

    def constant_text(self, i, e):
        """The text of a constant expression, or None if it has numbers that are computed."""
        if e.k == "paren":
            return self.constant_text(i, e.expr)
        if e.k == "lit":
            if e.type == "char":
                return chr(e.value)
            return None if e.type in ("float", "double") else str(e.value).lower() if e.type == "boolean" else str(e.value)
        if e.k == "binary" and e.op == "+":
            # `1 + 2 + "a"` adds the numbers first.
            parts = [self.constant_text(i, x) for x in (e.l, e.r)]
            return "".join(parts) if None not in parts and any(self.is_text(i, x) for x in (e.l, e.r)) else None
        f = self.constant_field(i, e)
        return self.constant_text(f.owner, f.init) if f and f.constant else None

    def is_text(self, i, e):
        if e.k in ("paren", "binary"):
            return any(self.is_text(i, x) for x in ([e.expr] if e.k == "paren" else [e.l, e.r]))
        f = self.constant_field(i, e)
        return f.q.ty == STR if f else e.k == "lit" and e.type == "String"

    def constant_field(self, i, e):
        if e.k == "name":
            return i.fields.get(e.name)
        c = self.find(e.expr.name, i.cls) if e.k == "select" and e.expr.k == "name" else None
        return self.insts[Ty(c.name)].fields.get(e.name) if c and c.node and Ty(c.name) in self.insts else None

    def method(self, i, node, env, targs=()):
        name, params = getattr(node, "name", "new"), []
        for p in node.params:
            if name == "equals" and len(node.params) == 1 and p.type.name == "Object":
                # `equals(Object)` compares with objects of the first class that declares it.
                own = [c for c in i.chain() if any(m.k == "method" and m.name == "equals" for m in c.cls.node.members)]
                params.append(Q(own[-1].ty if own else i.ty))
                params[-1].n.set()
            else:
                params.append(Q(self.ty(p.type, i.cls, env)))
        ret = None if node.k == "ctor" else Q(self.ty(node.ret, i.cls, env))
        many = any(p.varargs for p in node.params)
        m = Method(name, params, ret, i, node, "static" in node.mods, many)
        m.env, m.targs, m.abstract = env, targs, node.body is None
        m.vars = [Var(p.name, q, "param") for p, q in zip(node.params, params)]
        m.accessor, m.lib_root = getattr(node, "accessor", None), False
        if not m.abstract:
            self.todo.append(lambda: self.run_method(m))
        return m

    def families(self, i):
        """Joins each method with those it overrides, and copies default methods into the classes."""

        def match(m, o):
            return (
                len(m.params) == len(o.params)
                and not o.static
                and (m.name == "equals" or all(a.ty == b.ty for a, b in zip(m.params, o.params)))
            )

        above = i.above()
        for m in [m for ms in i.methods.values() for m in ms if not m.static]:
            for o in [o for a in above for o in a.methods.get(m.name, [])]:
                if match(m, o) and "private" not in o.node.mods:
                    m.link(o)
            for q in [q for a in [i, *above] for q in a.lib]:
                for sig, env in self.lib_methods(q, m.name):
                    if sig.abstract and len(sig.params) == len(m.params):
                        for a, b in zip(m.params, sig.params):
                            same(a, make_q(b, env))
                        same(m.ret, make_q(sig.ret, env))
                        m.lib_root = True
        if i.kind == "interface":
            return
        for o in [o for a in above if a.kind == "interface" for ms in a.methods.values() for o in ms if not o.static]:
            own = [m for c in i.chain() for m in c.methods.get(o.name, []) if match(m, o)]
            if own:
                own[0].link(o)
            elif not o.abstract or i.abstract:
                m = self.method(i, o.node, o.env)
                m.copied = True
                m.link(o)
                i.methods.setdefault(o.name, []).append(m)
