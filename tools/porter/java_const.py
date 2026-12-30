"""Computes what Java computes while it compiles: constant expressions (JLS 15.29).

A `final` field or variable of a primitive type or String that starts with such an expression is a
constant itself. Java writes its value wherever its name is used, so nothing sees it unset, however
early it looks. A constant can also take a smaller type: `byte b = SIZE;`.
"""

import math
import operator
from collections import namedtuple
from fractions import Fraction

# The value of a char is its code.
Const = namedtuple("Const", "type value")

BITS = {"byte": 8, "short": 16, "char": 16, "int": 32, "long": 64}
WIDE = ("int", "long", "float", "double")
REAL = ("float", "double")
KINDS = {*BITS, *REAL, "boolean", "String"}
COMPARE = {
    "==": operator.eq,
    "!=": operator.ne,
    "<": operator.lt,
    "<=": operator.le,
    ">": operator.gt,
    ">=": operator.ge,
}
BITWISE = {"&": operator.and_, "|": operator.or_, "^": operator.xor}
LOGIC = {**BITWISE, "&&": operator.and_, "||": operator.or_}


def evaluate(e, named):
    """The constant that the expression `e` is, or None. `named` gives the constant of a name."""
    if e.k == "lit":
        if e.type in REAL:
            return Const(e.type, nearest(Fraction(e.value), e.type))
        return Const(e.type, e.value) if e.value is not None else None
    if e.k in ("name", "select"):
        return named(e)
    if e.k == "paren":
        return evaluate(e.expr, named)
    if e.k == "cast":
        c = evaluate(e.expr, named)
        return convert(c, e.type.name) if c and e.type.name in KINDS and not e.type.dims else None
    if e.k == "unary":
        c = evaluate(e.expr, named)
        return negated(e.op, c) if c else None
    if e.k == "binary":
        a, b = evaluate(e.l, named), evaluate(e.r, named)
        return compute(e.op, a, b) if a and b else None
    if e.k == "ternary":
        c, a, b = (evaluate(x, named) for x in (e.cond, e.a, e.b))
        kind = shared(a, b) if c and a and b else None
        return convert(a if c.value else b, kind) if kind else None
    return None


def library_constant(ty, qxide):
    """The constant that java_lib.txt lists with the type `ty` and its Qxide text, or None."""
    if ty.name in REAL:
        # The infinities and NaN are written as divisions.
        a, _, b = qxide.strip("()").rstrip("f").partition(" / ")
        return Const(ty.name, nearest(real("/", float(a), float(b or 1)), ty.name))
    # Boolean.TRUE is an object.
    return Const(ty.name, int(qxide.rstrip("L"))) if ty.name in BITS else None


def convert(c, kind):
    """The constant after a cast to `kind`, or None if Java has no such cast."""
    if c.type == kind:
        return c
    if {"boolean", "String"} & {c.type, kind}:
        return None
    v = c.value
    if kind in REAL:
        return Const(kind, nearest(v, kind))
    if c.type in REAL:
        # It stops at the ends of `long` or `int`, also on the way to a smaller type.
        low = -(1 << (63 if kind == "long" else 31))
        v = 0 if math.isnan(v) else low if v <= low else ~low if v >= ~low else int(v)
    return Const(kind, wrap(v, kind))


def fits(c, kind):
    """Whether the whole number `c` keeps its value in the type `kind`."""
    return c.type in BITS and wrap(c.value, kind) == c.value


def shared(a, b):
    """The type of `c ? a : b`, or None if it is not a constant."""
    if a.type == b.type:
        return a.type
    if {"boolean", "String"} & {a.type, b.type}:
        return None
    for x, y in ((a, b), (b, a)):
        if x.type in ("byte", "short", "char") and y.type == "int" and fits(y, x.type):
            return x.type
    return "short" if {a.type, b.type} == {"byte", "short"} else wider(a.type, b.type)


def wider(*kinds):
    """The type Java computes in."""
    return WIDE[max(WIDE.index(k) if k in WIDE else 0 for k in kinds)]


def wrap(n, kind):
    """What is left of a whole number in the bits of `kind`."""
    bits = BITS[kind]
    n &= (1 << bits) - 1
    return n - (1 << bits) if kind != "char" and n >> (bits - 1) else n


def negated(op, c):
    """`!c`, `~c`, `-c` or `+c`."""
    if op == "!" or c.type in ("boolean", "String"):
        return Const("boolean", not c.value) if op == "!" and c.type == "boolean" else None
    c = convert(c, wider(c.type))
    if op == "+":
        return c
    if c.type in REAL:
        return Const(c.type, -c.value) if op == "-" else None
    return Const(c.type, wrap(-c.value if op == "-" else ~c.value, c.type))


