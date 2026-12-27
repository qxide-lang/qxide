"""A small model of Java for fuzz.py: trees that print themselves as Java and that can run here.

It follows the Java language specification and shares no code with the porter, so that each of the
two can show the mistakes of the other.
"""

import math
import operator
import struct
from dataclasses import dataclass, field
from decimal import Decimal

BITS = {"byte": 8, "short": 16, "char": 16, "int": 32, "long": 64}
NUMBERS = ["byte", "short", "char", "int", "long", "float", "double"]
REAL = ("float", "double")
COMPARE = {"<": operator.lt, "<=": operator.le, ">": operator.gt, ">=": operator.ge, "==": operator.eq, "!=": operator.ne}
LEVEL = {"*": 12, "/": 12, "%": 12, "+": 11, "-": 11, "<<": 10, ">>": 10, ">>>": 10}
LEVEL |= {"<": 9, "<=": 9, ">": 9, ">=": 9, "==": 8, "!=": 8, "&": 7, "^": 6, "|": 5, "&&": 4, "||": 3}
STEPS = 20000


class TooLong(Exception):
    """The program runs for too many steps to be a useful test."""


class Jump(Exception):
    def __init__(self, kind, label=None, value=None):
        self.kind, self.label, self.value = kind, label, value


# Values: int for whole numbers and characters, float, bool, str, None, list for arrays, dict for objects.


def wrap(t, v):
    v &= (1 << BITS[t]) - 1
    return v - (1 << BITS[t]) if t != "char" and v >> BITS[t] - 1 else v


def single(v):
    """Rounds a number to a float."""
    if isinstance(v, int) and abs(v) >= 1 << 53:
        s = abs(v).bit_length() - 24
        q, r = divmod(abs(v), 1 << s)
        q += r > 1 << s - 1 or (r == 1 << s - 1 and q & 1)
        return math.copysign(float(q << s), v)
    try:
        return struct.unpack("f", struct.pack("f", v))[0]
    except OverflowError:
        return math.copysign(math.inf, v)


def convert(v, t):
    """A number as the type `t`, by an assignment or a cast."""
    if t in REAL:
        return float(v) if t == "double" else single(v)
    if t not in BITS:
        return v
    if isinstance(v, float):
        if v != v:
            return 0
        top = (1 << BITS["long" if t == "long" else "int"] - 1) - 1
        v = top if v >= top else -top - 1 if v <= -top - 1 else int(v)
    return wrap(t, v)


def promote(*types):
    return max("int", *types, key=NUMBERS.index)


def widens(a, b):
    """Whether Java turns `a` into `b` without a cast."""
    if a == b:
        return True
    if a not in NUMBERS or b not in NUMBERS or b == "char":
        return False
    return NUMBERS.index(a) < NUMBERS.index(b) and (a, b) != ("char", "short")


def show(t, v):
    """The text of a value in Java."""
    if v is None:
        return "null"
    if t == "boolean":
        return "true" if v else "false"
    if t == "char":
        return chr(v)
    return show_real(v, t == "float") if t in REAL else str(v)


def show_real(v, short):
    if v != v:
        return "NaN"
    if math.isinf(v):
        return "Infinity" if v > 0 else "-Infinity"
    if v == 0:
        return "-0.0" if math.copysign(1, v) < 0 else "0.0"
    text = next(d for d in (f"{v:.{p}e}" for p in range(9)) if single(float(d)) == v) if short else repr(v)
    sign, digits, exp = Decimal(text).normalize().as_tuple()
    d = "".join(map(str, digits))
    point = len(d) + exp
    if not -3 < point <= 7:
        s = f"{d[0]}.{d[1:] or 0}E{point - 1}"
    elif point <= 0:
        s = "0." + "0" * -point + d
    else:
        s = d[:point].ljust(point, "0") + "." + (d[point:] or "0")
    return "-" * sign + s


def binary_type(op, a, b):
    if op in COMPARE or op in ("&&", "||") or a == b == "boolean":
        return "boolean"
    if "String" in (a, b):
        return "String"
    return promote(a) if op in ("<<", ">>", ">>>") else promote(a, b)


