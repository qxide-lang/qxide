"""Random Java programs about objects for fuzz.py: constructors, inheritance, the order of initialization, null."""

import random
from dataclasses import dataclass

from fuzz_java import (
    Assign, Binary, Choice, Do, If, Jump, Leave, Let, Lit, Method, Name, Print, State, Unary, at, block, convert, run_all,
)

TRACE = Method("int", "t", [("String", "s"), ("int", "v")], [
    Print(Binary("+", Name("String", "s"), Lit("String", " ")), False), Leave("return", "", Name("int", "v")),
])  # fmt: skip


class Stopped(Exception):
    """An exception of Java that nothing catches."""


# Classes are named by their text in the trees, so that a tree never holds a whole class.


@dataclass
class Slot:
    """A field with its first value, which can be missing."""

    t: str
    name: str
    first: object

    def java(self):
        return [f"{self.t} {self.name}{f' = {self.first.java()}' if self.first else ''};"]


@dataclass
class Block:
    body: list

    def java(self):
        return ["{", *block(self.body), "}"]


@dataclass
class Class:
    name: str
    parent: str
    members: list  # Slot and Block, in their order
    makers: list  # Method, named like the class
    methods: list

    def java(self):
        rows = [f"static class {self.name}{f' extends {self.parent}' if self.parent else ''} {{"]
        return rows + ["    " + line for m in [*self.members, *self.makers, *self.methods] for line in m.java()] + ["}"]


@dataclass
class Get:
    """A field that the class `owner` declares, of the object `of`."""

    t: str
    owner: str
    name: str
    of: object
    here: bool = False  # written without its object
    prec = 16

    def java(self):
        return self.name if self.here else f"{at(self.of, 15)}.{self.name}"

    def place(self, s):
        me = self.of.run(s)
        if me is None:
            raise Stopped
        return me, f"{self.owner}.{self.name}"

    def run(self, s):
        box, key = self.place(s)
        return box[key]


@dataclass
class Send:
    """A call of a method of the object `of`, or of `super` in the class `above`."""

    t: str
    name: str
    of: object
    args: list
    above: str = ""
    prec = 16

    def java(self):
        of = "super." if self.above else "" if isinstance(self.of, Name) and self.of.name == "this" else f"{at(self.of, 15)}."
        return f"{of}{self.name}({', '.join(a.java() for a in self.args)})"

    def run(self, s):
        me = self.of.run(s)
        args = [a.run(s) for a in self.args]
        if me is None:
            raise Stopped
        return s.call(s.find(self.above or me["class"], self.name), args, me)


@dataclass
class New:
    t: str
    args: list
    prec = 16

    def java(self):
        return f"new {self.t}({', '.join(a.java() for a in self.args)})"

    def run(self, s):
        args = [a.run(s) for a in self.args]
        me = {"class": self.t}
        for c in s.chain(self.t):
            for m in c.members:
                if isinstance(m, Slot):
                    me[f"{c.name}.{m.name}"] = 0 if m.t == "int" else None
        s.make(self.t, args, me)
        return me


@dataclass
class Is:
    of: object
    kind: str
    t = "boolean"
    prec = 9

    def java(self):
        return f"{at(self.of, 10)} instanceof {self.kind}"

    def run(self, s):
        me = self.of.run(s)
        return me is not None and self.kind in [c.name for c in s.chain(me["class"])]


@dataclass
class As:
    t: str
    of: object
    prec = 14

    def java(self):
        return f"({self.t}) {at(self.of, 14)}"

    def run(self, s):
        me = self.of.run(s)
        if me is not None and self.t not in [c.name for c in s.chain(me["class"])]:
            raise Stopped
        return me


@dataclass
class Same:
    """`==` and `!=` between objects or null."""

    op: str
    a: object
    b: object  # None for null
    t = "boolean"
    prec = 8

    def java(self):
        return f"{at(self.a, 8)} {self.op} {at(self.b, 9) if self.b else 'null'}"

    def run(self, s):
        a, b = self.a.run(s), self.b.run(s) if self.b else None
        return (a is b) == (self.op == "==")


@dataclass
class Text:
    """An object where Java turns it into text."""

    of: object
    t = "String"

    @property
    def prec(self):
        return self.of.prec

    def java(self):
        return self.of.java()

    def run(self, s):
        me = self.of.run(s)
        return "null" if me is None else s.call(s.find(me["class"], "toString"), [], me)


