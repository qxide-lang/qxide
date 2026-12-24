"""What Java does without saying it: the steps of a constructor, and the start of static fields.

Qxide makes an object with all its fields at once. So the porter needs to know which fields can
still be null when a constructor ends or lets go of `this`, and which functions use static fields.
This runs on the tree that java_typer.py has annotated.
"""

from collections import namedtuple

from java_front import walk
from java_types import Field, Unported, prim

# `kind` is "args" (binds the parameters of the constructor `method`; `node` is the call, or None),
# "init" (the initializer of the field `node`) or "stmt" (the statement `node` of `method`).
Step = namedtuple("Step", "kind owner method node")


def ctor_call(m):
    """The `this(...)` or `super(...)` a constructor starts with."""
    first = m.body.stmts[0] if m.body.stmts else None
    return first.expr if first is not None and first.k == "expr" and first.expr.k == "ctor_call" else None


def steps(i, m):
    """Everything `new` runs for the constructor `m` of the class `i`, in Java's order."""
    call, stmts, out = ctor_call(m), m.body.stmts, []
    if call is not None and hasattr(stmts[0], "unported"):
        d = stmts[0].unported
        raise Unported(d.code, d.detail, d.line)
    if call is not None and call.which == "this":
        out = [Step("args", i, call.method, call), *steps(i, call.method)]
    else:
        if i.parent:
            up = call.method if call is not None else next((c for c in i.parent.ctors if not c.params), None)
            if up is None:
                raise Unported("J0202", f"super() of {i.ty}", m.node.line)
            out = [Step("args", i.parent, up, call), *steps(i.parent, up)]
        out += [step(i, x) for x in i.inits if not x.static]
    return out + [Step("stmt", i, m, s) for s in stmts[call is not None :]]


def step(i, x):
    """The step of a field or of an initializer block."""
    return Step("init", i, None, x) if isinstance(x, Field) else Step("stmt", i, None, x.body)


def nodes(s):
    """The tree nodes of a step."""
    if s.kind == "init":
        return list(walk(s.node.init)) if s.node.init is not None else []
    return list(walk(s.node)) if s.node is not None else []


def own_field(n):
    """The field of `this` that a node names."""
    f = getattr(n, "field", None)
    return f if f and not f.static and (n.k == "name" or n.expr.k in ("this", "super")) else None


def lets_go(s):
    """Whether a step uses `this` for more than its fields, so that the object must exist."""
    for n in nodes(s):
        for c in n.nodes():
            if c.k == "this" and not (n.k == "select" and getattr(n, "field", None)):
                return True
        if n.k == "return":
            return True
        m = getattr(n, "method", None)
        if n.k == "call" and m and not m.static and (n.recv is None or n.recv.k == "super"):
            return True
        if n.k == "lambda" and any(own_field(x) for x in walk(n.body)):
            return True
    return False


def assigned(s):
    """The fields that are certainly set after the statement `s`."""
    if s is None or hasattr(s, "unported"):
        return set()
    if s.k == "block":
        return set().union(*map(assigned, s.stmts))
    if s.k == "if":
        a, b = assigned(s.then), assigned(s.els)
        if not getattr(s.then, "completes", True):
            return b
        return a if s.els is not None and not getattr(s.els, "completes", True) else a & b
    return {e.target.field for e in chain(s) if e.k == "assign" and getattr(e.target, "field", None)}


def chain(s):
    """The assignments of a statement `a = b = c;`, from the left."""
    out, e = [], s.expr if s.k == "expr" else None
    while e is not None and e.k in ("assign", "incdec"):
        out.append(e)
        e = e.value if e.k == "assign" else None
    return out


def nested(all_steps):
    """The fields that are assigned inside other statements or expressions, for example in an `if`."""
    out = set()
    for s in [s for s in all_steps if s.kind == "stmt"]:
        top = {id(e) for e in chain(s.node)}
        for n in nodes(s):
            if n.k in ("assign", "incdec") and id(n) not in top and getattr(n.target, "field", None):
                out.add(n.target.field)
    return out


def reference(f):
    return not prim(f.q.ty)