def binary(op, ta, a, tb, b):
    """The value of `a op b` for operands that were already computed."""
    t = binary_type(op, ta, tb)
    if t == "String":
        text = show(ta, a) + show(tb, b)
        if len(text) > STEPS:
            raise TooLong
        return text
    if op in ("<<", ">>", ">>>"):
        n = b & BITS[t] - 1
        return wrap(t, a << n if op == "<<" else (a & (1 << BITS[t]) - 1 if op == ">>>" else a) >> n)
    if ta in NUMBERS:
        c = promote(ta, tb)
        a, b = convert(a, c), convert(b, c)
    if op in COMPARE:
        return COMPARE[op](a, b)
    if op in "&|^":
        v = a & b if op == "&" else a | b if op == "|" else a ^ b
        return v if t == "boolean" else wrap(t, v)
    if t not in REAL:
        if op in "/%":
            q = abs(a) // abs(b) * (1 if (a < 0) == (b < 0) else -1)
            return wrap(t, q if op == "/" else a - b * q)
        return wrap(t, a + b if op == "+" else a - b if op == "-" else a * b)
    if op == "%":
        v = math.nan if math.isinf(a) or b == 0 or a != a or b != b else math.fmod(a, b)
    elif op == "/" and b == 0:
        v = math.nan if a == 0 or a != a else math.copysign(math.inf, a) * math.copysign(1, b)
    else:
        v = a + b if op == "+" else a - b if op == "-" else a * b if op == "*" else a / b
    return single(v) if t == "float" else v


# Expressions: `t` is the static type, `prec` how strongly the text binds.


def at(e, prec):
    return e.java() if e.prec >= prec else f"({e.java()})"


def quote(s, mark):
    return mark + "".join("\\" + c if c in "\\" + mark else "\\n" if c == "\n" else c for c in s) + mark


@dataclass
class Lit:
    t: str
    v: object

    @property
    def prec(self):
        return 14 if self.java()[0] == "-" else 16

    def java(self):
        if self.t in ("String", "char"):
            return quote(show(self.t, self.v), '"' if self.t == "String" else "'")
        return show(self.t, self.v) + {"long": "L", "float": "f"}.get(self.t, "")

    def run(self, s):
        return self.v


@dataclass
class Name:
    t: str
    name: str
    prec = 16

    def java(self):
        return self.name

    def place(self, s):
        name = self.name.split(".")[-1]
        return (s.vars if name in s.vars else s.statics), name

    def run(self, s):
        box, key = self.place(s)
        return box[key]


@dataclass
class Index:
    t: str
    items: object
    i: object
    prec = 16

    def java(self):
        return f"{at(self.items, 15)}[{self.i.java()}]"

    def place(self, s):
        return self.items.run(s), self.i.run(s)

    def run(self, s):
        box, key = self.place(s)
        return box[key]


@dataclass
class Field:
    t: str
    of: object
    name: str
    prec = 16

    def java(self):
        return f"{at(self.of, 15)}.{self.name}"

    def place(self, s):
        return self.of.run(s), self.name

    def run(self, s):
        box, key = self.place(s)
        return box[key]


@dataclass
class Unary:
    t: str
    op: str
    a: object
    prec = 14

    def java(self):
        text = at(self.a, 14)
        return self.op + (f"({text})" if text[0] == self.op else text)

    def run(self, s):
        v = self.a.run(s)
        if self.op == "!":
            return not v
        return convert(-v if self.op == "-" else ~v if self.op == "~" else v, self.t)


@dataclass
class Binary:
    op: str
    a: object
    b: object

    @property
    def t(self):
        return binary_type(self.op, self.a.t, self.b.t)

    @property
    def prec(self):
        return LEVEL[self.op]

    def java(self):
        return f"{at(self.a, self.prec)} {self.op} {at(self.b, self.prec + 1)}"

    def run(self, s):
        a = self.a.run(s)
        if self.op == "&&" and not a or self.op == "||" and a:
            return a
        b = self.b.run(s)
        return b if self.op in ("&&", "||") else binary(self.op, self.a.t, a, self.b.t, b)


@dataclass
class Cast:
    t: str
    a: object
    prec = 14

    def java(self):
        return f"({self.t}) {at(self.a, 14)}"

    def run(self, s):
        return convert(self.a.run(s), self.t)


@dataclass
class Choice:
    t: str
    c: object
    a: object
    b: object
    prec = 2

    def java(self):
        return f"{at(self.c, 3)} ? {at(self.a, 2)} : {at(self.b, 2)}"

    def run(self, s):
        return convert((self.a if self.c.run(s) else self.b).run(s), self.t)


