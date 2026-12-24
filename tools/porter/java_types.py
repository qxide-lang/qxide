"""Gives every expression of a Java program its type, and finds where a null can go.

The tree of java_front.py is annotated in place: `q` is the type of an expression, `to` the type
its place needs, and names, calls and jumps get what they refer to. Generic classes and methods
are copied for each set of type arguments the program uses, so all types are concrete.

`Q` is a type with a mark on each reference inside it: whether a null can flow there. The marks
spread along assignments, arguments and returns, through the whole program.
"""

import copy
import re
from collections import namedtuple
from pathlib import Path

LEVELS = {
    "J0101": ("error", "Java syntax: {}"),
    "J0201": ("error", "not ported: {}"),
    "J0202": ("error", "no type found for `{}`"),
    "J0301": ("error", "no rule for the library call `{}`"),
    "J0401": ("warning", "Java compares the objects here, Qxide the values: `{}`"),
    "J0402": ("warning", "the last digit of `{}` can differ from Java's"),
    "J0403": ("warning", "the order here is not fixed in Java: {}"),
    "J0404": ("warning", "a copy here, a live view in Java: `{}`"),
    "J0405": ("warning", "`{}` calls itself; Qxide stops at a depth of 200 calls"),
    "J0406": ("warning", "text with characters outside the first 65536: Java counts each as two"),
    "J0407": ("warning", "`{}` changes while a loop goes through it: Java throws, Qxide goes on"),
    "J0408": ("warning", "static fields start before `main`, not at the first use: {}"),
    "J0409": ("warning", "Java shows an address for `{}`, which has no `toString`"),
    "J0410": ("warning", "`{}` is generic and never used, so it is not in the output"),
}


class Diag(namedtuple("Diag", "code line detail")):
    @property
    def level(self):
        return LEVELS[self.code][0]

    def __str__(self):
        return f"{self.line}: {self.level} {self.code}: {LEVELS[self.code][1].format(self.detail)}"


class Unported(Exception):
    def __init__(self, code, detail, line):
        super().__init__(f"{code} {detail} ({line})")
        self.diag = Diag(code, line, detail)


class Ty(namedtuple("Ty", "name args")):
    __slots__ = ()

    def __new__(cls, name, args=()):
        return super().__new__(cls, name, tuple(args))

    def __str__(self):
        if self.name == "[]":
            return f"{self.args[0]}[]"
        return self.name + (f"<{', '.join(map(str, self.args))}>" if self.args else "")


NUMBERS = ["byte", "short", "char", "int", "long", "float", "double"]
PRIM = {*NUMBERS, "boolean"}
BOX = dict(byte="Byte", short="Short", char="Character", int="Integer", long="Long")
BOX.update(float="Float", double="Double", boolean="Boolean")
UNBOX = {v: k for k, v in BOX.items()}
INT, BOOL, STR, VOID, NULL = Ty("int"), Ty("boolean"), Ty("String"), Ty("void"), Ty("null")
# Java names for one Qxide type.
SAME = {"StringBuffer": "StringBuilder", "Stack": "Deque", "Vector": "ArrayList", "LinkedList": "Deque"}


def prim(t):
    return t.name in PRIM


def array(t):
    return Ty("[]", [t])


def widens(a, b):
    if a == b:
        return True
    if a.name not in NUMBERS or b.name not in NUMBERS or b.name == "char":
        return False
    if a.name == "char":
        return NUMBERS.index(b.name) >= 3
    return NUMBERS.index(a.name) < NUMBERS.index(b.name)


class Mark:
    """Whether a null can be here; `out` are the places it goes on to. Java throws for a null in a `firm` place."""

    def __init__(self, firm=False):
        self.null, self.out, self.firm = False, [], firm

    def set(self):
        todo = [self]
        while todo:
            m = todo.pop()
            if not m.null and not m.firm:
                m.null = True
                todo += m.out

    def to(self, other):
        self.out.append(other)
        if self.null:
            other.set()


class Kind:
    """Facts that every place a value goes through shares, such as `code` for a character."""

    def __init__(self):
        self.flags, self.near = set(), []

    def add(self, flag):
        todo = [self]
        while todo:
            k = todo.pop()
            if flag not in k.flags:
                k.flags.add(flag)
                todo += k.near

    def join(self, other):
        if self is not other:
            self.near.append(other)
            other.near.append(self)
            for f in list(self.flags | other.flags):
                self.add(f)
                other.add(f)


