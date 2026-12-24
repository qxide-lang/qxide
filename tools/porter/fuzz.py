"""Makes random Java programs, ports them, and compares what they print with the model in fuzz_java.py.

    python tools/porter/fuzz.py --qxide EXE [--seeds 0:200] [--engine ast]
    python tools/porter/fuzz.py --java JAVA [--seeds 0:50]

The first form checks the porter, the second one the model. A program that fails is made as small
as possible before it is shown.
"""

import argparse
import random
import sys
import time
import traceback
from dataclasses import fields, is_dataclass

import fuzz_java as j
import jdk_check
import porter
import test_porter
from fuzz_java import (
    Arm, Assign, Binary, Bump, Call, Cast, Choice, Do, Each, Field, If, Index, Jump, Leave, Let, Lib, Lit, Loop, Method, Name,
    Pick, Print, Program, Switch, TooLong, Unary, convert, promote, show, widens,
)
from fuzz_lists import ListMaker, Op
from fuzz_objects import Block, Class, ObjectMaker, Send, Slot

WHOLE = ["byte", "short", "char", "int", "long"]
SAMPLES = {
    "int": [0, 1, 2, 3, 5, 7, 10, 31, 33, 100, 255, 65535, -1, -2, -7, -128, 2**31 - 1, -(2**31)],
    "long": [0, 1, 3, 9, 63, 65, -1, -5, 2**31, 2**32 + 7, 2**63 - 1, -(2**63), 1234567890123],
    "float": [0.0, 1.0, 0.5, -2.5, 3.25, 100.0, 16777216.0, 0.0009765625],
    "double": [0.0, 1.0, 0.1, -0.5, 2.5, 1e10, 1e-5, 123456.789, -7.75, 3e300],
    "String": ["", "a", "xy", "7", "Q z", 'say "hi"', "{x}", "back\\slash"],
    "char": [ord(c) for c in "abcz09 Q{'\\\""],
    "boolean": [True, False],
}


def constant(e):
    """Whether `e` is a constant expression in Java."""
    if isinstance(e, (Binary, Choice, Unary, Cast)):
        return all(constant(v) for v in vars(e).values() if is_dataclass(v))
    return isinstance(e, Lit)


def choice_type(a, b):
    """The type of `c ? a : b`."""
    for x, y in ((a, b), (b, a)):
        if x.t in ("byte", "short", "char") and y.t == "int" and constant(y) and y.run(None) == convert(y.run(None), x.t):
            return x.t
    return a.t if a.t == b.t else "short" if {a.t, b.t} == {"byte", "short"} else promote(a.t, b.t)


THIS = Name("Cell", "this")
CELL = [
    Method("int", "bump", [("int", "d")], [Do(Assign(Field("int", THIS, "v"), "+", Name("int", "d"))), Leave("return", "", Field("int", THIS, "v"))], ""),
    Method("Cell", "same", [], [Print(Lit("String", "same "), False), Leave("return", "", THIS)], ""),
]
CELL_TEXT = [
    "static class Cell {", "    int v;", "    long w;", "", "    Cell(int v) {", "        this.v = v;", "    }",
    *[line for m in CELL for line in ["", *["    " + x for x in m.java()]]], "}", "",
]