@dataclass
class Assign:
    target: object
    op: str
    value: object
    prec = 1

    @property
    def t(self):
        return self.target.t

    def java(self):
        return f"{self.target.java()} {self.op}= {self.value.java()}"

    def run(self, s):
        box, key = self.target.place(s)
        old = box[key] if self.op else None
        v = self.value.run(s)
        box[key] = convert(binary(self.op, self.t, old, self.value.t, v) if self.op else v, self.t)
        return box[key]


@dataclass
class Bump:
    """`++` and `--`, before or after a variable."""

    target: object
    op: str
    before: bool

    @property
    def t(self):
        return self.target.t

    @property
    def prec(self):
        return 14 if self.before else 15

    def java(self):
        text = self.target.java()
        return self.op + text if self.before else text + self.op

    def run(self, s):
        box, key = self.target.place(s)
        old = box[key]
        box[key] = convert(old + (1 if self.op == "++" else -1), self.t)
        return box[key] if self.before else old


@dataclass
class Call:
    """A method of the program: static, or of the object `of`."""

    method: object
    args: list
    of: object = None
    prec = 16

    @property
    def t(self):
        return self.method.t

    def java(self):
        args = ", ".join(a.java() for a in self.args)
        return (f"{at(self.of, 15)}." if self.of else "") + f"{self.method.name}({args})"

    def run(self, s):
        me = self.of.run(s) if self.of else None
        args = [a.run(s) for a in self.args]
        return s.call(self.method, args, me)


@dataclass
class Lib:
    """A call into Java's library, as its text and what it does."""

    t: str
    form: str
    does: object
    args: list
    prec = 16

    def java(self):
        parts = [at(a, 15 if self.form.startswith("{%d}." % i) else 0) for i, a in enumerate(self.args)]
        return self.form.format(*parts)

    def run(self, s):
        return self.does(*[a.run(s) for a in self.args])


@dataclass
class Pick:
    """A `switch` with arrows that gives a value."""

    t: str
    on: object
    arms: list  # (constants, expression)
    other: object
    prec = 14

    def java(self):
        arms = [f"case {', '.join(c.java() for c in cs)} -> {e.java()}; " for cs, e in self.arms]
        return f"switch ({self.on.java()}) {{ {''.join(arms)}default -> {self.other.java()}; }}"

    def run(self, s):
        v = self.on.run(s)
        return convert(next((e for cs, e in self.arms if v in [c.v for c in cs]), self.other).run(s), self.t)


# Statements: `java()` gives lines.


def block(body):
    return ["    " + line for stmt in body for line in stmt.java()]


def run_all(body, s):
    for stmt in body:
        s.step()
        stmt.run(s)


@dataclass
class Let:
    t: str
    name: str
    value: object
    word: str = ""

    def java(self):
        return [f"{self.word or self.t} {self.name} = {self.value.java()};"]

    def run(self, s):
        s.vars[self.name] = convert(self.value.run(s), self.t)


@dataclass
class Do:
    e: object

    def java(self):
        return [self.e.java() + ";"]

    def run(self, s):
        self.e.run(s)


@dataclass
class Print:
    e: object
    line: bool = True

    def java(self):
        return [f"System.out.print{'ln' if self.line else ''}({self.e.java()});"]

    def run(self, s):
        s.out.append(show(self.e.t, self.e.run(s)) + "\n" * self.line)


@dataclass
class If:
    c: object
    yes: list
    no: list

    def java(self):
        rest = ["} else {", *block(self.no)] if self.no else []
        return [f"if ({self.c.java()}) {{", *block(self.yes), *rest, "}"]

    def run(self, s):
        run_all(self.yes if self.c.run(s) else self.no, s)


@dataclass
class Loop:
    """`for`, `while` and `do`: the kind says which parts are used."""

    kind: str
    label: str
    inits: list
    c: object
    steps: list
    body: list

    def java(self):
        head = f"{self.label}: " if self.label else ""
        if self.kind == "for":
            inits = self.inits[0].java()[0][:-1] + "".join(f", {i.name} = {i.value.java()}" for i in self.inits[1:])
            head += f"for ({inits}; {self.c.java()}; {', '.join(e.java() for e in self.steps)}) {{"
            return [head, *block(self.body), "}"]
        if self.kind == "while":
            return [f"{head}while ({self.c.java()}) {{", *block(self.body), "}"]
        return [f"{head}do {{", *block(self.body), f"}} while ({self.c.java()});"]

    def run(self, s):
        for i in self.inits:
            i.run(s)
        first = self.kind == "do"
        while first or self.c.run(s):
            first = False
            s.step()
            try:
                run_all(self.body, s)
            except Jump as j:
                if j.kind == "return" or j.label not in (None, self.label):
                    raise
                if j.kind == "break":
                    return
            for e in self.steps:
                e.run(s)


