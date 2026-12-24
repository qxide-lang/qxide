"""Turns a checked Java program into Qxide: names, classes, constructors, enums and static fields.

A constructor becomes a function that computes the fields and then makes the object. When the Java
constructor lets go of `this` before its end, the object is made at that point and filled in after.
Static fields that are not constants live in one object, `g`, which is passed to what uses them.
"""

import math

from java_const import REAL, decimal
from java_ctors import all_fields, lets_go, nested, ready, steps
from java_front import N, walk
from java_types import STR, UNBOX, VOID, Diag, Unported
from qx_calls import Calls
from qx_code import FUNCTIONS, MUL, POST, TYPES, WORDS, Code, V, call, fixed, lower_first, made, quote, upper_first
from qx_exprs import Exprs
from qx_stmts import Stmts
from qx_types import Types, closed

# What Qxide computes outside of functions exactly as Java does.
COMPUTED = ("lit", "paren", "unary", "binary", "name", "select")


class Fn:
    """What is known while one function is written."""

    def __init__(self, this, g):
        self.this, self.g = this, g
        self.out, self.log, self.notes, self.used = [], [], [], set()
        self.names, self.alias, self.late = {}, {}, set()
        self.frames, self.sinks, self.maker, self.ret = [], [], None, None
        self.inside, self.inlined = 0, False


class Maker:
    """The fields of an object that does not exist yet. The `loose` ones are local variables."""

    def __init__(self, low, fields, loose):
        self.fields, self.made, self.loose, self.empty = fields, False, {}, set()
        self.values = {f: low.constant(f) for f in fields if ready(f)}
        for f in [f for f in fields if f in loose]:
            zero, kind = low.zero(f.q), low.type_text(f.q)
            name = self.loose[f] = low.fresh(f.name)
            low.add(f"{kind} {name} = {zero.text};" if zero else f"{kind}? {name} = null;")
            if not zero:
                self.empty.add(f)

    def read(self, low, f):
        if f in self.loose:
            v = V(self.loose[f], vars=[f], still=True, safe=True)
            return made(v.text + "!", POST, v) if f in self.empty else v
        return self.values.get(f) or low.zero(f.q) or fixed("null")

    def store(self, low, f, v):
        if f in self.loose:
            low.add(f"{self.loose[f]} = {v.text};")
            low.f.log.append(f)
        else:
            simple = v.still and not v.vars
            self.values[f] = v if simple else low.keep(v, low.type_text(f.q), low.fresh(f.name))


