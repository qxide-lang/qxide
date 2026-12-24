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
    fields = {id(c) for n in nodes(s) if n.k == "select" and getattr(n, "field", None) for c in n.nodes()}
    for n in nodes(s):
        if n.k == "this" and id(n) not in fields:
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


def ready(f):
    """Whether an object can start with this constant field: nothing sees that Java sets it later."""
    return not f.static and f.value is not None and not f.early


def mark_early(all_steps):
    """Marks the constant fields that Java sets when something can already see the object."""
    made = False
    for s in all_steps:
        if s.kind == "init" and s.node.value is not None and made:
            s.node.early = True
        made = made or lets_go(s)


def mark_nulls(all_steps, fields, escapes):
    """Marks the fields that something can see before they are set."""
    known, made = {f for f in fields if ready(f)}, False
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
            for other in [x for x in (i.parent, i.home) if x]:
                start(other)
            for x in [x for x in i.inits if x.static and not (isinstance(x, Field) and x.constant)]:
                s = step(i, x)
                for other in list(reach(i, s, set())):
                    start(other)
                out.append(s)

        for i in sorted(insts, key=lambda i: i is not self.main):
            start(i)
        return out


    def early(self):
        """The first step of each class that can notice that it runs before `main` and not later."""
        out = {}
        for s in self.steps:
            if s.owner is not self.main and s.owner not in out and any(self.notices(s, s.owner, set())):
                out[s.owner] = s
        return out.values()

    def notices(self, s, owner, done):
        """Whether a step prints or uses the static fields of another class, also through calls."""
        for n in nodes(s) if isinstance(s, Step) else self.parts(s):
            m = getattr(n, "method", None)
            yield getattr(n, "special", "").startswith("print") or self.is_static(n) and n.field.owner is not owner
            if m and m not in done:
                done.add(m)
                yield from self.notices(m, owner, done)


def recursive(methods):
    """The methods that can call themselves, directly or through others."""
    members, calls = {}, {}
    for m in methods:
        members.setdefault(m.root(), []).append(m)
        inits = m.owner.init_calls if m.ret is None else ()
        calls.setdefault(m.root(), set()).update(c.root() for c in {*m.calls, *inits})
    for root in calls:
        seen, todo = set(), list(calls[root])
        while todo:
            c = todo.pop()
            if c not in seen:
                seen.add(c)
                todo += calls.get(c, ())
        if root in seen:
            yield from [m for m in members[root] if any(c.root() in seen for c in m.calls)]


def warn(typer, statics):
    """Reports what the whole program shows and no single statement does."""
    for m in recursive(statics.methods + statics.ctors):
        typer.report("J0405", f"{m.owner.ty}.{m.name}", m.node.line)
    for s in statics.early():
        typer.report("J0408", s.owner.ty, s.node.node.line if s.kind == "init" else s.node.line)
    used = {ty.name for ty, i in typer.insts.items() if not i.shared}
    for c in typer.classes.values():
        if c.tparams and c.name not in used:
            typer.report("J0410", c.name, c.node.line)
    done = {key[0] for key in typer.minsts}
    for i in typer.insts.values():
        for n in [n for ns in i.generic.values() for n in ns if id(n) not in done]:
            typer.report("J0410", f"{i.ty}.{n.name}", n.line)


def mark_all(typer, main):
    """Marks what can be null because of the order in which objects and statics are made."""
    whole = []
    for i in list(typer.insts.values()):
        for m in [] if i.abstract or i.kind == "interface" else i.ctors:
            try:
                whole.append((steps(i, m), all_fields(i)))
            except Unported as e:
                m.node.unported = e.diag
    for all_steps, _ in whole:
        mark_early(all_steps)
    for all_steps, fields in whole:
        mark_nulls(all_steps, fields, lets_go)
    statics = Statics(typer, main)
    mark_nulls(statics.steps, statics.fields, statics.escapes)
    warn(typer, statics)
    return statics