class Maker:
    """Makes one program."""

    def __init__(self, seed):
        self.r = random.Random(seed)
        self.vars, self.statics, self.methods, self.loops = [], [], [], []  # variables: (type, name, kind)
        self.names, self.flat, self.returns = 0, False, None

    def maybe(self, chance):
        return self.r.random() < chance

    # Expressions

    def literal(self, t):
        if t in ("byte", "short"):
            return Cast(t, Lit("int", self.r.choice([0, 1, 5, 100, 127, -128, 200, 40000])))
        v = self.r.choice(SAMPLES[t])
        return Lit(t, self.r.randrange(-1000, 1000) if t == "int" and self.maybe(0.3) else v)

    def names_of(self, t, *kinds):
        return [Name(t, n) for vt, n, kind in self.vars + self.statics if vt == t and (not kinds or kind in kinds)]

    def leaf(self, t):
        names = self.names_of(t)
        return self.r.choice(names) if names and self.maybe(0.8) else self.literal(t)

    def index(self, depth):
        return Binary("&", self.value(self.r.choice(["int", "int", "short", "char"]), depth), Lit("int", 3))

    def target(self, t, depth):
        """A place of the type `t` that can change, or None."""
        out = self.names_of(t, "free")
        out += [Index(t, a, self.index(depth)) for a in self.names_of(t + "[]")]
        for c in self.names_of("Cell"):
            c = Call(CELL[1], [], c) if self.maybe(0.3) else c
            out += [Field(t, c, {"int": "v", "long": "w"}[t])] if t in ("int", "long") else []
        return self.r.choice(out) if out else None

    def change(self, t, depth):
        """An assignment to something of the type `t`, or None."""
        x = self.target(t, max(0, depth - 1))
        if x is None:
            return None
        if t in j.NUMBERS and self.maybe(0.35):
            return Bump(x, self.r.choice(["++", "--"]), self.maybe(0.5))
        if t == "boolean":
            return Assign(x, self.r.choice(["", "&", "|", "^"]), self.value(t, depth - 1))
        if t == "String":
            return Assign(x, *(("+", self.piece(depth - 1)) if self.maybe(0.6) else ("", self.value(t, depth - 1))))
        if self.maybe(0.4):
            return Assign(x, "", self.fitting(t, depth - 1))
        op = self.r.choice(["+", "-", "*", "/", "%"] + ["&", "|", "^", "<<", ">>", ">>>"] * (t in WHOLE))
        kinds = WHOLE if op in ("&", "|", "^", "<<", ">>", ">>>") else j.NUMBERS
        v = self.value(self.r.choice(kinds), depth - 1)
        return Assign(x, op, self.not_zero(v) if op in "/%" else v)

    def not_zero(self, e):
        return Binary("|", e, Lit("int", 1)) if e.t in WHOLE else e

    def fitting(self, t, depth):
        """A value that Java accepts where a `t` is needed."""
        small = [x for x in j.NUMBERS if x != t and widens(x, t)]
        return self.value(self.r.choice(small) if small and self.maybe(0.25) else t, depth)

    def value(self, t, depth):
        if depth <= 0 or self.maybe(0.1):
            return self.leaf(t)
        if self.maybe(0.12):
            e = self.change(t, depth)
            if e:
                return e
        if self.maybe(0.12):
            ms = [m for m in self.methods if m.t == t]
            if ms:
                m = self.r.choice(ms)
                return Call(m, [self.fitting(p, depth - 1) for p, _ in m.params])
        if self.maybe(0.1) and t in j.NUMBERS + ["String", "boolean"]:
            e = self.choice(t, depth)
            if e:
                return e
        make = {"boolean": self.truth, "String": self.words, "char": self.char}.get(t, self.number)
        return make(t, depth)

    def choice(self, t, depth):
        c = self.value("boolean", depth - 1)
        if self.maybe(0.25) and t != "boolean":
            on = Binary("&", self.value("int", depth - 1), Lit("int", 3))
            arms = [([Lit("int", 0)], self.value(t, depth - 1)), ([Lit("int", 1), Lit("int", 3)], self.value(t, depth - 1))]
            return Pick(t, on, arms, self.value(t, depth - 1))
        a = self.value(t, depth - 1)
        b = self.value(self.r.choice([x for x in j.NUMBERS if x != t]) if t in j.NUMBERS and self.maybe(0.3) else t, depth - 1)
        if t in ("byte", "short", "char") and self.maybe(0.4):
            b = Lit("int", self.r.choice([65, 98, 7]))
        a, b = (b, a) if self.maybe(0.5) else (a, b)
        return Choice(t, c, a, b) if choice_type(a, b) == t else None

    def char(self, t, depth):
        e = self.printable(depth - 1)
        return e if self.maybe(0.6) else Cast("char", self.value("int", depth - 1))

    def printable(self, depth):
        """A character that is safe to print."""
        kind = self.r.randrange(4 if depth > 0 else 2)
        names = self.names_of("char", "text")
        if kind == 0 and names:
            return self.r.choice(names)
        if kind < 2:
            return self.literal("char")
        if kind == 2:
            return Cast("char", Binary("+", Lit("char", ord("a")), Binary("&", self.value("int", depth - 1), Lit("int", 15))))
        return Lib("char", "{0}.charAt({1})", lambda s, i: ord(s[i]), [Lit("String", "ab{c"), self.index(depth - 1)])

    def number(self, t, depth):
        d = depth - 1
        kind = self.r.randrange(10)
        if t in ("byte", "short") or kind == 0:
            return Cast(t, self.value(self.r.choice([x for x in j.NUMBERS if x != t]), d))
        if kind == 1:
            inner = [x for x in j.NUMBERS if promote(x) == t]
            return Unary(t, self.r.choice("-+~" if t in ("int", "long") else "-+"), self.value(self.r.choice(inner), d))
        if kind == 2 and t in ("int", "long"):
            inner = [x for x in WHOLE if promote(x) == t]
            return Binary(self.r.choice(["<<", ">>", ">>>"]), self.value(self.r.choice(inner), d), self.value(self.r.choice(WHOLE), d))
        if kind == 3:
            return self.library(t, d)
        pairs = [(a, b) for a in j.NUMBERS for b in j.NUMBERS if promote(a, b) == t]
        a, b = (t, t) if self.maybe(0.5) else self.r.choice(pairs)
        op = self.r.choice(["+", "-", "*", "+", "-", "*", "/", "%"] + ["&", "|", "^"] * (t in ("int", "long")))
        b = self.value(b, d)
        return Binary(op, self.value(a, d), self.not_zero(b) if op in "/%" else b)

    def library(self, t, d):
        v = self.value(t, d)
        if t == "int" and self.maybe(0.5):
            k = self.r.randrange(4)
            if k == 0:
                return Lib("int", "{0}.length()", len, [self.value("String", d)])
            if k == 1:
                return Lib("int", "{0}.indexOf({1})", lambda s, c: s.find(chr(c)), [self.value("String", d), self.printable(d)])
            if k == 2:
                return Lib("int", "Integer.bitCount({0})", lambda n: bin(n & 0xFFFFFFFF).count("1"), [v])
            return Lib("int", "Long.compare({0}, {1})", lambda a, b: (a > b) - (a < b), [self.value("long", d), self.fitting("long", d)])
        other = self.fitting(t, d)
        if t in ("int", "long") and self.maybe(0.4):
            other = Binary("|", other, Lit("int", 1))
            if other.t == t:
                return Lib(t, "Math.floorMod({0}, {1})", lambda a, b: a % b, [v, other])
        if self.maybe(0.3):
            return Lib(t, "Math.abs({0})", lambda a: convert(abs(a), t), [v])
        name = self.r.choice(["max", "min"])
        return Lib(t, f"Math.{name}({{0}}, {{1}})", lambda a, b: extreme(name, convert(a, t), convert(b, t)), [v, other])

    def truth(self, t, depth):
        d = depth - 1
        kind = self.r.randrange(8)
        if kind < 3:
            a = self.r.choice(j.NUMBERS)
            return Binary(self.r.choice(list(j.COMPARE)), self.value(a, d), self.value(self.r.choice([a, a, "int", "double"]), d))
        if kind == 3:
            return Unary(t, "!", self.value(t, d))
        if kind == 4:
            return Lib(t, "{0}.equals({1})", lambda a, b: a == b, [self.value("String", d), self.value("String", d)])
        op = self.r.choice(["&&", "||", "&&", "||", "&", "|", "^", "==", "!="])
        return Binary(op, self.value(t, d), self.value(t, d))

    def piece(self, depth):
        """A value of any type that is safe to turn into text."""
        t = self.r.choice(["int", "long", "short", "byte", "double", "float", "boolean", "String", "char"])
        return self.printable(depth) if t == "char" else self.value(t, depth)

    def words(self, t, depth):
        d = depth - 1
        kind = self.r.randrange(8)
        if kind < 5:
            a, b = self.value("String", d), self.piece(d)
            return Binary("+", *((a, b) if self.maybe(0.6) else (b, a)))
        if kind == 5:
            p = self.piece(d)
            return Lib(t, "String.valueOf({0})", lambda v: show(p.t, v), [p])
        if kind == 6:
            return Lib(t, "{0}.repeat({1})", lambda s, n: s * n, [self.value("String", min(d, 1)), self.index(d)])
        return Lib(t, "Integer.toHexString({0})", lambda n: f"{n & 0xFFFFFFFF:x}", [self.value("int", d)])

    # Statements

    def name(self):
        if self.flat:
            self.names += 1
            return f"w{self.names}"
        used = {n for _, n, _ in self.vars}
        return next(n for n in (f"v{k}" for k in range(1000)) if n not in used)

    def body(self, depth, n):
        mark, flat, self.flat = len(self.vars), self.flat, False
        out = [s for _ in range(n) for s in self.statement(depth)]
        del self.vars[mark:]
        self.flat = flat
        return out

    def let(self, depth):
        t = self.r.choice(["int", "int", "int", "long", "short", "byte", "char", "char", "float", "double", "boolean", "String", "String"])
        name = self.name()
        if t == "char" and self.maybe(0.6):
            value, kind = self.printable(depth), "text"
        else:
            value, kind = self.fitting(t, depth), "free" if self.maybe(0.85) else "fixed"
        self.vars.append((t, name, kind))
        # A `final` variable with a constant value would be a constant expression itself.
        final = kind == "fixed" and not constant(value)
        word = "final " + t if final else "var" if value.t == t and self.maybe(0.1) else ""
        return [Let(t, name, value, word)]

    def statement(self, depth):
        kind = self.r.choices(
            ["let", "change", "print", "if", "loop", "each", "switch", "leave", "call"],
            [4, 6, 3, *([2.5, 2.5, 0.7, 1.8] if depth > 0 else [0] * 4), 1.2 if self.loops or self.returns else 0, 1],
        )[0]
        if kind == "let":
            return self.let(3)
        if kind == "change":
            text = self.names_of("char", "text")
            if text and self.maybe(0.1):
                return [Do(Assign(self.r.choice(text), "", self.printable(2)))]
            e = self.change(self.r.choice(["int", "int", "long", "short", "byte", "char", "float", "double", "boolean", "String"]), 3)
            return [Do(e)] if e else self.let(2)
        if kind == "print":
            p = self.piece(3) if self.maybe(0.3) else self.value("String", 3)
            return [Print(p, self.maybe(0.8))]
        if kind == "if":
            return [If(self.value("boolean", 3), self.body(depth - 1, self.r.randint(1, 3)), self.body(depth - 1, self.r.randint(0, 2)))]
        if kind == "switch":
            return [self.switch(depth)]
        if kind == "leave":
            return [self.leave()]
        if kind == "each":
            return self.each(depth)
        if kind == "loop":
            return self.loop(depth)
        ms = self.methods
        if ms and self.maybe(0.7):
            m = self.r.choice(ms)
            return [Do(Call(m, [self.fitting(p, 2) for p, _ in m.params]))]
        cells = self.names_of("Cell")
        return [Do(Call(CELL[0], [self.fitting("int", 2)], self.r.choice(cells)))] if cells else self.let(2)

    def leave(self):
        """A jump behind a condition, so that the statements after it can still run."""
        kinds = ["break", "continue"] * bool(self.loops) + ["return"] * bool(self.returns)
        return If(self.value("boolean", 2), [*(self.body(0, 1) if self.maybe(0.4) else []), self.jump(self.r.choice(kinds))], [])

    def jump(self, kind):
        if kind == "return":
            return Leave(kind, "", self.fitting(self.returns, 2))
        labels = [x for x in self.loops if x]
        return Leave(kind, self.r.choice(labels) if labels and self.maybe(0.5) else "")

    def label(self):
        self.names += 1
        self.loops.append(f"loop{self.names}" if self.maybe(0.35) else "")
        return self.loops[-1]

    def loop(self, depth):
        kind, name, label = self.r.choice(["for", "for", "for", "while", "do"]), self.name(), self.label()
        mark, i, count = len(self.vars), Name("int", name), self.r.randint(1, 6)
        n = Lit("int", count) if self.maybe(0.6) else Binary("&", self.value("int", 2), Lit("int", 7))
        before = []
        if kind == "for":
            up = self.maybe(0.7)
            self.vars.append(("int", name, "up" if up else "fixed"))
            step = Assign(i, "+" if up else "-", Lit("int", 2)) if self.maybe(0.2) else Bump(i, "++" if up else "--", self.maybe(0.3))
            inits, c = [Let("int", name, Lit("int", 0) if up else n)], Binary("<" if up else ">", i, n if up else Lit("int", 0))
            steps = [step]
            if self.maybe(0.15):
                other = self.name()
                inits.append(Let("int", other, self.value("int", 1)))
                self.vars.append(("int", other, "free"))
                steps.append(Bump(Name("int", other), "--", False))
            if self.maybe(0.15):
                c = Binary("&&", c, self.value("boolean", 2))
        else:
            self.vars.append(("int", name, "fixed"))
            before, inits, steps = [Let("int", name, Lit("int", count if kind == "while" else 0))], [], []
            c = Binary(">", Bump(i, "--", False), Lit("int", 0)) if kind == "while" else Binary("<", Bump(i, "++", True), Lit("int", count))
            if self.maybe(0.5):
                c = Binary("&&", c, self.value("boolean", 2))
        body = self.body(depth - 1, self.r.randint(1, 4))
        ups = [n for _, n, k in self.vars if k == "up"]
        if ups and self.maybe(0.2):
            body.insert(self.r.randint(0, len(body)), If(self.value("boolean", 1), [Do(Assign(Name("int", self.r.choice(ups)), "+", Lit("int", 1)))], []))
        self.loops.pop()
        del self.vars[mark + (1 if before else 0) :]
        return [*before, Loop(kind, label, inits, c, steps, body)]

    def each(self, depth):
        arrays = self.names_of("int[]") + self.names_of("long[]") + self.names_of("char[]")
        a, name, label = self.r.choice(arrays), self.name(), self.label()
        self.vars.append((a.t[:-2], name, "free"))
        body = self.body(depth - 1, self.r.randint(1, 3))
        self.loops.pop()
        self.vars.pop()
        return [Each(a.t[:-2], name, label, a, body)]

    def switch(self, depth):
        t = self.r.choice(["int", "int", "char", "String", "byte"])
        if t == "int":
            on, keys = Binary("%", self.value("int", 2), Lit("int", 5)), [Lit("int", k) for k in range(-1, 5)]
        elif t == "byte":
            on, keys = self.value(t, 2), [Lit("int", k) for k in (0, 1, 5, 100, -128)]
        else:
            on = self.printable(2) if t == "char" else self.value(t, 2)
            keys = [Lit(t, v) for v in SAMPLES[t]]
        self.r.shuffle(keys)
        arrow, arms = self.maybe(0.3), []
        count = self.r.randint(1, 4)
        other = self.r.randrange(count) if self.maybe(0.6) else None
        mark, flat, loops = len(self.vars), self.flat, self.loops[:]
        for k in range(count):
            self.flat = not arrow
            body = [s for _ in range(self.r.randint(0, 2)) for s in self.statement(depth - 1)]
            del self.vars[mark:]
            cs = None if k == other else [keys.pop() for _ in range(self.r.choice([1, 1, 2])) if keys]
            jumps = [x for x in ["continue"] * bool(self.loops) + ["return"] * bool(self.returns)]
            if cs and k < count - 1 and jumps and self.maybe(0.2):
                arms.append(Arm(cs, [*body, self.jump(self.r.choice(jumps))], False))
            elif cs is None or cs:
                arms.append(Arm(cs, body, not arrow and self.maybe(0.7)))
        self.flat, self.loops = flat, loops
        return Switch(on, arms, arrow)

    # Programs

    def method(self):
        t = self.r.choice(["int", "int", "long", "boolean", "String", "double", "char"])
        params = [(self.r.choice(["int", "int", "long", "boolean", "String", "double", "short"]), f"p{k}") for k in range(self.r.randint(0, 3))]
        name = f"f{len(self.methods)}"
        self.vars, self.returns = [(p, n, "free") for p, n in params], t
        body = [Print(Lit("String", name + " "), False)] if self.maybe(0.6) else []
        body += self.body(1, self.r.randint(0, 3))
        body.append(Leave("return", "", self.fitting(t, 2) if t != "char" else self.printable(2)))
        self.vars, self.returns = [], None
        self.methods.append(Method(t, name, params, body))

    def program(self):
        r, lets = self.r, []
        for k, t in enumerate(["int", "long", "String", r.choice(["int", "double", "byte", "boolean"])]):
            lets.append(Let(t, f"s{k}", self.literal(t)))
            self.statics.append((t, f"s{k}", "free"))
        for k, t in enumerate(["int", r.choice(["int", "long", "char", "byte", "double"])]):
            items = [self.literal(t) for _ in range(4)]
            lets.append(Let(t + "[]", f"a{k}", array(t, items)))
            self.statics.append((t + "[]", f"a{k}", "fixed"))
        for _ in range(r.randint(0, 3)):
            self.method()
        cell = Let("Cell", "cell", Lib("Cell", "new Cell({0})", lambda v: {"v": v, "w": 0}, [self.fitting("int", 1)]))
        self.vars = [("Cell", "cell", "fixed")]
        main = [cell, *[s for _ in range(r.randint(3, 9)) for s in self.statement(3)]]
        for t, n, _ in self.vars + self.statics:
            if t == "Cell":
                e = Binary("+", Binary("+", Field("int", Name(t, n), "v"), Lit("String", " ")), Field("long", Name(t, n), "w"))
            elif t.endswith("[]"):
                e = Name(t, n)
                if t == "char[]":
                    e = Binary("+", Index("char", e, Lit("int", 1)), Lit("int", 0))
                else:
                    e = Lib("String", "Arrays.toString({0})", lambda v, t=t: f"[{', '.join(show(t[:-2], x) for x in v)}]", [e])
            else:
                e = Cast("int", Name(t, n)) if t == "char" else Name(t, n)
            main.append(Print(Binary("+", Lit("String", n + "="), e)))
        return Program(CELL_TEXT, lets, self.methods, main)