class Lower(Types, Exprs, Calls, Stmts):
    def __init__(self, typer, statics, main, file, runtime_names):
        self.t, self.statics, self.main, self.file, self.line = typer, statics, main, file, 0
        self.taken = WORDS | FUNCTIONS | TYPES | set(runtime_names)
        self.helpers, self.functions, self.extra, self.forms, self.decls = {}, [], [], {}, []
        self.class_names, self.method_names, self.field_names = {}, {}, {}
        self.function_names, self.const_names, self.ctor_names = {}, {}, {}
        self.idents = {n.name for c in typer.classes.values() for n in walk(c.node) if isinstance(getattr(n, "name", None), str)}
        self.g = "g" if "g" not in self.idents else "statics"
        self.f = Fn(None, self.g)
        self.insts = list(typer.insts.values())
        self.name_all()
        self.knots, self.early = {}, set()
        self.insts = self.ordered(self.insts)

    def report(self, code, detail):
        self.t.report(code, detail, self.line)

    # Order

    def ordered(self, insts):
        """The classes in an order that Qxide accepts.

        Qxide takes the field `B? b;` only when it has already seen the class `B`, or is looking at it.
        A class that comes before its parents makes Qxide look at them too, so a parent can hold its
        child. When two classes need each other in another way, one of the fields (a knot) has an
        empty interface as its type, which can come later.
        """
        out, state, names, members = [], {}, {}, set(insts)

        def needs(i):
            for f in i.fields.values():
                for q in [q for q in f.q.parts() if q.null]:
                    c = self.t.insts.get(q.ty)
                    if q.ty.name in self.t.lib:
                        self.early.add(self.type_text(q, sure=True).partition("<")[0])
                    elif c and c.kind in ("class", "record") and not f.static:
                        yield c, f, q

        def visit(i):
            for p in reversed([p for p in i.chain() if p in members and p is not i]):
                if p not in state:
                    visit(p)
            if i in state:
                return
            line = [i]
            for c, _, _ in needs(i):
                more = [x for x in c.chain() if x in members and x not in state]
                if len(more) > 1 and i in more and not any(n[0] in more[1:] for x in more for n in needs(x)):
                    line = more
                    break
            state.update(dict.fromkeys(line, "open"))
            for c, f, q in [n for x in line for n in needs(x)]:
                if c is line[0] or state.get(c) == "done":
                    continue
                if not any(state.get(p) == "open" for p in c.chain()):
                    visit(c)
                elif q is f.q:
                    names[c] = names.get(c) or self.top("Any" + self.class_names[c.ty], upper=True)
                    self.knots[f] = names[c]
                else:
                    f.node.unported = Diag("J0201", f.node.line, f"`{f.name}` and `{c.ty}` need each other")
            state.update(dict.fromkeys(line, "done"))
            out.extend(line)

        for i in insts:
            if i not in state:
                visit(i)
        self.knot_names = names
        return out

    def untied(self, v, f):
        """The value of a field; one that is a knot gets its real class back."""
        if f not in self.knots:
            return v
        body = [Code("if v == null", [Code("return null;")]), Code(f"return ({self.type_text(f.q, sure=True)}) v;")]
        name = self.helper("as", f.q, "{T} {name}(" + self.knots[f] + "? v)", lambda: body)
        out = call(name, v, calls=v.calls)
        out.vars, out.safe = v.vars, v.safe
        return out

    # Names

    def top(self, base, upper=False):
        """A new name for a class, function or constant."""
        base = (upper_first if upper else lower_first)(base) if not base.isupper() else base
        name, n = base, 2
        while name in self.taken:
            name, n = f"{base}{n}", n + 1
        self.taken.add(name)
        return name

    def ty_word(self, t):
        if t.name == "[]":
            return self.ty_word(t.args[0]) + "Array"
        return upper_first(UNBOX.get(t.name, t.name).replace(".", "")) + "".join(map(self.ty_word, t.args))

    def overload(self, m, others):
        """The end of the name of a method that has others of the same Java name."""
        return "".join(self.ty_word(p.ty) for p in m.params) if len(others) > 1 else ""

    def name_all(self):
        methods = [(i, name, m) for i in self.insts for name, ms in i.methods.items() for m in ms]
        self.roots_with_family = {m.family and m.root() for _, _, m in methods}
        for i in self.insts:
            self.class_names[i.ty] = self.top(self.ty_word(i.ty), upper=True)
        crowded = set()
        for i in self.insts:
            seen = {}
            for c in [i, *i.above()]:
                for name, ms in c.methods.items():
                    seen.setdefault(name, set()).update(m.root() for m in ms if not m.static)
            crowded |= {r for roots in seen.values() if len(roots) > 1 for r in roots}
        for i, name, m in methods:
            if m.static or i.kind == "enum":
                base = m.name if i is self.main or i.kind == "enum" and False else self.class_names[i.ty] + upper_first(m.name)
                same = [o for ms in i.methods.values() for o in ms if o.name == m.name]
                word = "".join(map(self.ty_word, m.targs)) if m.targs else self.overload(m, same)
                self.function_names[m] = self.top(base + word) if m.name != "main" or i is not self.main else "main"
            elif m.root() not in self.method_names:
                root = m.root()
                word = "".join(self.ty_word(p.ty) for p in root.params) if root in crowded else ""
                word = word or "".join(map(self.ty_word, m.targs))
                if root in crowded and "private" in root.node.mods:
                    # Qxide would override it with the method of the same name in a subclass.
                    word += "In" + self.class_names[root.owner.ty]
                self.method_names[root] = m.name + word + ("_" if m.name + word in WORDS else "")
        shown = {self.method_names[m.root()] for _, _, m in methods if m.root() in self.method_names and (not m.accessor or self.is_method(m))}
        statics = set()
        for i in self.insts:
            for f in i.fields.values():
                long = self.class_names[i.ty] + upper_first(f.name)
                if f.constant:
                    self.const_names[f] = self.top(f.name if f.name not in self.taken else long)
                elif f.static:
                    self.field_names[f] = f.name if f.name not in statics | WORDS else lower_first(long)
                    statics.add(self.field_names[f])
                else:
                    hidden = any(f.name in c.fields for c in list(i.chain())[1:])
                    self.field_names[f] = lower_first(long) if hidden else f.name + "_" * (f.name in WORDS or f.name in shown)
                    if f.early:
                        self.const_names[f] = self.top(lower_first(long))
            for m in i.ctors:
                word = self.overload(m, i.ctors)
                self.ctor_names[i, m] = self.top(f"new{self.class_names[i.ty]}{word}")
        self.not_local = {*self.const_names.values(), self.g, "self"}

    # Functions

    def nested_function(self, run, this=None):
        """Runs `run` for a function of its own."""
        old, self.f = (self.f, self.line), Fn(this, self.g)
        try:
            return run()
        finally:
            self.f, self.line = old

    def block_of(self, body, ret=None):
        """The lines that `body` adds or returns, outside the loops around it."""
        f = self.f
        old = f.out, f.frames, f.sinks, f.ret, f.maker
        f.out, f.frames, f.sinks, f.ret = [], [], [], ret
        f.maker = f.maker if f.maker and not f.maker.made else None
        try:
            more = body()
            codes = f.out + (more if isinstance(more, list) else [])
            return closed(codes) if ret is not None and ret.ty != VOID else codes
        finally:
            f.out, f.frames, f.sinks, f.ret, f.maker = old

    def params(self, m, *first):
        extra = [f"Statics {self.g}"] if self.statics.uses(m) else []
        return ", ".join([*extra, *first, *(f"{self.type_text(v.q)} {self.declare(v)}" for v in m.vars)])

    def method(self, m, name, this, *first):
        """A method or function with the body of `m`."""

        def run():
            self.line = m.node.line
            self.comments(m.node)
            notes, self.f.out = self.f.out, []
            head = f"{self.type_text(m.root().ret if not m.static else m.ret)} {name}({self.params(m, *first)})"
            if m.owner.kind == "interface" and not m.static:
                # A default method is a method of each class that does not write its own.
                return [*notes, Code(head + ";", line=m.node.line)]
            text = quote(f"java.lang.AbstractMethodError: {m.owner.ty}.{m.name}")
            stop = [Code(f"stop({text});")]
            body = self.block_of((lambda: stop) if m.body is None else (lambda: self.stmts(m.body.stmts)), m.ret)
            return [*notes, Code(head, body, line=m.node.line)]

        try:
            return self.nested_function(run, this)
        except Unported as e:
            return self.failed(e.diag)

    def failed(self, d):
        """A function that says what is missing, in the place of a member that was not ported."""
        body = self.sub(lambda: self.marker(d))[0]
        return [Code(f"void {self.top('missing')}()", body, line=d.line)]

    # Objects

    def ctor_form(self, i, m):
        """The parts of `new` when a constructor only passes its parameters on, else None."""
        if (i, m) not in self.forms:
            self.forms[i, m] = None
            try:
                self.forms[i, m] = self.nested_function(lambda: self.constructor(i, m))
            except Unported as e:
                self.functions += self.failed(e.diag)
        return self.forms[i, m]

    def constructor(self, i, m):
        self.line = m.node.line
        if hasattr(m.node, "unported"):
            d = m.node.unported
            raise Unported(d.code, d.detail, d.line)
        self.comments(m.node)
        notes, self.f.out = self.f.out, []
        cls, fields, todo = self.class_names[i.ty], all_fields(i), steps(i, m)
        params = self.params(m)
        for v in [v for v in m.vars if not v.writes]:
            self.f.alias[v] = fixed(self.f.names[v])
        self.f.this = "self"
        maker = self.f.maker = Maker(self, fields, nested(todo))
        for s in todo:
            if not maker.made and lets_go(s):
                self.add(f"{cls} self = new {cls}({self.values(maker)});")
                maker.made = True
            self.step(s)
        if maker.made:
            self.add("return self;")
        else:
            given = [self.f.alias.get(v) for v in m.vars]
            parts = [given.index(x) if x in given else x for x in (maker.values.get(f) for f in fields)]
            used = [p for p in parts if isinstance(p, int)]
            if not self.f.out and None not in parts and used == list(range(len(given))) and not self.statics.uses(m):
                return parts
            self.add(f"return new {cls}({self.values(maker)});")
        body = self.f.out if self.f.out[-1].text.startswith("return") else closed(self.f.out)
        self.functions += [*notes, Code(f"{cls} {self.ctor_names[i, m]}({params})", body, line=m.node.line)]
        return None

    def values(self, maker):
        return ", ".join(maker.read(self, f).text for f in maker.fields)

    def constant(self, f):
        """The value of a constant field, as the program computes it if Qxide can do the same.

        Qxide 0.9 computes numbers and conditions outside of functions, and no texts with numbers.
        """
        e, kind = f.init, f.value.type

        def computed(n):
            top = getattr(n, "field", None) in (None, *self.const_names)
            return n.k in COMPUTED and top and not (hasattr(n, "q") and n.q.ty == STR)

        plain = kind not in ("char", "String") and not hasattr(e, "unported") and all(map(computed, walk(e)))
        if e.k != "lit" and not plain:
            v = f.value.value
            if kind in REAL:
                if not math.isfinite(v):
                    a, b = ("0.0", "0.0") if math.isnan(v) else ("1.0" if v > 0 else "-1.0", "0.0")
                    return made(" / ".join(x + "f" * (kind == "float") for x in (a, b)), MUL)
                v = decimal(v, kind).lower()
            # Java has no literals of the smaller types.
            e = N("lit", f.node.line, type="int" if kind in ("byte", "short") else kind, value=v)
            e.q = f.q.sure()
        return self.place(e, f.q)

    def step(self, s):
        """One step of a constructor or of the start of the static fields."""
        maker = self.f.maker
        if s.kind == "stmt":
            self.stmt(s.node)
        elif s.kind == "init" and s.node.init is not None and not ready(s.node):
            f = s.node
            self.line = f.node.line
            if hasattr(f.init, "unported"):
                d = f.init.unported
                raise Unported(d.code, d.detail, d.line)
            v = self.place(f.init, f.q)
            if maker.made:
                self.add(f"{self.f.g if f.static else self.f.this}.{self.field_names[f]} = {v.text};")
            else:
                maker.store(self, f, v)
        elif s.kind == "args":
            vals = []
            if s.node is not None:
                run, pack = self.arguments(s.node)
                vals = pack(self.seq(*run))
            self.f.inlined = True
            for v, x in zip(s.method.vars, vals):
                if v.writes:
                    self.add(f"{self.type_text(v.q)} {self.declare(v)} = {x.text};")
                else:
                    self.f.alias[v] = self.keep(x)

    def enum_field(self, f):
        """The function that gives the field `f` of an enum constant."""
        i = f.owner
        if ("field", f) not in self.helpers:
            name = self.helpers["field", f] = self.top(self.class_names[i.ty] + upper_first(f.name))
            arms = []
            for c in i.cls.node.constants:

                def run(c=c):
                    self.f.maker = maker = Maker(self, all_fields(i), nested(steps(i, c.ctor)))
                    run_args, pack = self.arguments(c)
                    for v, x in zip(c.ctor.vars, pack(self.seq(*run_args))):
                        self.f.alias[v] = x
                    for s in steps(i, c.ctor):
                        self.step(s)
                    v = maker.read(self, f)
                    if self.f.out or not v.still or f.writes > len(i.ctors):
                        raise Unported("J0201", f"the field `{f.name}` of an enum, which is not a constant", c.line)
                    return v

                arms.append(Code(f"{c.name} =>", [Code(f"return {self.nested_function(run).text};")]))
            head = f"{self.type_text(f.q)} {name}({self.class_names[i.ty]} self)"
            self.functions.append(Code(head, [Code("match self", arms)]))
        return self.helpers["field", f]

    # The program

    def class_code(self, i):
        """The declaration of a class, and the functions that go with it."""
        d, name = i.cls.node, self.class_names[i.ty]
        self.comments(d)
        lead, self.f.out = self.f.out, []
        if i.kind == "enum":
            out = [Code(f"enum {name} {{ {', '.join(c.name for c in d.constants)} }}", line=d.line)]
        else:
            ifaces = [self.class_names[a.ty] for a in i.above() if a.kind == "interface"]
            ifaces += [self.type_text(q, sure=True) for q in i.lib if q.ty.name != "Comparable"]
            if i in self.knot_names:
                ifaces.append(self.knot_names[i])
                lead.insert(0, Code(f"interface {self.knot_names[i]}", []))
            parent = f" extends {self.class_names[i.parent.ty]}" if i.parent else ""
            head = f"{i.kind if i.kind == 'interface' else 'class'} {name}{parent}"
            head += f" implements {', '.join(ifaces)}" if ifaces and i.kind != "interface" else ""
            body = []
            for f in [f for f in i.fields.values() if not f.static]:
                self.comments(f.node)
                if hasattr(f.node, "unported"):
                    d = f.node.unported
                    raise Unported(d.code, d.detail, d.line)
                kind = f"{self.knots[f]}?" if f in self.knots else self.type_text(f.q)
                body += self.f.out + [Code(f"{kind} {self.field_names[f]};", line=f.node.line)]
                self.f.out = []
            shown = [i, *(a for a in i.above() if i.kind == "interface")]
            for m in [m for c in shown for ms in c.methods.values() for m in ms if not m.static]:
                if not m.accessor or self.is_method(m):
                    body += self.method(m, self.method_names[m.root()], "this")
            out = [Code(head, body, line=d.line)]
            self.bodies[i] = body
        whole = i.kind in ("class", "record", "interface") and i is self.main and not self.bodies[i]
        self.decls += [] if whole or i.shared else lead + out
        for m in [m for ms in i.methods.values() for m in ms]:
            if m.static and self.function_names[m] != "main":
                self.decls += self.method(m, self.function_names[m], None)
            elif i.kind == "enum" and not m.static:
                self.decls += self.method(m, self.function_names[m], "self", f"{name} self")

    def program(self):
        """The top-level items of the output, in order."""
        self.bodies, main = {}, None
        for i in self.insts:
            for f in [f for f in i.fields.values() if f in self.const_names]:
                self.comments(f.node)
                self.decls += self.f.out
                self.f.out, self.line = [], f.node.line
                v = self.constant(f)
                kind = self.type_text(f.q, sure=True)
                self.decls.append(Code(f"final {kind} {self.const_names[f]} = {v.text};", line=f.node.line))
        for i in self.insts:
            try:
                self.class_code(i)
            except Unported as e:
                self.decls += self.failed(e.diag)
            for m in i.ctors if not i.abstract and i.kind != "enum" and not i.cls.tparams else []:
                self.ctor_form(i, m)
            main = next((m for m in i.methods.get("main", []) if i is self.main), main)
        for n in [n for c in self.t.classes.values() for n in [c.node, *c.node.members] if hasattr(n, "unported")]:
            if n.k != "ctor":
                self.decls += self.failed(n.unported)
        if self.statics.fields:
            self.nested_function(self.static_code)
        if main:
            self.functions += self.nested_function(lambda: self.main_code(main))
        for i, name in self.extra:
            self.bodies[i].append(self.nested_function(lambda i=i, name=name: self.extra_method(i, name), "this"))
        return self.decls + self.functions

    def static_code(self):
        """The class of the static fields, and the function that makes its object."""
        fields, todo = self.statics.fields, self.statics.steps
        maker = self.f.maker = Maker(self, fields, nested(todo))
        for s in todo:
            if not maker.made and self.statics.escapes(s):
                self.add(f"Statics {self.g} = new Statics({self.values(maker)});")
                maker.made = True
            self.step(s)
        self.add(f"return {self.g};" if maker.made else f"return new Statics({self.values(maker)});")
        body = [Code(f"{self.type_text(f.q)} {self.field_names[f]};", line=f.node.line) for f in fields]
        self.decls.append(Code("class Statics", body))
        self.decls.append(Code("Statics newStatics()", self.f.out))

    def main_code(self, m):
        self.comments(m.node)
        notes, self.f.out = self.f.out, []
        if self.statics.fields:
            self.add(f"Statics {self.g} = newStatics();")
        for v in m.vars:
            name = self.declare(v)
            if v.reads:
                self.add(f"{self.type_text(v.q)} {name} = new String[0];")
        self.stmts(m.body.stmts)
        return [*notes, Code("void main()", self.f.out, line=m.node.line)]
