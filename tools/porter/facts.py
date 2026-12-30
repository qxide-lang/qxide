"""Facts about Qxide that the porter relies on, checked against a built `qxide`.

Each fact is a small 2026-edition program and the text its run must contain. Run this again when
the language changes: a fact that no longer holds is a rule of the porter to revisit.

    python tools/porter/facts.py --qxide PATH [--only TEXT] [--show]

Programs run one at a time.
"""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

# (name, program, expected text; "Q...." means that error code)
FACTS = [
    # Numbers
    ("int-wraps", 'void main() { int a = 2147483647; a += 1; println("{}", a); }', "-2147483648"),
    ("int-min-div", 'void main() { int a = -2147483648; int b = -1; println("{} {}", a / b, a % b); }', "-2147483648 0"),
    ("rem-sign", 'void main() { int a = -7; println("{} {}", a / 2, a % 2); }', "-3 -1"),
    ("double-rem", 'void main() { double a = -7.5; println("{}", a % 2.0); }', "-1.5"),
    ("casts", 'void main() { double d = 3e10; println("{} {} {}", (int) d, (byte) 200, (long) d); }', "2147483647 -56 30000000000"),
    ("shift-mask", 'void main() { int a = 1; long b = 1L; int n = 33; println("{} {} {}", a << n, b << n, -8 >>> 28); }', "2 8589934592 15"),
    ("div-zero", 'void main() { int z = 0; println("{}", 1 / z); }', "Q0402"),
    ("int-plus-real", "void main() { int i = 1; i += 1.5; }", "Q0204"),
    ("double-text", 'void main() { println("{} {} {} {}", 1.0, 1e10, 1e-5, 100.0 / 3.0); }', "1.0 10000000000.0 1e-5 33.333333333333336"),
    ("double-concat", 'void main() { double a = 1.0; double z = 0.0; println("{}", "" + a + " " + 1e21 + " " + a / z + " " + z / z + " " + -z); }', "1.0 1e21 inf NaN -0.0"),
    ("float-text", 'void main() { float a = 1.1f; println("{} {} {}", a, a * 3, "" + 16777216f); }', "1.1 3.3000002 16777216.0"),
    ("bool-and", 'void main() { boolean a = true; boolean b = a & false; println("{}", b); }', "false"),
    # Text
    ("length-emoji", 'void main() { println("{}", "a\U0001f600b".length()); }', "3"),
    ("text-eq", 'void main() { String a = "x"; String b = "" + "x"; println("{}", a == b); }', "true"),
    ("text-null", 'void main() { String? s = null; println("{}", "v=" + s); }', "Q0204"),
    ("text-less", 'void main() { println("{}", "a" < "b"); }', "Q0204"),
    ("split-tail", 'void main() { println("{}", len("a,b,,".split(","))); }', "4"),
    ("parse-space", 'void main() { println("{}", " 42 ".parseInt()); }', "42"),
    ("string-array", 'void main() { String[] a = new String[2]; println("[{}]", a[0]); }', "[]"),
    # Null, classes, interfaces
    ("null-array", 'void main() { String?[] a = new String?[2]; println("{}", a[0] == null); }', "true"),
    ("field-not-narrowed", 'class N { int v; N? next; int f() { if this.next != null { return this.next.v; } return 0; } }\nvoid main() { println("{}", new N(1, new N(2, null)).f()); }', "Q0236"),
    ("nonnull", 'class N { int v; N? next; }\nvoid main() { N n = new N(1, null); println("{}", n.next!.v); }', "Q0423"),
    ("up-cast-list", 'class A { int v; int f() { return this.v; } }\nclass B extends A { int f() { return 10 + super.f(); } }\nvoid main() { List<A> l = new List(); l.add(new B(1)); l.add(new A(2)); println("{} {}", l.get(0).f(), l[1].f()); }', "11 2"),
    ("array-covariance", "class A { int v; }\nclass B extends A { }\nvoid main() { A[] a = new B[]{new B(1)}; }", "Q0204"),
    ("empty-class", 'class A { }\nvoid main() { A a = new A(); A b = a; println("{} {}", a == b, a == new A()); }', "true false"),
    ("iface-cast", 'interface I { int f(); }\nclass A implements I { int v; int f() { return this.v; } }\nvoid main() { I i = new A(3); if i instanceof A a { println("{}", a.v); } A b = (A) i; println("{}", b.v); }', "3\n3"),
    ("iface-null", 'interface I { int f(); }\nclass A implements I { int v; int f() { return this.v; } }\nvoid main() { I? i = null; println("{}", i == null); i = new A(4); println("{}", i!.f()); }', "true\n4"),
    ("iface-same", 'interface I { int f(); }\nclass A implements I { int v; int f() { return this.v; } }\nvoid main() { I i = new A(3); I j = i; println("{}", i == j); }', "true"),
    ("inherited-impl", 'interface I { int f(); }\nclass A { int v; int f() { return this.v; } }\nclass B extends A implements I { }\nvoid main() { I i = new B(5); println("{}", i.f()); }', "5"),
    ("bind-twice", 'class A { int v; }\nclass B extends A { }\nvoid main() { A a = new B(1); if a instanceof B b { println("{}", b.v); } if a instanceof B b { println("{}", b.v + 1); } }', "1"),
    ("same-name-twice", 'void main() { int a = 1; int a = 2; println("{}", a); }', "2"),
    ("shadow-inner", 'void main() { int a = 1; if true { int a = 2; println("{}", a); } println("{}", a); }', "2"),
    ("covariant-return", "class A { A me() { return this; } }\nclass B extends A { B me() { return this; } }\nvoid main() { }", "Q0237"),
    ("enum-eq", 'enum E { X, Y }\nvoid main() { E a = E.X; println("{}", a == E.X); }', "true"),
    ("enum-nullable", "enum E { X, Y }\nvoid main() { E? a = null; }", "Q0236"),
    ("int-nullable", "void main() { int? a = null; }", "Q0236"),
    ("class-map-key", "class A { int v; }\nvoid main() { Map<A, int> m = new Map(); }", ""),
    ("generic-bound-class", "interface I { int f(); }\nclass Box<T extends I> { T v; }\nvoid main() { }", "Q0105"),
    ("generic-extends", "class Box<T> { T v; }\nclass C extends Box<int> { }\nvoid main() { }", "Q0237"),
    ("generic-nullable", 'class A { int v; }\n<T> T? first(List<T> xs) { if xs.isEmpty() { return null; } return xs.get(0); }\nvoid main() { List<A> l = new List(); println("{}", first(l) == null); }', "Q0236"),
    ("generic-nullable-int", 'class Box<T> { T? v; }\nvoid main() { Box<int> b = new Box(1); }', "Q0236"),
    ("map-nullable-value", 'class A { int v; }\nvoid main() { Map<String, A?> m = new Map(); A? a = m.getOrDefault("k", null); println("{}", a == null); m.put("k", new A(1)); println("{}", m.getOrDefault("k", null)!.v); }', "true\n1"),
    # The key of a class object is its field values, not its identity.
    ("class-key-by-value", 'class A { int v; }\nvoid main() { Map<A, int> m = new Map(); A a = new A(1); m.put(a, 5); println("{} {}", m.containsKey(new A(1)), a == new A(1)); a.v = 2; println("{}", m.containsKey(a)); }', "true false\nfalse"),
    ("class-key-subclass", 'class A { int v; }\nclass B extends A { int w; }\nvoid main() { Map<A, int> m = new Map(); m.put(new B(1, 2), 5); println("{} {}", m.containsKey(new A(1)), m.containsKey(new B(1, 3))); }', "false false"),
    ("option-nullable", 'class A { int v; }\nvoid main() { Map<String, A?> m = new Map(); m.put("k", null); match m.get("k") { Some(a) => { println("some {}", a == null); } None => { println("none"); } } }', "some true"),
    ("generic-iface", 'interface Fn<A, B> { B apply(A a); }\nclass Inc implements Fn<int, int> { int by; int apply(int a) { return a + this.by; } }\n<A, B> List<B> map(List<A> xs, Fn<A, B> f) { List<B> out = new List(); for x in xs { out.add(f.apply(x)); } return out; }\nvoid main() { List<int> l = new List(); l.add(1); println("{} {}", map(l, new Inc(4))[0], map(l, a -> "s" + a)[0]); }', "5 s1"),
    ("generic-class", 'class Stack<T> { List<T> items; void push(T v) { this.items.add(v); } T top() { return this.items.get(this.items.size() - 1); } }\nvoid main() { Stack<String> s = new Stack(new List()); s.push("a"); s.push("b"); println("{}", s.top()); }', "b"),
    ("generic-null-arg", 'class A { int v; }\nclass Box<T> { T v; }\nvoid main() { Box<A?> b = new Box<A?>(null); println("{}", b.v == null); }', "true"),
    ("generic-compare-null", 'class Box<T> { T v; boolean has() { return this.v != null; } }\nvoid main() { }', "Q0230"),
    ("generic-text", 'class Box<T> { T v; String show() { return "" + this.v; } }\nvoid main() { }', "Q0230"),
    ("escape-this", 'class A { int v; void reg(List<A> l) { l.add(this); } }\nvoid main() { List<A> l = new List(); A a = new A(3); a.reg(l); a.v = 4; println("{}", l[0].v); }', "4"),
    ("private-word", "class A { private int v; }\nvoid main() { }", "Q0108"),
    ("null-if", 'class A { int v; }\nint f(A? a) { if a == null { return 0; } return a.v; }\nvoid main() { println("{} {}", f(null), f(new A(2))); }', "0 2"),
    ("null-while", 'class A { int v; A? next; }\nvoid main() { A? p = new A(1, new A(2, null)); int s = 0; while p != null { s += p.v; p = p.next; } println("{}", s); }', "3"),
    ("iface-to-iface", 'interface I { int f(); }\ninterface J { int g(); }\nclass A implements I, J { int v; int f() { return 1; } int g() { return 2; } }\nvoid main() { I i = new A(0); if i instanceof J j { println("{}", j.g()); } }', "2"),
    ("class-to-iface-test", 'interface J { int g(); }\nclass A { int v; }\nclass B extends A implements J { int g() { return 2; } }\nvoid main() { A a = new B(0); if a instanceof J j { println("{}", j.g()); } }', "2"),
    ("nullable-call-arg", 'class A { int v; }\nvoid f(A a) { }\nvoid main() { A? a = null; f(a); }', "Q0204"),
    ("list-of-arrays", 'void main() { List<int[]> l = new List(); l.add(new int[]{1, 2}); int[] a = l.get(0); a[0] = 9; println("{}", l.get(0)[0]); }', "9"),
    ("text-chars", 'void main() { String s = "abc"; println("{} {}", s.charAt(1) == "b", "abc".indexOf("c")); }', "true 2"),
    ("const-shape", 'final long M = 0x5DEECE66DL;\nfinal int A = 1 << 4;\nvoid main() { println("{} {}", M, A); }', "25214903917 16"),
    ("long-hash", 'void main() { long s = 42L; s = (s ^ 0x5DEECE66DL) & ((1L << 48) - 1L); s = (s * 0x5DEECE66DL + 0xBL) & ((1L << 48) - 1L); println("{}", (int) (s >>> 16)); }', "-1170105035"),
    ("compound-narrow", 'void main() { byte b = 127; b += 1; short s = 10; s *= 10000; int i = 5; i += 4294967296L; println("{} {} {}", b, s, i); }', "-128 -31072 5"),
    ("nested-fn-type", 'interface P { boolean test(int x); }\nvoid main() { P even = x -> x % 2 == 0; P not = x -> !even.test(x); println("{}", not.test(3)); }', "true"),
    ("depth-190", "int f(int n) { if n == 0 { return 0; } return 1 + f(n - 1); }\nvoid main() { int a = f(190); println(\"{}\", a); }", "190"),
    # Lambdas
    ("lambda-void", 'interface C { void take(int x); }\nvoid run(C c) { c.take(3); }\nvoid main() { List<int> l = new List(); run(x -> l.add(x)); println("{}", l.size()); }', "1"),
    ("lambda-this", 'interface F { int get(); }\nclass A { int v; F f() { return () -> this.v; } }\nvoid main() { A a = new A(1); F f = a.f(); a.v = 7; println("{}", f.get()); }', "7"),
    # Statements
    ("match-break", 'void main() { int n = 0; while n < 5 { match n { 2 => { break; } _ => { n += 1; } } } println("{}", n); }', "2"),
    ("after-return", "int f() { return 1; int x = 2; }\nvoid main() { }", ""),
    ("while-true-end", 'int f() { while true { return 3; } }\nvoid main() { println("{}", f()); }', "3"),
    ("index-once", 'int next(int[] c) { c[0] += 1; return c[0]; }\nvoid main() { int[] c = {0}; int[] a = {0, 0, 0}; a[next(c)] += 5; println("{} {} {}", a[0], a[1], c[0]); }', "0 5 1"),
    ("mutable-global", "int count = 0;\nvoid main() { }", "Q0"),
    ("nonnull-on-nonnull", 'class A { int v; }\nvoid main() { A? a = new A(1); if a != null { println("{}", a!.v); } A b = new A(2); println("{}", b!.v); }', "1\n2"),
    ("order", 'int tick(List<int> l, int v) { l.add(v); return v; }\nvoid main() { List<int> l = new List(); int r = tick(l, 1) - tick(l, 2) * tick(l, 3); println("{} {}{}{}", r, l[0], l[1], l[2]); }', "-5 123"),
    ("for-bound-once", 'void main() { int n = 3; int k = 0; for i in 0..n { n = 1; k += 1; } println("{}", k); }', "3"),
    ("depth", "int f(int n) { if n == 0 { return 0; } return 1 + f(n - 1); }\nvoid main() { int a = f(250); }", "Q0405"),
    # Names
    ("fn-named-h", "int h(int a) { return a; }\nvoid main() { }", "Q0217"),
    ("fn-named-reset", "void reset() { }\nvoid main() { }", "Q0217"),
    ("method-named-x", 'class P { int x; int y; int getX() { return this.x; } void reset() { this.x = 0; } int h() { return 1; } }\nvoid main() { P p = new P(1, 2); p.reset(); println("{} {}", p.x, p.h()); }', "0 1"),
    ("random", 'void main() { Random r = new Random(42); println("{}", r.nextInt(100)); }', "13"),
    # Since 2026-12-25; the porter still writes these in the older, longer way (docs/design/porter.md)
    ("later-class-field", 'class A { int v; B? b; }\nclass B { int w; A? a; List<A?> all; Map<int, A?> byId; }\nvoid main() { A a = new A(1, null); B b = new B(2, a, new List(), new Map()); a.b = b; println("{} {}", a.b!.w, b.a!.v); }', "2 1"),
    ("iface-extends", 'interface I { int f(); }\ninterface J extends I { int g(); }\nclass A implements J { int v; int f() { return 1; } int g() { return 2; } }\nvoid main() { J j = new A(0); I i = j; println("{} {} {}", j.f(), j.g(), i.f()); }', "1 2 1"),
    ("iface-default", 'interface I { int f(); default int twice() { return 2 * this.f(); } }\nclass A implements I { int f() { return 3; } }\nclass B implements I { int f() { return 3; } int twice() { return 0; } }\nvoid main() { I a = new A(); I b = new B(); println("{} {}", a.twice(), b.twice()); }', "6 0"),
    ("lambda-with-default", 'interface P { boolean test(int x); default P not() { return x -> !this.test(x); } }\nvoid main() { P even = x -> x % 2 == 0; println("{} {}", even.test(2), even.not().test(2)); }', "true false"),
    ("generic-method", 'interface Fn<A, B> { B apply(A a); }\nclass Box<T> { T v; <U> Box<U> map(Fn<T, U> f) { return new Box(f.apply(this.v)); } }\nvoid main() { Box<int> b = new Box(4); Box<String> s = b.map(x -> "n" + x); println("{}", s.v); }', "n4"),
    ("try-parse-int-32", 'void main() { match "2147483648".tryParseInt() { Ok(n) => { println("ok {}", n); } Err(e) => { println("err"); } } match "2147483648".tryParseLong() { Ok(n) => { println("ok {}", n); } Err(e) => { println("err"); } } }', "err\nok 2147483648"),
    ("parse-inf", 'void main() { match "inf".tryParseDouble() { Ok(d) => { println("ok {}", d); } Err(e) => { println("err"); } } }', "err"),
    ("const-text-number", 'final int A = 3;\nfinal String N = "n" + A;\nvoid main() { println("{}", N); }', "n3"),
    ("match-or", 'final int STONE = 1;\nfinal int DIRT = 2;\nString kind(int id) { match id { STONE | DIRT => { return "ground"; } _ => { return "other"; } } }\nvoid main() { println("{} {}", kind(2), kind(3)); }', "ground other"),
    ("enum-map-key", 'enum E { X, Y }\nvoid main() { Map<E, int> m = new Map(); m.put(E.Y, 7); println("{} {}", m.containsKey(E.X), m.getOrDefault(E.Y, 0)); }', "false 7"),
    ("round", 'import std.math;\nvoid main() { println("{} {}", math.round(-2.5), math.round(2.5)); }', "-3"),
]


