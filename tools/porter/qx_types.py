"""Java types in Qxide: how they are written, converted, compared, and shown as text.

A `char` is the String of one character, or its code (an `int`) when the program computes with it.
A boxed number or an enum that can be null is an `Option`; other references that can be null get `?`.
"""

import re

from java_types import NULL, STR, UNBOX, VOID, Q, Ty, Unported, prim, widens
from qx_code import ADD, CMP, POST, UNARY, Code, V, call, ends, fixed, made, quote, text

# Library classes whose Qxide type has another name.
NAMES = {
    "ArrayList": "List", "Set": "HashSet", "LinkedHashSet": "HashSet", "Map": "HashMap", "LinkedHashMap": "HashMap",
    "Map.Entry": "Entry", "Deque": "ArrayDeque", "Queue": "ArrayDeque", "Random": "JavaRandom",
    "UnaryOperator": "Function", "BinaryOperator": "BiFunction", "Map.Keys": "List", "Map.Values": "List",
}
KEYS = {"String": "TextKeys", "int": "IntKeys", "long": "LongKeys", "double": "DoubleKeys", "boolean": "BooleanKeys"}
HASHES = {"long": "longHash", "double": "doubleHash", "float": "floatBits", "boolean": "booleanHash"}


class Types:
    """The part of the lowering (qx_lower.py) that knows how Qxide holds the values of Java."""

    def kind(self, q):
        """`enum`, `record`, `class` or `interface` for a type of the program."""
        c = self.t.classes.get(q.ty.name)
        return c.kind if c else None

    def plain(self, q):
        """The primitive type behind a type, or its own name."""
        return UNBOX.get(q.ty.name, q.ty.name)

    def optional(self, q):
        """Whether a null of this type is `Option.None`."""
        return q.ty.name in UNBOX or self.kind(q) == "enum"

    def type_text(self, q, sure=False):
        t, null = q.ty, q.null and not sure
        name = self.plain(q)
        if name == "char":
            name = "int" if "code" in q.k.flags else "String"
        elif t.name == "[]":
            name = self.type_text(q.args[0]) + "[]"
        elif t in self.t.insts:
            name = self.class_names[t]
        elif t.name in self.t.lib and t.name not in UNBOX and t != STR:
            c = self.t.lib[t.name]
            if c.name in ("Comparable", "Object") or not (c.kind == "interface" or "new" in c.methods or c.supers):
                raise Unported("J0201", f"the type `{t}`", self.line)
            args = [self.type_text(a) for a in q.args]
            name = "PriorityQueue" if "heap" in q.k.flags else NAMES.get(t.name, t.name)
            args *= {"UnaryOperator": 2, "BinaryOperator": 3}.get(t.name, 1)
            name += f"<{', '.join(args)}>" if args else ""
        elif not prim(Ty(name)) and t not in (STR, VOID):
            raise Unported("J0202", t, self.line)
        if null:
            return f"Option<{name}>" if self.optional(q) else name + "?"
        return name

    def word(self, q):
        """A type as part of a name, such as `ListInt`."""
        name = self.type_text(q, sure=True)
        for a, b in (("[]", "Array"), ("Option<", "Optional"), ("?", "OrNull")):
            name = name.replace(a, b)
        name = "".join(p[:1].upper() + p[1:] for p in name.replace("<", " ").replace(">", " ").replace(",", " ").split())
        if q.ty.name in ("char", "Character"):
            name = "CharCode" if "code" in q.k.flags else "Char"
        return ("Optional" if q.null else "") + name

    def zero(self, q):
        """Java's default value of a type, or None if Qxide has none for it."""
        name = self.plain(q)
        if q.null:
            return fixed("Option.None" if self.optional(q) else "null")
        if name == "char":
            return fixed("0" if "code" in q.k.flags else '"\\u0000"')
        if name == "boolean":
            return fixed("false")
        if prim(Ty(name)):
            return fixed({"double": "0.0", "float": "0.0f"}.get(name, "0"))
        if q.ty == STR:
            return fixed('""')
        if self.kind(q) == "enum":
            return fixed(f"{self.class_names[q.ty]}.{self.t.classes[q.ty.name].node.constants[0].name}")
        return None

    # Conversions

    def some(self, v):
        return made(f"Option.Some({v.text})", POST, v)

    def null_text(self, q, sure=None):
        """Java's null; in a generic call Qxide does not find the type of `Option.None` by itself."""
        if not self.optional(q):
            return "null"
        sure = not self.f.inside if sure is None else sure
        return "Option.None" if sure else f"Option<{self.type_text(q, sure=True)}>.None"

    def solid(self, v, q):
        """A value where Java throws when it is null."""
        if not q.null:
            return v
        if v.text == "null" or re.fullmatch(r"Option(<.*>)?\.None", v.text):
            # A field that a constructor has not set yet. Qxide needs to know the type of the null.
            name = self.fresh("none")
            self.add(f"{self.type_text(q)} {name} = {v.text};")
            v = fixed(name)
        if v.raw or self.optional(q):
            out = call("unboxed", v.raw or v)
        else:
            out = made(v.at(POST) + "!", POST, v, safe=False)
        out.calls = v.calls
        return out

    def fit(self, v, a, b, node=None):
        """The value `v` of the type `a` in a place of the type `b`."""
        if a is b or VOID in (a.ty, b.ty):
            return v
        if a.ty == NULL:
            return fixed(self.null_text(b))
        if a.ty.name == "Map.Keys" and b.ty.name == "Set":
            return call("setFrom", fixed(self.keys(b.args[0])), fixed("true"), self.solid(v, a), calls=v.calls)
        x, y = self.plain(a), self.plain(b)
        if prim(Ty(x)) and prim(Ty(y)):
            if a.null and b.null and x == y:
                return v
            v = self.solid(v, a)
            if y == "char" and x != "char":
                v = self.char_of(v, node) if "code" not in b.k.flags else v
            elif x != y and (b.null or y in ("byte", "short") and not widens(Ty(x), Ty(y)) and not v.text.lstrip("-").isdigit()):
                # Qxide turns only a literal into a smaller type by itself, Java any constant.
                v = made(f"({y}) {v.at(UNARY)}", UNARY, v)
            return self.some(v) if b.null else v
        if self.optional(b) and b.null and not a.null:
            return self.some(v)
        if a.null and not b.null:
            return self.solid(v, a)
        if self.kind(a) == self.kind(b) == "interface" and a.ty != b.ty:
            return self.down_cast(v, a, b)
        return v

    def char_of(self, v, node):
        """A character that is written as a number."""
        while node is not None and node.k == "paren":
            node = node.expr
        if node is not None and node.k == "lit" and isinstance(node.value, int):
            return fixed(quote(chr(node.value)))
        return call("charText", v)

    def down_cast(self, v, a, b):
        """`(B) v`, where a null stays null."""
        name = self.type_text(b, sure=True)
        if not a.null:
            return made(f"({name}) {v.at(UNARY)}", UNARY, v, safe=False)
        v, out = self.keep(v), self.fresh()
        self.add(f"{name}? {out} = null;")
        self.f.out.append(Code(f"if {v.text} != null", [Code(f"{out} = ({name}) {v.at(POST)};")]))
        return V(out, vars=[out], still=True, safe=True)

    # Functions for a type, written when they are first needed

    def shape(self, q):
        """What tells types apart that Qxide writes alike, such as the codes of characters and numbers."""
        name = self.plain(q) if self.plain(q) in ("char", "Map.Keys") else ""
        return name, *[self.shape(a) for a in q.args]

    def helper(self, kind, q, head, body):
        """The name of the function `kind` for a type. `head` and `body` say how to write it."""
        key = (kind, self.type_text(q), self.shape(q))
        if key not in self.helpers:
            name = self.helpers[key] = self.top(kind + self.word(q))
            args = head.format(T=self.type_text(q), name=name)
            self.nested_function(lambda: self.functions.append(Code(args, self.block_of(body))))
        return self.helpers[key]

    def shown(self, v, q, node=None):
        """A value as Java shows it in a text. Numbers stay numbers: `+` turns them into text."""
        name = self.plain(q)
        if q.ty == STR:
            return text(call("textOrNull", v) if q.null else v)
        if q.ty == NULL:
            return text(fixed('"null"'))
        if not q.null:
            if name == "char":
                return text(call("charText", v) if "code" in q.k.flags else v)
            if name in ("double", "float"):
                return text(call(name + "Text", v))
            if prim(Ty(name)):
                return v
            if q.ty.name == "StringBuilder":
                return text(call(f"{v.at(POST)}.toString", calls=v.calls))
            if self.kind(q) and self.kind(q) != "enum":
                self.require(q, "toString")
                return text(call(f"{v.at(POST)}.toString", calls=True))
        out = call(self.helper("text", q, "String {name}({T} v)", lambda: self.text_body(q)), v, calls=v.calls)
        return text(out)

    def as_text(self, v, q, node=None):
        """A value as a String."""
        v = self.shown(v, q, node)
        return v if v.is_text else text(made('"" + ' + v.at(ADD + 1), ADD, v))

    def text_body(self, q):
        """The body of a function that shows `v`."""
        v = V("v")
        if q.null:
            sure = q.sure()
            if self.optional(q):
                some = Code("Some(x) =>", [Code(f"return {self.as_text(V('x'), sure).text};")])
                return [Code("match v", [some, Code("None =>", [Code('return "null";')])])]
            return [Code("if v == null", [Code('return "null";')]), Code(f"return {self.as_text(v, sure).text};")]
        if self.kind(q) == "enum":
            names = [c.name for c in self.t.classes[q.ty.name].node.constants]
            return [Code("match v", [Code(f"{n} =>", [Code(f"return {quote(n)};")]) for n in names])]
        name = self.type_text(q).partition("<")[0]
        inner = [f"x -> {self.as_text(V('x'), a).text}" for a in q.args]
        if name == "Entry":
            key, value = (self.as_text(V(f"v.{f}"), a) for f, a in zip(("key", "value"), q.args))
            return [Code(f'return {key.at(ADD)} + "=" + {value.at(ADD + 1)};')]
        if name == "HashMap":
            return [Code(f"return mapText(v, {inner[0]}, {inner[1]});")]
        if name in ("List", "HashSet", "ArrayDeque", "PriorityQueue"):
            return [Code(f"return listText({self.items('v', q)}, {inner[0]});")]
        raise Unported("J0201", f"the text of a value of the type `{q.ty}`", self.line)

    def items(self, v, q):
        """A collection as a List."""
        return v if self.type_text(q, sure=True).startswith("List") else f"{v}.items()"

    def same(self, a, p, b, q):
        """`a.equals(b)` for values of the types `p` and `q`, where nulls are equal."""
        if p.ty == NULL or q.ty == NULL:
            v, r = (b, q) if p.ty == NULL else (a, p)
            return self.is_null(v, r)
        if p.ty == STR or (prim(p.ty) and p.ty.name not in ("double", "float")):
            if not (q.null and self.optional(q)):
                return self.compared("==", a, b)
        place = p if p.null else q
        if "Map.Keys" in (p.ty.name, q.ty.name):
            place = Q(Ty("Set", p.ty.args), p.args)
            if p.null or q.null:
                place.n.set()
            a, b = self.fit(a, p, place), self.fit(b, q, place)
        if self.optional(p) or self.optional(q):
            place = p if self.optional(p) else q
            wide = Q(place.ty, place.args)
            wide.k = place.k
            if p.null or q.null:
                wide.n.set()
            a, b, place = self.fit(a, p, wide), self.fit(b, q, wide), wide
            if not wide.null and prim(Ty(self.plain(wide))) and self.plain(wide) not in ("double", "float"):
                return self.compared("==", a, b)
        name = self.helper("same", place, "boolean {name}({T} a, {T} b)", lambda: self.same_body(place))
        return call(name, a, b, calls=True)

    def same_body(self, q):
        a, b, name = V("a"), V("b"), self.plain(q)
        if q.null and self.optional(q):
            sure = q.sure()
            inner = [Code("Some(y) =>", [Code(f"return {self.same(V('x'), sure, V('y'), sure).text};")])]
            inner += [Code("None =>", [Code("return false;")])]
            none = [Code("return isNull(b);")]
            return [Code("match a", [Code("Some(x) =>", [Code("match b", inner)]), Code("None =>", none)])]
        if q.null:
            return [
                Code("if a == null || b == null", [Code("return a == null && b == null;")]),
                Code(f"return {self.same(a, q.sure(), b, q.sure()).text};"),
            ]
        if name in ("double", "float"):
            bits = "doubleBits" if name == "double" else "floatBits"
            return [Code(f"return {bits}(a) == {bits}(b);")]
        if self.kind(q) == "enum":
            return [Code(f"return {self.ordinal(a, q).text} == {self.ordinal(b, q).text};")]
        if self.kind(q):
            if not self.has(q, "equals", 1) and self.kind(q) != "record":
                # Qxide has no `equals` that every object has, so this asks for each class that does.
                own = [s for s in self.below(q) if s.kind == "record" or "equals" in s.methods]
                top = [s for s in own if not any(c in own for c in list(s.chain())[1:])]
                out = []
                for s in top:
                    self.require(Q(s.ty), "equals")
                    test = Code(f"return b instanceof {self.class_names[s.ty]} y && x.equals(y);")
                    out.append(Code(f"if a instanceof {self.class_names[s.ty]} x", [test]))
                return [*out, Code("return a == b;")]
            self.require(q, "equals")
            return [Code("return a.equals(b);")]
        name = self.type_text(q).partition("<")[0]
        if name == "HashSet":
            return [Code("return a.size() == b.size() && a.containsAll(b.items());")]
        if name == "Entry":
            tests = [self.same(V(f"a.{f}"), x, V(f"b.{f}"), x).at(CMP) for f, x in zip(("key", "value"), q.args)]
            return [Code(f"return {' && '.join(tests)};")]
        if name in ("List", "HashMap") and q.ty.name != "Map.Values":
            item = self.same(V("x"), q.args[-1], V("y"), q.args[-1]).text
            args = "a, b" if name == "HashMap" else "a.toArray(), b.toArray()"
            return [Code(f"return same{'Maps' if name == 'HashMap' else 'Items'}({args}, (x, y) -> {item});")]
        raise Unported("J0201", f"`equals` of `{q.ty}`", self.line)

    def is_null(self, v, q):
        if v.raw or self.optional(q):
            out = call("isNull", v.raw or v) if q.null else fixed("false")
            out.no, out.safe = "true" if out.text == "false" else "!" + out.text, v.safe
            return out
        return self.compared("==", v, fixed("null"))

    def compared(self, op, a, b, exact=True):
        """A comparison; `exact` when no NaN can make its opposite false too."""
        opposite = {"==": "!=", "!=": "==", "<": ">=", ">=": "<", ">": "<=", "<=": ">"}[op]
        # Java readers expect parentheses around bit operations here.
        x, y = (f"({v.text})" if v.op or v.prec <= CMP else v.text for v in (a, b))
        out = made(f"{x} {op} {y}", CMP, a, b)
        out.no = f"{x} {opposite} {y}" if exact else None
        return out

    def ordinal(self, v, q):
        def body():
            names = [c.name for c in self.t.classes[q.ty.name].node.constants]
            return [Code("match v", [Code(f"{n} =>", [Code(f"return {k};")]) for k, n in enumerate(names)])]

        return call(self.helper("ordinalOf", q.sure(), "int {name}({T} v)", body), v)

    def hashed(self, v, q):
        """`v.hashCode()`"""
        name = self.plain(q)
        if q.null or q.ty.name in self.t.lib and q.ty != STR and q.ty.name not in UNBOX:
            return call(self.helper("hashOf", q, "int {name}({T} v)", lambda: self.hash_body(q)), v, calls=True)
        if q.ty == STR:
            return call("textHash", v)
        if name == "char":
            return v if "code" in q.k.flags else call("charCode", v)
        if name in HASHES:
            return call(HASHES[name], v)
        if prim(Ty(name)):
            return v
        if self.kind(q) == "enum":
            self.report("J0403", f"the hash code of `{q.ty}`, an enum")
            return self.ordinal(v, q)
        if self.kind(q) == "record" or self.has(q, "hashCode", 0):
            self.require(q, "hashCode")
            return call(f"{v.at(POST)}.hashCode", calls=True)
        raise Unported("J0201", f"the hash code of `{q.ty}`, which has no `hashCode`", self.line)

    def hash_body(self, q):
        if q.null:
            sure = q.sure()
            if self.optional(q):
                some = Code("Some(x) =>", [Code(f"return {self.hashed(V('x'), sure).text};")])
                return [Code("match v", [some, Code("None =>", [Code("return 0;")])])]
            return [Code("if v == null", [Code("return 0;")]), Code(f"return {self.hashed(V('v'), sure).text};")]
        name = self.type_text(q).partition("<")[0]
        if name in ("Entry", "HashMap"):
            of = "v" if name == "Entry" else "x"
            key, value = (self.hashed(V(f"{of}.{f}"), a) for f, a in zip(("key", "value"), q.args))
            both = f"({key.text}) ^ ({value.text})"
            return [Code(f"return {both};" if name == "Entry" else f"return setHash(v.entrySet(), x -> {both});")]
        if name in ("List", "HashSet") and q.ty.name != "Map.Values":
            item = self.hashed(V("x"), q.args[0]).text
            if q.ty.name == "Map.Keys" or name == "HashSet":
                return [Code(f"return setHash({self.items('v', q)}, x -> {item});")]
            return [Code(f"return itemsHash(v.toArray(), x -> {item});")]
        raise Unported("J0201", f"the hash code of `{q.ty}`", self.line)

    def keys(self, q):
        """The object that gives a map the hash codes and the equality of its keys."""
        name = self.type_text(q)
        if name in KEYS:
            return f"new {KEYS[name]}()"
        key = ("keys", name, self.shape(q))
        if key not in self.helpers:
            cls = self.helpers[key] = self.top(self.word(q) + "Keys", upper=True)

            def write():
                hashed = self.block_of(lambda: [Code(f"return {self.hashed(V('key'), q).text};")])
                same = self.block_of(lambda: [Code(f"return {self.same(V('a'), q, V('b'), q).text};")])
                body = [Code(f"int hash({name} key)", hashed), Code(f"boolean same({name} a, {name} b)", same)]
                self.functions.append(Code(f"class {cls} implements Keys<{name}>", body))

            self.nested_function(write)
        return f"new {self.helpers[key]}()"

    def order(self, q):
        """The natural order of a type, as a lambda for `Comparator`. It stops at a null, as Java does."""
        name, a, b = self.plain(q), self.solid(V("a"), q), self.solid(V("b"), q)
        if q.ty == STR or (name == "char" and "code" not in q.k.flags):
            return f"(a, b) -> compareText({a.text}, {b.text})"
        if self.kind(q) == "enum":
            return f"(a, b) -> {self.ordinal(a, q.sure()).text} - {self.ordinal(b, q.sure()).text}"
        if prim(Ty(name)):
            word = {"long": "Longs", "double": "Doubles", "float": "Doubles"}.get(name, "Ints")
            return f"(a, b) -> compare{word}({a.text}, {b.text})"
        m = self.has(q, "compareTo", 1)
        if not m:
            raise Unported("J0201", f"the natural order of `{q.ty}`", self.line)
        return f"(a, b) -> {a.at(POST)}.{self.method_names[m.root()]}({b.text})"

    # Methods that every object has

    def has(self, q, name, count):
        """The method of the program that a call on the type `q` finds."""
        i = self.t.insts.get(q.ty)
        for c in [i, *i.above()] if i else []:
            for m in c.methods.get(name, []):
                if len(m.params) == count and not m.static:
                    return m
        return None

    def below(self, q):
        """The classes that extend or implement a type of the program."""
        out, todo = [], list(self.t.insts[q.ty].subs)
        while todo:
            out.append(todo.pop())
            todo += out[-1].subs
        return out

    def require(self, q, name):
        """Gives the class or interface a `toString`, `equals` or `hashCode` that can be called."""
        i = self.t.insts[q.ty]
        if self.has(q, name, name == "equals") or any((c, name) in self.extra for c in i.chain()):
            return
        self.extra.append((i, name))
        if name == "toString" and i.kind == "class":
            self.report("J0409", i.ty)
        for s in i.subs if i.kind == "interface" else []:
            self.require(Q(s.ty), name)

    def extra_method(self, i, name):
        """The method that Java gives a class or record that does not write it."""
        cls, fields = self.class_names[i.ty], [f for c in i.chain() for f in c.fields.values() if not f.static]
        head = {"toString": "String toString()", "hashCode": "int hashCode()", "equals": f"boolean equals({cls}? other)"}
        if i.kind == "interface":
            return Code(head[name] + ";")

        def body():
            read = [(f"this.{self.field_names[f]}", f.q) for f in fields]
            if name == "toString" and i.kind == "record":
                parts, lead = [], f"{i.cls.name.rpartition('.')[2]}["
                for (x, q), f in zip(read, fields):
                    parts += [quote(f"{lead}{f.name}="), self.shown(V(x), q).at(ADD + 1)]
                    lead = ", "
                return [Code(f"return {' + '.join([*parts, quote(']')] if parts else [quote(lead + ']')])};")]
            if name == "toString":
                return [Code(f"return {quote(i.cls.name.rpartition('.')[2] + '@0')};")]
            if name == "hashCode":
                out = "0"
                for x, q in read:
                    h = self.hashed(V(x), q).at(ADD + 1)
                    out = h if out == "0" else f"31 * {out if out.isidentifier() else f'({out})'} + {h}"
                return [Code(f"return {out};")]
            tests = [self.same(V(x), q, V(x.replace("this", "other", 1)), q).at(CMP) for x, q in read]
            return [Code("if other == null", [Code("return false;")]), Code(f"return {' && '.join(tests) or 'true'};")]

        return Code(head[name], self.block_of(body))


def closed(codes):
    """The body of a function that returns a value, with an end that Qxide accepts."""
    return codes if ends(codes) else [*codes, Code("while true", [])]
