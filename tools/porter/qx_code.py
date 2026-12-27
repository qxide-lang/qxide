"""Pieces of Qxide: expressions with their precedence, lines of code, and names."""

OR, AND, CMP, BITOR, XOR, BITAND, SHIFT, ADD, MUL, UNARY, POST = range(1, 12)

# Words that no name in the output can be. `io` and `math` are the imported modules.
WORDS = set(
    "final var struct class null enum match consume import public if else for in while break continue return "
    "true false loop impl use mod const with_ancilla let fn mut PI io math extern".split()
)
# Functions and types that Qxide has itself.
FUNCTIONS = set("qubit qreg h x z s sdg t tdg reset rx ry rz cx ccx measure discard len println fill main".split())
TYPES = set("String List Map Option Result Random Bit BitReg Qubit QReg Statics".split())


class V:
    """An expression of Qxide.

    `still`: it reads only literals and local variables; `vars` are those that are assigned again.
    `safe`: computing it without need changes nothing and cannot stop the program.
    `calls`: it calls something that can have effects.
    """

    def __init__(self, text, prec=POST, vars=(), still=False, safe=False, calls=False):
        self.text, self.prec, self.vars = text, prec, frozenset(vars)
        self.still, self.safe, self.calls = still, safe, calls
        self.no = None  # the text of the opposite condition
        self.raw = None  # the `Option` that this value comes from
        self.op = None  # the operator, for bit operations
        self.is_text = False  # a String, and not something that `+` turns into one

    def at(self, prec):
        """The text where an operator needs at least the precedence `prec`."""
        return self.text if self.prec >= prec else f"({self.text})"


def fixed(text, prec=POST):
    return V(text, prec, still=True, safe=True)


def made(text, prec, *parts, safe=True, still=True, calls=False):
    """An expression made of other expressions."""
    names = frozenset().union(*(p.vars for p in parts))
    return V(
        text,
        prec,
        names,
        still and all(p.still for p in parts),
        safe and all(p.safe for p in parts),
        calls or any(p.calls for p in parts),
    )


def call(name, *args, calls=False):
    """A call of a function; without `calls`, of one that only computes."""
    return made(f"{name}({', '.join(a.text for a in args)})", POST, *args, safe=False, still=False, calls=calls)


def text(v):
    v.is_text = True
    return v


class Code:
    """A line, or a head with a block; `els` is the block after `else`."""

    def __init__(self, text, body=None, els=None, line=None):
        self.text, self.body, self.els, self.line = text, body, els, line
        self.notes = []


def ends(codes):
    """Whether Qxide can see that the program never goes past these lines."""
    if not codes:
        return False
    c = codes[-1]
    if c.body is None:
        return c.text.startswith("return") or c.text in ("break;", "continue;")
    if c.text == "while true":
        return not leaves(c.body)
    if c.text.startswith("if "):
        return bool(c.els) and ends(c.body) and ends(c.els)
    return c.text.startswith("match ") and all(ends(arm.body) for arm in c.body)


def leaves(codes):
    """Whether a `break` in these lines leaves the loop around them."""
    for c in codes:
        if c.text == "break;" or c.els and leaves(c.els):
            return True
        if c.body and not c.text.startswith(("while ", "for ")) and leaves(c.body):
            return True
    return False


def render(codes, depth=0, out=None):
    """The lines of the output, each with the Java line it comes from."""
    out = [] if out is None else out
    pad = "    " * depth
    for c in codes:
        head, note = pad, f" // {', '.join(dict.fromkeys(c.notes))}" if c.notes else ""
        while True:
            rows = (c.text + ("" if c.body is None else " {")).split("\n")
            out.append(((head + rows[0]).rstrip() + (note if len(rows) == 1 else ""), c.line))
            out += [((pad + r).rstrip(), c.line) for r in rows[1:]]
            if c.body is None:
                break
            render(c.body, depth + 1, out)
            if c.els and len(c.els) == 1 and c.els[0].text.startswith("if ") and c.els[0].body is not None:
                c, head = c.els[0], pad + "} else "
                note = f" // {', '.join(dict.fromkeys(c.notes))}" if c.notes else ""
                continue
            if c.els:
                out.append((pad + "} else {", c.line))
                render(c.els, depth + 1, out)
            out.append((pad + "}", c.line))
            break
    return out


def quote(s):
    """A String literal. Braces are doubled in Qxide, where they hold values."""
    out = ""
    for c in s:
        n = ord(c)
        if c in '\\"':
            out += "\\" + c
        elif c in "{}":
            out += c * 2
        elif c in "\n\t\r":
            out += {"\n": "\\n", "\t": "\\t", "\r": "\\r"}[c]
        elif n < 32 or 127 <= n < 160 or 0xD800 <= n < 0xE000:
            out += f"\\u{n:04x}"
        else:
            out += c
    return f'"{out}"'


def numeral(kind, value, raw=None):
    """A number as Qxide writes it, with its precedence."""
    if kind in ("int", "long"):
        out = raw.rstrip("lL") if raw and raw[:2].lower() in ("0x", "0b") else str(value)
        return out + ("L" if kind == "long" else ""), UNARY if out[0] == "-" else POST
    out = str(value)
    if out[0] == ".":
        out = "0" + out
    head, e, power = out.partition("e")
    if "." not in head and not e:
        head += ".0"
    if head[-1] == ".":
        head += "0"
    return head + e + power + ("f" if kind == "float" else ""), UNARY if out[0] == "-" else POST


def lower_first(s):
    return s[0].lower() + s[1:]


def upper_first(s):
    return s[0].upper() + s[1:]
