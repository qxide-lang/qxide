// `extends` and `default` methods of interfaces in the 2026 edition (docs/design/classes.md) on
// every engine.

use super::engine::Engine;
use super::{edition_tests, features};

fn prints(src: &str, want: &[&str]) {
    let out = edition_tests::run(src);
    let want = want.join(r"\n") + r"\n";
    assert!(out.contains(&want), "want {want}\n{src}\n{out}");
}

fn reports(cases: &[(&str, &str)]) {
    for (src, want) in cases {
        let src = if src.contains("void main()") {
            src.to_string()
        } else {
            format!("{src} void main() {{ }}")
        };
        let out = edition_tests::run(&src);
        assert!(out.contains(want), "{src}: want {want}\n{out}");
    }
}

#[test]
fn an_interface_has_the_methods_of_the_ones_above() {
    prints(
        "interface Named { String name(); }
interface Shape extends Named { double area(); }
interface Solid extends Shape, Sized { double depth(); }
interface Sized { int size(); }
class Box implements Solid { int n; String name() { return \"box\"; } double area() { return 6.0 * this.n * this.n; } double depth() { return this.n * 1.0; } int size() { return this.n; } }
struct Dot implements Shape { int at; String name() { return \"dot\" + this.at; } double area() { return 0.0; } }
enum Kind implements Shape { Flat, Wide(int w); String name() { return \"kind\"; } double area() { match this { Flat => { return 1.0; } Wide(w) => { return w * 1.0; } } } }
String of(Named n) { return n.name(); }
double all(List<Shape> xs) { double s = 0.0; for x in xs { s += x.area(); } return s; }
<T extends Solid> int bounded(T t) { return t.size() + len(t.name()) + len(of(t)); }
<T extends Named> int loose(T t) { return len(t.name()); }
<T extends Shape> int through(T t) { return loose(t); }
void main() {
    Solid s = new Box(2); Shape h = s; Named n = h; Sized z = s;
    println(\"{} {} {} {}\", of(s), of(h), n.name(), z.size());
    List<Shape> xs = new List(); xs.add(s); xs.add(new Dot(4)); xs.add(Kind.Wide(3)); xs.add(h);
    println(\"{} {}\", all(xs), of(xs[1]));
    println(\"{} {}\", bounded(new Box(5)), through(new Dot(12)));
    println(\"{} {} {}\", n instanceof Shape, n instanceof Solid, xs[1] instanceof Solid);
    Solid back = (Solid) n; println(\"{}\", back.depth());
}",
        &["box box box 2", "51.0 dot4", "11 5", "true true false", "2.0"],
    );
}

#[test]
fn a_default_method_is_kept_or_replaced() {
    prints(
        "interface Named { String name(); default String hello() { return \"hi \" + this.name(); } default String twice() { return this.hello() + this.hello(); } }
interface Loud extends Named { default String hello() { return this.name() + \"!\"; } }
struct A implements Named { int n; String name() { return \"a\" + this.n; } }
struct B implements Named { String s; String name() { return this.s; } String hello() { return \"own\"; } }
class C implements Loud { String name() { return \"c\"; } }
class D extends C { String name() { return \"d\"; } }
class E extends D { String hello() { return \"e:\" + super.hello(); } }
class F extends C implements Named { }
enum G implements Named { X, Y(int n); String name() { return \"g\"; } }
String call(Named n) { return n.twice(); }
<T extends Named> String bound(T t) { return t.twice() + t.hello(); }
String object(C c) { return c.hello() + c.twice(); }
void main() {
    println(\"{} {} {}\", new A(1).hello(), new A(2).twice(), call(new A(3)));
    println(\"{} {} {}\", new B(\"b\").twice(), call(new B(\"b\")), bound(new B(\"b\")));
    println(\"{} {} {}\", new C().twice(), call(new C()), bound(new C()));
    println(\"{} {} {}\", new D().twice(), call(new D()), bound(new D()));
    println(\"{} {} {}\", new E().twice(), call(new E()), bound(new E()));
    println(\"{} {} {}\", object(new C()), object(new D()), object(new E()));
    println(\"{} {}\", call(new F()), call(G.Y(3)));
}",
        &[
            "hi a1 hi a2hi a2 hi a3hi a3",
            "ownown ownown ownownown",
            "c!c! c!c! c!c!c!",
            "d!d! d!d! d!d!d!",
            "e:d!e:d! e:d!e:d! e:d!e:d!e:d!",
            "c!c!c! d!d!d! e:d!e:d!e:d!",
            "c!c! hi ghi g",
        ],
    );
}

#[test]
fn a_bound_finds_the_method_of_the_class() {
    // The class of the object decides, not the type argument.
    prints(
        "interface I { int f(); }
class P implements I { int f() { return 1; } }
class Q extends P { int g; }
class R extends Q { int f() { return 3; } }
<T extends I> int run(T t) { return t.f(); }
void main() { P p = new R(0); Q q = new Q(0); println(\"{} {} {} {}\", run(p), run(q), run(new R(0)), run(new P())); }",
        &["3 1 3 1"],
    );
}

#[test]
fn generic_interfaces_extend_and_have_defaults() {
    prints(
        "interface Source<T> { T get(int i); int size(); default T first() { return this.get(0); } default List<T> all() { List<T> out = new List(); for i in 0..this.size() { out.add(this.get(i)); } return out; } }
interface Pairs<A, B> extends Source<A> { B other(int i); default B last() { return this.other(this.size() - 1); } }
class Rows<T> implements Pairs<T, String> { List<T> xs; T get(int i) { return this.xs[i]; } int size() { return this.xs.size(); } String other(int i) { return \"o\" + i; } }
struct Count implements Source<int> { int n; int get(int i) { return this.n - i; } int size() { return this.n; } }
int sum(Source<int> s) { int t = 0; for x in s.all() { t += x; } return t * 10 + s.first(); }
<T> int count(Source<T> s) { return s.all().size(); }
<S extends Source<int>> int via(S s) { return sum(s) + s.first(); }
void main() {
    List<int> xs = new List(); xs.add(4); xs.add(5); Rows<int> r = new Rows(xs);
    List<String> ys = new List(); ys.add(\"y\"); Rows<String> t = new Rows(ys);
    println(\"{} {} {} {}\", r.first(), r.last(), t.first(), t.last());
    println(\"{} {} {} {}\", sum(r), sum(new Count(3)), count(t), count(new Count(7)));
    println(\"{} {}\", via(r), via(new Count(2)));
    Pairs<int, String> p = r; Source<int> s = p; println(\"{} {}\", p.last(), s.first());
}",
        &["4 o1 y o0", "94 63 1 7", "98 34", "o1 4"],
    );
}

#[test]
fn a_lambda_stands_for_the_one_method_without_a_body() {
    prints(
        "interface Fn<A, B> { B apply(A a); }
interface Num extends Fn<int, int> { default int twice(int a) { return this.apply(this.apply(a)); } default Num then(Num g) { return x -> g.apply(this.apply(x)); } }
int once(Fn<int, int> f) { return f.apply(1); }
<A, B> B one(A a, Fn<A, B> f) { return f.apply(a); }
void main() {
    int k = 3; Num f = x -> x * k; Num g = x -> x + 1;
    println(\"{} {} {}\", f.apply(2), f.twice(2), once(f));
    println(\"{} {} {}\", f.then(g).twice(2), g.then(f).apply(0), one(7, f));
}",
        &["6 18 3", "22 3 21"],
    );
}

#[test]
fn a_default_method_changes_the_value_it_is_called_on() {
    prints(
        "interface Counter { void add(int n); int get(); default void more() { this.add(1); this.add(2); } default Counter self() { return this; } }
struct V implements Counter { int n; void add(int k) { this.n += k; } int get() { return this.n; } }
class O implements Counter { int n; void add(int k) { this.n += k; } int get() { return this.n; } }
<T extends Counter> int run(T t) { t.more(); return t.get(); }
void main() {
    V v = new V(0); v.more(); V w = v; w.more(); O o = new O(0); o.more(); O p = o; p.more();
    println(\"{} {} {} {}\", v.n, w.n, o.n, p.n);
    println(\"{} {} {} {}\", run(v), v.n, run(o), o.n);
    Counter c = v; c.more(); println(\"{} {}\", c.get(), v.n);
    Counter s = v.self(); s.more(); println(\"{} {}\", s.get(), v.n);
    Counter t = o.self(); t.more(); println(\"{} {}\", t.get(), o.n);
}",
        &["3 6 6 6", "6 3 9 9", "6 3", "6 3", "12 12"],
    );
}

#[test]
fn mistakes_in_interfaces_are_errors() {
    let a = "interface A { int f(); } ";
    let ab = "interface A { default int f() { return 1; } } interface B { default int f() { return 2; } } ";
    let case = |head: &str, rest: &str| format!("{head}{rest}");
    let cases = [
        (case(a, "interface B extends A { } struct S implements B { }"), "Q0232"),
        (case(a, "interface B extends A { long f(); }"), "Q0232"),
        (case(a, "interface B extends A, A { }"), "Q0205"),
        (case("struct S { int x; } ", "interface B extends S { }"), "Q0232"),
        ("interface A extends B { } interface B extends A { }".into(), "Q0232"),
        ("interface A<T> extends A<List<T>> { T f(); }".into(), "Q0232"),
        ("interface A extends A { }".into(), "Q0232"),
        ("interface A { int f(); } interface B { long f(); } interface C extends A, B { }".into(), "Q0232"),
        (case(ab, "struct S implements A, B { }"), "both `A` and `B`"),
        (case(ab, "interface C extends A, B { }"), "both `A` and `B`"),
        ("interface A { default int f() { return 1; } } interface B { int f(); } class S implements A, B { }".into(), "both `A` and `B`"),
        ("interface A { default int f() { return \"a\"; } }".into(), "Q0204"),
        ("interface A { default int f() { } }".into(), "Q0213"),
        ("interface A { default int f() { return this.g(); } }".into(), "Q0220"),
        ("interface A { int f() { return 1; } }".into(), "begins with `default`"),
        ("interface A { default int f(); }".into(), "Q0"),
        ("interface A { default int f() { return 1; } } struct S implements A { long f() { return 1; } }".into(), "Q0232"),
        (case(a, "interface B extends A { int g(); } void main() { B b = () -> 1; }"), "Q0235"),
        (case(a, "interface B extends A { } void main() { A a = () -> 1; B b = a; }"), "Q0204"),
        (case(a, "struct S { int f() { return 1; } } <T extends A> int g(T t) { return t.f(); } void main() { int x = g(new S()); }"), "Q0232"),
    ];
    let cases: Vec<(&str, &str)> = cases.iter().map(|(s, w)| (s.as_str(), *w)).collect();
    reports(&cases);
    // One of two is chosen by a method of its own.
    prints(
        &case(ab, "struct S implements A, B { int f() { return 3; } } interface C extends A, B { default int f() { return 4; } } struct T implements C { } void main() { println(\"{} {}\", new S().f(), new T().f()); }"),
        &["3 4"],
    );
    // Reached twice, it is one method.
    prints(
        "interface A { default int f() { return 1; } } interface B extends A { } interface C extends A { default int f() { return 2; } } struct S implements B, C { } struct T implements A, B { } void main() { println(\"{} {}\", new S().f(), new T().f()); }",
        &["2 1"],
    );
}

#[test]
fn the_new_words_are_names_elsewhere() {
    prints(
        "interface default2 { int f(); } struct extends2 { int n; }
int f(int default, int extends) { return default - extends; }
void main() { int default = 3; int extends = 2; println(\"{}\", f(default, extends)); }",
        &["1"],
    );
    features::with_edition(false, || {
        for src in [
            "interface A { int f(); } interface B extends A { } void main() { }",
            "interface A { default int f() { return 1; } } void main() { }",
        ] {
            let out = edition_tests::on(Engine::Ast, src);
            assert!(out.contains("Q01"), "{src}: {out}");
        }
        let src = "struct default { int n; } interface A { default f(default d); } struct S implements A { default f(default d) { return d; } } void main() { println(\"{}\", new S().f(new default(4)).n); }";
        let out = edition_tests::on(Engine::Ast, src);
        assert!(out.contains("4"), "{out}");
    });
}

#[test]
fn default_methods_handle_qubits() {
    let src = "interface Prep { int times(); default void prep(Qubit q) { for i in 0..this.times() { x(q); } } default Bit end(consume Qubit q) { this.prep(q); return measure(q); } }
class Odd implements Prep { int times() { return 3; } } struct Even implements Prep { int times() { return 2; } }
void main() { Prep p = new Odd(); Qubit q = qubit(); Bit a = p.end(q); Qubit r = qubit(); Bit b = new Even().end(r); Qubit s = qubit(); if a { new Odd().prep(s); } Bit c = measure(s); println(\"{} {} {}\", a, b, c); }";
    // Circuits are numbered as they are made.
    let of = |e| {
        let out = features::with_edition(true, || edition_tests::on(e, src));
        out.split("circuit: ")
            .map(|p| {
                p.trim_start_matches(|c: char| c.is_ascii_digit())
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    let want = of(Engine::Ast);
    assert!(want.len() == 4 && want[3].contains("index: 2"), "{want:?}");
    assert_eq!(of(Engine::Ir), want);
    #[cfg(feature = "jit")]
    assert_eq!(of(Engine::Jit), want);
    reports(&[(
        "interface Prep { default Bit end(consume Qubit q) { return measure(q); } } class A implements Prep { } void main() { Qubit q = qubit(); Bit a = measure(q); Qubit r = qubit(); if a { Bit b = new A().end(r); } }",
        "Q0314",
    )]);
}

#[test]
fn a_class_below_takes_the_default_of_its_own_interface() {
    prints(
        "interface I { default int f() { return 1; } } interface J extends I { default int f() { return 2; } }
class C implements I { } class B extends C implements J { } class A extends B { }
int of(C c) { return c.f(); } <T extends I> int via(T t) { return t.f(); }
void main() { C c = new B(); println(\"{} {} {} {} {} {}\", c.f(), of(new C()), of(new A()), via(c), via(new A()), new B().f()); }",
        &["2 1 2 2 2 2"],
    );
    reports(&[(
        "interface I { default int f() { return 1; } } interface J extends I { int f(); } class C implements J { }",
        "Q0232",
    )]);
}