def array(t, items):
    text = ", ".join(e.java() for e in items).replace("{", "{{").replace("}", "}}")
    return Lib(t + "[]", f"new {t}[] {{{{{text}}}}}", lambda: [convert(e.run(None), t) for e in items], [])


def extreme(name, a, b):
    if a != a or b != b:
        return a if a != a else b
    if a == b == 0 and isinstance(a, float):
        first = min(a, b, key=lambda v: j.math.copysign(1, v))
        return first if name == "min" else max(a, b, key=lambda v: j.math.copysign(1, v))
    return max(a, b) if name == "max" else min(a, b)


# Checking


def valid(p):
    """Whether Java would take a program that was made smaller: no code after a jump, no endless or empty loops."""
    for x, key, v in slots(p):
        if isinstance(v, Leave) and isinstance(x, list) and key < len(x) - 1:
            return False
        if isinstance(x, Do) and not isinstance(v, (Assign, Bump, Call, Send)):
            return False
        if isinstance(v, Loop) and (constant(v.c) or not all(isinstance(e, (Assign, Bump)) for e in v.steps)):
            return False
    return True


def expected(p):
    """What the program prints, or None if it is no useful test."""
    try:
        return p.output() if valid(p) else None
    except (TooLong, Jump, LookupError, TypeError, AttributeError, ArithmeticError, StopIteration, RuntimeError):
        return None