@dataclass
class First:
    """`super(…)` or `this(…)` at the start of a constructor."""

    word: str
    args: list

    def java(self):
        return [f"{self.word}({', '.join(a.java() for a in self.args)});"]

    def run(self, s):
        raise TypeError("only a constructor can start like this")


class Objects(State):
    def __init__(self, classes):
        super().__init__()
        self.classes = {c.name: c for c in classes}

    def chain(self, name):
        """The class and its parents."""
        while name:
            yield self.classes[name]
            name = self.classes[name].parent

    def find(self, name, method):
        return next(m for c in self.chain(name) for m in c.methods if m.name == method)

    def make(self, name, args, me):
        """Runs the constructor of the class `name` that takes these arguments."""
        c = self.classes[name]
        kinds = ["int" if isinstance(a, int) else "String" for a in args]
        maker = next(m for m in c.makers or [Method("", name, [], [])] if [t for t, _ in m.params] == kinds)
        saved, self.vars = self.vars, {"this": me} | {n: v for (_, n), v in zip(maker.params, args)}
        first = maker.body[0] if maker.body and isinstance(maker.body[0], First) else First("super", [])
        values = [a.run(self) for a in first.args]
        if first.word == "this":
            self.make(name, values, me)
        else:
            if c.parent:
                self.make(c.parent, values, me)
            mine, self.vars = self.vars, {"this": me}
            for m in c.members:
                if isinstance(m, Block):
                    run_all(m.body, self)
                elif m.first:
                    me[f"{name}.{m.name}"] = m.first.run(self)
            self.vars = mine
        run_all(maker.body[1:] if maker.body and maker.body[0] is first else maker.body, self)
        self.vars = saved


@dataclass
class ObjectProgram:
    classes: list
    main: list

    def java(self):
        rows = [line for c in self.classes for line in [*c.java(), ""]]
        rows += [*TRACE.java(), "", *Method("void", "main", [("String[]", "args")], self.main, "public static ").java()]
        return "\n".join(["import java.util.*;", "", "public class Main {", *["    " + r if r else "" for r in rows], "}", ""])

    def output(self):
        """What the program prints, and whether it stops with an exception."""
        s = Objects(self.classes)
        try:
            run_all(self.main, s)
        except Stopped:
            return "".join(s.out), True
        return "".join(s.out), False