def run(exe, source, folder, args=()):
    path = Path(folder) / "fact.qx"
    path.write_text(source, encoding="utf-8")
    cmd = [exe, "run", str(path), "--edition", "2026", "--seed", "1", *args]
    done = subprocess.run(cmd, capture_output=True, timeout=60)
    out = done.stdout.decode("utf-8", "replace").replace("\r\n", "\n").strip()
    err = done.stderr.decode("utf-8", "replace").replace("\r\n", "\n").strip()
    return done.returncode, out, err


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--qxide", required=True, help="a built qxide executable")
    p.add_argument("--only", default="", help="run the facts whose name contains this text")
    p.add_argument("--engine", action="append", choices=["ast", "ir", "jit"], help="default: all three")
    p.add_argument("--show", action="store_true", help="print every result")
    a = p.parse_args()
    bad = count = 0
    with tempfile.TemporaryDirectory() as folder:
        for name, source, want in FACTS:
            if a.only not in name:
                continue
            for engine in a.engine or ["ast", "ir", "jit"]:
                count += 1
                code, out, err = run(a.qxide, source, folder, ["--engine", engine])
                got = out if code == 0 else err.split("\n")[0]
                holds = want in got if want.startswith("Q0") else code == 0 and want in out
                bad += not holds
                if a.show or not holds:
                    tail = "" if holds else f" (expected {want!r})"
                    print(f"{'ok  ' if holds else 'DIFF'} {name} [{engine}]: {got!r}{tail}")
    print(f"{count - bad} of {count} facts hold")
    return bad != 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
