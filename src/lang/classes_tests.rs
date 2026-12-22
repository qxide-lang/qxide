// `--experimental classes` (docs/design/classes.md) on every engine. The work is in functions
// without `println`, which native code can run.

use super::{edition_tests, features};

fn run(src: &str) -> String {
    features::set_classes(true);
    let out = edition_tests::run(src);
    features::set_classes(false);
    out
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
        "class P { int x; P? next; } interface Op { int at(int a); }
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
    P? cap = new P(6, null); Op f = a -> { if cap != null { return cap.x + a; } return a; }; println(\"c{}\", f.at(1));
    Map<String, P?> m = new Map(); m.put(\"k\", null); P? got = m.getOrDefault(\"k\", new P(1, null)); println(\"{} {}\", got == null, m.size());
    Op? op = null; println(\"{}\", op == null); op = a -> a * 2; println(\"op{}\", op.at(4));
}",
        &[
            "none a! -1 7", "0 3 3 5", "n9", "5 1 4", "c7", "true 1", "true", "op8",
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
fn without_the_flag_the_words_are_names() {
    let out = edition_tests::run("void main() { int fill = 1; println(\"{}\", fill + 1); }");
    assert!(out.contains('2'), "{out}");
    let out = edition_tests::run("class A { int x; } void main() { }");
    assert!(out.contains("error"), "{out}");
}

#[test]
fn the_formatter_knows_nullable_types() {
    let src = "class Node {\n    int value;\n}\n\nvoid main() {\n    Node?[] ns = new Node?[2];\n    int a = ns[0]!.value - 5L - x![0] + f(null, -1);\n    boolean b = !(ns[1] == null) && !c;\n}\n";
    features::set_classes(true);
    let out = features::with_edition(true, || super::fmt::format(src));
    features::set_classes(false);
    assert_eq!(out.ok().as_deref(), Some(src));
}