class ObjectMaker:
    """Makes one program."""

    def __init__(self, seed):
        self.r = random.Random(seed)
        self.classes, self.vars, self.me, self.level, self.stops = [], [], None, 0, 0.02
        self.uses = 0

    def maybe(self, chance):
        return self.r.random() < chance

    def up(self, name):
        while name:
            c = next(c for c in self.classes if c.name == name)
            yield c
            name = c.parent

    def slots(self, name, kind):
        """The fields of the type `kind` that a `name` has under their own names."""
        seen, out = set(), []
        for c in self.up(name):
            for m in c.members:
                # A field that the class will declare later hides the one above it from the start.
                if c.name != name == self.me and getattr(m, "name", "") in self.planned:
                    continue
                if isinstance(m, Slot) and m.name not in seen:
                    seen.add(m.name)
                    out += [(c.name, m)] if m.t == kind else []
        return out

    def objects(self):
        """Expressions for objects, and how sure it is that they are not null."""
        out = [(Name(t, n), True) for t, n in self.vars if t not in ("int", "String")]
        return out + ([(Name(self.me, "this"), True)] if self.me else [])

    def field(self, kind):
        found = []
        for o, _ in self.objects():
            for owner, m in self.slots(o.t, kind):
                here = o.name == "this" and m.name not in [n for _, n in self.vars] and self.maybe(0.5)
                found.append(Get(kind, owner, m.name, o, here))
        return self.r.choice(found) if found else None

    def number(self, depth):
        names = [Name("int", n) for t, n in self.vars if t == "int"]
        kind = self.r.randrange(9)
        if depth <= 0 or kind == 0:
            return self.r.choice(names) if names and self.maybe(0.7) else Lit("int", self.r.randrange(-9, 10))
        if kind < 3:
            return self.field("int") or self.number(depth - 1)
        if kind < 5:
            return Binary(self.r.choice("+-*"), self.number(depth - 1), self.number(depth - 1))
        if kind == 5:
            self.uses += 1
            return trace(f"t{self.uses}", self.number(depth - 1))
        if kind == 6 and self.level > 0:
            return self.send("int", depth) or self.number(depth - 1)
        if kind == 7:
            return Choice("int", self.truth(depth - 1), self.number(depth - 1), self.number(depth - 1))
        ref = self.reference()
        if ref and self.slots(ref.t, "int"):
            owner, m = self.r.choice(self.slots(ref.t, "int"))
            value = Get("int", owner, m.name, ref)
            return value if self.maybe(self.stops) else Choice("int", Same("!=", ref, None), value, Lit("int", -1))
        return self.number(depth - 1)

    def reference(self):
        """A field that holds an object or null."""
        found = [f for c in self.classes for f in [self.field(c.name)] if f]
        return self.r.choice(found) if found else None

    def send(self, t, depth):
        """A call of a method that gives a `t`, of a level below the method around it."""
        found = [(o, m) for o, _ in self.objects() for m in {m.name: m for c in self.up(o.t) for m in c.methods}.values()
                 if m.t == t and m.name != "toString" and int(m.name[1:]) < self.level]  # fmt: skip
        if not found:
            return None
        o, m = self.r.choice(found)
        return Send(t, m.name, o, [self.value(p, depth - 1) for p, _ in m.params])

    def truth(self, depth):
        kind, objects = self.r.randrange(5), self.objects()
        ref = self.reference()
        if kind == 0 and ref:
            return Same(self.r.choice(["==", "!="]), ref, None)
        if kind == 1 and objects:
            o = self.r.choice(objects)[0]
            below = [c.name for c in self.classes if o.t in [x.name for x in self.up(c.name)]]
            return Is(o, self.r.choice(below))
        if kind == 2 and ref:
            other = [o for o, _ in objects if o.t == ref.t]
            if other:
                return Same("==", ref, self.r.choice(other))
        if kind == 3:
            return Unary("boolean", "!", self.truth(depth - 1)) if depth > 0 else self.truth(0)
        return Binary(self.r.choice(["<", ">=", "=="]), self.number(depth - 1), self.number(depth - 1))

    def words(self, depth):
        names = [Name("String", n) for t, n in self.vars if t == "String"]
        kind = self.r.randrange(6)
        if depth > 0 and kind < 2:
            return Binary("+", self.words(depth - 1), self.r.choice([self.words, self.number])(depth - 1))
        if depth > 0 and kind == 2:
            return self.field("String") or self.words(depth - 1)
        if depth > 0 and kind == 3 and self.level > 0:
            return self.send("String", depth) or self.words(depth - 1)
        return self.r.choice(names) if names and self.maybe(0.6) else Lit("String", self.r.choice(["", "k", "zed", "-"]))

    def value(self, t, depth):
        return self.number(depth) if t == "int" else self.words(depth) if t == "String" else self.object(t, depth)

    def object(self, t, depth):
        """An object of the class `t` or one below it."""
        kinds = [c for c in self.classes if t in [x.name for x in self.up(c.name)] and c.name in self.ready]
        same = [o for o, _ in self.objects() if t in [x.name for x in self.up(o.t)]]
        if same and (not kinds or self.maybe(0.4)):
            return self.r.choice(same)
        if not kinds:
            return None
        c = self.r.choice(kinds)
        maker = self.r.choice(c.makers) if c.makers else Method("", c.name, [], [])
        return New(c.name, [self.value(p, depth - 1) for p, _ in maker.params])

    def statement(self, depth):
        kind = self.r.randrange(8)
        if kind < 3:
            t = self.r.choice(["int", "int", "String", *[c.name for c in self.classes]])
            x = self.field(t)
            v = x and self.value(t, 2)
            if v:
                return [Do(Assign(x, self.r.choice(["", "", "+"]) if t in ("int", "String") else "", v))]
        if kind == 3 and depth > 0:
            return [If(self.truth(1), self.body(depth - 1, 2), self.body(depth - 1, self.r.randint(0, 1)))]
        if kind == 4:
            e = self.send(self.r.choice(["int", "String"]), 1)
            if e:
                return [Do(e)]
        if kind == 5 and self.level > 9:
            o = self.r.choice(self.objects())[0] if self.objects() else None
            if o:
                return [Print(Binary("+", Lit("String", "obj "), Text(o)))]
        return [Print(self.words(2) if self.maybe(0.5) else self.number(2), self.maybe(0.7))]

    def body(self, depth, n):
        return [s for _ in range(n) for s in self.statement(depth)]

    def klass(self, k):
        r, name = self.r, "ABCD"[k]
        parent = r.choice([*[c.name for c in self.classes], ""]) if k else ""
        c = Class(name, parent, [], [], [])
        self.classes.append(c)
        self.me, self.level = name, 3
        self.planned = dict.fromkeys("x" if self.maybe(0.15) else f"{name.lower()}{i}" for i in range(r.randint(0, 3)))
        for field in self.planned:
            t = r.choice(["int", "int", "String", "ABCD"[r.randrange(self.count)]])
            first = None
            if self.maybe(0.6) and (t in ("int", "String") or t in self.ready):
                first = self.value(t, 2) if t != "int" or self.maybe(0.5) else trace(f"{name}.{field}", self.number(1))
            c.members.append(Slot(t, field, first))
            if self.maybe(0.2):
                c.members.append(Block(self.body(0, 1)))
        c.methods = self.methods(c)
        for params in r.sample([[], ["int"], ["int", "String"]], r.randint(0, 2)):
            self.maker(c, [(t, f"p{i}") for i, t in enumerate(params)])
        self.me = None
        self.ready.append(name)

    def methods(self, c):
        """Methods that call only those of a lower number, so that no call goes on forever."""
        out, had = [], {m.name: m for x in list(self.up(c.name))[1:] for m in x.methods}
        for k, (t, params) in enumerate([("int", ["int"]), ("int", []), ("String", ["String"])]):
            if self.maybe(0.4 if f"m{k}" in had else 0.7):
                self.level, self.vars = k, [(p, f"p{i}") for i, p in enumerate(params)]
                body = [Print(Lit("String", f"{c.name}.m{k} "), False), *self.body(1, self.r.randint(0, 2))]
                value = self.value(t, 2)
                if f"m{k}" in had and self.maybe(0.6):
                    args = [Name(p, n) for p, n in self.vars]
                    value = Binary("+", Send(t, f"m{k}", Name(c.name, "this"), args, c.parent), value)
                out.append(Method(t, f"m{k}", self.vars, [*body, Leave("return", "", value)], ""))
        self.level, self.vars = 0, []
        if "toString" not in had or self.maybe(0.3):
            value = Binary("+", Lit("String", c.name), self.words(2))
            if "toString" in had:
                value = Binary("+", value, Send("String", "toString", Name(c.name, "this"), [], c.parent))
            out.append(Method("String", "toString", [], [Leave("return", "", value)], "public "))
        return out

    def maker(self, c, params):
        self.vars, me, self.me, first = params, self.me, None, []
        others = [m for m in c.makers if not (m.body and isinstance(m.body[0], First) and m.body[0].word == "this")]
        above = next((x.makers for x in self.classes if x.name == c.parent), [])
        if others and self.maybe(0.4):
            first = [First("this", [self.value(t, 1) for t, _ in self.r.choice(others).params])]
        elif above:
            first = [First("super", [self.value(t, 1) for t, _ in self.r.choice(above).params])]
        self.me, self.level = me, 3
        body = self.body(1, self.r.randint(0, 3))
        self.level, self.vars = 0, []
        c.makers.append(Method("", c.name, params, [*first, *body], ""))

    def program(self):
        self.count, self.ready = self.r.randint(2, 4), []
        for k in range(self.count):
            self.klass(k)
        # A class without constructors needs a parent that can be made without arguments.
        for c in self.classes:
            above = next((x.makers for x in self.classes if x.name == c.parent), [])
            if not c.makers and above and all(m.params for m in above):
                c.makers.append(Method("", c.name, [], [First("super", [Lit(t, 3 if t == "int" else "q") for t, _ in above[0].params])], ""))
        main = []
        for k in range(self.r.randint(2, 4)):
            t = self.r.choice(self.classes).name
            v = self.object(t, 2)
            main.append(Let(t, f"o{k}", v))
            self.vars.append((t, f"o{k}"))
            self.level = 10
            main += [Print(Lit("String", "")), *self.body(1, self.r.randint(1, 3))]
        for t, n in self.vars:
            main.append(Print(Binary("+", Lit("String", f"{n} "), Text(Name(t, n)))))
            for kind in ("int", "String"):
                for owner, m in self.slots(t, kind):
                    main.append(Print(Binary("+", Lit("String", f"{n}.{m.name}="), Get(kind, owner, m.name, Name(t, n)))))
        return ObjectProgram(self.classes, main)


def trace(text, e):
    from fuzz_java import Call

    return Call(TRACE, [Lit("String", text), e])