@dataclass
class Each:
    """`for (T x : items)`."""

    t: str
    name: str
    label: str
    items: object
    body: list

    def java(self):
        head = f"{self.label}: " if self.label else ""
        return [f"{head}for ({self.t} {self.name} : {self.items.java()}) {{", *block(self.body), "}"]

    def run(self, s):
        items = self.items.run(s)
        for i in range(len(items)):
            s.vars[self.name] = items[i]
            s.step()
            try:
                run_all(self.body, s)
            except Jump as j:
                if j.kind == "return" or j.label not in (None, self.label):
                    raise
                if j.kind == "break":
                    return


@dataclass
class Leave:
    """`break`, `continue` or `return`."""

    kind: str
    label: str = ""
    value: object = None

    def java(self):
        return [" ".join([self.kind, *[x for x in (self.label, self.value and self.value.java()) if x]]) + ";"]

    def run(self, s):
        raise Jump(self.kind, self.label or None, self.value and self.value.run(s))


@dataclass
class Arm:
    cases: list  # None for `default`
    body: list
    ends: bool  # whether it ends with `break`


@dataclass
class Switch:
    on: object
    arms: list
    arrow: bool = False

    def java(self):
        out = [f"switch ({self.on.java()}) {{"]
        for a in self.arms:
            if self.arrow:
                head = "default" if a.cases is None else "case " + ", ".join(c.java() for c in a.cases)
                out += [f"    {head} -> {{", *["    " + x for x in block(a.body)], "    }"]
            else:
                out += ["    default:"] if a.cases is None else [f"    case {c.java()}:" for c in a.cases]
                out += ["    " + x for x in block(a.body)] + ["        break;"] * a.ends
        return [*out, "}"]

    def run(self, s):
        v = self.on.run(s)
        k = next((k for k, a in enumerate(self.arms) if a.cases and v in [c.v for c in a.cases]), None)
        if k is None:
            k = next((k for k, a in enumerate(self.arms) if a.cases is None), len(self.arms))
        try:
            for a in self.arms[k:]:
                run_all(a.body, s)
                if a.ends or self.arrow:
                    return
        except Jump as j:
            if j.kind != "break" or j.label:
                raise


@dataclass
class Method:
    t: str
    name: str
    params: list  # (type, name)
    body: list
    words: str = "static "

    def java(self):
        params = ", ".join(f"{t} {n}" for t, n in self.params)
        return [f"{self.words}{self.t} {self.name}({params}) {{", *block(self.body), "}"]


@dataclass
class Program:
    parts: list  # lines of members that are always there
    statics: list  # Let
    methods: list
    main: list
    objects: dict = field(default_factory=dict)

    def java(self):
        rows = ["import java.util.*;", "", "public class Main {"]
        members = ["static " + line for x in self.statics for line in x.java()]
        for m in [*self.methods, Method("void", "main", [("String[]", "args")], self.main, "public static ")]:
            members += ["", *m.java()]
        used = self.parts if any("Cell" in m for m in members) else []
        return "\n".join([*rows, *["    " + m if m else "" for m in [*used, *members]], "}", ""])

    def output(self):
        """What the program prints, and whether it stops with an exception."""
        s = State()
        for x in self.statics:
            x.run(s)
        s.statics, s.vars = s.vars, {}
        run_all(self.main, s)
        return "".join(s.out), False


class State:
    def __init__(self):
        self.out, self.statics, self.vars, self.steps = [], {}, {}, 0

    def step(self):
        self.steps += 1
        if self.steps > STEPS:
            raise TooLong

    def call(self, method, args, me=None):
        saved = self.vars
        self.vars = {n: convert(v, t) for (t, n), v in zip(method.params, args)}
        if me is not None:
            self.vars["this"] = me
        try:
            run_all(method.body, self)
            if method.t != "void":
                raise TypeError("a method without a return")
        except Jump as j:
            if j.kind != "return":
                raise
            return j.value if j.value is None else convert(j.value, method.t)
        finally:
            self.vars = saved