def failure(p, run):
    """How the program fails and the output it gave, or None."""
    want = expected(p)
    if want is None:
        return None
    try:
        kind, got = run(p.java())
    except Exception as e:
        where = traceback.extract_tb(e.__traceback__)[-1]
        return f"crash in {where.name}: {type(e).__name__}", traceback.format_exc(limit=-4)
    text, stops = want
    fine = kind.startswith("stop") and got.startswith(text) if stops else (kind, got) == ("", text)
    return None if fine else (kind or "output", got)


def through_porter(engine):
    def run(java):
        result = porter.port(java, "Main.java")
        errors = [d for d in result.diags if d.level == "error"]
        if errors:
            return f"diagnostic {errors[0].code} {errors[0].detail}", ""
        code, out, err = test_porter.run(result.text, engine)
        return ("" if code == 0 else "stop " + err.split("\n")[0].split("`")[0][:40]), out + err * (code != 0)

    return run


def through_java(java):
    def run(source):
        code, out, err = jdk_check.run([java], "Main.java", source)
        return ("" if code == 0 else "stop"), out + err

    return run


def slots(tree):
    """The places in a tree that hold a part of it, the outer ones first."""
    todo = [tree]
    for x in todo:
        items = enumerate(x) if isinstance(x, (list, tuple)) else ((f.name, getattr(x, f.name)) for f in fields(x))
        for key, v in items:
            if key != "method" and (isinstance(v, (list, tuple)) or is_dataclass(v)):
                if not isinstance(x, tuple):
                    yield x, key, v
                todo.append(v)


