// `Q0804`: a struct that is copied where Java would share the object (src/lang/aliases.rs).

use super::features;

const HEAD: &str = "struct Vec { int x; Part p; void grow() { this.x += 1; } void twice() { this.grow(); } int sum() { return this.x; } Vec moved() { this.x += 1; return this; } }
struct Part { int n; void up() { this.n += 1; } }
class Body { Vec pos; Vec at() { return this.pos; } Vec made() { return new Vec(this.pos.x, new Part(0)); } }
interface Grows { void grow(); }
struct Leaf implements Grows { int n; void grow() { this.n += 1; } }
void show(Vec v) { println(\"{}\", v.x); }
Vec vec() { return new Vec(1, new Part(2)); }
";

// The warnings of a program of the 2026 edition without errors.
fn warnings(src: &str) -> String {
    features::with_edition(true, || match super::check("t.qx", src) {
        Ok(()) => super::take_warnings(),
        Err(e) => panic!("{src}\n{e:?}"),
    })
}

// The lines of the body of `run` with a warning, and what was reported.
fn warned(body: &str) -> (Vec<usize>, String) {
    let src = format!("{HEAD}void run(Body b, Vec[] vs, List<Vec> list, int i, Vec arg) {{\n{body}\n}}\nvoid main() {{ run(new Body(vec()), new Vec[3], new List<Vec>(), 0, vec()); }}");
    let first = HEAD.lines().count() + 1;
    let found = warnings(&src);
    let lines = found.split("warning[Q0804]").skip(1).map(|w| {
        let at = w.split(":").find_map(|n| n.trim().parse::<usize>().ok());
        at.map_or(0, |n| n - first)
    });
    (lines.collect(), found)
}

fn at(body: &str, want: &[usize]) {
    let (lines, found) = warned(body);
    assert_eq!(lines, want, "{body}\n{found}");
}

#[test]
fn a_change_of_a_copy_is_reported() {
    at("Vec v = b.pos;\nv.x = 1;", &[2]);
    at("Vec v = vs[i];\nv.x += 1;", &[2]);
    at("Vec v = vs[0];\nv.p.n = 1;", &[2]);
    at("Vec v = vs[0];\nv.p.up();", &[2]);
    at("Vec v = b.pos;\nv.twice();", &[2]);
    at("Vec v = list.get(0);\nv.grow();", &[2]);
    at("Vec v = b.at();\nv.grow();", &[2]);
    at("Vec v = list.get(i);\nv.grow();\nlist.set(i + 1, v);", &[2]);
    at(
        "for k in 0..3 {\nVec v = list.get(k);\nv.grow();\nlist.set(k, v);\nv.grow();\n}",
        &[5],
    );
    at("Vec v = vec();\nVec w = v;\nw.x = 1;\nshow(v);", &[3]);
    at("Vec v = vec();\nv = b.pos;\nv.x = 1;\nv = vec();", &[3]);
    at(
        "Vec v = b.pos;\nif i > 0 {\nv.x = 1;\n} else {\nv.x = 2;\nb.pos = v;\n}",
        &[3],
    );
    at(
        "Vec v = b.pos;\nif i > 0 {\nv.x = 1;\nreturn;\n}\nv = vec();",
        &[3],
    );
    at(
        "while i > 0 {\nVec v = b.pos;\nv.x = 1;\nif v.x > 3 { break; }\nb.pos = v;\n}",
        &[3],
    );
    // The caller's value.
    at("arg.x = 1;", &[1]);
    at("arg.grow();\nshow(arg);", &[1]);
    // In a loop, and through an interface.
    at("for v in vs {\nv.grow();\n}", &[2]);
    at(
        "Leaf l = new Leaf(1);\nGrows g = l;\ng.grow();\nprintln(\"{}\", l.n);",
        &[3],
    );
}

#[test]
fn a_change_of_a_copy_nobody_keeps_is_reported() {
    at("list.get(0).grow();", &[1]);
    at("b.at().grow();", &[1]);
    at("Vec v = vec();\nv.moved().grow();", &[2]);
    at("b.made().grow();\nvec().grow();", &[]);
}

#[test]
fn a_change_after_storing_is_reported() {
    at("Vec v = vec();\nlist.add(v);\nv.x = 1;", &[3]);
    at("Vec v = vec();\nb.pos = v;\nv.grow();", &[3]);
    at("Vec v = vec();\nvs[i] = v;\nv.x = 1;", &[3]);
    at("Vec v = vec();\nBody c = new Body(v);\nv.x = 1;", &[3]);
    // The second round changes what the first one stored.
    at(
        "Vec v = vec();\nfor k in 0..3 {\nv.x = k;\nlist.add(v);\n}",
        &[3],
    );
    at(
        "for k in 0..3 {\nVec v = vec();\nv.x = k;\nlist.add(v);\n}",
        &[],
    );
}

#[test]
fn an_old_copy_that_is_still_used_is_reported() {
    at("Vec old = b.pos;\nb.pos.x = 1;\nshow(old);", &[2]);
    at("Vec old = b.pos;\nb.pos.p.up();\nshow(old);", &[2]);
    at("Vec old = vs[i];\nvs[i].grow();\nshow(old);", &[2]);
    at("Vec v = vec();\nVec old = v;\nv.x = 1;\nshow(old);", &[3]);
    at("Vec v = vec();\nb.pos = v;\nb.pos.x = 1;\nshow(v);", &[3]);
    at("Vec old = b.pos;\nb.pos.x = 1;", &[]);
    at("Vec old = b.pos;\nshow(old);\nb.pos.x = 1;", &[]);
    at(
        "Vec old = b.pos;\nfor k in 0..2 {\nshow(old);\nb.pos.x = 1;\n}",
        &[4],
    );
    // Another object: Java would not change the old one either.
    at(
        "Vec old = b.pos;\nb.pos = vec();\nb.pos.x = 1;\nshow(old);",
        &[],
    );
}

#[test]
fn values_that_are_not_shared_are_not_reported() {
    for body in [
        "Vec v = vec();\nv.x = 1;\nshow(v);",
        "Vec v = b.pos;\nv.x = 1;\nb.pos = v;",
        "Vec v = vs[i];\nv.grow();\nvs[i] = v;",
        "b.pos.x = 1;\nb.pos.grow();\nvs[i].grow();\nvs[i].p.n = 2;",
        "Vec v = b.pos;\nprintln(\"{} {}\", v.x, v.sum());",
        "Vec cur = vec();\nfor k in 0..3 {\nVec next = cur;\nnext.x += 1;\ncur = next;\n}",
        "Vec v = b.pos;\nv = vec();\nv.x = 1;",
        "Vec v = b.made();\nv.x = 1;",
        "Vec v = vec();\nv.x = 1;\nlist.add(v);\nb.pos = v;",
        "Body c = b;\nc.pos.x = 1;",
        "Vec v = list.removeAt(0);\nv.x = 1;",
        "Vec v = list.get(i);\nv.x = 1;\nlist.set(i, v);",
        "Map<String, Vec> m = new Map();\nVec v = m.getOrDefault(\"a\", arg);\nv.x = 1;\nm.put(\"a\", v);",
    ] {
        at(body, &[]);
    }
}

#[test]
fn lambdas_work_on_copies() {
    let src = "interface Run { void run(); }\nstruct C { int n; }\nvoid main() { C c = new C(1); Run r = () -> { println(\"{}\", c.n); }; c.n = 2; r.run(); }";
    let found = warnings(src);
    assert_eq!(found.matches("Q0804").count(), 1, "{found}");
    assert!(found.contains("the lambda"), "{found}");
}

#[test]
fn the_message_names_the_place_and_nothing_else_changes() {
    let src = "struct V { int x; }\nclass E { V pos; }\nvoid main() { E e = new E(new V(1)); V v = e.pos; v.x = 5; println(\"{} {}\", v.x, e.pos.x); }";
    let out = super::edition_tests::run(src);
    assert!(out.contains("5 1"), "{out}");
    let text = warnings(src);
    for part in [
        "warning[Q0804]: this changes only `v`, a copy: `e.pos` stays as it was",
        "copied here",
        "`class`, or put it back with `e.pos = v;`",
    ] {
        assert!(text.contains(part), "{text}");
    }
    // The first edition shares structs.
    let old = src.replace("class E", "struct E");
    features::with_edition(false, || {
        assert!(super::check("t.qx", &old).is_ok());
        assert_eq!(super::take_warnings(), "");
    });
}

#[test]
fn a_default_method_may_change_a_copy() {
    let head = "interface Count { void add(int n); int get(); default void more() { this.add(1); } default void twice() { this.more(); } default int peek() { return this.get(); } }
struct V implements Count { int n; void add(int k) { this.n += k; } int get() { return this.n; } }
class E { V v; int k; }
class O implements Count { int n; void add(int k) { this.n += k; } int get() { return this.n; } }";
    for (call, want) in [("more", 1), ("twice", 1), ("peek", 0), ("get", 0)] {
        for (made, times) in [
            ("E e = new E(new V(1), 0); V v = e.v;", want),
            ("O v = new O(1);", 0),
        ] {
            let src = format!("{head}\nvoid main() {{ {made} v.{call}(); }}");
            assert_eq!(warnings(&src).matches("Q0804").count(), times, "{src}");
        }
    }
}
