// `class`, `struct` values and `T?` of the 2026 edition (docs/design/classes.md) on every engine. The work is in functions
// without `println`, which native code can run.

use super::engine::Engine;
use super::{edition_tests, features};

fn run(src: &str) -> String {
    edition_tests::run(src)
}

fn prints(src: &str, lines: &[&str]) {
    let out = run(src);
    for line in lines {
        assert!(out.contains(line), "want {line}\n{src}\n{out}");
    }
}

fn reports(head: &str, cases: &[(&str, &str)]) {
    for (body, want) in cases {
        let out = run(&format!("{head}\nvoid main() {{ {body} }}"));
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
}

#[test]
fn classes_refer_to_each_other() {
    prints(
        "class Node { int value; Node? next; }
class Level { String name; List<Mob> mobs; }
class Mob { int hp; Level? level; Mob? target; }
enum Tag { Num(int n), Items(List<Tag> tags) }
Node? chain(int n) { Node? head = null; for i in 0..n { head = new Node(i, head); } return head; }
int sum(Node? head) { int s = 0; Node? at = head; while at != null { s += at.value; at = at.next; } return s; }
int last(Node? n) { if n == null { return -1; } if n.next == null { return n.value; } return last(n.next); }
Node? reverse(Node? head) { Node? done = null; Node? at = head; while at != null { Node? next = at.next; at.next = done; done = at; at = next; } return done; }
int total(Tag t) { match t { Num(n) => { return n; } Items(ts) => { int s = 0; for x in ts { s += total(x); } return s; } } }
boolean big(Mob? m) { return m != null && m.hp > 10; }
boolean small(Mob? m) { return m == null || m.hp <= 10; }
void main() {
    println(\"{} {} {}\", sum(chain(10)), last(chain(10)), sum(null));
    Node? r = reverse(chain(5)); println(\"r{} {}\", r!.value, last(r));
    Level l = new Level(\"over\", new List<Mob>()); Mob a = new Mob(20, l, null); Mob b = new Mob(5, l, a);
    l.mobs.add(a); l.mobs.add(b); a.target = b; b.target!.hp -= 1;
    println(\"{} {} {}\", a.hp, l.mobs[1].target == a, a.target != b);
    println(\"{} {} {} {}\", big(a), big(b), big(null), small(null));
    List<Tag> ts = new List<Tag>(); ts.add(Tag.Num(3)); ts.add(Tag.Num(4)); List<Tag> outer = new List<Tag>(); outer.add(Tag.Items(ts)); outer.add(Tag.Num(5));
    println(\"t{}\", total(Tag.Items(outer)));
}",
        &["45 0 0", "r0 4", "19 true false", "true false false true", "t12"],
    );
}

#[test]
fn nullable_values_are_tested_first() {
    prints(
        "class P { int x; P? next; } class Two<A, B> { A a; B b; } interface Op { int at(int a); }
String text(String? s) { if s == null { return \"none\"; } return s + \"!\"; }
int first(int[]? xs) { if xs != null && len(xs) > 0 { return xs[0]; } return -1; }
int pick(P? a, P? b) { if a == null || b == null { return 0; } return a.x + b.x; }
int until(P? p) { int n = 0; while true { if p == null { break; } n += p.x; p = p.next; } return n; }
int fresh() { P? p = null; p = new P(4, null); int a = p.x; if a > 3 { p = new P(5, null); } return p.x; }
void main() {
    int[] xs = {7}; println(\"{} {} {} {}\", text(null), text(\"a\"), first(null), first(xs));
    println(\"{} {} {} {}\", pick(null, null), pick(new P(1, null), new P(2, null)), until(new P(1, new P(2, null))), fresh());
    P?[] ps = new P?[3]; ps[1] = new P(9, null); int n = 0; for p in ps { if p != null { n += p.x; } } println(\"n{}\", n);
    P[] made = fill(3, i -> new P(i * i, null)); made[0].x = 5; println(\"{} {} {}\", made[0].x, made[1].x, made[2].x);
    var vs = fill(2, i -> new P(i + 3, null)); println(\"v{} {}\", vs[1].x, len(fill(4, i -> new P(i, null))));
    Two<int, int>[] ts = fill(2, i -> new Two(i, i + 1)); println(\"two{}\", ts[1].b);
    P? cap = new P(6, null); Op f = a -> { if cap != null { return cap.x + a; } return a; }; println(\"c{}\", f.at(1));
    Map<String, P?> m = new Map(); m.put(\"k\", null); P? got = m.getOrDefault(\"k\", new P(1, null)); println(\"{} {}\", got == null, m.size());
    Op? op = null; println(\"{}\", op == null); op = a -> a * 2; println(\"op{}\", op.at(4));
}",
        &[
            "none a! -1 7", "0 3 3 5", "n9", "5 1 4", "v4 4", "two2", "c7", "true 1", "true", "op8",
        ],
    );
    let head = "class P { int x; P? next; } P? find() { return null; } class Q2 { P p; }";
    reports(
        head,
        &[
            ("P? p = find(); println(\"{}\", p.x);", "Q0236"),
            ("P p = null;", "Q0204"),
            ("P p = find();", "Q0204"),
            ("var p = null;", "Q0236"),
            ("int? n = null;", "Q0236"),
            ("Qubit? q = null;", "Q0236"),
            ("Bit? q = null;", "Q0236"),
            ("P? p = new P(1, null); p = find(); int x = p.x;", "Q0236"),
            (
                "P? p = find(); if p != null { p = p.next; int x = p.x; }",
                "Q0236",
            ),
            (
                "P? p = find(); if p != null { while true { int x = p.x; p = p.next; } }",
                "Q0236",
            ),
            (
                "P? p = find(); if p != null || true { int x = p.x; }",
                "Q0236",
            ),
            ("P p = new P(1, null); int x = p.next.x;", "Q0236"),
            ("P[] ps = new P[3];", "Q0225"),
            ("Q2[] ps = new Q2[3];", "Q0225"),
            ("P? p = find(); int x = p!.x;", "Q0423"),
            ("P?[] ps = new P?[2]; int x = ps[0]!.x;", "Q0423"),
        ],
    );
}

#[test]
fn in_the_first_edition_the_words_are_names_and_structs_are_shared() {
    let src = "struct V { int n; } boolean same(V a, V b) { return a.n == b.n; }
void main() { int fill = 1; int super = 2; V a = new V(1); V b = a; b.n = 5; println(\"{} {} {}\", a.n, fill + super, same(a, b)); }";
    for e in [Engine::Ast, Engine::Ir, Engine::Jit] {
        let out = edition_tests::on(e, src);
        assert!(out.contains("5 3 true"), "{out}");
    }
    // Neither the keyword nor what classes add: a chain of itself, `==` between objects.
    for src in [
        "class A { int x; } void main() { }",
        "struct N { N[] next; } void main() { }",
        "struct V { int n; } void main() { V a = new V(1); println(\"{}\", a == a); }",
    ] {
        let out = edition_tests::on(Engine::Ast, src);
        assert!(out.contains("error"), "{out}");
    }
}

#[test]
fn the_formatter_knows_nullable_types() {
    let src = "class Node {\n    int value;\n}\n\nvoid main() {\n    Node?[] ns = new Node?[2];\n    int a = ns[0]!.value - 5L - x![0] + f(null, -1);\n    boolean b = !(ns[1] == null) && !c;\n}\n";
    let out = features::with_edition(true, || super::fmt::format(src));
    assert_eq!(out.ok().as_deref(), Some(src));
}

const ZOO: &str = "interface Named { String name(); }
class Animal implements Named {
    int hp; Animal? friend;
    String name() { return \"animal\"; }
    int power() { return this.hp; }
    int hit(int n) { this.hp -= n; return this.power(); }
    String label() { return this.name() + \"!\"; }
}
class Dog extends Animal {
    int bite;
    String name() { return \"dog\"; }
    int power() { return super.power() + this.bite; }
}
class Puppy extends Dog {
    boolean small;
    int power() { return super.power() * 10; }
}
class Cat extends Animal { String name() { return \"cat\"; } }
";

#[test]
fn a_class_extends_another() {
    let src = format!(
        "{ZOO}
int sum(List<Animal> all) {{ int s = 0; for a in all {{ s += a.power(); }} return s; }}
String names(Named[] all) {{ String s = \"\"; for a in all {{ s += a.name() + \",\"; }} return s; }}
int hits(Animal a) {{ return a.hit(1) + a.hit(1); }}
Animal pick(boolean dog) {{ if dog {{ return new Dog(5, null, 2); }} return new Cat(7, null); }}
int kind(Animal? a) {{
    if a instanceof Puppy p && p.small {{ return p.bite; }}
    if a instanceof Dog d {{ return d.bite + 100; }} else if a instanceof Cat d {{ return d.hp + 200; }}
    if a == null {{ return -1; }}
    return 0;
}}
int early(Animal a) {{ if !(a instanceof Dog d) {{ return -1; }} d.hp += 1; return d.hp * 10 + d.bite; }}
int chain(Animal? a) {{ int n = 0; Animal? at = a; while at instanceof Dog d {{ n += d.bite; at = d.friend; }} return n; }}
int cast(Animal a) {{ return ((Dog) a).bite; }}
int same() {{ Dog d = new Dog(5, null, 2); Animal a = d; a.hp = 9; if a == d {{ return d.hp; }} return 0; }}
void main() {{
    Puppy p = new Puppy(1, null, 2, true); Dog d = new Dog(5, p, 3);
    List<Animal> all = new List<Animal>(); all.add(p); all.add(d); all.add(new Cat(7, null)); all.add(new Animal(1, null));
    println(\"{{}} {{}} {{}}\", sum(all), hits(d), hits(p));
    println(\"{{}} {{}} {{}}\", names(new Named[]{{p, d, new Cat(1, null)}}), p.label(), pick(false).label());
    println(\"k {{}} {{}} {{}} {{}} {{}}\", kind(p), kind(d), kind(new Cat(7, null)), kind(null), kind(new Animal(1, null)));
    println(\"e {{}} {{}} {{}} {{}} {{}}\", early(d), early(new Cat(1, null)), chain(d), cast(pick(true)), same());
    Animal?[] slots = new Animal?[2]; slots[1] = d; Dog? got = (Dog) slots[1]; Dog? none = (Dog) slots[0];
    println(\"{{}} {{}} {{}}\", got!.bite, none == null, got == d);
    boolean both = slots[1] instanceof Dog && !(slots[0] instanceof Animal); println(\"b {{}}\", both);
}}"
    );
    // 30 + 8 + 7 + 1; 7 + 6; 20 + 10 (hp 0, then -1)
    prints(
        &src,
        &[
            "46 13 30",
            "dog,dog,cat, dog! cat!",
            "k 2 103 207 -1 0",
            "e 43 -1 5 2 9",
            "3 true true",
            "b true",
        ],
    );
}

#[test]
fn inheritance_is_checked() {
    let head = format!(
        "{ZOO} class Rock {{ int w; }} Animal some() {{ return new Cat(1, null); }}
void feed(Dog d) {{ }} void pet(Animal a) {{ }}"
    );
    reports(
        &head,
        &[
            ("feed(some());", "Q0204"),
            ("Animal a = new Dog(1, null, 2); int b = a.bite;", "Q0226"),
            ("Dog d = (Dog) some();", "Q0424"),
            ("Rock r = (Rock) some();", "Q0223"),
            ("boolean b = some() instanceof Rock;", "Q0223"),
            (
                "Animal a = some(); if a instanceof Dog d { } int x = d.bite;",
                "Q0236",
            ),
            (
                "Animal a = some(); int d = 1; if a instanceof Dog d { }",
                "Q0205",
            ),
            ("Dog[] ds = {}; Animal[] xs = ds;", "Q0204"),
            ("List<Animal> xs = new List<Dog>();", "Q0204"),
            ("Dog d = new Dog(1, null);", "Q0203"),
        ],
    );
    for (decls, want) in [
        ("class A extends B { int x; } class B extends A { int y; }", "Q0237"),
        ("struct S { int x; } class A extends S { int y; }", "Q0237"),
        ("class B<T> { T x; } class A extends B<int> { int y; }", "Q0237"),
        ("class B { int x; } class A extends B { int x; }", "Q0205"),
        ("class B { int f(int a) { return a; } } class A extends B { int f(long a) { return 1; } }", "Q0237"),
        ("class B { int f() { return 1; } } class A extends B { long f() { return 1; } }", "Q0237"),
        ("class B { void f(Qubit q) { h(q); } } class A extends B { void f(consume Qubit q) { discard(q); } }", "Q0237"),
        ("class B { int f() { return super.f(); } }", "Q0220"),
        ("interface I { int g(); } class B implements I { int f() { return 1; } } class A extends B { int y; }", "Q0232"),
    ] {
        let out = run(&format!("{decls}\nvoid main() {{ }}"));
        assert!(out.contains(want), "{decls}: want {want}\n{out}");
    }
}

// A call the object decides may run any of the methods, so none may do what an `if` on a
// measured bit forbids.
#[test]
fn replaced_methods_keep_the_qubit_rules() {
    let head = "class Gate { int n; void on(Qubit q) { x(q); } }
class Spin extends Gate { void on(Qubit q) { h(q); } }";
    let ok = run(&format!(
        "{head} void main() {{ Gate g = new Spin(1); Qubit q = qubit(); Qubit p = qubit(); Bit b = measure(p); if b {{ g.on(q); }} g.on(q); Bit c = measure(q); println(\"{{}}\", g.n); }}"
    ));
    assert!(!ok.contains("error"), "{ok}");
    let bad = run(&format!(
        "{head} class Look extends Gate {{ void on(Qubit q) {{ Qubit t = qubit(); Bit b = measure(t); }} }}
void main() {{ Gate g = new Spin(1); Qubit q = qubit(); Qubit p = qubit(); Bit b = measure(p); if b {{ g.on(q); }} discard(q); }}"
    ));
    assert!(bad.contains("Q0314"), "{bad}");
}

// Every way a stored struct reaches a second place. Each case changes one of the two and returns
// the other: `1` everywhere, as in C#. The same program with `class` shares the object.
const VALUES: &str = "interface Reads { int read(); }
KIND V implements Reads { int n; int read() { return this.n; } void inc() { this.n += 1; } V self() { return this; } }
KIND Box2 { V v; int k; }
KIND Pair2<A, B> { A a; B b; }
class Holder { V v; }
enum Opt2 { Some2(V v), None2 }
V made() { return new V(1); }
void change(V v) { v.n = 9; }
V back(V v) { return v; }
<T> T same(T t) { return t; }
<T> List<T> twice(T t) { List<T> l = new List(); l.add(t); l.add(t); return l; }
int var_() { V a = made(); V b = a; b.n = 9; return a.n; }
int assign() { V a = made(); V b = made(); b = a; b.n = 9; return a.n; }
int arg() { V a = made(); change(a); return a.n; }
int ret() { V a = made(); V b = back(a); b.n = 9; return a.n; }
int this_() { V a = made(); V b = a.self(); b.n = 9; return a.n; }
int field() { V a = made(); Box2 b = new Box2(a, 0); b.v.n = 9; return a.n; }
int fieldSet() { V a = made(); Box2 b = new Box2(made(), 0); b.v = a; a.n = 9; return b.v.n; }
int fieldGet() { Box2 b = new Box2(made(), 0); V a = b.v; a.n = 9; return b.v.n; }
int nested() { Box2 b = new Box2(made(), 0); Box2 c = b; c.v.n = 9; return b.v.n; }
int inClass() { V a = made(); Holder h = new Holder(a); h.v.n = 9; return a.n; }
int elem() { V a = made(); V[] xs = {a, a}; xs[0].n = 9; return xs[1].n; }
int elemSet() { V[] xs = new V[2]; xs[0] = made(); xs[1] = xs[0]; xs[0].n = 9; return xs[1].n; }
int elemGet() { V[] xs = {made()}; V a = xs[0]; a.n = 9; return xs[0].n; }
int each() { V[] xs = {made()}; for x in xs { V y = x; y.n = 9; } return xs[0].n; }
int listAdd() { V a = made(); List<V> l = new List<V>(); l.add(a); a.n = 9; return l.get(0).n; }
int listGet() { List<V> l = new List<V>(); l.add(made()); V a = l.get(0); a.n = 9; return l[0].n; }
int listEach() { List<V> l = new List<V>(); l.add(made()); for x in l { V y = x; y.n = 9; } return l[0].n; }
int toArray() { List<V> l = new List<V>(); l.add(made()); V[] xs = l.toArray(); xs[0].n = 9; return l[0].n; }
int map() { V a = made(); Map<String, V> m = new Map(); m.put(\"k\", a); a.n = 9; return m.getOrDefault(\"k\", a).n; }
int mapGet() { Map<String, V> m = new Map(); m.put(\"k\", made()); match m.get(\"k\") { Some(v) => { v.n = 9; } None => { } } return m.getOrDefault(\"k\", made()).n; }
int mapValues() { Map<String, V> m = new Map(); m.put(\"k\", made()); V[] xs = m.values(); xs[0].n = 9; return m.getOrDefault(\"k\", made()).n; }
int payload() { V a = made(); Opt2 o = Opt2.Some2(a); a.n = 9; match o { Some2(v) => { return v.n; } None2 => { return 0; } } }
int bound() { Opt2 o = Opt2.Some2(made()); match o { Some2(v) => { v.n = 9; } None2 => { } } match o { Some2(v) => { return v.n; } None2 => { return 0; } } }
int iface() { V a = made(); Reads r = a; a.n = 9; return r.read(); }
int unboxed() { V a = made(); Reads r = a; V b = (V) r; b.n = 9; return r.read(); }
int lambda() { V a = made(); Reads r = () -> a.n; a.n = 9; return r.read(); }
int generic() { V a = made(); V b = same(a); b.n = 9; return a.n; }
int genericTwice() { List<V> l = twice(made()); l[0].n = 9; return l[1].n; }
int genericPair() { V a = made(); Pair2<V, int> p = new Pair2(a, 1); Pair2<V, int> q = p; q.a.n = 9; return p.a.n; }
int filled() { V a = made(); V[] xs = fill(2, i -> a); xs[0].n = 9; return xs[1].n; }
int orElse() { V a = made(); Option<V> none = Option.None; V b = none.orElse(a); b.n = 9; return a.n; }
void main() {
    println(\"{} {} {} {} {} {} {} {} {} {}\", var_(), assign(), arg(), ret(), this_(), field(), fieldSet(), fieldGet(), nested(), inClass());
    println(\"{} {} {} {} {} {} {} {} {} {}\", elem(), elemSet(), elemGet(), each(), listAdd(), listGet(), listEach(), toArray(), map(), mapGet());
    println(\"{} {} {} {} {} {} {} {} {} {} {}\", mapValues(), payload(), bound(), iface(), unboxed(), lambda(), generic(), genericTwice(), genericPair(), filled(), orElse());
}";

#[test]
fn structs_are_values_and_classes_are_not() {
    let out = run(&VALUES.replace("KIND", "struct"));
    let ones = |n: usize| vec!["1"; n].join(" ");
    for line in [ones(10), ones(11)] {
        assert!(out.contains(&line), "{out}");
    }
    assert!(!out.contains('9'), "{out}");
    let shared = run(&VALUES
        .replace("KIND", "class")
        .replace("new V[2]", "fill(2, i -> made())"));
    let nines = ["9"; 10].join(" ");
    assert_eq!(shared.matches(&nines).count(), 3, "{shared}");
}

// An array is shared even where a struct would be copied: its elements stay the same places.
#[test]
fn arrays_of_structs_are_not_copied() {
    prints(
        "interface F { int at(int i); } <T> T same(T t) { return t; }
struct V { int n;
    void viaGeneric(V[] xs) { V[] ys = same(xs); this.n += 1; }
    void viaLambda(V[] xs) { F f = i -> xs[i].n; this.n += 1; }
    int seen(V[] xs) { F f = i -> xs[i].n; this.n += 1; return f.at(0); } }
int a() { V[] xs = {new V(1)}; xs[0].viaGeneric(xs); return xs[0].n; }
int b() { V[] xs = {new V(1)}; xs[0].viaLambda(xs); return xs[0].n; }
int c() { V[] xs = {new V(1)}; return xs[0].seen(xs); }
void main() { println(\"{} {} {}\", a(), b(), c()); }",
        &["2 2 2"],
    );
}

// The names `T` and `E` are free for a program's own types (`fill` has a `T` of its own).
#[test]
fn types_named_like_the_parameter_of_fill() {
    prints(
        "class T { int n; } class T1 { int n; }
void main() { T[] a = fill(3, i -> new T(i)); T1[] b = fill(2, i -> new T1(i + 5)); Option<T> o = Option.Some(a[2]);
 match o { Some(v) => { println(\"{} {}\", v.n, b[1].n); } None => { } } }",
        &["2 6"],
    );
}

// A long chain is freed without recursion.
#[test]
fn long_chains_are_dropped() {
    prints(
        "class Node { int v; Node? next; }
Node? chain(int n) { Node? h = null; for i in 0..n { h = new Node(i, h); } return h; }
void main() { Node? h = chain(300000); println(\"{}\", h!.v); h = null; println(\"done\"); }",
        &["299999", "done"],
    );
}

// `qxide fix --classes` keeps what a program with shared structs prints.
#[test]
fn shared_structs_become_classes() {
    let src = "struct V { int n; double d; } enum Kind { One(V v), Two }
struct B { V v; String s; int[][] g; List<int> l; Kind k; boolean on; long far;
    V[] more(int n) { return new V[n]; } }
struct N { float f; short s; byte b; }
int len2(int n) { return n + 1; }
void main() {
    B[] bs = new B[3]; B b = bs[0]; b.v.n = 5; b.l.add(1); int k = 2;
    V[][] grid = new V[2][k]; grid[1][1].n = 7; V[] vs = bs[1].more(len2(len(new V[2]))); vs[0].n = 4;
    Kind[] ks = new Kind[2]; match ks[0] { One(v) => { v.n = 6; } Two => { } } int[] plain = new int[2]; N[] ns = new N[2]; ns[1].f += 0.5f;
    println(\"{} {} {} {}\", bs[0].v.n, bs[1].v.n, bs[0].l.size(), bs[1].l.size());
    println(\"{} {} {} {} {}\", grid[1][1].n, grid[0][1].n, len(vs), vs[0].n + vs[2].n, len(plain));
    match ks[0] { One(v) => { println(\"k{}\", v.n); } Two => { } }
}";
    let done = super::to_classes("t.qx", src);
    let (out, left) = done.unwrap_or_else(|e| panic!("{}", e.0));
    assert!(left.is_empty(), "{left:?}");
    assert!(!out.contains("struct"), "{out}");
    // What the source printed while the structs of the edition were shared.
    prints(&out, &["5 0 1 0", "7 0 3 4 2", "k6"]);
}

// Paths go through a struct without copying it.
#[test]
fn stores_reach_the_struct_in_place() {
    prints(
        "struct V { int n; void inc() { this.n += 1; } } struct B { V v; } class H { B b; V[] vs; }
int go() {
    H h = new H(new B(new V(1)), new V[2]); h.b.v.n = 5; h.b.v.inc(); h.vs[1].n = 7; h.vs[1].inc(); h.b.v.n += h.vs[1].n;
    List<V> l = new List<V>(); l.add(new V(1)); l[0].n = 3; l[0].inc();
    return h.b.v.n * 100 + h.vs[1].n * 10 + l[0].n + h.vs[0].n;
}
void main() { println(\"{}\", go()); }",
        &["1484"],
    );
    reports(
        "interface I { } struct W implements I { float f; } struct V { int n; } struct B { V v; } class C { V v; } V f() { return new V(1); } C c() { return new C(new V(1)); }",
        &[
            ("f().n = 2;", "Q0238"),
            ("List<B> l = new List<B>(); l.add(new B(f())); l.get(0).v.n = 2;", "Q0238"),
            ("c().v.n = 2; println(\"ok{}\", 1);", "ok1"),
            ("V[] vs = {f()}; for v in vs { v.n = 2; }", "Q0238"),
            ("List<B> l = new List<B>(); for b in l { b.v.n = 2; }", "Q0238"),
            ("C[] cs = {c()}; for x in cs { x.v.n = 2; } println(\"ok{}\", cs[0].v.n);", "ok2"),
            ("I i = new W(1.5f); if i instanceof W w { }", "not an object"),
            ("I i = new W(1.5f); if i instanceof W { println(\"w{}\", ((W) i).f); }", "w1.5"),
            ("V? v = null;", "Q0236"),
        ],
    );
}

// `null`, `x!`, `==`, `instanceof` and casts in native code: every place a `T?` can be kept, each
// with and without a value, and what each reports when it is `null`.
#[test]
fn nullable_values_run_in_native_code() {
    let decls = "interface I { int id(); }
class A implements I { int v; A? next; String? name; int[]? xs; I? any; int id() { return this.v; } }
class B extends A { int w; int id() { return this.w; } }
class C extends B { }
struct S { A? a; int k; }
enum E { None, Some(A? a) }
A mk(int v, A? n) { return new A(v, n, null, null, null); }
A? pick(A a, int k) { if k % 2 == 0 { return a; } return null; }
int walk(A? h) { int s = 0; A? n = h; while n != null { s += n!.v; n = n!.next; } return s; }
int deep(A a) { return a.next!.next!.v + len(a.next!.xs!) + a.next!.xs![1]; }
int kinds(A a) { int s = 0; if a instanceof B { s += 1; } if a instanceof C { s += 10; } if a instanceof A { s += 100; } I i = a; if i instanceof B b { s += b.w * 1000; } if a instanceof B b { b.w += 1; } return s; }
int arrays(A?[] all) { int s = 0; for i in 0..len(all) { if all[i] == null { s += 1; all[i] = mk(i, null); } else { s += all[i]!.v * 10; all[i] = null; } } return s; }
int same(A a, A b, A? c) { int s = 0; if a == b { s += 1; } if a != b { s += 2; } if c == a { s += 4; } if c == null { s += 8; } if a.any == null { s += 16; } if a.name == null { s += 32; } if a.xs == a.xs { s += 64; } return s; }
int held(A a, int k) { S s = new S(pick(a, k), k); E e = E.Some(s.a); int r = 0; match e { Some(x) => { if x != null { r += x!.v; } } None => { } } a.any = s.a; a.name = \"n\" + k; if a.any != null { r += a.any!.id(); } A? t = s.a; s.a = null; if t != null && s.a == null { r += 100; } a.any = null; return r + len(a.name!); }
int cast(A a) { return ((B) a).w; }
int unwrap(A? a) { return a!.v; }
int inner(A a) { return a.next!.v; }
int name(A a) { return len(a.name!); }
int swap(A a) { int s = 0; for i in 0..3 { A n = a.next!; a.next = mk(n.v + 1, null); s += n.v; } return s; }
";
    let main = |body: &str| {
        format!("{decls}void main() {{ A z = mk(3, null); A y = new A(2, z, \"y\", new int[]{{7, 8}}, null); A x = mk(1, y); B b = new B(5, x, null, null, null, 6); C c = new C(4, null, null, null, null, 9); {body} }}")
    };
    let good = main(
        "println(\"a{} {} {}\", walk(x), walk(null), deep(x)); println(\"b{} {} {} {}\", kinds(x), kinds(b), kinds(c), b.w);
 A?[] all = {null, x, null}; println(\"c{} {}\", arrays(all), arrays(all)); println(\"d{} {} {}\", same(x, x, x), same(x, y, null), same(y, x, y));
 println(\"e{} {} {}\", held(x, 2), held(x, 3), x.any == null); println(\"f{} {} {}\", cast(b), unwrap(x), swap(x));",
    );
    let out = run(&good);
    // `all[2]` is made with v = 2, `all[0]` with v = 0.
    for line in [
        "a6 0 13",
        "b100 6101 9111 7",
        "c12 21",
        "d117 122 86",
        "e104 2 true",
        "f7 1 9",
    ] {
        assert!(out.contains(line), "want {line}\n{out}");
    }
    for (bad, code) in [
        ("cast(x)", "Q0424"),
        ("unwrap(null)", "Q0423"),
        ("inner(z)", "Q0423"),
        ("name(x)", "Q0423"),
        ("deep(y)", "Q0423"),
    ] {
        let out = run(&main(&format!("println(\"{{}}\", {bad});")));
        assert!(out.contains(code), "{bad}: want {code}\n{out}");
    }
}

// What a `match` arm finds out about `null` holds in that arm, and after the `match` only if every
// arm that gets there found it out.
#[test]
fn match_arms_do_not_share_null_checks() {
    let program = |body: &str| {
        format!(
            "class P {{ int x; }}\nenum K {{ A, B, C }}\nint f(K k, P? p) {{ {body} }}\nvoid main() {{ println(\"<{{}} {{}}>\", f(K.A, new P(4)), f(K.B, new P(4))); }}"
        )
    };
    for body in [
        "p = null; match k { A => { p = new P(1); } _ => { } } return p.x;",
        "p = null; match k { _ => { } } return p.x;",
        "p = null; match k { A => { } B => { p = new P(1); } C => { return 0; } } return p.x;",
        "p = null; match k { A => { p = new P(1); } _ => { return p.x; } } return 0;",
        "if p == null { return 0; } match k { A => { p = null; } _ => { } } return p.x;",
        "if p == null { return 0; } while true { match k { A => { p = null; break; } _ => { return 1; } } } return p.x;",
        "while true { match k { A => { p = new P(1); break; } _ => { break; } } } return p.x;",
        "p = new P(1); int n = 0; while n < 2 { n += p.x; match k { A => { p = null; continue; } _ => { } } } return n;",
    ] {
        let out = run(&program(body));
        assert!(out.contains("Q0236"), "{body}\n{out}");
    }
    for (body, want) in [
        (
            "if p == null { return 0; } match k { A => { p = null; } _ => { return p.x; } } return 1;",
            "<1 4>",
        ),
        (
            "if p == null { return 0; } match k { A => { p = null; return 2; } _ => { } } return p.x;",
            "<2 4>",
        ),
        (
            "p = null; match k { A => { p = new P(1); } _ => { p = new P(2); } } return p.x;",
            "<1 2>",
        ),
        (
            "p = null; match k { A => { p = new P(1); } _ => { return 9; } } return p.x;",
            "<1 9>",
        ),
        (
            "match k { A => { if p == null { return 0; } match k { A => { } _ => { p = null; return 3; } } return p.x; } _ => { return 5; } }",
            "<4 5>",
        ),
    ] {
        let out = run(&program(body));
        assert!(out.contains(want), "{body}\n{out}");
    }
}

// A field or element of a value struct type is one place: a store that began, or a method that
// runs on it, still means that place after another value was put there. The values are those of the
// same program in C#.
#[test]
fn stores_reach_a_place_whose_value_was_replaced() {
    prints(
        "struct V { int x; int y; void swapped(E e) { e.pos = new V(50, 60); this.x += 1; } }
struct W { V a; V b; int n; }
struct Pair<T> { T first; T second; }
class E { V pos; W w; V[] vs;
    int reset() { this.pos = new V(50, 60); this.w = new W(new V(7, 8), new V(9, 10), 11); return 7; }
    int set() { this.pos.x = this.reset(); return this.pos.x * 100 + this.pos.y; }
    int add() { this.pos.x += this.reset(); return this.pos.x * 100 + this.pos.y; }
    int deep() { this.w.b.y = this.reset(); return this.w.a.x * 1000 + this.w.b.x * 100 + this.w.b.y; } }
E make() { V[] vs = {new V(1, 2), new V(3, 4)}; return new E(new V(1, 2), new W(new V(1, 2), new V(3, 4), 5), vs); }
int swap(V[] a) { a[0] = new V(50, 60); return 7; }
int elem() { V[] a = new V[1]; a[0].x = swap(a); return a[0].x * 100 + a[0].y; }
int method() { E e = make(); e.pos.swapped(e); return e.pos.x * 100 + e.pos.y; }
int apart() { E e = make(); V v = e.pos; e.pos = e.vs[1]; e.vs[1].x = 9; e.vs[0] = e.pos; e.pos.y = 8; v.x += 5; return v.x * 10000 + e.pos.x * 1000 + e.pos.y * 100 + e.vs[0].x * 10 + e.vs[0].y; }
int nested() { E e = make(); W w = new W(new V(6, 6), new V(7, 7), 8); e.w = w; w.a.x = 1; e.w.a = e.w.b; e.w.b.x = 2; return e.w.a.x * 100 + e.w.b.x * 10 + w.a.x; }
int moved(E e) { e.vs = new V[2]; return 1; }
int order() { E e = make(); V[] old = e.vs; e.vs[moved(e)] = new V(40, 41); return old[1].x * 100 + e.vs[1].x; }
<T> void put(T[] to, int i, T v) { to[i] = v; }
int generic() { V[] a = {new V(1, 1), new V(2, 2)}; put(a, 0, a[1]); a[1].x = 5; int[] n = {1}; put(n, 0, 3); Pair<V> p = new Pair(a[0], a[1]); p.first = p.second; p.second.x = 6; return a[0].x * 1000 + n[0] * 100 + p.first.x * 10 + p.second.x; }
void main() { println(\"<{} {} {} {} {}>\", make().set(), make().add(), make().deep(), elem(), method()); println(\"<{} {} {} {} {}>\", apart(), nested(), order(), generic(), 0); }",
        &["<760 860 7907 760 5160>", "<63834 721 4000 2356 0>"],
    );
    reports(
        "struct V { int x; } int f(int z) { return 1 / z; }",
        &[
            ("V[] a = new V[1]; a[3] = new V(f(0));", "Q0402"),
            ("V[] a = new V[1]; a[3] = new V(f(1));", "Q0403"),
        ],
    );
}

// Programs without generics and methods, which need no other work from `mono`.
#[test]
fn plain_programs_copy_structs_too() {
    prints(
        "struct C { int n; } class H { C c; }
void set(C c) { c.n = 9; }
int f() { C a = new C(1); C b = a; b.n = 8; set(a); H h = new H(a); C c = h.c; c.n = 7; C[] cs = {a, a}; cs[0].n = 6; return a.n * 100 + h.c.n * 10 + cs[1].n; }
void main() { println(\"{}\", f()); C a = new C(2); var b = a; b.n = 5; println(\"{} {}\", a.n, b.n); }",
        &["111", "2 5"],
    );
}

// `new P(1).f();` as a statement, in both editions. `new` stays a name elsewhere.
#[test]
fn statements_may_begin_with_new() {
    let src =
        "struct P { int x; int[] to; P add(int n) { this.to[0] += this.x * n; return this; } }
struct Box<T> { T v; void put(T[] to) { to[1] = this.v; } }
int calls() {
    int[] to = {0, 0, 0};
    new P(2, to).add(10);
    new P(1, to).add(1).add(2);
    new Box<int>(7).put(to);
    new Box(to[1] + 1).put(to);
    new P(5, to);
    new List<int>().add(3);
    if to[0] > 0 { new P(100, to).add(1); }
    int new = 3;
    new += 1;
    return to[0] * 100 + to[1] * 10 + new;
}
void main() { println(\"<{}>\", calls()); }";
    prints(src, &["<12384>"]);
    let first = features::with_edition(false, || edition_tests::on(Engine::Dual, src));
    assert!(first.contains("<12384>"), "{first}");
    prints(
        "class C { int n; int[] to; void f() { this.to[0] = this.n; } } class D extends C { void f() { super.f(); this.to[0] *= 2; } }
int go() { int[] to = {0}; new D(4, to).f(); int a = to[0]; new C(3, to).n = 1; return a * 10 + to[0]; }
void main() { println(\"<{}>\", go()); }",
        &["<88>"],
    );
    reports(
        "struct V { int x; }",
        &[
            ("new V(1).x = 2;", "Q0238"),
            ("new V(1)", "Q0"),
            ("new V(1).y();", "Q0"),
        ],
    );
}

#[test]
fn type_arguments_are_found_through_nullable_parameters() {
    prints(
        "class N<V> { V v; N<V>? next; }
<V> int size(N<V>? n) { int k = 0; N<V>? at = n; while at != null { k += 1; at = at.next; } return k; }
<T> int count(List<T>? l) { if l == null { return 0; } return l.size(); }
<T> T or(T[]? xs, T x) { if xs == null { return x; } return xs[0]; }
void main() {
    N<int> a = new N<int>(1, null); N<int>? b = new N<int>(2, a);
    List<String>? none = null; int[]? xs = null;
    println(\"{} {} {} {}\", size(a), size(b), count(none), count(new List<String>()));
    println(\"{} {} {}\", or(xs, 5), or(new int[]{7}, 5), or(null, 6));
}",
        &["1 2 0 0", "5 7 6"],
    );
}

#[test]
fn a_method_of_a_wrong_receiver_is_not_an_error_of_its_own() {
    let out = edition_tests::run(
        "void main() { String s = \"a{}\".replace(\"a\", \"b\"); println(\"{}\", s); }",
    );
    assert!(out.contains("Q0214") && !out.contains("Q0203"), "{out}");
}

#[test]
fn type_arguments_are_found_through_implemented_interfaces() {
    prints(
        "interface Fn<A, B> { B apply(A x); }
class Off implements Fn<int, String> { int k; String apply(int x) { return \"v\" + (x + this.k); } }
class Far extends Off { String apply(int x) { return super.apply(x) + \"!\"; } }
struct Twin<T> implements Fn<int, T[]> { T it; T[] apply(int x) { T[] r = {this.it, this.it}; return r; } }
<C> C run(Fn<int, C> f) { return f.apply(1); }
<C> C or(Fn<int, C>? f, C other) { if f == null { return other; } return f.apply(2); }
void main() {
    println(\"{} {} {}\", run(new Off(2)), run(new Far(3)), len(run(new Twin<double>(1.5))));
    println(\"{} {}\", or(new Off(5), \"no\"), or(null, \"no\"));
}",
        &["v3 v4! 2", "v7 no"],
    );
}

#[test]
fn a_null_check_in_a_lambda_says_nothing_about_the_code_after_it() {
    prints(
        "class N { int v; }
interface P { int at(int d); }
N? find(int k) { if k > 0 { return new N(k); } return null; }
void main() {
    N? none = find(0); N? seen = find(1);
    P q = d -> { if none == null { return -d; } return none.v; };
    println(\"{} {} {}\", q.at(4), seen != none, none == null);
}",
        &["-4 true true"],
    );
    let out = edition_tests::run(
        "class N { int v; } interface P { int at(int d); }
void main() { N? n = null; P q = d -> { if n == null { return d; } return n.v; }; println(\"{}\", n.v); }",
    );
    assert!(out.contains("error"), "{out}");
    assert!(!out.contains("Q0423"), "{out}");
}

const MAPS: &str = "interface F<A, B> { B on(A a); }
interface G<A, T> { A on(A a, T t); }
<A, B> List<B> map(List<A> l, F<A, B> f) { List<B> r = new List<B>(); for v in l { r.add(f.on(v)); } return r; }
<A, T> A fold(List<T> l, A a, G<A, T> f) { A r = a; for v in l { r = f.on(r, v); } return r; }
List<int> upTo(int n) { List<int> l = new List<int>(); for i in 0..n { l.add(i); } return l; }
class Animal { String name() { return \"animal\"; } }
class Dog extends Animal { String name() { return \"dog\"; } }
";

#[test]
fn what_a_lambda_returns_decides_a_type_argument() {
    prints(
        &format!(
            "{MAPS}
void main() {{
    var l = upTo(4);
    var m = map(l, n -> n * 2);
    println(\"{{}} {{}}\", m.size(), m[3]);
    println(\"{{}}\", map(map(l, n -> n + 1), n -> \"<\" + n + \">\")[2]);
    println(\"{{}}\", fold(map(l, n -> {{ if n > 2 {{ return 0.5; }} return n; }}), 0.0, (a, d) -> a + d));
    var pets = map(l, n -> {{ if n == 1 {{ return new Dog(); }} return new Animal(); }});
    println(\"{{}} {{}}\", pets[0].name(), pets[1].name());
    var some = map(l, n -> {{ if n == 0 {{ return null; }} return new Dog(); }});
    println(\"{{}} {{}}\", some[0] == null, some[1] == null);
    long big = 3000000000L;
    println(\"{{}}\", map(l, n -> n + big)[1]);
}}"
        ),
        &[
            "4 6",
            "<3>",
            "3.5",
            "animal dog",
            "true false",
            "3000000001",
        ],
    );
}

#[test]
fn a_type_parameter_of_the_caller_may_have_the_callees_name() {
    let out = edition_tests::run(
        &format!(
            "{MAPS}
class Box<T> {{
    List<T> all;
    List<T> twice() {{ return fold(this.all, new List<T>(), (acc, v) -> {{ acc.add(v); acc.add(v); return acc; }}); }}
}}
void main() {{ println(\"{{}}\", new Box<int>(upTo(3)).twice().size()); }}"
        ),
    );
    assert!(out.starts_with("[Text(\"6\\n\")]"), "{out}");
}

#[test]
fn errors_in_a_lambda_without_a_known_result_are_its_own() {
    let main = |body: &str| edition_tests::run(&format!("{MAPS}\nvoid main() {{ {body} }}"));
    // One error, for the name, not another for the lambda around it.
    let out = main("var m = map(upTo(2), n -> n + nope);");
    assert!(out.contains("nope") && !out.contains("Q0235"), "{out}");
    assert_eq!(out.matches("error[").count(), 1, "{out}");
    let out = main("var m = map(upTo(2), n -> { int k = n; });");
    assert!(out.contains("Q0235"), "{out}");
    let out = main("int k = 1; var m = map(upTo(2), n -> n + k); k = 2;");
    assert_eq!(out.matches("Q0235").count(), 1, "{out}");
}

#[test]
fn lambdas_deep_inside_each_other_are_checked_quickly() {
    let mut e = "n".to_string();
    for _ in 0..24 {
        e = format!("map(upTo(1), n -> {e}).size()");
    }
    let e = e.replace("n ->", "q ->");
    let out = edition_tests::run(&format!(
        "{MAPS}\nvoid main() {{ int n = 7; println(\"{{}}\", {e}); }}"
    ));
    assert!(out.starts_with("[Text(\"1\\n\")]"), "{out}");
}

#[test]
fn a_loop_in_a_lambda_goes_through_a_captured_collection() {
    let out = edition_tests::run(
        "interface F<A, B> { B at(A a); }
<T> F<T, T> chain(List<F<T, T>> all) { return v -> { T r = v; for f in all { r = f.at(r); } return r; }; }
void main() {
    List<int> c = new List<int>(); c.add(5); c.add(6); int[] a = {1, 2};
    F<int, int> sum = v -> { int k = v; for x in c { for y in a { k += x * y; } } return k; };
    F<int, F<int, int>> deep = v -> w -> { int k = v * w; for x in c { k += x; } return k; };
    List<F<long, long>> l = new List<F<long, long>>(); l.add(n -> n + 1L); l.add(n -> n * 10L);
    println(\"{} {} {}\", sum.at(4), deep.at(2).at(3), chain(l).at(4L));
}",
    );
    assert!(out.starts_with("[Text(\"37 17 50\\n\")]"), "{out}");
}

#[test]
fn a_loop_goes_through_what_a_generic_call_returns() {
    let out = edition_tests::run(
        "class Box<T> { T it; List<T> twice() { List<T> l = new List<T>(); l.add(this.it); l.add(this.it); return l; } }
<T> T[] pair(T a, T b) { return new T[]{a, b}; }
void main() {
    double sum = 0.0;
    for d in new Box<double>(1.5).twice() { sum += d; }
    for n in pair(3, 4) { sum += n; }
    println(\"{}\", sum);
}",
    );
    assert!(out.starts_with("[Text(\"10.0\\n\")]"), "{out}");
}