def put(x, key, v):
    if isinstance(x, list):
        x[key : key + 1] = v if isinstance(v, list) else [v]
    else:
        setattr(x, key, v)


def simpler(x, key, v):
    """Smaller things to try in place of `v`."""
    if isinstance(x, list) and hasattr(v, "run") and not hasattr(v, "t") or isinstance(v, (Let, Method, Slot, Block, Class)):
        yield []
        for name in () if isinstance(v, (Method, Block)) else ("body", "yes", "no"):
            if getattr(v, name, None):
                yield getattr(v, name)
    elif hasattr(v, "prec"):
        for part in vars(v).values():
            for e in part if isinstance(part, list) else [part]:
                if getattr(e, "t", None) == v.t and hasattr(e, "prec"):
                    yield e
        if not isinstance(v, (Lit, Name)) and v.t in SAMPLES:
            yield Lit(v.t, SAMPLES[v.t][1])
    elif isinstance(v, (Arm, Op)):
        yield []


def shrink(p, run, kind, seconds):
    """Makes a failing program smaller while it fails in the same way."""
    again, end = True, time.monotonic() + seconds
    while again:
        again = False
        for x, key, v in list(slots(p)):
            if time.monotonic() > end:
                return p
            if (x[key] if isinstance(x, list) and key < len(x) else getattr(x, str(key), None)) is not v:
                continue
            for new in simpler(x, key, v):
                size = len(new) if isinstance(new, list) and isinstance(x, list) else 1
                put(x, key, new)
                found = failure(p, run)
                if found and found[0] == kind:
                    again = True
                    break
                if isinstance(x, list):
                    x[key : key + size] = [v]
                else:
                    setattr(x, key, v)
    return p


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    a = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    a.add_argument("--qxide", help="the qxide program, to check the porter")
    a.add_argument("--java", help="the java program, to check the model")
    a.add_argument("--engine", default="ast", choices=["ast", "ir", "jit"])
    a.add_argument("--seeds", default="0:100", help="FIRST:END")
    a.add_argument("--kind", default="values", choices=["values", "objects", "lists"], help="what the programs are about")
    a.add_argument("--stop", type=int, default=3, help="stop after this many different failures")
    a.add_argument("--seconds", type=float, default=50, help="stop after this time, with a third of it for each failure")
    a = a.parse_args()
    end = time.monotonic() + a.seconds
    test_porter.EXE = a.qxide
    run = through_java(a.java) if a.java else through_porter(a.engine)
    first, last = map(int, a.seeds.split(":"))
    ran, seen = 0, {}
    for seed in range(first, last):
        if time.monotonic() > end:
            break
        p = {"values": Maker, "objects": ObjectMaker, "lists": ListMaker}[a.kind](seed).program()
        if expected(p) is None:
            continue
        ran += 1
        found = failure(p, run)
        if not found or found[0] != "output" and found[0] in seen:
            continue
        seen[found[0]] = seed
        shrink(p, run, found[0], a.seconds / 3)
        kind, got = failure(p, run)
        print(f"=== seed {seed}: {kind}\n{p.java()}--- expected\n{p.output()[0]}--- got\n{got}")
        if len(seen) >= a.stop:
            break
    print(f"{ran} programs from the seeds {first} to {seed}, {len(seen)} different failures")
    return bool(seen)


if __name__ == "__main__":
    raise SystemExit(main())