class Q:
    def __init__(self, ty, args=None):
        self.ty, self.n, self.k = ty, None if prim(ty) or ty == VOID else Mark(), Kind()
        self.args = [Q(a) for a in ty.args] if args is None else args

    @property
    def null(self):
        return bool(self.n and self.n.null)

    def sure(self):
        """The same type where the program has checked that the value is not null."""
        out = Q(self.ty, self.args)
        out.k = self.k
        return out

    def parts(self):
        """This type and those inside it."""
        return [self, *(p for a in self.args for p in a.parts())]


def flow(a, b):
    if a is not b:
        if a.n and b.n:
            a.n.to(b.n)
        a.k.join(b.k)
        for x, y in zip(a.args, b.args):
            same(x, y)


def same(a, b):
    if a is not b:
        flow(a, b)
        if a.n and b.n:
            b.n.to(a.n)


class Var:
    def __init__(self, name, q, kind, depth=0):
        self.name, self.q, self.kind, self.depth = name, q, kind, depth
        self.writes, self.captured, self.reads = 0, False, 0
        # Whether only an `instanceof` told that it is not null, which Qxide does not see.
        self.tested = False
        # The constant it is (java_const.py), or None.
        self.value = None


class Field:
    def __init__(self, name, q, static, node, owner, final=False):
        self.name, self.q, self.static, self.node, self.owner, self.final = name, q, static, node, owner, final
        self.init = copy.deepcopy(getattr(node, "init", None))
        self.writes = 0
        # The constant it is, or None. Decls.value finds it when it is first needed.
        self.value, self.valued = None, False
        # Whether an object shows itself before Java sets this constant field of it.
        self.early = False

    @property
    def constant(self):
        """Whether it becomes a constant of the output, and not a part of `Statics`."""
        return self.static and self.value is not None


class Method:
    """A method, or a constructor when `ret` is None. For the library, `text` is its Qxide."""

    def __init__(self, name, params, ret, owner, node=None, static=False, varargs=False):
        self.name, self.params, self.ret, self.owner, self.node = name, params, ret, owner, node
        self.static, self.varargs, self.vars = static, varargs, []
        self.body = copy.deepcopy(node.body) if node is not None and node.body else None
        self.calls, self.uses_statics, self.targs, self.family = set(), False, (), None
        self.text, self.nulls, self.flags, self.tparams, self.copied = None, "", (), (), False

    def root(self):
        m = self
        while m.family:
            m = m.family
        return m

    def link(self, other):
        a, b = self.root(), other.root()
        if a is not b:
            a.family = b
        for x, y in zip(self.params, other.params):
            same(x, y)
        if self.ret and other.ret and self.ret.ty != VOID:
            same(self.ret, other.ret)


class Cls:
    """A class as it is written, or a class of the library."""

    def __init__(self, name, tparams, node=None, outer=None, kind="class"):
        self.name, self.tparams, self.node, self.outer, self.kind = name, tparams, node, outer, kind
        self.supers, self.methods, self.inner, self.consts = [], {}, {}, {}


class Inst:
    """A class of the program with concrete type arguments.

    The static members of a generic class are the same for all of these. They have an `Inst` of
    their own, without arguments: the `home` of the others.
    """

    def __init__(self, cls, ty):
        self.cls, self.ty, self.kind, self.home = cls, ty, cls.kind, self
        self.shared = bool(cls.tparams) and not ty.args
        self.env = dict(zip(cls.tparams, ty.args))
        self.fields, self.methods, self.ctors, self.inits = {}, {}, [], []
        self.parent, self.ifaces, self.lib, self.generic = None, [], [], {}
        self.abstract = "abstract" in cls.node.mods or cls.kind == "interface"
        self.subs, self.init_calls = [], set()

    def chain(self):
        i = self
        while i:
            yield i
            i = i.parent

    def above(self):
        """The superclasses and all the interfaces, without the class itself."""
        out = []
        for i in self.chain():
            for x in ([] if i is self else [i]) + i.ifaces:
                for y in [x] + (x.above() if x.kind == "interface" else []):
                    if y not in out:
                        out.append(y)
        return out

    def scope(self):
        """The classes whose members a name in this class can mean."""
        return [x for c in [self, *self.above()] for x in dict.fromkeys((c, c.home))]