def compute(op, a, b):
    """`a op b`, or None if Java has no such operation or throws."""
    if op == "+" and "String" in (a.type, b.type):
        return Const("String", joined(text(a) + text(b)))
    if {"boolean", "String"} & {a.type, b.type}:
        if a.type == b.type and op in ("==", "!="):
            return Const("boolean", COMPARE[op](a.value, b.value))
        return Const("boolean", LOGIC[op](a.value, b.value)) if a.type == b.type == "boolean" and op in LOGIC else None
    if op in ("<<", ">>", ">>>"):
        return shifted(op, a, b)
    kind = wider(a.type, b.type)
    x, y = convert(a, kind).value, convert(b, kind).value
    if op in COMPARE:
        return Const("boolean", COMPARE[op](x, y))
    if kind in REAL:
        return Const(kind, nearest(real(op, x, y), kind)) if op in "+-*/%" else None
    if op in "/%" and y == 0:
        return None
    if op in BITWISE:
        v = BITWISE[op](x, y)
    else:
        whole = abs(x) // abs(y) * (1 if (x < 0) == (y < 0) else -1) if y else 0
        v = {"+": x + y, "-": x - y, "*": x * y, "/": whole, "%": x - whole * y}[op]
    return Const(kind, wrap(v, kind))


def shifted(op, a, b):
    kind = wider(a.type)
    if kind in REAL or b.type in REAL:
        return None
    n, by = a.value, b.value & (BITS[kind] - 1)
    if op == ">>>":
        n &= (1 << BITS[kind]) - 1
    return Const(kind, wrap(n << by if op == "<<" else n >> by, kind))


def real(op, x, y):
    """The operators of doubles. A float is rounded after it, which gives what floats give."""
    if op == "%":
        return math.nan if y == 0 or not math.isfinite(x) else math.fmod(x, y)
    if op == "/" and y == 0:
        return math.nan if x == 0 or math.isnan(x) else math.copysign(math.inf, x) * math.copysign(1, y)
    return {"+": operator.add, "-": operator.sub, "*": operator.mul, "/": operator.truediv}[op](x, y)


def nearest(v, kind):
    """The float or double nearest to the number `v`."""
    if isinstance(v, float) and (kind == "double" or v == 0 or not math.isfinite(v)):
        return v
    v = Fraction(v)
    if kind == "double":
        try:
            return float(v)
        except OverflowError:
            return math.inf if v > 0 else -math.inf
    size = abs(v)
    # The last of the 24 bits of a float is worth 2**last.
    last = size.numerator.bit_length() - size.denominator.bit_length() - 24
    last = max(last + (size >= Fraction(2) ** (last + 24)), -149)
    out = math.ldexp(round(size / Fraction(2) ** last), last)
    out = math.inf if out >= 2.0**128 else out
    return -out if v < 0 else out


# Text


def joined(s):
    """Two halves of a character that a `+` brings together become one."""
    return s.encode("utf-16", "surrogatepass").decode("utf-16", "surrogatepass")


def text(c):
    """The constant as `"" + c` writes it."""
    if c.type in REAL:
        return decimal(c.value, c.type)
    if c.type == "char":
        return chr(c.value)
    return str(c.value).lower() if c.type == "boolean" else str(c.value)


def decimal(v, kind):
    """A float or double as JDK 19 and later write it.

    These are the shortest digits that give the number back, but at least two; the nearest of them,
    and the even one of two that are equally near.
    """
    if not math.isfinite(v):
        return "NaN" if math.isnan(v) else "Infinity" if v > 0 else "-Infinity"
    sign, size = "-" if math.copysign(1, v) < 0 else "", abs(v)
    if v == 0:
        return sign + "0.0"
    for n in range(1, 18):
        head, _, power = f"{size:.{n}e}".partition("e")
        power, near = int(power) - n, int(head.replace(".", ""))
        unit = Fraction(10) ** power
        good = [d for d in (near - 1, near, near + 1) if nearest(d * unit, kind) == size]
        if good:
            break
    digits = str(min(good, key=lambda d: (abs(d * unit - Fraction(size)), d % 2)))
    first = len(digits) - 1 + power
    digits = digits.rstrip("0")
    if not -3 <= first < 7:
        return f"{sign}{digits[0]}.{digits[1:] or '0'}E{first}"
    digits = "0" * -first + digits.ljust(first + 1, "0")
    point = max(first, 0) + 1
    return f"{sign}{digits[:point]}.{digits[point:] or '0'}"
