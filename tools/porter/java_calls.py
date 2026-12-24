"""Calls: overloads, type arguments, lambdas, and the methods of the library table."""

import re

from java_front import N
from java_types import (
    BOOL, BOX, INT, NULL, STR, UNBOX, VOID, Mark, Q, Ty, Unported, array, make_q, open_vars, poly, prim, same, subst, tvar,
)

# What a program can do with a live view of a collection when Qxide has a copy.
READS = ("size", "isEmpty", "contains", "containsAll", "get", "indexOf", "lastIndexOf", "getFirst", "getLast", "subList", "forEach")
MAP_VIEWS = ("keySet", "values", "entrySet")


def without_null(q):
    """The type `q` for a place where Java throws for a null."""
    out = q.sure()
    out.n = Mark(firm=True) if q.n else None
    return out


class Calls:
    """The part of the type checker (java_typer.py) that resolves calls."""

    # Which methods there are

    def lib_methods(self, q, name):
        """The library methods `name` of a type, each with the marks of its type parameters."""
        out, todo = [], [q]
        while todo:
            x = todo.pop(0)
            c = self.lib.get(x.ty.name)
            if c:
                env = dict(zip(c.tparams, x.args))
                out += [(m, env) for m in c.methods.get(name, []) if not any(m.params == o.params for o, _ in out)]
                todo += [make_q(s, env) for s in c.supers]
        return out

    def user_methods(self, i, name):
        out = []
        for m in [m for c in i.scope() for m in c.methods.get(name, [])]:
            if not any([p.ty for p in m.params] == [p.ty for p in o.params] for o in out):
                out.append(m)
        return out

    def functional(self, q):
        """The one abstract method of an interface: name, parameters, result, and the method if it is the program's."""
        if q.ty.name in self.classes:
            i = self.inst(q.ty)
            ms = [m for c in [i, *i.above()] for ms in c.methods.values() for m in ms if m.abstract]
            if i.kind == "interface" and len({m.root() for m in ms}) == 1:
                return ms[0].name, ms[0].params, ms[0].ret, ms[0]
        elif q.ty.name in self.lib:
            c = self.lib[q.ty.name]
            env = dict(zip(c.tparams, q.args))
            m = self.lib_abstract(c)
            if m:
                return m.name, [make_q(p, env) for p in m.params], make_q(m.ret, env), None
        return None

    def lib_abstract(self, c):
        return next((m for ms in c.methods.values() for m in ms if m.abstract), None)

    def arity(self, ty):
        """How many arguments a lambda for the type `ty` takes, or None."""
        if ty.name in self.lib:
            m = self.lib_abstract(self.lib[ty.name])
            return len(m.params) if m else None
        f = self.functional(Q(ty)) if ty.name in self.classes else None
        return len(f[1]) if f else None

    # Overloads

    def accepts(self, e, ty, box):
        while e.k == "paren":
            e = e.expr
        if e.k == "lambda":
            return self.arity(ty) == len(e.names)
        if e.k == "method_ref":
            n, forms = self.arity(ty), self.ref_forms(e)
            return n is not None and (not forms or n in [k for k, _ in forms])
        if e.k == "new" and poly(e):
            c = self.find(e.type.name, self.i.cls)
            return ty.name[0] == "'" or (c is not None and ty.name in self.super_names(c))
        if e.k == "call" and poly(e):
            return bool(tvar(ty)) or e.waits in self.lib and ty.name in self.super_names(self.lib[e.waits])
        return poly(e) or self.matches(e.q.ty, ty, box)

    def early(self, args):
        """Finds the types of the arguments that do not need to know their place."""
        for a in args:
            if poly(a):
                continue
            try:
                self.x(a)
            except Unported as e:
                if a.k != "call" or not hasattr(a, "result") or not e.diag.detail.startswith("the type parameter"):
                    raise
                a.waits = a.result

    def super_names(self, c):
        """The names of a class and its supertypes, for `new Name<>()`."""
        names, todo = set(), [c]
        while todo:
            c = todo.pop()
            names.add(c.name)
            if c.node is None:
                todo += [self.lib[s.name] for s in c.supers]
            else:
                above = [t.name for t in [c.node.parent, *c.node.ifaces] if t]
                todo += [x for x in (self.find(n, c) for n in above) if x]
        return names

    def matches(self, a, ty, box):
        """Whether `a` fits a parameter type that can still have type variables."""
        if not open_vars(ty):
            return self.fits(a, ty, box)
        if a in (NULL, VOID):
            return a == NULL
        if ty.name[0] == "'":
            return box or not prim(a)
        if ty.name == "[]":
            return a.name == "[]" and (ty.args[0].name[0] == "'" or self.matches(a.args[0], ty.args[0], False))
        return not prim(a) and self.up(Q(a), ty.name) is not None

    def pick(self, methods, args, node, name, envs=None):
        """Java's overload rules: the first phase in which a method fits, then the most specific one."""
        self.early(args)
        envs = envs or [{} for _ in methods]
        for phase in ("exact", "box", "many"):
            good = []
            for m, env in zip(methods, envs):
                known = {k: v.ty for k, v in env.items()}
                types = [subst(p, known) if isinstance(p, Ty) else p.ty for p in m.params]
                if phase == "many":
                    if not m.varargs or len(args) < len(types) - 1:
                        continue
                    types = types[:-1] + [types[-1].args[0]] * (len(args) - len(types) + 1)
                if len(types) == len(args) and all(self.accepts(a, t, phase != "exact") for a, t in zip(args, types)):
                    good.append((m, env, types))
            best = [g for g in good if all(self.at_least(g, h) for h in good)]
            if best:
                return best[0][0], best[0][1], phase == "many"
            if good:
                raise Unported("J0202", f"{name}, for which more than one method fits", node.line)
        types = ", ".join(str(a.q.ty) if hasattr(a, "q") else "..." for a in args)
        library = methods and methods[0].text is not None
        raise Unported("J0301" if library else "J0202", f"{name}({types})", node.line)

    def at_least(self, g, h):
        """Whether the method `g` is as specific as `h`."""
        return g is h or all(
            a == b or b.name[0] == "'" or (not open_vars(a) and not open_vars(b) and self.fits(a, b, False))
            for a, b in zip(g[2], h[2])
        )

    # Type arguments

    def unify(self, p, a, bind, line, raw=False):
        """Finds type variables of `p` by comparing it with the actual type `a`."""
        if a in (NULL, VOID):
            return
        if p.name[0] == "'":
            if prim(a) and not raw:
                a = Ty(BOX[a.name])
            old = bind.get(tvar(p))
            if old is None or (old != a and self.sub(old, a)):
                bind[tvar(p)] = a
            elif old != a and not self.sub(a, old):
                raise Unported("J0202", f"{old} and {a} for one type parameter", line)
        elif p.name == "[]" and a.name == "[]":
            # The table's `T[]` also stands for arrays of primitive types.
            self.unify(p.args[0], a.args[0], bind, line, raw=True)
        elif p.args and not prim(a):
            up = self.up(Q(a), p.name)
            for x, y in zip(p.args, up.ty.args if up else ()):
                self.unify(x, y, bind, line)

    def infer(self, tparams, types, ret, args, want, line):
        """The type arguments of a generic call."""
        bind = {}
        if want is not None and ret is not None and ret.name == want.ty.name:
            # `List<Shape> l = List.of(new Square())`: the place decides before the arguments do.
            for x, y in zip(ret.args, want.ty.args):
                self.unify(x, y, bind, line, raw=True)
        for t, a in zip(types, args):
            if not poly(a):
                self.unify(t, a.q.ty, bind, line)
        for t, a in zip(types, args):
            if a.k in ("lambda", "method_ref") and t.name in self.lib and self.arity(t) is not None:
                c = self.lib[t.name]
                sig, env = self.lib_abstract(c), dict(zip(c.tparams, t.args))
                for p, known in zip(sig.params, self.known_params(a, len(sig.params))):
                    self.unify(subst(p, env), known, bind, line)
                self.expand_ref(a, self.arity(t))
                params = [subst(subst(p, env), bind) for p in sig.params]
                result = subst(sig.ret, env)
                if open_vars(subst(result, bind)) and not any(open_vars(p) for p in params):
                    self.unify(result, self.lambda_body(a, [Q(p) for p in params], None), bind, line)
        for v in tparams:
            if v not in bind:
                raise Unported("J0202", f"the type parameter {v}", line)
        return bind

    def pass_args(self, e, args, params, many, firm=False):
        """Lets the arguments flow into the parameters; with `many` the last ones become an array.

        With `firm`, Java throws for an argument that is null, also when its place could hold one.
        """
        e.many = len(params) - 1 if many else None
        e.params = params
        if many:
            params = params[:-1] + [params[-1].args[0]] * (len(args) - len(params) + 1)
        for a, p in zip(args, params):
            self.to(a, without_null(p) if firm else p)
            if firm:
                a.place = p

    def lib_call(self, e, methods, args, name, want=None):
        m, env, many = self.pick([m for m, _ in methods], args, e, name, [v for _, v in methods])
        for flag, code in (("ratio", "J0402"), ("order", "J0403")):
            if flag in m.flags:
                self.report(code, name, e.line)
        for a, p in zip(args, m.params):
            # The library only reads or copies a collection that it asks for.
            a.viewed = p.name in self.lib
        if "plain" in m.flags:
            self.plain(args[0], empty=len(args) == 1)
        if m.tparams:
            types = [subst(p, {k: v.ty for k, v in env.items()}) for p in m.params]
            if many:
                types = types[:-1] + [types[-1].args[0]] * (len(args) - len(types) + 1)
            e.result = m.ret.name if m.ret else None
            bind = self.infer(m.tparams, types, m.ret, args, want, e.line)
            env ={**env, **{k: Q(v) for k, v in bind.items()}}
        e.sig, e.sig_env = m, env
        for t in re.findall(r"\{zero:(\w+)\}", m.text or ""):
            # `Arrays.copyOf` fills the places at the end with null.
            if env[t].n:
                env[t].n.set()
        params = [make_q(p, env) for p in m.params]
        firm = "firm" in m.flags
        for p, q in zip(m.params, params):
            if q.n and not tvar(p):
                q.n = Mark(firm=True)
                q.args = [without_null(a) for a in q.args] if firm and not many else q.args
        self.pass_args(e, args, params, many, firm)
        q = make_q(m.ret, env) if m.ret else None
        if q and "opt" in m.flags:
            out = Q(Ty(BOX.get(q.ty.name, q.ty.name), q.ty.args), q.args)
            out.k = q.k
            out.n.set()
            return out
        return q.sure() if q and "sure" in m.flags else q

    def view(self, e):
        """The name of the call when `e` is a live view in Java and a copy in Qxide, else None."""
        while e.k == "paren":
            e = e.expr
        m = getattr(e, "sig", None)
        # `Arrays.asList(a, b)` makes a list of its own; `Arrays.asList(array)` is a view.
        return m.name if m and "view" in m.flags and (m.name != "asList" or e.many is None) else None

    def change_view(self, e):
        """A call that changes the collection behind a view."""
        name = self.view(e.recv)
        if e.name == "removeIf" and name in MAP_VIEWS or e.name == "clear" and name == "subList":
            e.special = f"{e.name}_view"
        else:
            raise Unported("J0201", f"`{e.name}` on a live view, {name or 'the keys or values of a map'}", e.line)

    def plain(self, e, empty):
        """Turns a regular expression that is only text, such as `"\\\\|"`, into that text."""
        known = e.k == "lit" and (e.value or empty)
        out = re.sub(r"\\([^\w\s])", lambda m: chr(0xE000 + ord(m[1])), e.value) if known else "("
        if re.search(r"[\\^$.|?*+()\[\]{}]", out):
            raise Unported("J0201", "a regular expression", e.line)
        e.value = "".join(chr(ord(c) - 0xE000) if 0xE000 <= ord(c) < 0xE080 else c for c in out)

    # Calls of the program's methods

    def user_call(self, e, m, many):
        e.method = m
        self.pass_args(e, e.args, m.params, many)
        (self.m.calls if self.m else self.i.init_calls).add(m)
        return m.ret or Q(VOID)

    def generic_call(self, e, i, nodes, want):
        self.early(e.args)
        for node in [n for n in nodes if len(n.params) == len(e.args)]:
            names = [t.name for t in node.tparams]
            env = {**i.env, **{v: Ty("'" + v) for v in names}}
            types = [self.ty(p.type, i.cls, env) for p in node.params]
            bind = self.infer(names, types, self.ty(node.ret, i.cls, env), e.args, want, e.line)
            targs = tuple(bind[v] for v in names)
            key = (id(node), i.ty, targs)
            if key not in self.minsts:
                if "static" not in node.mods and i.subs:
                    raise Unported("J0201", "a generic method in a class with subclasses", node.line)
                m = self.minsts[key] = self.method(i, node, {**i.env, **bind}, targs)
                i.methods.setdefault(f"{node.name}<{','.join(map(str, targs))}>", []).append(m)
            return self.user_call(e, self.minsts[key], False)
        raise Unported("J0202", f"{e.name}()", e.line)

    def generics(self, i, name):
        return [n for a in i.scope() for n in a.generic.get(name, [])]

    def x_call(self, e, want):
        r = e.recv
        if r is None:
            return self.own_call(e, want)
        if r.k == "select" and r.expr.k == "name" and r.expr.name == "System" and r.name in ("out", "err"):
            return self.print_call(e)
        c = self.type_of(r) if r.k in ("name", "select", "type_name") else None
        if c is not None:
            return self.static_call(e, c, want)
        if r.k == "super":
            above = self.user_methods(self.i.parent, e.name) if self.i.parent else []
            if not above:
                raise Unported("J0201", f"`super.{e.name}()` of Object", e.line)
            m, _, many = self.pick(above, e.args, e, e.name)
            return self.user_call(e, m, many)
        q = self.x(r)
        r.deref = True
        if prim(q.ty) or q.ty == VOID:
            raise Unported("J0202", f"{q.ty}.{e.name}()", e.line)
        i = self.inst(q.ty) if q.ty.name in self.classes else None
        ms = self.user_methods(i, e.name) if i else []
        if ms:
            m, _, many = self.pick(ms, e.args, e, f"{q.ty}.{e.name}")
            return self.user_call(e, m, many)
        if i and self.generics(i, e.name):
            return self.generic_call(e, i, self.generics(i, e.name), want)
        return self.object_call(e, q, i, want)

    def own_call(self, e, want):
        """A call without a receiver: a method of this class or of a class around it."""
        c = self.i.cls
        while c:
            own = c is self.i.cls
            i = self.i if own else self.inst(Ty(c.name))
            ms = self.user_methods(i, e.name)
            if ms:
                m, _, many = self.pick(ms, e.args, e, e.name)
                if not m.static and (self.static or not own):
                    raise Unported("J0201", f"the method `{e.name}` of the outer object", e.line)
                return self.user_call(e, m, many)
            if self.generics(i, e.name):
                return self.generic_call(e, i, self.generics(i, e.name), want)
            if i.kind == "enum" and e.name in ("values", "valueOf"):
                return self.static_call(e, c, want)
            c = c.outer
        if self.static:
            raise Unported("J0202", f"{e.name}()", e.line)
        e.recv = N("this", e.line)
        return self.x_call(e, want)

    def object_call(self, e, q, i, want):
        """Methods that every object or every enum has, then those of the library table."""
        n = len(e.args)
        if (e.name, n) in (("toString", 0), ("hashCode", 0), ("equals", 1)) or (e.name == "clone" and q.ty.name == "[]"):
            e.special = e.name
            if e.name == "clone":
                return q.sure()
            if e.name != "equals":
                return Q(STR if e.name == "toString" else INT)
            self.compare(q, self.x(e.args[0]), e.line)
            return Q(BOOL)
        if i and i.kind == "enum" and e.name in ("name", "ordinal", "compareTo"):
            e.special = f"enum_{e.name}"
            for a in e.args:
                self.to(a, Q(q.ty))
                a.deref = True
            return Q(STR if e.name == "name" else INT)
        if q.ty.name == "StringBuilder" and e.name in ("append", "insert") and n in (1, 2):
            if self.x(e.args[-1]).ty == array(Ty("char")) or n != (1 if e.name == "append" else 2):
                raise Unported("J0301", f"StringBuilder.{e.name}(char[])", e.line)
            if n == 2:
                self.to(e.args[0], Q(INT))
            e.special = e.name
            return q.sure()
        if q.ty == STR and e.name == "split" and n == 1 and e.args[0].k == "lit" and e.args[0].value == r"\s+":
            e.name, e.args = "splitSpaces", []
        ms = self.lib_methods(q, e.name)
        if not ms:
            raise Unported("J0301" if q.ty.name in self.lib else "J0202", f"{q.ty}.{e.name}()", e.line)
        if (self.view(e.recv) or q.ty.name in ("Map.Keys", "Map.Values")) and e.name not in READS:
            self.change_view(e)
        return self.lib_call(e, ms, e.args, f"{q.ty.name}.{e.name}", want)

    def compare(self, p, q, line):
        """Checks an `equals` between two types; the elements of two collections then have the same nulls."""
        a, b = (Ty(BOX.get(t.name, t.name), t.args) for t in (p.ty, q.ty))
        if a.name in UNBOX and b.name in UNBOX:
            # An `Integer` never equals a `Long`.
            good = a == b
        else:
            ups = [(self.up(Q(a), n), self.up(Q(b), n)) for n in ("List", "Set", "Map")]
            good = self.fits(a, b) or self.fits(b, a) or any(x and y and x.ty == y.ty for x, y in ups)
        if not good:
            raise Unported("J0201", f"`equals` between `{p.ty}` and `{q.ty}`", line)
        p.k.join(q.k)
        if a.args == b.args:
            for x, y in zip(p.args, q.args):
                same(x, y)

    def print_call(self, e):
        e.special = {"out": "print", "err": "print_err"}[e.recv.name]
        if e.name in ("printf", "format"):
            self.format_call(e)
            return Q(VOID)
        if e.name not in ("print", "println") or len(e.args) > 1:
            raise Unported("J0301", f"System.{e.recv.name}.{e.name}()", e.line)
        for a in e.args:
            if self.x(a).ty in (array(Ty("char")), VOID):
                raise Unported("J0301", f"{e.name}({a.q.ty})", e.line)
        return Q(VOID)

    def format_call(self, e):
        if not e.args or e.args[0].k != "lit" or e.args[0].type != "String":
            raise Unported("J0201", "a format that is not a text literal", e.line)
        for a in e.args[1:]:
            self.x(a)
        e.format = e.args[0].value

    def static_call(self, e, c, want):
        name = f"{c.name}.{e.name}"
        if c.node is not None:
            i = self.inst(Ty(c.name))
            ms = [m for m in self.user_methods(i, e.name) if m.static]
            if ms:
                m, _, many = self.pick(ms, e.args, e, name)
                return self.user_call(e, m, many)
            if i.kind == "enum" and e.name in ("values", "valueOf"):
                e.special, e.enum = f"enum_{e.name}", i
                for a in e.args:
                    self.to(a, Q(STR))
                return Q(array(i.ty) if e.name == "values" else i.ty)
            return self.generic_call(e, i, self.generics(i, e.name), want)
        special = {"String.format": STR, "Objects.equals": BOOL, "Objects.hash": INT}.get(name)
        if name in ("String.valueOf", "Objects.toString") and len(e.args) == 1:
            special = STR if self.x(e.args[0]).ty.name != "[]" else None
        if name == "String.join" and len(e.args) > 2:
            special = STR
        if e.name == "hashCode" and c.name in UNBOX:
            special = INT
        if special is None:
            ms = [(m, {}) for m in c.methods.get(e.name, []) if m.static]
            if not ms:
                raise Unported("J0301", f"{name}()", e.line)
            return self.lib_call(e, ms, e.args, name, want)
        e.special = name if e.name != "hashCode" else "hash"
        if e.name == "format":
            self.format_call(e)
        for a in e.args if e.name != "format" else []:
            if e.name == "join":
                self.to(a, Q(STR))
            elif e.name == "hashCode":
                self.to(a, Q(Ty(UNBOX[c.name])))
            else:
                self.x(a)
        if name == "Objects.equals":
            self.compare(*[a.q for a in e.args], e.line)
        return Q(special)

    # Objects

    def x_ctor_call(self, e, want):
        i = self.i if e.which == "this" else self.i.parent
        if i is not None:
            m, _, many = self.pick(i.ctors, e.args, e, e.which)
            self.user_call(e, m, many)
        return Q(VOID)

    def x_new(self, e, want):
        if e.body is not None:
            raise Unported("J0201", "an anonymous class", e.line)
        c = self.find(e.type.name, self.i.cls)
        ty = self.ty(e.type, self.i.cls, self.env())
        if any(a.name == "diamond" for a in e.type.args):
            ty = self.diamond(e, c, ty, want)
        q = Q(ty)
        if c.node is None:
            ms = [(m, dict(zip(c.tparams, q.args))) for m in c.methods.get("new", [])]
            if not ms:
                raise Unported("J0301", f"new {ty}()", e.line)
            self.lib_call(e, ms, e.args, f"new {c.name}")
            if c.name == "PriorityQueue":
                # `Queue` is one of two classes in Qxide.
                q.k.add("heap")
            return q
        i = self.inst(ty)
        if i.abstract or i.kind == "enum":
            raise Unported("J0202", f"new {ty}()", e.line)
        m, _, many = self.pick(i.ctors, e.args, e, f"new {ty}")
        self.user_call(e, m, many)
        return q

    def diamond(self, e, c, ty, want):
        """The type arguments of `new Name<>(...)`."""
        if want is not None and want.ty.args and not open_vars(want.ty):
            if c.node is None or want.ty.name == c.name:
                return Ty(ty.name, want.ty.args)
        for a in e.args:
            if not poly(a):
                self.x(a)
        for m in c.methods.get("new", []) if c.node is None else []:
            # `new HashMap<>(other)`
            if len(m.params) == len(e.args) and not any(poly(a) for a in e.args):
                bind = {}
                for p, a in zip(m.params, e.args):
                    if self.matches(a.q.ty, p, False):
                        self.unify(p, a.q.ty, bind, e.line)
                if set(bind) == set(c.tparams):
                    return Ty(ty.name, [bind[v] for v in c.tparams])
        if c.node is not None:
            env = {v: Ty("'" + v) for v in c.tparams}
            for m in c.node.members:
                if m.k == "ctor" and m.params is not None and len(m.params) == len(e.args):
                    types = [self.ty(p.type, c, env) for p in m.params]
                    bind = self.infer(c.tparams, types, None, e.args, None, e.line)
                    return Ty(ty.name, [bind[v] for v in c.tparams])
        raise Unported("J0202", f"the type arguments of `new {c.name}<>`", e.line)

    # Lambdas

    def x_lambda(self, e, want):
        f = self.functional(want) if want is not None else None
        if f is None:
            raise Unported("J0202", "the interface of a lambda", e.line)
        self.expand_ref(e, len(f[1]))
        if len(f[1]) != len(e.names):
            raise Unported("J0202", f"a lambda with {len(e.names)} parameters for {want.ty}", e.line)
        e.iface = want
        self.lambda_body(e, f[1], f[2])
        return want.sure()

    x_method_ref = x_lambda

    def known_params(self, e, count):
        """The types that `(Score x) -> …` or `Score::points` says its parameters have."""
        if e.k == "lambda":
            return [self.ty(t, self.i.cls, self.env()) for t in getattr(e, "types", None) or []]
        c = self.type_of(e.expr) if e.expr.k in ("name", "select", "type_name") else None
        if c and c.node and not c.tparams and (count, "object") in self.ref_forms(e):
            return [Ty(c.name)]
        return []

    def ref_forms(self, e):
        """How many arguments `A::b` can take, and what the first one is: the `object`, or an `argument`."""
        c = self.type_of(e.expr) if e.expr.k in ("name", "select", "type_name") else None
        if e.name == "new" or c is None or c.node is None:
            return None
        own = [m for m in c.node.members if m.k == "method" and m.name == e.name]
        return {(len(m.params) + (o == "object"), o) for m in own for o in ["argument" if "static" in m.mods else "object"]}

    def expand_ref(self, e, count):
        """Turns `A::b` into the lambda it stands for."""
        if e.k != "method_ref":
            return
        line = e.line
        e.names = [f"a{k}" for k in range(count)]
        args = [N("name", line, name=n) for n in e.names]
        c = self.type_of(e.expr) if e.expr.k in ("name", "select", "type_name") else None
        if e.name == "new":
            t = e.expr.type if e.expr.k == "type_name" else N("type", line, name=e.expr.name, args=[], dims=0)
            e.body = N("new_array", line, type=t, sizes=args) if t.dims else N("new", line, type=t, args=args, body=None)
        elif c is None:
            if e.expr.k not in ("this", "super", "name", "select"):
                raise Unported("J0201", "a method reference on a computed object", line)
            e.body = N("call", line, recv=e.expr, name=e.name, args=args)
        else:
            if c.node is None:
                static = [len(m.params) for m in c.methods.get(e.name, []) if m.static]
            else:
                own = [m for m in c.node.members if m.k == "method" and m.name == e.name]
                static = [len(m.params) for m in own if "static" in m.mods]
            whole = count in static or name_is_text(c.name, e.name)
            recv, rest = (e.expr, args) if whole else (args[0], args[1:])
            e.body = N("call", line, recv=recv, name=e.name, args=rest)
        e.k = "lambda"

    def lambda_body(self, e, params, ret):
        """Checks the body once. Without `ret`, returns the type of its result."""
        if not hasattr(e, "results"):
            keep = self.ret, self.results, self.jumps, self.nonnull
            self.results, self.jumps, self.depth = [], [], self.depth + 1
            self.scopes.append({})
            e.vars = [self.var(n, q, "param") for n, q in zip(e.names, params)]
            if e.body.k == "block":
                self.block(e.body.stmts)
                self.raise_unported([e.body])
            else:
                if ret is not None or not poly(e.body):
                    self.x(e.body, ret if ret is not None and ret.ty != VOID else None)
                self.results.append(e.body)
            e.results = self.results
            self.scopes.pop()
            self.ret, self.results, self.jumps, self.nonnull = keep
            self.depth -= 1
        else:
            for v, q in zip(e.vars, params):
                same(v.q, q)
        if ret is None:
            return e.results[0].q.ty if e.results and hasattr(e.results[0], "q") else VOID
        for r in e.results if ret.ty != VOID else []:
            self.to(r, ret)
        return ret.ty


def name_is_text(cls, name):
    """`String::valueOf` and the like, which the type checker handles itself."""
    return (cls, name) in (("String", "valueOf"), ("Objects", "toString"))