def read_library(path=Path(__file__).with_name("java_lib.txt")):
    classes, now = {}, None
    ty = r"[\w.]+\??(?:<[^()]*?>)?(?:\[\])*"

    def types(text, tvars):
        out, depth, part = [], 0, ""
        for c in text + ",":
            depth += (c == "<") - (c == ">")
            if c == "," and not depth:
                if part.strip():
                    out.append(one(part.strip(), tvars))
                part = ""
            else:
                part += c
        return out

    def one(text, tvars):
        if text.endswith("[]"):
            return array(one(text[:-2], tvars))
        name, _, args = text.partition("<")
        return Ty("'" + name if name.rstrip("?") in tvars else name, types(args[:-1], tvars) if args else ())

    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        m = re.match(r"(class|interface) ([\w.]+)(?:<([\w, ]+)>)?(?: : (.*))?$", line)
        if m:
            now = Cls(m[2], re.findall(r"\w+", m[3] or ""), kind=m[1])
            now.supers = types(re.sub(r" (?![^<]*>)", ",", m[4] or ""), now.tparams)
            classes[m[2]] = now
            continue
        m = re.match(rf"const ({ty}) (\w+) = (.*)$", line)
        if m:
            now.consts[m[2]] = (one(m[1], ()), m[3])
            continue
        m = re.match(
            rf"(static |abstract )?(?:({ty}) )?(\w+)\((.*?)\)(?: <([\w, ]+)>)?(?: \[([\w ]+)\])?(?: =\s?(.*))?$", line
        )
        assert m, line
        own = re.findall(r"\w+", m[5] or "")
        tvars = own if m[1] == "static " else [*now.tparams, *own]
        varargs = m[4].endswith("...")
        params = types(m[4].replace("...", "[]"), tvars)
        out = Method(m[3], params, one(m[2], tvars) if m[2] else None, now, static=m[1] == "static ", varargs=varargs)
        out.text, _, out.nulls = m[7].partition(" | ") if m[7] else (m[7], "", "")
        out.flags, out.tparams = (m[6] or "").split(), own
        out.abstract = m[1] == "abstract "
        now.methods.setdefault(m[3], []).append(out)
    return classes


def tvar(ty):
    """The type variable that a type is, without the `?` of a variable that can be null, or None."""
    return ty.name[1:].rstrip("?") if ty.name[0] == "'" else None


def subst(ty, env):
    if ty.name[0] == "'":
        return env.get(tvar(ty), ty)
    return Ty(ty.name, [subst(a, env) for a in ty.args]) if ty.args else ty


def open_vars(ty):
    return ty.name[0] == "'" or any(open_vars(a) for a in ty.args)


def make_q(ty, env):
    """The marks of a library type, sharing those of the type arguments in `env`."""
    if ty.name[0] == "'":
        q = env[tvar(ty)]
        if ty.name[-1] != "?":
            return q
        if q.ty.name not in UNBOX:
            q.n.set()
            return q
        # A number that can be missing here does not make those in the map an `Option`.
        out = Q(q.ty, q.args)
        out.k = q.k
        out.n.set()
        return out
    args = [make_q(a, env) for a in ty.args]
    return Q(Ty(ty.name, [a.ty for a in args]), args)


def true_const(e):
    while e is not None and e.k == "paren":
        e = e.expr
    return e is None or (e.k == "lit" and e.value is True)


def given(node):
    """The values that the `switch` expression around `node` gets from it."""
    for n in node.nodes():
        if n.k == "yield":
            yield n.expr
        elif n.k != "switch_expr":
            yield from given(n)


def poly(e):
    """Whether the type of an expression depends on the place it is in."""
    if e.k == "paren":
        return poly(e.expr)
    if e.k == "switch_expr":
        return any(poly(x) for c in e.cases for x in given(c))
    if e.k == "ternary":
        return poly(e.a) or poly(e.b)
    if e.k == "call":
        # `comparingInt(x -> x.id)` or `List.of()`, which the checker could not type without its place.
        return hasattr(e, "waits")
    return e.k in ("lambda", "method_ref") or (
        e.k == "new" and any(a.name == "diamond" for a in e.type.args)
    )
