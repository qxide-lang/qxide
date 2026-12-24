"""Calls: of the program's methods, of the library table, and of what every Java object has."""

import re

from java_types import Q, Unported, make_q
from qx_code import ADD, BITAND, CMP, POST, UNARY, Code, V, call, fixed, made, quote, text
from qx_exprs import bare

PART = re.compile(r"\{(?:(\d)(:text|:items|!)?|(\w+):(\w+)(?::(\d))?|(\w+))\}")
FORMAT = re.compile(r"%(\d+\$)?([-#+ 0,(]*)(\d+)?(?:\.(\d+))?([a-zA-Z%])")
# Library classes and methods that only compute.
PURE = ("Math", "Integer", "Long", "Double", "Float", "Short", "Byte", "Boolean", "Character", "String")
QUIET = ("size", "isEmpty", "get", "contains", "containsKey", "getOrDefault", "indexOf", "peek", "getKey", "getValue", "length")


class Calls:
    """The part of the lowering (qx_lower.py) for calls and `new`."""

    def x_call(self, e):
        if hasattr(e, "special"):
            return getattr(self, "c_" + e.special.replace(".", "_"))(e)
        return self.user_call(e) if hasattr(e, "method") else self.lib_call(e)

    # Methods of the program

    def arguments(self, e):
        """The steps for the arguments, and what puts variable arguments into an array."""

        def pack(vals):
            if e.many is None:
                return vals
            return [*vals[: e.many], self.packed(vals[e.many :], e.params[-1].args[0])]

        return [lambda a=a: self.place(a) for a in e.args], pack

    def user_call(self, e):
        m, root = e.method, e.method.root()
        steps, pack = self.arguments(e)
        extra = [fixed(self.f.g)] if self.statics.uses(m) else []
        if m.static:
            return call(self.function_names[m], *extra, *pack(self.seq(*steps)), calls=True)
        if e.recv is None or e.recv.k in ("this", "super"):
            recv = fixed("super" if e.recv is not None and e.recv.k == "super" else self.f.this)
            vals = pack(self.seq(*steps))
        else:
            recv, *vals = self.seq(lambda: self.value(e.recv), *steps)
            vals = pack(vals)
        if m.accessor and not self.is_method(m):
            f = next(f for f in m.owner.fields.values() if f.name == m.accessor)
            return V(f"{recv.at(POST)}.{self.field_names[f]}", vars=recv.vars, safe=recv.safe, calls=recv.calls)
        if m.owner.kind == "enum":
            return call(self.function_names[m], *extra, recv, *vals, calls=True)
        out = call(f"{recv.at(POST)}.{self.method_names[root]}", *extra, *vals, calls=True)
        if recv.text not in (self.f.this, "super"):
            out.vars |= recv.vars
        if m.ret.ty != root.ret.ty:
            # An overriding method has the result type of the first one in Qxide.
            return made(f"({self.type_text(m.ret)}) {out.text}", UNARY, out)
        return out

    def is_method(self, m):
        """Whether the accessor of a record is more than its field: written out, or part of an interface."""
        return m.family is not None or m.root() in self.roots_with_family

    def x_new(self, e):
        if hasattr(e, "sig"):
            return self.lib_call(e)
        i = self.t.insts[e.q.ty]
        steps, pack = self.arguments(e)
        vals = pack(self.seq(*steps))
        form = self.ctor_form(i, e.method)
        if form is not None:
            parts = [vals[p] if isinstance(p, int) else p for p in form]
            return call(f"new {self.class_names[i.ty]}", *parts, calls=any(v.calls for v in vals))
        extra = [fixed(self.f.g)] if self.statics.uses(e.method) else []
        return call(self.ctor_names[i, e.method], *extra, *vals, calls=True)

    # Methods of the library table

    def lib_call(self, e):
        m, generic = e.sig, bool(e.sig.tparams or e.sig_env)
        steps, pack = self.arguments(e)
        has_recv = not m.static and m.name != "new"
        self.f.inside += generic
        steps = [lambda a=a: self.lambda_arg(a) for a in e.args]
        vals = self.seq(*([lambda: self.value(e.recv)] if has_recv else []), *steps)
        first, vals = (vals[0], vals[1:]) if has_recv else (None, vals)
        vals = [first, *pack(vals)]
        if m.text is None:
            # The method of an interface such as Function, which the runtime has under the same name.
            return call(f"{first.at(POST)}.{m.name}", *vals[1:], calls=True)
        nulls = bool(m.nulls) and e.sig_env[(re.findall(r"\{isNull:(\w+)\}", m.nulls) or m.tparams)[0]].null
        form = m.nulls if nulls else m.text
        for least in [int(f[-1]) for f in m.flags if f.startswith("least")]:
            if not self.at_least(e.args[0], least):
                self.add(f"checkCapacity({vals[1].text}, {least});")
                vals[1] = None
        self.keep_order(form, vals)
        out = "".join(self.fill_in(form, e, vals))
        self.f.inside -= generic
        if not form:
            return fixed("")
        pure = m.owner.name in PURE or m.name in QUIET
        parts = [v for v in vals if v]
        v = made(out, template_level(form, parts), *parts, safe=False, still=False, calls=not pure)
        if m.owner.name == "Math" and "floor" not in m.name or m.name in ("size", "length", "isEmpty"):
            v.safe = all(p.safe for p in parts)
        if "yes" in m.flags and not getattr(e, "alone", False):
            self.add(f"{v.text};")
            return fixed("true")
        if m.text in ("{0}", "{1}") and len(parts) == 1 and out == parts[0].text:
            v = parts[0]
        if "opt" in m.flags and not nulls:
            return self.from_option(v, e.q, make_q(m.ret, e.sig_env))
        if m.ret and m.ret.name in ("char", "Character"):
            has, wants = "code" in m.flags, "code" in e.q.k.flags
            return v if has == wants else call("charCode" if wants else "charText", v, calls=v.calls)
        if str(m.ret) == "char[]" and "code" in e.q.args[0].k.flags:
            return call("charCodes", v, calls=v.calls)
        return v

    def keep_order(self, form, vals):
        """Puts into variables what the text `form` would compute twice, never, or not in Java's order."""
        uses = [int(p[1] or p[5]) for p in PART.finditer(form) if p[1] or p[5]]
        in_lambda = [int(p[5]) for p in PART.finditer(form) if p[5]]
        need = []
        for k, v in enumerate(vals):
            count = uses.count(k)
            moved = v and v.calls and (uses != sorted(uses) or k in in_lambda)
            if v and (moved or count == 0 and (v.calls or not v.safe) or count > 1 and (v.calls or len(v.text) > 30)):
                need.append(k)
        effects = [n for n in need if vals[n].calls]
        for k, v in enumerate(vals):
            if k in need or v and not v.still and (any(n > k for n in effects) or v.calls and any(n > k for n in need)):
                vals[k] = self.keep(v)

    def at_least(self, e, least):
        """Whether a number is clearly not below `least`, which is 0 or 1."""
        e, known = bare(e), self.t.const(e)
        if known:
            return known.value >= least
        if e.k == "binary" and e.op in ("+", "*", "/"):
            return least == 0 and self.at_least(e.l, 0) and self.at_least(e.r, 0)
        return least == 0 and (hasattr(e, "sig") and e.name in ("size", "length") or getattr(e, "length", False))

    def lambda_arg(self, a):
        """An argument; a lambda inside two generic calls needs a variable with its type."""
        v = self.place(a)
        if a.k == "lambda" and self.f.inside > 1:
            return self.typed(v, self.type_text(a.iface, sure=True))
        return v

    def typed(self, v, kind):
        name = self.fresh()
        self.add(f"{kind} {name} = {v.text};")
        return fixed(name)

    def fill_in(self, form, e, vals):
        """The pieces of the Qxide text of a library call."""
        m, at = e.sig, 0
        for p in PART.finditer(form):
            yield form[at : p.start()]
            at = p.end()
            alone = (p.start() == 0 or form[: p.start()].endswith(("(", ", "))) and form[at : at + 1] in ("", ",", ")")
            if p[1]:
                v, node = vals[int(p[1])], e.args[int(p[1]) - 1] if p[1] != "0" and int(p[1]) <= len(e.args) else e.recv
                param = str(m.params[int(p[1]) - 1] if p[1] != "0" else e.recv.q.ty)
                if param in ("char", "Character"):
                    v = self.char_as(v, node, p[2] == ":text")
                elif param == "char[]" and "code" in node.q.args[0].k.flags:
                    v = call("charTexts", v)
                if p[2] == "!":
                    v = self.solid(v, node.q)
                if p[2] == ":items":
                    v = self.listed(v, node.q, node.to)
                yield v.text if alone else v.at(POST)
            elif p[3]:
                q = e.sig_env[p[4]]
                if p[3] in ("key", "value"):
                    # Qxide does not find the types of `x -> x.key` in a call by itself.
                    kind = f"Function<{self.type_text(e.q.args[0])}, {self.type_text(q)}>"
                    yield self.typed(V(f"x -> x.{p[3]}"), kind).text
                    continue
                yield self.behavior(p[3], q, vals[int(p[5])] if p[5] else None)
            else:
                yield self.type_text(e.sig_env[p[6]])
        yield form[at:]

    def listed(self, v, q, to):
        """A collection as a List whose elements have the type that the library method wants."""
        v = fixed(self.items(v.at(POST), q)) if self.items("", q) else v
        a, b = q.args[0], to.args[0]
        if self.type_text(a) == self.type_text(b):
            return v
        kind = f"Function<{self.type_text(a)}, {self.type_text(b)}>"
        return call("eachAs", v, self.typed(V(f"x -> {self.fit(V('x'), a, b).text}"), kind))

    def char_as(self, v, node, as_text):
        """A character as a String or as its code."""
        if ("code" in node.q.k.flags) != as_text:
            return v
        while node.k == "paren":
            node = node.expr
        if node.k == "lit":
            return fixed(quote(chr(node.value)) if as_text else str(node.value))
        return call("charText" if as_text else "charCode", v)

    def behavior(self, word, q, arg):
        """What Java does with a type inside a library call: compare, show, order."""
        x, y = V("x"), V("y")
        if word == "keys":
            return self.keys(q)
        if word == "zero":
            zero = fixed(self.null_text(q)) if self.optional(q) else self.zero(q)
            if not zero:
                raise Unported("J0201", f"a new array of `{q.ty}` with empty places", self.line)
            return zero.text
        if word == "null":
            return self.null_text(q)
        if word == "isNull":
            return self.function_value(f"x -> {self.is_null(x, q).text}", "Predicate", q)
        if word == "order":
            return self.function_value(self.order(q), "Comparator", q)
        if word == "text":
            return self.function_value(f"x -> {self.as_text(x, q).text}", "Function", q, "String")
        if word == "hash":
            return self.function_value(f"x -> {self.hashed(x, q).text}", "ToIntFunction", q)
        if word == "same2":
            return self.function_value(f"(x, y) -> {self.same(x, q, y, q).text}", "BiPredicate", q, q)
        return self.function_value(f"x -> {self.same(x, q, self.keep(arg), q).text}", "Predicate", q)

    def function_value(self, code, kind, *args):
        if self.f.inside < 2:
            return code
        names = [a if isinstance(a, str) else self.type_text(a) for a in args]
        return self.typed(fixed(code), f"{kind}<{', '.join(names)}>").text

    def from_option(self, v, q, item):
        """The result of a Qxide method that returns an `Option` of an `item`, as the reference Java returns."""
        if item.null:
            return call("orElse", v, fixed(self.null_text(item, sure=False)), calls=v.calls)
        inner = q.sure()
        if self.optional(q):
            return v
        name = self.helper("orNull", inner, "{T}? {name}(Option<{T}> v)", lambda: OR_NULL)
        out = call(name, v, calls=v.calls)
        out.raw = v
        return out

    # Changes through a live view

    def c_removeIf_view(self, e):
        view = bare(e.recv)
        name = {"entrySet": "removeWhere", "keySet": "removeKeys", "values": "removeValues"}[view.name]
        m, gone = self.seq(lambda: self.value(view.recv), lambda: self.place(e.args[0]))
        return call(f"{m.at(POST)}.{name}", gone, calls=True)

    def c_clear_view(self, e):
        view = bare(e.recv)
        parts = self.seq(lambda: self.value(view.recv), *[lambda a=a: self.place(a) for a in view.args])
        return call("removeRange", *parts, calls=True)

    # Methods of every object, enums, and texts

    def c_toString(self, e):
        return self.as_text(self.value(e.recv), e.recv.q.sure(), e.recv)

    def c_String_valueOf(self, e):
        return self.as_text(self.x(e.args[0]), e.args[0].q, e.args[0])

    c_Objects_toString = c_String_valueOf

    def c_hashCode(self, e):
        return self.hashed(self.value(e.recv), e.recv.q.sure())

    def c_hash(self, e):
        return self.hashed(self.place(e.args[0]), e.args[0].to)

    def c_Objects_hash(self, e):
        vals = self.seq(*[lambda a=a: self.x(a) for a in e.args])
        out = fixed("1")
        for v, a in zip(vals, e.args):
            h = self.hashed(v, a.q)
            out = made(f"31 * {out.at(UNARY)} + {h.at(ADD + 1)}", ADD, out, h)
        return out

    def c_equals(self, e):
        a, b = e.recv, e.args[0]
        x, y = self.seq(lambda: self.value(a), lambda: self.x(b))
        m = self.has(a.q, "equals", 1)
        return self.same(x, a.q.sure(), y, b.q) if not m else call(f"{x.at(POST)}.equals", y, calls=True)

    def c_Objects_equals(self, e):
        x, y = self.seq(*[lambda a=a: self.x(a) for a in e.args])
        return self.same(x, e.args[0].q, y, e.args[1].q)

    def c_clone(self, e):
        return call("cloneArray", self.value(e.recv))

    def c_append(self, e):
        sb, v = self.seq(lambda: self.value(e.recv), lambda: self.as_text(self.x(e.args[0]), e.args[0].q))
        return call(f"{sb.at(POST)}.append", v, calls=True)

    def c_insert(self, e):
        at, x = e.args
        sb, i, v = self.seq(lambda: self.value(e.recv), lambda: self.place(at), lambda: self.as_text(self.x(x), x.q))
        return call(f"{sb.at(POST)}.insert", i, v, calls=True)

    def c_enum_name(self, e):
        return self.shown(self.value(e.recv) if e.recv.k != "this" else fixed(self.f.this), e.recv.q.sure())

    def c_enum_ordinal(self, e):
        return self.ordinal(self.value(e.recv), e.recv.q)

    def c_enum_compareTo(self, e):
        a, b = self.seq(lambda: self.value(e.recv), lambda: self.value(e.args[0]))
        x, y = self.ordinal(a, e.recv.q), self.ordinal(b, e.recv.q)
        return made(f"{x.text} - {y.text}", ADD, x, y)

    def c_enum_values(self, e):
        name, names = self.class_names[e.enum.ty], [c.name for c in e.enum.cls.node.constants]
        q = Q(e.enum.ty)
        body = [Code(f"return new {name}[]{{{', '.join(f'{name}.{n}' for n in names)}}};")]
        return call(self.helper("valuesOf", q, "{T}[] {name}()", lambda: body))

    def c_enum_valueOf(self, e):
        name, names = self.class_names[e.enum.ty], [c.name for c in e.enum.cls.node.constants]
        body = [Code(f"if name == {quote(n)}", [Code(f"return {name}.{n};")]) for n in names]
        body.append(Code(f'stop("java.lang.IllegalArgumentException: No enum constant {name}." + name);'))
        body.append(Code("while true", []))
        v = self.value(e.args[0])
        return call(self.helper("named", Q(e.enum.ty), "{T} {name}(String name)", lambda: body), v)

    def c_String_join(self, e):
        sep, *items = self.seq(*[lambda a=a: self.place(a) for a in e.args])
        return text(call(f"{sep.at(POST)}.join", self.packed(items, e.args[1].to)))

    def c_print(self, e, stream="write"):
        if hasattr(e, "format"):
            return call(f"io.{stream}", self.formatted(e), calls=True)
        v = self.as_text(self.x(e.args[0]), e.args[0].q, e.args[0]) if e.args else fixed('""')
        return call(f"io.{stream}{'Line' if e.name == 'println' else ''}", v, calls=True)

    def c_print_err(self, e):
        return self.c_print(e, "writeErr")

    def c_String_format(self, e):
        return self.formatted(e)

    def formatted(self, e):
        """`String.format` with a format that is known here."""
        nodes = e.args[1:]
        vals = self.seq(*[lambda a=a: self.x(a) for a in nodes])
        parts, at, used = [], 0, 0
        for p in FORMAT.finditer(e.format):
            parts.append(text(fixed(quote(e.format[at : p.start()]))))
            at = p.end()
            if p[5] in "n%":
                parts.append(text(fixed('"\\n"' if p[5] == "n" else '"%"')))
                continue
            if p[1] or used >= len(vals):
                raise Unported("J0301", f"the format `{p[0]}`", e.line)
            parts.append(self.format_one(p, vals[used], nodes[used]))
            used += 1
        if "%" in e.format[at:]:
            raise Unported("J0301", f"the format `{e.format}`", e.line)
        parts = [v for v in [*parts, text(fixed(quote(e.format[at:])))] if v.text != '""'] or [text(fixed('""'))]
        return text(made(" + ".join(v.at(ADD + (k > 0)) for k, v in enumerate(parts)), ADD if len(parts) > 1 else POST, *parts))

    def format_one(self, p, v, node):
        flags, width, places, kind, q = p[2], p[3], p[4], p[5], node.q
        name = self.plain(q)
        whole = name in ("byte", "short", "int", "long")
        v = self.solid(v, q) if kind in "dxXfc" else v
        q = q.sure() if kind in "dxXfc" else q
        if kind == "f" and name in ("float", "double") and not set(flags) - set("-0"):
            v = text(call("fixedText", v, fixed(places or "6")))
        elif kind == "d" and whole and not set(flags) - set("-0,"):
            v = text(call("groupedText", v)) if "," in flags else self.as_text(v, q)
        elif kind in "xX" and whole and not set(flags) - set("-0"):
            bits = v if name == "long" else made(f"{v.at(UNARY)} & 0xFFFFFFFFL", BITAND, v)
            v = text(call("bitsText", bits, fixed("4")))
            v = text(call(f"{v.text}.toUpperCase")) if kind == "X" else v
        elif kind in "sbc" and places is None and not set(flags) - set("-") and (kind != "b" or name == "boolean"):
            v = self.as_text(v, q, node)
        else:
            raise Unported("J0301", f"the format `{p[0]}` for `{node.q.ty}`", node.line)
        if width is None:
            return v
        if "0" in flags:
            return text(call("zeroPad", v, fixed(width)))
        if "-" in flags:
            return text(call("padRight", v, fixed(width)))
        return text(call("padLeft", v, fixed(width), fixed('" "')))


OR_NULL = [Code("match v", [Code("Some(x) =>", [Code("return x;")]), Code("None =>", [Code("return null;")])])]


def template_level(template, parts):
    """The precedence of the text of a library call."""
    depth, bare = 0, ""
    for c in PART.sub("a", template):
        depth -= c == ")"
        bare += c if not depth else ""
        depth += c == "("
    for sign, level in (("==", CMP), (">=", CMP), (" & ", BITAND), (" + ", ADD), (" - ", ADD)):
        if sign in bare:
            return level
    return UNARY if template.startswith(("(int) ", "(long) ", "(double) ", "-")) else POST
