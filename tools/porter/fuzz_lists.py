"""Random Java programs about lists, maps, sets, queues and builders for fuzz.py, with a model of each.

The rules of the tables and heaps, which decide the order, are those in the sources of JDK 21.
"""

import random
from dataclasses import dataclass

from fuzz_java import wrap


def hash_of(k):
    if k is None:
        return 0
    if isinstance(k, int):
        return k
    h = 0
    for c in k:
        h = wrap("int", 31 * h + ord(c))
    return h


class Table:
    """HashMap and LinkedHashMap; a set is one whose values are not used."""

    def __init__(self, linked, first=0):
        self.linked, self.first, self.of, self.rows = linked, first, {}, []

    def row(self, k):
        h = hash_of(k) & 0xFFFFFFFF
        return self.rows[(h ^ h >> 16) & len(self.rows) - 1]

    def room(self):
        return len(self.rows) * 3 // 4

    def grow(self):
        keys = [k for r in self.rows for k in r]
        self.rows = [[] for _ in range(2 * len(self.rows) or self.first or 16)]
        for k in keys:
            self.row(k).append(k)

    def add(self, k, v, front):
        """A new key: `put` adds it at the end of its bucket, the methods that compute in front."""
        row = self.row(k)
        n = len(row)
        row.insert(0 if front else n, k)
        self.of[k] = v
        if n >= (7 if front else 8):
            if len(self.rows) >= 64:
                raise LookupError("a tree, which has an order of its own")
            self.grow()

    def put(self, k, v):
        old = self.of.get(k)
        if k in self.of:
            self.of[k] = v
            return old
        if not self.rows:
            self.grow()
        self.add(k, v, False)
        if len(self.of) > self.room():
            self.grow()
        return None

    def compute(self, k, make, keep_null=False):
        """`compute`, `computeIfAbsent` and `merge`; `keep_null` leaves the map as it is for a null."""
        if not self.rows or len(self.of) > self.room():
            self.grow()
        v = make(self.of.get(k))
        if v is None:
            if not keep_null:
                self.drop(k)
        elif k in self.of:
            self.of[k] = v
        else:
            self.add(k, v, True)
        return v

    def drop(self, k):
        if k in self.of:
            self.row(k).remove(k)
        return self.of.pop(k, None)

    def drop_if(self, test):
        gone = [k for k in self.keys() if test(k, self.of[k])]
        for k in gone:
            self.drop(k)
        return bool(gone)

    def keys(self):
        return list(self.of) if self.linked else [k for r in self.rows for k in r]

    def fill(self, other):
        """`putAll`"""
        n = len(other.of)
        if n and not self.rows:
            wanted = -(-4 * n // 3)
            self.first = power(wanted) if wanted > self.first else self.first
        while n > self.room() and self.rows:
            self.grow()
        for k in other.keys():
            self.put(k, other.of[k])


def power(n):
    size = 1
    while size < n:
        size *= 2
    return size


def set_from(items, linked=False):
    """`new HashSet<>(items)`"""
    t = Table(linked, power(-(-4 * max(12, len(items)) // 3)))
    for v in items:
        t.put(v, True)
    return t


def copied(other, linked):
    t = Table(linked)
    t.fill(other)
    return t


class Heap(list):
    """PriorityQueue"""

    def up(self, k, x):
        while k > 0 and x < self[(k - 1) >> 1]:
            self[k] = self[(k - 1) >> 1]
            k = (k - 1) >> 1
        self[k] = x

    def down(self, k, x):
        while k < len(self) >> 1:
            c = 2 * k + 1
            c += c + 1 < len(self) and self[c] > self[c + 1]
            if x <= self[c]:
                break
            self[k] = self[c]
            k = c
        self[k] = x
        return k

    def add(self, x):
        self.append(x)
        self.up(len(self) - 1, x)

    def arrange(self):
        for i in range((len(self) >> 1) - 1, -1, -1):
            self.down(i, self[i])

    def take(self, i):
        x, last = self[i], self.pop()
        if i < len(self) and self.down(i, last) == i:
            self.up(i, last)
        return x


def heap_from(items):
    h = Heap(items)
    h.arrange()
    return h


def text(v):
    if isinstance(v, Table):
        return "{" + ", ".join(f"{text(k)}={text(v.of[k])}" for k in v.keys()) + "}"
    if isinstance(v, (list, tuple)):
        return "[" + ", ".join(map(text, v)) + "]"
    return "null" if v is None else str(v).lower() if isinstance(v, bool) else str(v)


@dataclass
class Op:
    """A line of the program and what it does; the value it gives, if any, is printed."""

    line: str
    does: object
    shows: bool

    def java(self):
        return f"System.out.println({self.line});" if self.shows else f"{self.line};"


@dataclass
class ListProgram:
    lets: list
    main: list

    def java(self):
        rows = ["import java.util.*;", "", "public class Main {", "    public static void main(String[] args) {"]
        return "\n".join([*rows, *["        " + o.java() for o in [*self.lets, *self.main]], "    }", "}", ""])

    def output(self):
        env, out = {}, []
        for o in [*self.lets, *self.main]:
            v = o.does(env)
            out += [text(v) + "\n"] if o.shows else []
        return "".join(out), False


def at(items, i, last=0):
    """The number `i`, if the list has such a place."""
    if not 0 <= i < len(items) + last:
        raise LookupError
    return i


def removed(items, v):
    """`remove(Object)`: whether the value was there."""
    if v in items:
        items.remove(v)
        return True
    return False


def filled(t, pairs):
    for k, v in pairs:
        t.put(k, v)


def change(e, name, v):
    e[name] = v


def swapped(items, i, j):
    items[i], items[j] = items[j], items[i]


def kept(items, test):
    """`removeIf`: keeps what passes the test, and tells whether anything went."""
    n = len(items)
    items[:] = [w for w in items if test(w)]
    return len(items) < n


def list_hash(items):
    h = 1
    for v in items:
        h = wrap("int", 31 * h + hash_of(v))
    return h


def plussed(t, a, b):
    return wrap("int", a + b) if t == "Integer" else a + b


def present(table, k, make):
    """`computeIfPresent`"""
    if table.of.get(k) is None:
        return None
    v = make(table.of[k])
    if v is None:
        table.drop(k)
    else:
        table.of[k] = v
    return v


class ListMaker:
    """Makes one program."""

    def __init__(self, seed):
        self.r = random.Random(seed)
        # Only some programs put nulls into their maps, so that the others test the shorter code.
        self.nulls = self.r.random() < 0.3

    def value(self, t, nulls=False):
        """A value as Java writes it, and as Python."""
        if nulls and self.nulls and self.r.random() < 0.25:
            return "null", None
        if t == "Integer":
            v = self.r.choice([0, 1, 2, 3, 5, 8, -1, 17, 33, 100, 65536, -40, self.r.randrange(-300, 300)])
            return str(v), v
        v = self.r.choice(["a", "b", "ab", "Aa", "BB", "zebra", "", "k1", "k2", "k17", "long text", "x" * self.r.randint(1, 4)])
        return f'"{v}"', v

    def some(self, t):
        """A few values as a collection that Java writes in one line."""
        pairs = list(dict([self.value(t) for _ in range(self.r.randint(1, 4))]).items())
        java, vs = ", ".join(a for a, _ in pairs), [v for _, v in pairs]
        form = self.r.choice(["List.of({})", "List.of({})", "new HashSet<>(List.of({}))", "new ArrayDeque<>(List.of({}))"])
        return form.format(java), set_from(vs).keys() if "Hash" in form else vs

    def list_ops(self, x, t):
        r = self.r
        a, v = self.value(t)
        i, j = r.randint(0, 6), r.randint(0, 6)
        many, vs = self.some(t)
        box = a if t == "String" else f"Integer.valueOf({a})"
        yield f"{x}.add({a})", lambda e: e[x].append(v), 0
        yield f"{x}.add({i}, {a})", lambda e: e[x].insert(at(e[x], i, 1), v), 0
        yield f"{x}.get({i})", lambda e: e[x][at(e[x], i)], 1
        yield f"{x}.set({i}, {a})", lambda e: (e[x][at(e[x], i)], e[x].__setitem__(i, v))[0], 1
        yield f"{x}.remove({i})", lambda e: e[x].pop(at(e[x], i)), 1
        yield f"{x}.remove({box})", lambda e: removed(e[x], v), 1
        yield f"{x}.contains({a})", lambda e: v in e[x], 1
        yield f"{x}.indexOf({a})", lambda e: e[x].index(v) if v in e[x] else -1, 1
        yield f"{x}.lastIndexOf({a})", lambda e: max((k for k, w in enumerate(e[x]) if w == v), default=-1), 1
        yield f"{x}.addAll({many})", lambda e: e[x].extend(vs), 0
        yield f"{x}.addAll({many})", lambda e: (e[x].extend(vs), True)[1], 1
        yield f"{x}.addAll({i}, {many})", lambda e: (e[x].__setitem__(slice(at(e[x], i, 1), i), vs), True)[1], 1
        yield f"{x}.removeAll({many})", lambda e: kept(e[x], lambda w: w not in vs), 1
        yield f"{x}.retainAll({many})", lambda e: kept(e[x], lambda w: w in vs), 1
        yield f"{x}.containsAll({many})", lambda e: all(w in e[x] for w in vs), 1
        yield f"{x}.subList({min(i, j)}, {max(i, j)})", lambda e: e[x][min(i, j) : at(e[x], max(i, j), 1)], 1
        yield f"{x}.subList({min(i, j)}, {max(i, j)}).clear()", lambda e: e[x].__delitem__(slice(min(i, j), at(e[x], max(i, j), 1))), 0
        yield f"Collections.sort({x})", lambda e: e[x].sort(), 0
        yield f"{x}.sort(null)", lambda e: e[x].sort(), 0
        yield f"{x}.sort(Comparator.reverseOrder())", lambda e: e[x].sort(reverse=True), 0
        yield f"Collections.reverse({x})", lambda e: e[x].reverse(), 0
        yield f"Collections.swap({x}, {i}, {j})", lambda e: swapped(e[x], at(e[x], i), at(e[x], j)), 0
        yield f"{x}.equals(new ArrayList<>({x}))", lambda e: True, 1
        yield f"{x}.hashCode()", lambda e: list_hash(e[x]), 1
        yield f"new HashSet<>({x})", lambda e: set_from(e[x]).keys(), 1
        if t == "Integer":
            yield f"{x}.removeIf(v -> v % {i + 2} == 0)", lambda e: kept(e[x], lambda w: abs(w) % (i + 2) != 0), 1
            yield f"{x}.replaceAll(v -> v * 3 - {i})", lambda e: e[x].__setitem__(slice(None), [wrap("int", w * 3 - i) for w in e[x]]), 0
        else:
            yield f"String.join(\"-\", {x})", lambda e: "-".join(e[x]), 1
            yield f"{x}.sort(Comparator.comparing(String::length))", lambda e: e[x].sort(key=len), 0
        yield x, lambda e: list(e[x]), 1

    def map_ops(self, m, k, t):
        r = self.r
        a, key = self.value(k, True)
        b, v = self.value(t, True)
        c, w = self.value(t)
        n, step = r.randint(5, 40), r.choice([1, 3, 16, 7919])
        many = [(i * step if k == "Integer" else f"w{i * step}", i if t == "Integer" else f"v{i}") for i in range(n)]
        name, value = f"i * {step}" if k == "Integer" else f'"w" + i * {step}', "i" if t == "Integer" else '"v" + i'
        loop = f"for (int i = 0; i < {n}; i++) {m}"

        def add(old):
            return w if old is None else plussed(t, old, w)

        plus = f"o == null ? {c} : o + {c}"
        yield f"{m}.put({a}, {b})", lambda e: e[m].put(key, v), 1
        yield f"{m}.put({a}, {b})", lambda e: e[m].put(key, v), 0
        yield f"{loop}.put({name}, {value})", lambda e: filled(e[m], many), 0
        yield f"{loop}.computeIfAbsent({name}, q -> {c})", lambda e: [e[m].compute(q, lambda o: w if o is None else o) for q, _ in many], 0
        yield f"{m}.get({a})", lambda e: e[m].of.get(key), 1
        yield f"{m}.getOrDefault({a}, {b})", lambda e: e[m].of.get(key, v), 1
        yield f"{m}.containsKey({a})", lambda e: key in e[m].of, 1
        yield f"{m}.containsValue({b})", lambda e: v in e[m].of.values(), 1
        yield f"{m}.remove({a})", lambda e: e[m].drop(key), 1
        yield f"{m}.remove({a}, {b})", lambda e: e[m].drop_if(lambda q, o: q == key and o == v), 1
        yield f"{m}.putIfAbsent({a}, {b})", lambda e: e[m].of.get(key) if e[m].of.get(key) is not None else e[m].put(key, v), 1
        yield f"{m}.computeIfAbsent({a}, q -> {b})", lambda e: e[m].compute(key, lambda o: v if o is None else o, True), 1
        yield f"{m}.computeIfPresent({a}, (q, o) -> o + {c})", lambda e: present(e[m], key, lambda o: plussed(t, o, w)), 1
        yield f"{m}.computeIfPresent({a}, (q, o) -> null)", lambda e: present(e[m], key, lambda o: None), 1
        yield f"{m}.compute({a}, (q, o) -> {plus})", lambda e: e[m].compute(key, add), 1
        yield f"{m}.compute({a}, (q, o) -> o == null ? {c} : null)", lambda e: e[m].compute(key, lambda o: w if o is None else None), 1
        yield f"{m}.replace({a}, {b})", lambda e: e[m].put(key, v) if key in e[m].of else None, 1
        yield f"{m}.replace({a}, {b}, {c})", lambda e: key in e[m].of and e[m].of[key] == v and (e[m].put(key, w), True)[1], 1
        yield f"{m}.replaceAll((q, o) -> {plus})", lambda e: e[m].of.update({q: add(o) for q, o in e[m].of.items()}), 0
        yield f"{m} = new HashMap<>({m})", lambda e: change(e, m, copied(e[m], False)), 0
        yield f"{m} = new LinkedHashMap<>({m})", lambda e: change(e, m, copied(e[m], True)), 0
        yield f"new HashMap<>({m})", lambda e: copied(e[m], False), 1
        yield f"{m}.clear()", lambda e: (e[m].of.clear(), [row.clear() for row in e[m].rows]), 0
        yield f"{m}.size()", lambda e: len(e[m].of), 1
        yield f"{m}.keySet()", lambda e: e[m].keys(), 1
        yield f"{m}.values()", lambda e: [e[m].of[q] for q in e[m].keys()], 1
        yield f"{m}.keySet().removeIf(q -> Objects.equals(q, {a}))", lambda e: e[m].drop_if(lambda q, o: q == key), 1
        yield f"{m}.entrySet().removeIf(q -> Objects.equals(q.getValue(), {b}))", lambda e: e[m].drop_if(lambda q, o: o == v), 1
        join = "Integer::sum" if t == "Integer" else "String::concat"
        yield f"{m}.merge({a}, {c}, {join})", lambda e: e[m].compute(key, add), 1
        yield f"{loop}.merge({name}, {c}, {join})", lambda e: [e[m].compute(q, add) for q, _ in many], 0
        yield f"{m}.merge({a}, {c}, (o, p) -> null)", lambda e: e[m].compute(key, lambda o: w if o is None else None), 1
        yield m, lambda e: e[m], 1

    def set_ops(self, s, t):
        a, v = self.value(t, True)
        many, vs = self.some(t)
        n = self.r.randint(5, 30)
        yield f"{s}.add({a})", lambda e: v not in e[s].of and e[s].put(v, True) is None, 1
        yield f"{s}.add({a})", lambda e: e[s].put(v, True), 0
        yield f"{s}.remove({a})", lambda e: e[s].drop(v) is not None, 1
        yield f"{s}.contains({a})", lambda e: v in e[s].of, 1
        yield f"{s}.addAll({many})", lambda e: (len(e[s].of), filled(e[s], [(q, True) for q in vs]))[0] < len(e[s].of), 1
        yield f"{s}.removeAll({many})", lambda e: e[s].drop_if(lambda q, _: q in vs), 1
        yield f"{s}.retainAll({many})", lambda e: e[s].drop_if(lambda q, _: q not in vs), 1
        yield f"{s}.containsAll({many})", lambda e: all(q in e[s].of for q in vs), 1
        yield f"{s} = new HashSet<>({s})", lambda e: change(e, s, set_from(e[s].keys())), 0
        if t == "Integer":
            yield f"for (int i = 0; i < {n}; i++) {s}.add(i * i)", lambda e: filled(e[s], [(i * i, True) for i in range(n)]), 0
        yield f"{s}.removeIf(q -> Objects.equals(q, {a}))", lambda e: e[s].drop_if(lambda q, _: q == v), 1
        yield f"{s}.size()", lambda e: len(e[s].of), 1
        yield s, lambda e: e[s].keys(), 1

    def queue_ops(self, d, q):
        a, v = self.value("Integer")
        many, vs = self.some("Integer")
        yield f"{d}.addFirst({a})", lambda e: e[d].insert(0, v), 0
        yield f"{d}.addLast({a})", lambda e: e[d].append(v), 0
        yield f"{d}.push({a})", lambda e: e[d].insert(0, v), 0
        yield f"{d}.offer({a})", lambda e: e[d].append(v), 0
        yield f"{d}.addAll({many})", lambda e: (e[d].extend(vs), True)[1], 1
        yield f"{d}.poll()", lambda e: e[d].pop(0) if e[d] else None, 1
        yield f"{d}.pollLast()", lambda e: e[d].pop() if e[d] else None, 1
        yield f"{d}.peekFirst()", lambda e: e[d][0] if e[d] else None, 1
        yield f"{d}.peekLast()", lambda e: e[d][-1] if e[d] else None, 1
        yield f"{d}.pop()", lambda e: e[d].pop(at(e[d], 0)), 1
        yield f"{d}.contains({a})", lambda e: v in e[d], 1
        yield f"{d}.remove(Integer.valueOf({a}))", lambda e: removed(e[d], v), 1
        yield f"{d}.removeIf(v -> v < {a})", lambda e: kept(e[d], lambda w: w >= v), 1
        yield d, lambda e: list(e[d]), 1
        yield f"{q}.add({a})", lambda e: e[q].add(v), 0
        yield f"{q}.add({a})", lambda e: e[q].add(v), 0
        yield f"{q}.addAll({many})", lambda e: ([e[q].add(w) for w in vs], True)[1], 1
        yield f"{q}.poll()", lambda e: e[q].take(0) if e[q] else None, 1
        yield f"{q}.peek()", lambda e: e[q][0] if e[q] else None, 1
        yield f"{q}.remove(Integer.valueOf({a}))", lambda e: v in e[q] and (e[q].take(e[q].index(v)), True)[1], 1
        yield f"{q}.removeIf(v -> v < {a})", lambda e: kept(e[q], lambda w: w >= v) and (e[q].arrange(), True)[1], 1
        yield f"{q} = new PriorityQueue<>({many})", lambda e: change(e, q, heap_from(vs)), 0
        yield q, lambda e: list(e[q]), 1

    def builder_ops(self, b):
        a, v = self.value(self.r.choice(["Integer", "String"]))
        i, j = sorted((self.r.randint(0, 9), self.r.randint(0, 9)))
        yield f"{b}.append({a})", lambda e: change(e, b, e[b] + str(v)), 0
        yield f"{b}.append('c').append({a})", lambda e: change(e, b, e[b] + "c" + str(v)), 0
        yield f"{b}.insert({i}, {a})", lambda e: change(e, b, e[b][: at(e[b], i, 1)] + str(v) + e[b][i:]), 0
        yield f"{b}.reverse()", lambda e: change(e, b, e[b][::-1]), 0
        yield f"{b}.setLength({i})", lambda e: change(e, b, e[b][: at(e[b], i, 1)]), 0
        yield f"{b}.deleteCharAt({i})", lambda e: change(e, b, e[b][: at(e[b], i)] + e[b][i + 1 :]), 0
        yield f"{b}.delete({i}, {j})", lambda e: change(e, b, e[b][: at(e[b], i, 1)] + e[b][j:]), 0
        yield f"{b}.setCharAt({i}, 'Z')", lambda e: change(e, b, e[b][: at(e[b], i)] + "Z" + e[b][i + 1 :]), 0
        yield f"{b}.charAt({i})", lambda e: e[b][at(e[b], i)], 1
        yield f"{b}.indexOf(\"a\")", lambda e: e[b].find("a"), 1
        yield f"{b}.length()", lambda e: len(e[b]), 1
        yield b, lambda e: e[b], 1

    def program(self):
        r = self.r
        lets, main = [], []

        def let(java, name, make):
            lets.append(Op(java, lambda e: e.__setitem__(name, make()), False))

        for x, t in (("li", "Integer"), ("ls", "String")):
            let(f"List<{t}> {x} = new ArrayList<>()", x, list)
        for m, k, t in (("ms", "String", "Integer"), ("mi", "Integer", "String")):
            linked, first = r.random() < 0.25, r.choice([0, 0, 0, 1, 2, 16, 40])
            form = f"Map<{k}, {t}> {m} = new {'Linked' * linked}HashMap<>({first or ''})"
            let(form, m, lambda c=linked, n=first: Table(c, power(n) if n else 0))
        for s, t in (("si", "Integer"), ("ss", "String")):
            linked = r.random() < 0.25
            let(f"Set<{t}> {s} = new {'Linked' * linked}HashSet<>()", s, lambda linked=linked: Table(linked))
        let("Deque<Integer> dq = new ArrayDeque<>()", "dq", list)
        let("PriorityQueue<Integer> pq = new PriorityQueue<>()", "pq", Heap)
        let("StringBuilder sb = new StringBuilder()", "sb", str)
        env = {}
        for o in lets:
            o.does(env)
        while len(main) < 40:
            ops = r.choice([
                lambda: self.list_ops("li", "Integer"), lambda: self.list_ops("ls", "String"),
                lambda: self.map_ops("ms", "String", "Integer"), lambda: self.map_ops("mi", "Integer", "String"),
                lambda: self.set_ops("si", "Integer"), lambda: self.set_ops("ss", "String"),
                lambda: self.queue_ops("dq", "pq"), lambda: self.builder_ops("sb"),
            ])()  # fmt: skip
            line, does, shows = r.choice(list(ops))
            o = Op(line, does, bool(shows))
            try:
                # Only what works now goes into the program.
                o.does(env)
            except LookupError:
                continue
            main.append(o)
        names = {"li": list, "ls": list, "ms": None, "mi": None, "si": Table.keys, "ss": Table.keys, "dq": list, "pq": list, "sb": str}
        main += [Op(n, lambda e, n=n, f=f: f(e[n]) if f else e[n], True) for n, f in names.items()]
        return ListProgram(lets, main)