def all_fields(i):
    """The fields of an object, in the order Qxide's `new` takes them."""
    out = []
    for c in reversed(list(i.chain())):
        out += [f for f in c.fields.values() if not f.static]
    return out


def mark_nulls(all_steps, fields, escapes):
    """Marks the fields that something can see before they are set."""
    known, made = set(), False
    for s in all_steps:
        if not made and escapes(s):
            made = True
            for f in fields:
                if f not in known and reference(f):
                    f.q.n.set()
        targets = {id(n.target) for n in nodes(s) if n.k == "assign" and not n.op}
        for n in nodes(s):
            f = getattr(n, "field", None)
            if f in fields and f not in known and reference(f) and id(n) not in targets:
                f.q.n.set()
        if s.kind == "init":
            if s.node.init is not None:
                known.add(s.node)
        elif s.kind == "stmt":
            known |= assigned(s.node)
    for f in fields:
        if f not in known and reference(f):
            f.q.n.set()


class Statics:
    """The static fields that are not constants: who uses them, and how they start."""

    def __init__(self, typer, main):
        self.typer, self.main = typer, main
        insts = list(typer.insts.values())
        self.fields = [f for i in insts for f in i.fields.values() if f.static and not f.constant]
        self.methods = [m for i in insts for ms in i.methods.values() for m in ms]
        self.ctors = [m for i in insts for m in i.ctors]
        self.users = self.find_users()
        self.steps = self.find_steps(insts)

    def parts(self, m):
        """The nodes a method or constructor runs itself."""
        if m.ret is not None or m.name != "new":
            return list(walk(m.body)) if m.body else []
        try:
            return [n for s in steps(m.owner, m) for n in nodes(s)]
        except Unported:
            return []

    def find_users(self):
        """The families of methods that need the static fields, themselves or for a call."""
        direct, calls = set(), {}
        for m in self.methods + self.ctors:
            here = self.parts(m)
            if any(self.is_static(n) for n in here):
                direct.add(m.root())
            calls.setdefault(m.root(), set()).update(n.method.root() for n in here if getattr(n, "method", None))
        out, more = direct, True
        while more:
            more = {m for m, to in calls.items() if m not in out and to & out}
            out = out | more
        return out

    def is_static(self, n):
        f = getattr(n, "field", None)
        return bool(f and f.static and not f.constant)

    def uses(self, m):
        return m.root() in self.users

    def escapes(self, s):
        """Whether a step of the start needs the finished object."""
        for n in nodes(s):
            if getattr(n, "method", None) and self.uses(n.method):
                return True
            if n.k == "lambda" and any(self.is_static(x) for x in walk(n.body)):
                return True
        return False

    def find_steps(self, insts):
        """The static initializers in the order Java runs them when `main` starts."""
        out, seen = [], set()

        def reach(i, s, done):
            """The classes that a step uses, also through the methods it calls."""
            for n in nodes(s) if isinstance(s, Step) else self.parts(s):
                f, m = getattr(n, "field", None), getattr(n, "method", None)
                if f and f.static and not f.constant:
                    yield f.owner
                if m and m not in done:
                    done.add(m)
                    yield m.owner
                    yield from reach(i, m, done)

        def start(i):
            if i in seen:
                return
            seen.add(i)
            if i.parent:
                start(i.parent)
            for x in [x for x in i.inits if x.static and not (isinstance(x, Field) and x.constant)]:
                s = step(i, x)
                for other in list(reach(i, s, set())):
                    start(other)
                out.append(s)

        for i in sorted(insts, key=lambda i: i is not self.main):
            start(i)
        return out


def mark_all(typer, main):
    """Marks what can be null because of the order in which objects and statics are made."""
    for i in list(typer.insts.values()):
        for m in [] if i.abstract or i.kind == "interface" else i.ctors:
            try:
                mark_nulls(steps(i, m), all_fields(i), lets_go)
            except Unported as e:
                m.node.unported = e.diag
    statics = Statics(typer, main)
    mark_nulls(statics.steps, statics.fields, statics.escapes)
    return statics
