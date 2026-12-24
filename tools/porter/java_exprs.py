"""Expressions other than calls: their types, conversions, and the places nulls go to."""

from java_front import PRIMS
from java_types import (
    BOOL, BOX, INT, NULL, NUMBERS, STR, UNBOX, VOID, Q, Ty, Unported, flow, make_q, poly, prim, widens,
)

SMALL = ("byte", "short", "char")
SHIFTS = ("<<", ">>", ">>>")


class Exprs:
    """The part of the type checker (java_typer.py) that goes through expressions."""

    # Subtypes and conversions

    def up(self, q, name):
        """The type `q` seen as its supertype `name`, or None."""
        todo = [q]
        while todo:
            x = todo.pop()
            if x.ty.name == name:
                return x
            if x.ty.name in self.classes:
                i = self.inst(x.ty)
                todo += [y for a in [i, *i.above()] for y in a.lib]
            elif x.ty.name in self.lib:
                c = self.lib[x.ty.name]
                env = dict(zip(c.tparams, x.args))
                above = [make_q(s, env) for s in c.supers]
                for y in above:
                    # A `Queue` must know that it holds a PriorityQueue.
                    y.k = x.k
                todo += above
        return None

    def sub(self, a, b):
        """Whether a reference of type `a` is one of type `b`."""
        if a == b or a == NULL:
            return not prim(b) or a == b
        if prim(a) or prim(b) or a.name[0] == "'" or b.name[0] == "'":
            return False
        if b.name == "Object":
            return True
        if a.name in self.classes and b.name in self.classes:
            return any(x.ty == b for x in self.inst(a).above())
        x = self.up(Q(a), b.name) if "[]" not in (a.name, b.name) else None
        if x and b.name == "Collection":
            # The library only reads these: `Collection<? extends E>` in Java.
            return self.sub(x.ty.args[0], b.args[0])
        return x is not None and x.ty == b

    def fits(self, a, b, box=True):
        """Whether a value of type `a` can go to a place of type `b`."""
        if prim(a) and prim(b):
            return widens(a, b)
        if VOID in (a, b):
            return False
        if prim(a):
            return box and self.sub(Ty(BOX[a.name]), b)
        if prim(b):
            return box and a.name in UNBOX and widens(Ty(UNBOX[a.name]), b)
        return self.sub(a, b)

    def to(self, e, q):
        """Checks the expression `e` for a place of type `q`, and lets its nulls flow there."""
        if not hasattr(e, "q") or poly(e):
            self.x(e, q)
        if self.view(e) and not getattr(e, "viewed", False):
            self.report("J0404", self.view(e), e.line)
        a, b = e.q.ty, q.ty
        small = UNBOX.get(b.name, b.name) in SMALL
        if small and a != b and (a == INT or a.name in SMALL) and self.const(e):
            e.narrow = True
        elif not self.fits(a, b):
            raise Unported("J0202", f"{a} to {b}", e.line)
        if a.name in ("char", "Character"):
            if b.name in ("char", "Character"):
                e.q.k.join(q.k)
            else:
                e.q.k.add("code")
        if a == NULL:
            q.n.set()
        elif not prim(a) and not prim(b):
            flow(self.up(e.q, b.name) or e.q if b.name in self.lib else e.q, q)
        e.to = q
        return q

    def const(self, e):
        """Whether Java computes the expression while it compiles."""
        if e.k == "lit":
            return e.value is not None
        if e.k in ("paren", "unary", "cast"):
            return self.const(e.expr)
        if e.k == "binary":
            return self.const(e.l) and self.const(e.r)
        f = getattr(e, "field", None)
        return hasattr(e, "lib_const") or bool(f and f.constant)

    def small(self, e, t):
        """Whether a constant of the type int fits the type `t`, as far as its text shows."""
        sign = 1
        while e.k in ("paren", "unary"):
            sign *= -1 if e.k == "unary" and e.op == "-" else 1
            e = e.expr
        if e.k != "lit":
            return True
        low, high = {"byte": (-128, 127), "short": (-32768, 32767), "char": (0, 65535)}[t.name]
        return low <= sign * e.value <= high

    def x(self, e, want=None):
        """Finds and keeps the type of an expression; `want` is the type of its place, if known."""
        e.q = getattr(self, "x_" + e.k, self.x_unknown)(e, want)
        return e.q

    def x_unknown(self, e, want):
        raise Unported("J0201", f"`{e.k}` expressions", e.line)

    def x_lit(self, e, want):
        q = Q(Ty(e.type))
        if e.type == "null":
            q.n.set()
        if e.type == "String" and any(ord(c) > 0xFFFF for c in e.value):
            self.report("J0406", "", e.line)
        return q

    def x_paren(self, e, want):
        return self.x(e.expr, want)

    def x_this(self, e, want):
        if self.static:
            raise Unported("J0202", "this", e.line)
        return Q(self.i.ty)

    def x_super(self, e, want):
        """`super` in `super.field`; `super.method()` does not come here."""
        if self.static or not self.i.parent:
            raise Unported("J0202", "super", e.line)
        return Q(self.i.parent.ty)

    # Names

    def field(self, i, name):
        return next((c.fields[name] for c in [i, *i.above()] if name in c.fields), None)

    def constant(self, i, e):
        """The number of an enum constant."""
        names = [c.name for c in i.cls.node.constants]
        if e.name not in names:
            raise Unported("J0202", e.name, e.line)
        return names.index(e.name)

    def x_name(self, e, want):
        v = self.lookup(e.name)
        if v:
            if v.kind == "bad":
                raise Unported("J0202", f"{e.name}, whose declaration was not ported", e.line)
            e.var = v
            v.reads += 1
            v.captured = v.captured or v.depth < self.depth
            e.sure = v in self.nonnull and v.q.n is not None
            return v.q.sure() if e.sure else v.q
        c = self.i.cls
        while c:
            own = c is self.i.cls
            if own or not c.tparams:
                i = self.i if own else self.inst(Ty(c.name))
                f = self.field(i, e.name)
                if f:
                    if not f.static and (self.static or not own):
                        raise Unported("J0201", f"the field `{e.name}` of the outer object", e.line)
                    e.field = f
                    return f.q
                if i.kind == "enum" and any(k.name == e.name for k in c.node.constants):
                    e.constant = self.constant(i, e)
                    return Q(i.ty)
            c = c.outer
        # All the classes of the program are known, so another one is of a library.
        raise Unported("J0301" if e.name[0].isupper() else "J0202", e.name, e.line)

    def type_of(self, e):
        """The class that `Name` or `a.b.Name` stands for, or None if it is a value."""
        if e.k == "type_name":
            return self.find(e.type.name, self.i.cls) if e.type.name not in PRIMS and not e.type.dims else None
        parts, x = [], e
        while x.k == "select":
            parts.append(x.name)
            x = x.expr
        if x.k != "name" or self.lookup(x.name) or self.field(self.i, x.name):
            return None
        return self.find(".".join([x.name, *reversed(parts)]), self.i.cls)

    def x_select(self, e, want):
        c = self.type_of(e.expr)
        if c is not None and c.node is None:
            if e.name not in c.consts:
                raise Unported("J0301", f"{c.name}.{e.name}", e.line)
            ty, e.lib_const = c.consts[e.name]
            return Q(ty)
        if c is not None:
            i = self.inst(Ty(c.name))
            if i.kind == "enum" and any(k.name == e.name for k in c.node.constants):
                e.constant = self.constant(i, e)
                return Q(i.ty)
            f = self.field(i, e.name)
            if f is None or not f.static:
                raise Unported("J0202", f"{c.name}.{e.name}", e.line)
            e.field = f
            return f.q
        q = self.x(e.expr)
        e.expr.deref = True
        if q.ty.name == "[]" and e.name == "length":
            e.length = True
            return Q(INT)
        f = self.field(self.inst(q.ty), e.name) if q.ty.name in self.classes else None
        if f is None:
            raise Unported("J0202", f"{q.ty}.{e.name}", e.line)
        e.field = f
        return f.q

    def x_index(self, e, want):
        q = self.x(e.base)
        if q.ty.name != "[]":
            raise Unported("J0202", f"{q.ty}[]", e.line)
        e.base.deref = True
        self.to(e.index, Q(INT))
        return q.args[0]

    # Operators

    def number(self, e):
        """The primitive type of an operand once it is unboxed."""
        q = e.q if hasattr(e, "q") else self.x(e)
        ty = Ty(UNBOX.get(q.ty.name, q.ty.name))
        if not prim(ty):
            raise Unported("J0202", f"{q.ty} as a number", e.line)
        e.deref = True
        return ty

    def promote(self, *tys):
        """The type Java computes in: at least `int`."""
        return Ty(NUMBERS[max(3, *(NUMBERS.index(t.name) for t in tys))])

    def codes(self, *operands):
        """Marks characters that are used as numbers."""
        for e in operands:
            if e.q.ty.name in ("char", "Character"):
                e.q.k.add("code")

    def x_unary(self, e, want):
        self.x(e.expr)
        ty = self.number(e.expr)
        if (ty == BOOL) != (e.op == "!"):
            raise Unported("J0202", f"{e.op}{ty}", e.line)
        if ty == BOOL:
            return Q(BOOL)
        self.codes(e.expr)
        return Q(self.promote(ty))

    def x_binary(self, e, want):
        op = e.op
        if op in ("&&", "||"):
            self.to(e.l, Q(BOOL))
            self.under(self.facts(e.l, op == "&&"), lambda: self.to(e.r, Q(BOOL)))
            return Q(BOOL)
        a, b = self.x(e.l), self.x(e.r)
        if op == "+" and STR in (a.ty, b.ty):
            if VOID in (a.ty, b.ty):
                raise Unported("J0202", f"{a.ty} + {b.ty}", e.line)
            e.concat = True
            return Q(STR)
        if op in ("==", "!=") and not prim(a.ty) and not prim(b.ty):
            return self.same_object(e, a, b)
        x, y = self.number(e.l), self.number(e.r)
        if BOOL in (x, y):
            if x != y or op not in ("==", "!=", "&", "|", "^"):
                raise Unported("J0202", f"{x} {op} {y}", e.line)
            return Q(BOOL)
        if op in ("==", "!=") and x.name == y.name == "char":
            a.k.join(b.k)
        else:
            self.codes(e.l, e.r)
        if op in ("==", "!=", "<", ">", "<=", ">="):
            return Q(BOOL)
        return Q(self.promote(x) if op in SHIFTS else self.promote(x, y))

    def same_object(self, e, a, b):
        """`==` between references."""
        if not (self.sub(a.ty, b.ty) or self.sub(b.ty, a.ty)):
            raise Unported("J0202", f"{a.ty} {e.op} {b.ty}", e.line)
        valued = a.ty == STR or a.ty.name in UNBOX
        if valued and NULL not in (a.ty, b.ty) and not (self.const(e.l) and self.const(e.r)):
            self.report("J0401", e.op, e.line)
        e.refs = True
        return Q(BOOL)

    def written(self, t):
        """The type of the target of an assignment."""
        q = self.x(t)
        t.sure = False
        v, f = getattr(t, "var", None), getattr(t, "field", None)
        if v:
            if v.depth < self.depth:
                raise Unported("J0202", f"an assignment to `{v.name}` in a lambda", t.line)
            v.writes += 1
            v.reads -= 1
            t.q = v.q
            return v.q
        if f:
            f.writes += 1
        elif t.k != "index":
            raise Unported("J0202", "an assignment here", t.line)
        return q

    def x_assign(self, e, want):
        q = self.written(e.target)
        if not e.op:
            self.to(e.value, q)
            if getattr(e.target, "var", None):
                self.note_value(e.target.var, e.value)
            return q
        self.x(e.value)
        if e.op == "+" and q.ty == STR:
            e.concat = True
            if getattr(e.target, "var", None):
                self.nonnull.add(e.target.var)
            return q
        x, y = Ty(UNBOX.get(q.ty.name, q.ty.name)), self.number(e.value)
        if BOOL in (x, y):
            if x != y or e.op not in ("&", "|", "^"):
                raise Unported("J0202", f"{x} {e.op}= {y}", e.line)
            e.work = BOOL
        else:
            e.work = self.promote(x) if e.op in SHIFTS else self.promote(x, y)
            self.codes(e.target, e.value)
        return q

    def x_incdec(self, e, want):
        q = self.written(e.target)
        self.number(e.target)
        self.codes(e.target)
        return q

    def x_ternary(self, e, want):
        self.to(e.cond, Q(BOOL))
        yes, no = self.facts(e.cond, True), self.facts(e.cond, False)
        want = None if want and prim(want.ty) else want
        self.under(yes, lambda: self.x(e.a, want))
        self.under(no, lambda: self.x(e.b, want))
        return self.joined([e.a, e.b], want, e)

    def joined(self, results, want, node):
        """The type of an expression that takes the value of one of `results`."""
        ty = results[0].q.ty
        for r in results[1:]:
            ty = self.join(ty, r.q.ty, results, want, node)
        q = Q(want.ty if ty == NULL and want else ty)
        for r in results:
            self.to(r, q)
        return q

    def join(self, x, y, results, want, node):
        if x == y:
            return x
        p, r = Ty(UNBOX.get(x.name, x.name)), Ty(UNBOX.get(y.name, y.name))
        if prim(p) and prim(r) and BOOL not in (p, r):
            for s, t in ((p, r), (r, p)):
                if t == INT and s.name in SMALL and all(self.const(e) and self.small(e, s) for e in results if e.q.ty == INT):
                    return s
            if {p.name, r.name} == {"byte", "short"}:
                return Ty("short")
            return p if p == r else self.promote(p, r)
        if NULL in (x, y):
            other = y if x == NULL else x
            return Ty(BOX.get(other.name, other.name), other.args)
        for s, t in ((x, y), (y, x)):
            if self.sub(s, t):
                return t
        if want and self.sub(x, want.ty) and self.sub(y, want.ty):
            return want.ty
        raise Unported("J0202", f"{x} : {y}", node.line)

    def x_switch_expr(self, e, want):
        self.switch_parts(e)
        keep = self.results, self.jumps
        self.results, self.jumps = [], []
        for c in e.cases:
            c.completes = self.case_body(c)
            self.raise_unported(c.body)
        results = self.results
        self.results, self.jumps = keep
        for r in results:
            if poly(r):
                self.x(r, want)
        if want and want.ty.name in NUMBERS and all(r.q.ty.name in NUMBERS for r in results):
            # Unlike `?:`, each value goes to the place on its own.
            for r in results:
                self.to(r, want)
            return Q(want.ty)
        return self.joined(results, want, e)

    # Types in expressions

    def x_cast(self, e, want):
        t = Q(self.ty(e.type, self.i.cls, self.env()))
        q = self.x(e.expr, None if prim(t.ty) else t)
        a, b = q.ty, t.ty
        if prim(b):
            self.number(e.expr)
            if a == b:
                return q
            for x in (q, t):
                if x.ty.name in ("char", "Character"):
                    x.k.add("code")
        elif prim(a):
            self.to(e.expr, t)
        elif a == b:
            return q
        elif self.sub(a, b) or self.sub(b, a) or "interface" in (self.kind(a), self.kind(b)):
            if q.n:
                q.n.to(t.n)
        else:
            raise Unported("J0202", f"({b}) {a}", e.line)
        return t

    def kind(self, t):
        return self.classes[t.name].kind if t.name in self.classes else None

    def x_instanceof(self, e, want):
        q = self.x(e.expr)
        t = Q(self.ty(e.type, self.i.cls, self.env()))
        if self.kind(q.ty) is None or self.kind(t.ty) is None:
            raise Unported("J0201", f"`{q.ty} instanceof {t.ty}`", e.line)
        e.is_type, e.var = t, None
        if e.name:
            e.var = self.var(e.name, t, "pattern")
        return Q(BOOL)

    def x_new_array(self, e, want):
        for s in e.sizes:
            self.to(s, Q(INT))
        q = last = Q(self.ty(e.type, self.i.cls, self.env()))
        for _ in e.sizes:
            last = last.args[0]
        if last.n:
            last.n.set()
        if last.ty.name == "char":
            last.k.add("code")
        return q

    def x_array_lit(self, e, want):
        q = Q(self.ty(e.type, self.i.cls, self.env())) if e.type else want
        if q is None or q.ty.name != "[]":
            raise Unported("J0202", "an array initializer here", e.line)
        for x in e.items:
            self.to(x, q.args[0])
        return q if e.type else q.sure()

    def x_type_name(self, e, want):
        raise Unported("J0202", f"{e.type.name} as a value", e.line)
