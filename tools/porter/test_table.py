"""Calls each method of java_lib.txt with a receiver and arguments that log when they are computed.

    QXIDE=PATH python -m unittest test_table        (from tools/porter)

Java computes the receiver and then the arguments, each once, so the expected log is known without
Java. The programs also show that what the table writes for a method is accepted by Qxide, when its
value is used and when it is not, for elements that are never null and for those that can be.
"""

import os
import unittest

import porter
from java_types import read_library
from test_porter import ENGINES, EXE, program, run

# The class that a method is called on, for each part of the table that has methods to call.
RECEIVERS = {
    "String": '"abcabc"', "StringBuilder": 'new StringBuilder("abcabc")', "Random": "new Random(1)",
    "Integer": "some(5)", "Long": "Long.valueOf(5)", "Double": "Double.valueOf(5)", "Float": "Float.valueOf(5)",
    "Boolean": "Boolean.valueOf(true)", "Character": "Character.valueOf('a')",
    "Collection": "list()", "List": "list()", "ArrayList": "new ArrayList<Integer>(list())", "Set": "set()", "Map": "map()",
    "Queue": "heap()", "Deque": "deque()", "Map.Values": "map().values()", "Map.Keys": "map().keySet()",
}
# An argument for each type of a parameter. A lambda is not logged.
ARGUMENTS = {
    "int": "1", "long": "2L", "double": "1.5", "float": "2.5f", "char": "'b'", "byte": "(byte) 3", "boolean": "true",
    "String": '"b"', "'K": '"k"', "'V": "some(5)", "'E": "some(5)", "'T": "some(5)", "'T[]": "array()", "char[]": "letters()",
    "Integer": "some(5)", "Long": "Long.valueOf(5)", "Double": "Double.valueOf(5)", "Float": "Float.valueOf(5)",
    "Character": "Character.valueOf('b')",
    "Collection": "list()", "List": "list()", "Set": "set()", "Map": "map()", "PriorityQueue": "heap()", "Random": "new Random(2)",
    "Comparator": "(x, y) -> 0", "Predicate": "x -> x == null", "UnaryOperator": "x -> x", "Consumer": "x -> { }",
    "Function": "x -> 8", "BiConsumer": "(x, y) -> { }", "BiFunction": "(x, y) -> y",
}
# The arguments of the classes where a type variable stands for a text.
TEXTS = {"'T": 'word("b")', "'E": 'word("b")', "Collection": "words()"}
PRIMITIVES = ("int", "long", "double", "float", "char", "byte", "boolean")
MEMBERS = """
static StringBuilder log = new StringBuilder();
static String done() { String s = log.toString(); log.setLength(0); return s; }
static int at(int n, int v) { log.append(n); return v; }
static long at(int n, long v) { log.append(n); return v; }
static double at(int n, double v) { log.append(n); return v; }
static float at(int n, float v) { log.append(n); return v; }
static char at(int n, char v) { log.append(n); return v; }
static byte at(int n, byte v) { log.append(n); return v; }
static boolean at(int n, boolean v) { log.append(n); return v; }
static <T> T ref(int n, T v) { log.append(n); return v; }
static Integer some(int v) { return VALUE; }
static String word(String v) { return WORD; }
static List<String> words() { return new ArrayList<>(Arrays.asList(word("a"), word("b"))); }
static Integer[] array() { return new Integer[]{some(5), some(6), some(7), some(8)}; }
static char[] letters() { return new char[]{'a', 'b', 'c', 'd'}; }
static List<Integer> list() { return new ArrayList<>(Arrays.asList(some(5), some(6), some(7))); }
static Set<Integer> set() { return new HashSet<>(list()); }
static Map<String, Integer> map() { Map<String, Integer> m = new HashMap<>(); m.put("k", some(5)); m.put("b", some(6)); return m; }
static Deque<Integer> deque() { return new ArrayDeque<>(list()); }
static PriorityQueue<Integer> heap() { return new PriorityQueue<>(list()); }
"""


def calls():
    """The class, the text and the result type of a call of each method, and how many values it logs."""
    for c in read_library().values():
        for name, methods in c.methods.items():
            for m in methods:
                params = [str(p) for p in m.params]
                made = name == "new"
                if m.abstract or m.text is None or "null" in params or not (made or m.static or c.name in RECEIVERS):
                    continue
                if "Comparator" in (c.name, m.ret and m.ret.name) or (c.name, name) == ("Map.Values", "removeIf"):
                    continue  # A function made of functions, and a change to a view, which is only ported in place.
                known = {**ARGUMENTS, **TEXTS} if c.name in ("String", "Boolean", "Map.Keys") else ARGUMENTS
                params = params[:-1] + [params[-1][:-2]] if m.varargs else params
                args = [known[p if p in known else p.partition("<")[0]] for p in params]
                if name in ("parseInt", "parseLong", "valueOf") and params[0] == "String":
                    args[0] = '"1"'
                args[1:] = ["2" if a == "1" else a for a in args[1:]]
                logs = [not a.startswith(("x ->", "(x, y) ->")) for a in args]
                if "plain" in m.flags:
                    logs[0] = False  # A regular expression has to be a constant.
                by = ["at" if p in PRIMITIVES else "ref" for p in params]
                texts = [f"{f}({n}, {a})" if on else a for n, (f, a, on) in enumerate(zip(by, args, logs), 1)]
                want = "".join(str(n) for n, on in enumerate(logs, 1) if on)
                if made:
                    kinds = "<String, Integer>" if len(c.tparams) == 2 else "<Integer>" if c.tparams else ""
                    head = f"new {c.name}{kinds}"
                else:
                    head = f"{c.name}.{name}" if m.static else f"ref(0, {RECEIVERS[c.name]}).{name}"
                    want = want if m.static else "0" + want
                yield c.name, f"{head}({', '.join(texts)})", str(m.ret) if m.ret else c.name if made else None, want


def lines(call, ret):
    """Statements that make the call, once for its value when it has one that is easy to use."""
    yield f"{call};"
    if ret and ret.endswith("[]"):
        yield f"if (({call}).length > 99) System.out.println();"
    elif ret and "Comparator" not in ret and ret not in ("void", "Random"):
        yield f'if (("" + {call}).equals("?")) System.out.println();'


def table_program(some, nullable):
    body, want = [], []
    for call, ret, logged in some:
        for line in lines(call, ret):
            body.append(line + ' System.out.println("' + call.replace('"', "'").replace("\\", "") + ' " + done());')
            want.append(call.replace('"', "'").replace("\\", "") + " " + logged)
    value, word = ("v > 99 ? null : v", "v.isEmpty() ? null : v") if nullable else ("v", "v")
    return program(MEMBERS.replace("VALUE", value).replace("WORD", word), "\n".join(body)), want


class TableTest(unittest.TestCase):
    def test_every_method(self):
        groups = {}
        for owner, *call in calls():
            groups.setdefault(owner, []).append(call)
        for owner, some in groups.items():
            for nullable in (False, True):
                with self.subTest(owner, nullable=nullable):
                    java, want = table_program(some, nullable)
                    result = porter.port(java, "Main.java")
                    self.assertEqual([str(d) for d in result.diags if d.level == "error"], [])
                    for engine in ENGINES if EXE else []:
                        code, out, err = run(result.text, engine)
                        self.assertEqual((out.rstrip("\n").split("\n"), code), (want, 0), f"[{engine}] {err[:700]}")


if __name__ == "__main__":
    unittest.main()
