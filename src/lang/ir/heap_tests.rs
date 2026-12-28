// Programs on the traced heap: what they print, the steps they take and their errors are those of
// the reference counted values of the `ast` engine, however often the heap collects. The other
// unit tests run this way too with `QXIDE_TEST_HEAP=off`, `always` or `busy`.

use super::super::ast::Ty;
use super::super::edition_tests::run;
use super::super::engine::{self, Engine};
use super::super::features::{self, HeapMode};
use super::super::heap::Stats;
use super::super::interp::Value;
use super::super::stdlib::LogOnly;
use super::super::{front, Limits};
use super::objects;

// Runs `src` in every mode; `text` is what it prints or reports.
fn all_modes(src: &str, text: &str) {
    for mode in [HeapMode::On, HeapMode::Always, HeapMode::Busy] {
        let _heap = features::hold_heap(mode);
        let out = run(src);
        assert!(out.contains(text), "{mode:?}: want {text}\n{out}");
    }
}

#[test]
fn references_are_found_wherever_a_program_keeps_them() {
    all_modes(
            "interface Named { String name(); }
class Node implements Named { int v; Node? next; Node?[] all; String name() { return \"n\" + this.v; } }
struct Pair { Node a; String s; }
enum Tree { Leaf, Fork(Tree l, Node n, Tree r) }
Tree grow(int d) { if d == 0 { return Tree.Leaf; } return Tree.Fork(grow(d - 1), new Node(d, null, new Node?[1]), grow(d - 1)); }
int sum(Tree t) { match t { Leaf => { return 0; } Fork(l, n, r) => { return sum(l) + n.v + sum(r); } } }
Node pass(Node n, int k) { if k == 0 { return n; } Node m = new Node(k, n, new Node?[2]); return pass(m, k - 1); }
void main() {
    List<Node> l = new List<Node>();
    Map<String, Node> m = new Map<String, Node>();
    for i in 0..30 { Node n = new Node(i, null, new Node?[3]); l.add(n); m.put(\"k\" + (i % 7), n); n.all[1] = n; }
    Pair p = new Pair(l[3], \"s\" + \"t\");
    Named q = l.removeAt(5);
    String?[] texts = new String?[4];
    for i in 0..4 { texts[i] = q.name() + p.s; }
    int s = 0;
    for n in l { if n.all[1] != null { s += n.v; } }
    for n in m.values() { s += n.v; }
    Node end = pass(l[0], 20);
    while end.next != null { s += end.v; end = end.next!; }
    println(\"{} {} {} {}\", s, sum(grow(5)), texts[3]!, end == l[0]);
}",
            "\"822 57 n5st true\\n\"",
        );
}

#[test]
fn a_frame_used_again_refers_to_nothing_that_is_gone() {
    // Each call leaves its objects in the frame the next call at that depth takes over, before it
    // has written to it, right after the call or many collections later.
    all_modes(
        "class N { int v; N? next; }
interface Shape { int area(N n); }
class A implements Shape { int k; int area(N n) { N m = new N(this.k, n); return m.next!.v + m.v; } }
class B extends A { int area(N n) { N m = new N(n.v, null); N o = new N(this.k, m); return o.next!.v * o.v; } }
int deep(int d, boolean late) {
    if d == 0 { return 1; }
    if late { N a = new N(d, new N(1, null)); String s = \"x\" + d; return a.v + a.next!.v + s.length() + deep(d - 1, late); }
    int r = deep(d - 1, late);
    N b = new N(r, null); int[] c = new int[3]; c[1] = b.v;
    return c[1] + 1;
}
int churn(int n) { int s = 0; for i in 0..n { s += new N(i, new N(1, null)).next!.v; } return s; }
void main() {
    Shape[] shapes = new Shape[]{new A(2), new B(3), new A(5)};
    int s = 0;
    for r in 0..60 {
        s += deep(6, r % 2 == 0);
        if r % 3 == 0 { s += churn(r * 5); }
        s += deep(4, r % 2 == 1) + shapes[r % 3].area(new N(r, null));
    }
    println(\"{}\", s);
}",
        "\"8190\\n\"",
    );
}

#[test]
fn what_is_taken_out_of_an_object_while_marking_stays() {
    all_modes(
        "class N { int v; N? next; }
class Hold { N? one; N?[] many; List<N> list; Map<int, N> map; }
N chain(int k, int v) { N n = new N(v, null); for i in 1..k { n = new N(v + i, n); } return n; }
N or(Option<N> o, N x) { match o { Some(v) => { return v; } None => { return x; } } }
int total(N? n) { int s = 0; N? at = n; while at != null { s += at.v; at = at.next; } return s; }
void main() {
    Hold h = new Hold(chain(9, 1), new N?[2], new List<N>(), new Map<int, N>());
    h.many[0] = chain(9, 1);
    for i in 0..4 { h.list.add(chain(9, 1)); h.map.put(i, chain(9, 1)); }
    int s = 0;
    for round in 0..40 {
        N? a = h.one; h.one = null; N x = a!; h.one = chain(9, 1);
        N? b = h.many[0]; h.many[0] = chain(9, 1);
        N c = h.list.removeAt(round % 4); h.list.add(chain(9, 1));
        N d = h.list[0]; h.list.set(0, chain(9, 1));
        N e = or(h.map.get(round % 4), x); h.map.put(round % 4, chain(9, 1));
        N f = or(h.map.remove((round + 1) % 4), x); h.map.put((round + 1) % 4, chain(9, 1));
        N g = or(h.list.pop(), x); h.list.insert(0, chain(9, 1));
        s += total(x) + total(b) + total(c) + total(d) + total(e) + total(f) + total(g);
    }
    N last = h.list[1]; h.list.clear(); N kept = or(h.map.get(2), last); h.map.clear();
    s += total(chain(50, 1)) + total(last) + total(kept);
    println(\"{}\", s);
}",
        // 45 a chain, 7 of them a round, then 1275 and two more.
        "\"13965\\n\"",
    );
}

#[test]
fn a_field_overwritten_before_marking_comes_to_it_keeps_its_old_value() {
    // A cycle of `Busy` takes about as many safe points as there are objects, so each `x` is
    // taken at another moment of one and read after its end.
    all_modes(
            "class N { int v; N? next; }
class Hold { N? one; N?[] many; }
int spin(int n) { int s = 0; for i in 0..n { s += i % 2; } return s; }
void main() {
    Hold[] hs = new Hold[]{HOLDS};
    int s = 0;
    for r in 0..60 {
        Hold h = hs[(r * 7) % 16];
        N x = h.one!; h.one = new N(r, new N(1, null));
        N y = h.many[r % 2]!; h.many[r % 2] = new N(r, new N(1, null));
        spin(90 + r * 3);
        s += x.next!.v + y.next!.v;
    }
    println(\"{}\", s);
}"
            .replace(
                "HOLDS",
                &["new Hold(new N(1, new N(1, null)), new N?[]{new N(1, new N(1, null)), new N(1, new N(1, null))})"; 16].join(", "),
            )
            .as_str(),
            "\"120\\n\"",
        );
}

// Expected texts, not a comparison: the engines share the code for texts. Lengths and places count
// characters, and an object holds bytes.
#[test]
fn texts_of_any_length_and_alphabet() {
    all_modes(
        r#"import std.path;
enum Kind { Odd(String s), Even }
Kind kind(String s) { if s.length() % 2 == 1 { return Kind.Odd(s); } return Kind.Even; }
String show(Result<long, String> r) { match r { Ok(n) => { return "ok " + n; } Err(e) => { return "no " + e; } } }
void main() {
    String s = "가나" + "é" + "x🙂" + "";
    String all = "";
    for i in 0..s.length() { all = all + s.charAt(i) + "."; }
    println("{} {} {} {}", all, s.length(), len(s), s.indexOf("x"));
    println("{} {} [{}] {}", s.substring(1, 4), s.substring(5, 5) == "", s.substring(2, 3), "abc".substring(1, 2));
    String[] parts = "a,,나무,b".split(",");
    println("{} {} {}", len(parts), "-".join(parts), parts[1] == "");
    println("{} {} {}", "|".join(s.chars()), "|".join(" 한 글\tx ".splitWhitespace()), "|".join("a\r\n\nb".lines()));
    println("{} {} {}", s.toUpperCase(), "ß".toUpperCase(), "가a가".replace("가", "bc"));
    println("{} {} {}", "é".repeat(3), show("12".tryParseLong()), show("나".tryParseLong()));
    println("{} {} {} {}", 1 + "a", "a" + 1.5, "a" + true, path.fileName("x/가.qx"));
    String[] none = new String[3]; none[1] = none[1] + "z"; none[2] += "가" + 1;
    println("[{}] [{}] [{}]", none[0], none[1], none[2]);
    Map<String, String> m = new Map<String, String>();
    for w in "가 a 가 b a 가".split(" ") { m.put(w, m.getOrDefault(w, "") + "1"); }
    println("{} {} {}", "|".join(m.keys()), "|".join(m.values()), m.containsKey("b" + ""));
    match kind("가" + "나" + "다") { Odd(t) => { println("{}", t); } Even => { println("even"); } }
    int big = 0; for i in 0..200 { String t = "가".repeat(i * 20); big += t.length() + t.trim().length(); }
    println("{}", big);
}"#,
        &[
            "가.나.é.x.🙂. 5 5 3",
            "나éx true [é] b",
            "4 a--나무-b true",
            "가|나|é|x|🙂 한|글|x a||b",
            "가나ÉX🙂 SS bcabc",
            "ééé ok 12 no cannot parse `나` as `long`",
            "1a a1.5 atrue 가.qx",
            "[] [z] [가1]",
            "가|a|b 111|11|1 true",
            "가나다",
            "796000",
        ]
        .join("\\n"),
    );
}

// An array is marked 2048 elements at a time, and its elements before the next part of it: those
// moved to the part already seen meanwhile must not be missed.
#[test]
fn elements_that_move_within_a_long_list_stay() {
    all_modes(
        "class N { int v; int[] w; }
void main() {
    List<N> l = new List<N>();
    for i in 0..5000 { l.add(new N(i, new int[]{i})); }
    int s = 0;
    for r in 0..9000 {
        N x = l.removeAt(r % 3);
        if x.v != x.w[0] { s += 1; }
        l.add(new N(r, new int[]{r}));
    }
    for x in l { if x.v != x.w[0] { s += 1; } }
    println(\"{} {} {}\", s, len(l), l[4999].w[0]);
}",
        "\"0 5000 8999\\n\"",
    );
}

#[test]
fn what_leaves_a_list_before_marking_comes_to_it_stays() {
    // One way to leave at a time, at many moments of a cycle: another one would show the barrier
    // what this one does not.
    for leave in [
        "l.set(r % 3, new N(r, new N(1, null)));",
        "l.pop(); l.add(new N(r, new N(1, null)));",
        "l.clear(); for i in 0..3 { l.add(new N(r, new N(1, null))); }",
        "l.removeAt(r % 3); l.add(new N(r, new N(1, null)));",
    ] {
        let src = "class N { int v; N? next; }
int spin(int n) { int s = 0; for i in 0..n { s += i % 2; } return s; }
void main() {
    List<N>[] ls = new List<N>[16];
    for l in ls { for i in 0..3 { l.add(new N(i, new N(1, null))); } }
    int s = 0;
    for r in 0..90 {
        List<N> l = ls[(r * 7) % 16];
        N x = l[r % 3]; N y = l[2];
        LEAVE
        spin(90 + r * 3);
        s += x.next!.v + y.next!.v;
    }
    println(\"{}\", s);
}";
        all_modes(&src.replace("LEAVE", leave), "\"180\\n\"");
    }
}

#[test]
fn lists_of_every_kind_of_element() {
    all_modes(
        "struct P { int a; int b; }
void main() {
    List<byte> b = new List<byte>(); List<short> h = new List<short>(); List<int> n = new List<int>();
    List<long> l = new List<long>(); List<float> f = new List<float>(); List<double> d = new List<double>();
    List<boolean> t = new List<boolean>(); List<String> s = new List<String>(); List<String?> o = new List<String?>();
    List<P> p = new List<P>(); List<int[]> a = new List<int[]>(); List<List<int>> ll = new List<List<int>>();
    for i in 0..70 {
        b.add((byte) (i * 5)); h.add((short) (i * 700)); n.add(i * 50000000); l.add(1L << (i % 63)); f.add(0.1f * i);
        d.add(i); t.add(i % 3 == 0); s.add(\"s\" + i); o.add(null); p.add(new P(i, -i)); a.add(new int[]{i}); ll.add(new List<int>());
        ll[i].add(i); if i % 2 == 0 { o.set(i, \"o\" + i); d.set(i / 2, 7); b.set(0, (byte) 200); }
    }
    P q = p[3]; q.a = 100;
    println(\"{} {} {} {} {} {} {} {}\", b[60], b[0], h[69], n[69], l[62], f[3], d[69], d[10]);
    println(\"{} {} {} {} {} {} {}\", t[69], s[69], o[68]!, o[69] == null, p[3].a, a[69][0], ll[69][0]);
    println(\"{} {} {} {}\", len(b.toArray()), f.toArray()[69], s.toArray()[7], new List<P>().isEmpty());
    List<int>[] many = new List<int>[3]; many[1].add(4); s.clear(); s.add(\"again\");
    println(\"{} {} {} {}\", len(many[0]), many[1][0], s[0], s.size());
}",
        [
            "44 -56 -17236 -844967296 4611686018427387904 0.3 69.0 7.0",
            "true s69 o68 true 3 69 69",
            "70 6.9 s7 true",
            "0 4 again 1",
        ]
        .join("\\n")
        .as_str(),
    );
}

#[test]
fn places_outside_a_list_are_errors() {
    for (call, text) in [
        ("l.get(3)", "length is 3 but the index is 3"),
        ("l[-1]", "length is 3 but the index is -1"),
        ("l.removeAt(3)", "length is 3 but the index is 3"),
        ("set(l, 3)", "length is 3 but the index is 3"),
        ("insert(l, 4)", "length is 3 but the index is 4"),
        ("new List<int>().get(0)", "length is 0 but the index is 0"),
    ] {
        let src = "int set(List<int> l, int i) { l.set(i, 1); return 0; }
int insert(List<int> l, int i) { l.insert(3, 1); l.pop(); l.insert(i, 1); return 0; }
int f(List<int> l) { return CALL; }
void main() { List<int> l = new List<int>(); l.add(1); l.add(2); l.add(3); println(\"{}\", f(l)); }";
        all_modes(&src.replace("CALL", call), text);
    }
}

#[test]
fn maps_keep_their_order_and_copies_of_struct_keys() {
    all_modes(
        r#"struct K { int a; String s; }
struct Q { K k; boolean b; }
void main() {
    Map<int, int> m = new Map<int, int>();
    for i in 0..200 { m.put(i * 7 % 200, i); }
    for i in 0..200 { if i % 3 != 0 { m.remove(i); } }
    m.put(1, -1); m.put(3, -3);
    int h = 0; for k in m.keys() { h = h * 31 + k; } for v in m.values() { h = h * 31 + v; }
    println("{} {} {} {}", m.size(), h, m.keys()[0], m.keys()[67]);
    Map<K, String> t = new Map<K, String>();
    for i in 0..12 { K k = new K(i % 5, "s" + i % 4); t.put(k, "v" + i); k.a = 100; }
    K one = new K(1, "s" + 1); K[] ks = t.keys(); ks[1].a = 50;
    println("{} {} {} {}", t.size(), t.getOrDefault(one, "none"), t.containsKey(new K(100, "s0")), t.keys()[1].a);
    Map<Q, long> q = new Map<Q, long>();
    for i in 0..40 { q.put(new Q(new K(i % 10, "x"), i % 2 == 0), i); }
    println("{} {} {}", q.size(), q.getOrDefault(new Q(new K(3, "x"), false), 0), q.getOrDefault(new Q(new K(3, "x"), true), 0));
    Map<String, byte> b = new Map<String, byte>(); Map<boolean, double> d = new Map<boolean, double>();
    for w in "b a c a b d e f g h i j a".split(" ") { b.put(w, (byte) (b.getOrDefault(w, (byte) 100) + 100)); }
    b.remove("c"); b.remove("zz"); d.put(true, 1); d.put(false, 2); d.put(true, 3);
    println("{} {} {} {} {}", "".join(b.keys()), b.getOrDefault("a", (byte) 0), b.size(), d.values()[0], d.size());
    Map<int, int> few = new Map<int, int>(); for i in 0..5 { few.put(i, i); }
    few.remove(1); few.remove(4); few.put(1, 9); int f = 0; for k in few.keys() { f = f * 10 + k; }
    m.clear(); m.put(5, 6); println("{} {} {} {}", f, few.values()[3], m.size(), m.values()[0]);
}"#,
        [
            "68 -807511040 0 1",
            "12 v1 false 1",
            "10 33 0",
            "badefghij -112 9 3.0 2",
            "231 9 1 6",
        ]
        .join("\\n")
        .as_str(),
    );
}

#[test]
fn what_leaves_a_map_before_marking_comes_to_it_stays() {
    // As for lists. Maps of 3 have no index, those of 20 do. Keys are read from the array that
    // `keys` made, values from variables.
    for n in ["3", "20"] {
        for leave in [
            "m.put(k, new N(r, new N(1, null)));",
            "m.remove(k); m.put(k, new N(r, new N(1, null)));",
            "m.clear(); for i in 0..COUNT { m.put(\"k\" + i, new N(i, new N(1, null))); }",
            "for i in 0..COUNT { m.remove(\"k\" + i); } for i in 0..COUNT { m.put(\"k\" + i, new N(i, new N(1, null))); }",
        ] {
            let src = "class N { int v; N? next; }
int spin(int n) { int s = 0; for i in 0..n { s += i % 2; } return s; }
void main() {
    N none = new N(0, null);
    Map<String, N>[] ms = new Map<String, N>[8];
    for m in ms { for i in 0..COUNT { m.put(\"k\" + i, new N(i, new N(1, null))); } }
    int s = 0;
    for r in 0..60 {
        Map<String, N> m = ms[(r * 5) % 8];
        String k = m.keys()[r % 3];
        N x = m.getOrDefault(k, none); N y = m.getOrDefault(\"k2\", none);
        LEAVE
        spin(90 + r * 5);
        s += x.next!.v + y.next!.v + k.length();
    }
    println(\"{}\", s);
}";
            let src = src.replace("LEAVE", leave).replace("COUNT", n);
            all_modes(&src, "\"240");
        }
    }
}

// Removing makes holes, and closing them moves entries past the part of the arrays seen so far.
#[test]
fn entries_that_move_within_a_long_map_stay() {
    all_modes(
        r#"class N { int v; int[] w; }
void main() {
    N none = new N(0, new int[]{1});
    Map<String, N> m = new Map<String, N>();
    for i in 0..1500 { m.put("k" + i, new N(i, new int[]{i})); }
    int s = 0;
    for r in 1500..20000 {
        m.put("k" + r, new N(r, new int[]{r}));
        if r >= 1600 {
            N x = m.getOrDefault("k" + (r - 100), none);
            if x.v != x.w[0] { s += 1; }
            m.remove("k" + (r - 100));
        }
    }
    for k in m.keys() { N x = m.getOrDefault(k, none); if x.v != x.w[0] { s += 1; } if k.length() < 2 { s += 1; } }
    println("{} {} {}", s, m.size(), m.keys()[1500]);
}"#,
        "\"0 1600 k19900",
    );
}

#[test]
fn json_objects_of_any_size_find_their_members() {
    all_modes(
        r#"import std.json;
Json read(String t) { match json.parse(t) { Ok(v) => { return v; } Err(e) => { println("{}", e); return json.ofNull(); } } }
Json part(Json o, String k) { match o.get(k) { Some(v) => { return v; } None => { return o; } } }
int at(Json o, String k) { match o.get(k) { Some(v) => { return (int) v.asInt(); } None => { return -1; } } }
void main() {
    for n in new int[]{0, 1, 8, 9, 13, 700} {
        String t = "{{";
        for i in 0..n { t = t + "\"k" + i + "\":" + i + ","; }
        // Each third name once more: it keeps its place and takes the last value.
        for i in 0..n { if i % 3 == 0 { t = t + "\"k" + i + "\":" + (i + 1000) + ","; } }
        Json o = read(t + "\"end\":[]}}");
        int wrong = 0;
        for i in 0..n {
            int want = i; if i % 3 == 0 { want = i + 1000; }
            if at(o, "k" + i) != want { wrong += 1; }
            if o.keys()[i] != "k" + i { wrong += 1; }
        }
        println("{} {} {} {}", o.size(), wrong, o.has("k" + n), json.stringify(read(json.stringify(o))) == json.stringify(o));
    }
    Json leaf = read("{{\"\\u00e9\\n\": [\"a\\\"b\", \"\", \"é\", 1.0, -5, true, null]}}");
    Json both = json.ofArray(new Json[]{leaf, leaf});
    for i in 0..5 { both = json.ofArray(new Json[]{both, both}); }
    println("{} {}", json.stringify(leaf), json.stringify(both).length());
    println("{} {}", part(leaf, "é\n").items()[0].asString(), read("[1, {{\"a\": tru}}]").isNull());
}"#,
        r##"1 0 false true\n2 0 false true\n9 0 false true\n10 0 false true\n14 0 false true\n701 0 false true\n{\"é\\n\":[\"a\\\"b\",\"\",\"é\",1.0,-5,true,null]} 2749\ninvalid JSON at line 1, column 11: unexpected character 't'\na\"b true"##,
    );
}

#[test]
fn what_a_returned_call_used_is_gone() {
    all_modes(
        "int blank(int k) { String[] a = new String[k + 1]; String t = \"x\" + k; return len(a[k]) + len(t); }
void main() { int s = 0; for i in 0..50 { s += blank(i % 3); } println(\"{}\", s); }",
        "\"100\\n\"",
    );
}

#[test]
fn arguments_from_the_host_are_roots() {
    let src = "String twice(String s, int n) { int k = 0; for i in 0..n { String t = \"a\" + i; k += len(t); } return s + s; } void main() {}";
    let p = front(src).unwrap_or_else(|e| panic!("{e:?}"));
    for mode in [HeapMode::On, HeapMode::Always, HeapMode::Busy] {
        let _heap = features::hold_heap(mode);
        let args = vec![Value::Str("host".into()), Value::Int(300)];
        let mut host = LogOnly::default();
        let r = engine::elaborate_call(&p, "twice", args, &mut host, &Limits::CLI);
        let v = r.unwrap_or_else(|e| panic!("{e:?}")).1;
        assert_eq!(format!("{v:?}"), "Str(\"hosthost\")", "{mode:?}");
    }
}

#[test]
fn values_cross_into_the_library_and_back() {
    all_modes(
        "import std.json;
struct K { int a; String b; }
enum Kind { Num(int n), Text(String s), None0 }
String again(String text) { match json.parse(text) { Ok(j) => { return json.stringify(j); } Err(e) => { return e; } } }
void main() {
    Map<K, List<String>> m = new Map<K, List<String>>();
    for i in 0..6 { List<String> l = new List<String>(); l.add(\"v\" + i); m.put(new K(i % 3, \"b\"), l); }
    K[] ks = m.keys();
    Map<String, Json> o = new Map<String, Json>();
    o.put(\"list\", json.ofArray(new Json[]{json.ofInt(1), json.ofString(\"x\" + \"y\")}));
    List<Json> js = new List<Json>(); js.add(json.ofBoolean(true)); js.add(o.getOrDefault(\"list\", json.ofNull()));
    o.put(\"more\", json.ofList(js));
    String text = json.stringify(json.ofMap(o));
    String[] parts = \"a,b,,c\".split(\",\");
    int[][] grid = new int[3][4]; grid[2][3] = 7;
    println(\"{} {} {} {} {} {}\", ks[2].a, ks[2].b, text, text == again(text), \"-\".join(parts), grid[2][3] + len(grid[1]));
}",
        "2 b {\\\"list\\\":[1,\\\"xy\\\"],\\\"more\\\":[true,[1,\\\"xy\\\"]]} true a-b--c 11",
    );
}

#[test]
fn errors_are_those_of_the_other_engines() {
    for (body, code) in [
        ("int[] a = new int[2]; a[2] = 1;", "Q0403"),
        ("int n = -1; int[] a = new int[n];", "Q0408"),
        ("List<int> l = new List<int>(); l.removeAt(0);", "Q0403"),
        (
            "String s = \"abc\"; println(\"{}\", s.substring(2, 9));",
            "Q04",
        ),
    ] {
        all_modes(&format!("void main() {{ {body} }}"), code);
    }
    let src = "class A { int v; } class B extends A { } A mk(int k) { return new A(k); }
A? no() { return null; } void main() { BODY }";
    for (body, code) in [("B b = (B) mk(1);", "Q0424"), ("A a = no()!;", "Q0423")] {
        all_modes(&src.replace("BODY", body), code);
    }
}

// What the heap did when it ran `src`, which prints `text`: the fewest cycles and the most memory
// of the engines that use it.
fn stats_of(src: &str, text: &str) -> Stats {
    let (a, b) = (
        stats_on(Engine::Ir, src, text),
        stats_on(Engine::Jit, src, text),
    );
    Stats {
        cycles: a.cycles.min(b.cycles),
        live: a.live.max(b.live),
        held: a.held.max(b.held),
    }
}

fn stats_on(engine: Engine, src: &str, text: &str) -> Stats {
    let _heap = features::hold_heap(HeapMode::On);
    objects::STATS.with(|s| s.set(Default::default()));
    let out = features::with_edition(true, || super::super::edition_tests::on(engine, src));
    assert!(out.contains(text), "{engine:?}: {out}");
    objects::STATS.with(|s| s.get())
}

#[test]
fn trees_of_json_are_freed() {
    let src = "import std.json;
int size(String t) { match json.parse(t) { Ok(v) => { return v.size(); } Err(e) => { return 0; } } }
void main() {
    Json[] a = new Json[2000]; for i in 0..2000 { a[i] = json.ofInt(i); }
    String t = json.stringify(json.ofArray(a)); int s = 0;
    for i in 0..400 { s += size(t); }
    println(\"{}\", s);
}";
    // About 20 MB of nodes.
    let stats = stats_of(src, "800000");
    assert!(stats.cycles >= 3, "{stats:?}");
}

#[test]
fn objects_in_cycles_are_freed() {
    // About 34 MB of rings, one of them alive at a time.
    let src = "class N { N? other; int[] data; }
void main() { int s = 0; for i in 0..700 { N a = new N(null, new int[12000]); N b = new N(a, new int[4]); a.other = b; s += len(b.other!.data); } println(\"{}\", s); }";
    let stats = stats_of(src, "8400000");
    assert!(stats.cycles > 2, "{stats:?}");
    assert!(stats.held < 24 << 20, "{stats:?}");
}

// Native code collects while the interpreter below it holds qubits and objects of its own, and
// while its own references are only in registers and stack slots.
#[test]
fn native_code_collects_below_a_function_with_qubits() {
    all_modes(
            "class Node { int v; Node? next; int[] data; }
Node chain(int n) { Node head = new Node(0, null, new int[3]); for i in 1..n { Node m = new Node(i, head, new int[2 + i % 5]); m.data[0] = i; head = m; } return head; }
int total(Node? n) { int sum = 0; while n != null { sum += n!.v + n!.data[0]; n = n!.next; } return sum; }
int deep(Node n, int k) { if k == 0 { return n.v; } Node m = new Node(k, n, new int[1]); int below = deep(m, k - 1); return below + m.v + n.v + total(chain(3)); }
void main() {
    Qubit q = qubit();
    h(q);
    Node mine = chain(20);
    String s = \"a\" + mine.v;
    Node far = chain(300);
    int d = deep(mine, 40);
    Bit b = measure(q);
    println(\"{} {} {} {}\", total(mine), total(far), d, s);
}",
            "380 89700 ",
        );
}

// Moves references between fields and elements with nothing but a local variable holding them in
// between, while the heap marks one object at every allocation.
#[test]
fn native_stores_show_the_heap_what_they_overwrite() {
    all_modes(
            "class Node { int v; Node? next; }
int churn(Node?[] a, Node?[] b, Node[] c, int rounds) {
    int junk = 0;
    for r in 0..rounds {
        int i = r * 7 % 48; int j = r * 11 % 48; int k = r * 5 % 48;
        Node? x = a[i]; a[i] = null;
        int[] t = new int[3]; junk += t[1];
        Node? y = b[j]; b[j] = x;
        junk += new Node(r, null).v;
        Node? z = c[k].next; c[k].next = y;
        junk += new Node(r, null).v;
        a[i] = z;
    }
    return junk % 1000;
}
int sum(Node?[] a) { int s = 0; for i in 0..48 { if a[i] != null { s += a[i]!.v; } } return s; }
void main() {
    Node?[] a = new Node?[48]; Node?[] b = new Node?[48]; Node[] c = nodes(48);
    for i in 0..48 { a[i] = new Node(i, null); b[i] = new Node(100 + i, null); c[i].next = new Node(1000 + i, null); }
    churn(a, b, c, 6000);
    int s = sum(a) + sum(b);
    for i in 0..48 { if c[i].next != null { s += c[i].next!.v; } }
    println(\"{}\", s);
}
Node[] nodes(int n) { List<Node> l = new List<Node>(); for i in 0..n { l.add(new Node(i, null)); } return l.toArray(); }",
            "56184",
        );
}

#[test]
fn small_objects_made_in_a_loop_are_freed() {
    // 32 MB of objects made without any other call, one of them alive at a time.
    let src = "class N { long v; long w; }
long make(int n) { long s = 0; for i in 0..n { N a = new N(i, 1); s += a.w; } return s; }
void main() { println(\"{}\", make(1000000)); }";
    let stats = stats_of(src, "1000000");
    assert!(stats.cycles > 2, "{stats:?}");
    assert!(stats.held < 12 << 20, "{stats:?}");
}

// `all_modes` with structs stored in their arrays (`features::FLAT`).
fn flat_modes(src: &str, text: &str) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            features::hold_flat(None);
        }
    }
    let _reset = Reset;
    for on in [false, true] {
        features::hold_flat(Some(on));
        all_modes(src, text);
    }
}

#[test]
fn structs_in_arrays_are_places_with_values() {
    flat_modes(
        "struct In { byte b; double d; String s; }
struct P {
    byte tag; long n; String name; In in1; int[] xs; List<P> none;
    P moved(int k) { this.n += k; this.in1.b += 100; return this; }
    void set(P[] ps) { ps[0] = new P((byte) 9, 90L, \"new\", new In((byte) 1, 0.5, \"q\"), new int[]{4}, new List<P>()); this.n += 1; this.name += \"!\"; }
}
struct Two { short a; boolean b; }
struct Key { byte b; String s; }
struct Zero { }
interface Sized { int size(); }
struct Box<T> implements Sized { T it; int size() { return 7; } }
P make(int i) { return new P((byte) i, i * 1000L, \"p\" + i, new In((byte) i, i * 0.5, \"i\" + i), new int[]{i}, new List<P>()); }
void show(P p) { println(\"{} {} {} {} {} {}\", p.tag, p.n, p.name, p.in1.b, p.in1.s, p.xs[0]); }
void main() {
    P[] ps = new P[3];
    println(\"[{}] {} {}\", ps[2].name + ps[2].in1.s, len(ps[1].xs), len(ps));
    for i in 0..3 { ps[i] = make(i); }
    P kept = ps[1]; ps[1].n = 5L; ps[1].in1.s += \"z\"; ps[1].xs[0] = 77;
    show(kept); show(ps[1]);
    P m = ps[2].moved(3); m.n = 1L; show(ps[2]); show(m);
    ps[0].set(ps); show(ps[0]);
    ps[2] = ps[0]; ps[0].name = \"other\"; ps[1] = ps[1]; ps[1] = ps[1].moved(1); show(ps[2]); show(ps[1]);
    P t = ps[0]; ps[0] = ps[1]; ps[1] = t; show(ps[0]); show(ps[1]);
    P[] lit = {ps[0], kept, make(8)}; lit[0].n = -1L; show(ps[0]); show(lit[0]); show(lit[2]);
    P[][] grid = new P[2][2]; grid[1][0] = kept; P[] row = grid[1]; row[0].n += 1; show(grid[1][0]);
    Two[] two = new Two[5]; two[3].a = (short) 40000; two[3].b = true; two[4] = two[3]; two[3].a = (short) 1;
    println(\"{} {} {} {}\", two[3].a, two[4].a, two[4].b, two[2].b);
    Zero[] z = new Zero[4]; Zero one = z[3]; println(\"{}\", len(z));
    List<P> l = new List<P>(); for p in ps { l.add(p); } l.add(ps[1]); l[0].n = 12L;
    P[] back = l.toArray(); back[0].n = 13L; show(l[0]); show(back[0]); show(ps[0]);
    Key[] ks = {new Key((byte) 1, \"k\"), new Key((byte) 2, \"l\")}; Map<Key, Two> map = new Map<Key, Two>(); map.put(ks[1], two[4]); map.put(ks[1], two[3]); ks[1].b = (byte) 3;
    Key[] keys = map.keys(); keys[0].b = (byte) 50; println(\"{} {} {}\", map.size(), map.containsKey(ks[1]), map.values()[0].a);
    Box<P>[] boxes = new Box<P>[]{new Box<P>(ps[0]), new Box<P>(ps[1])};
    Sized any = boxes[1]; boxes[1].it.n = 99L; println(\"{} {} {}\", any.size(), boxes[1].it.n, ps[1].n);
    Sized?[] maybe = new Sized?[2]; maybe[1] = boxes[0]; boxes[0].it.n = 0L; println(\"{}\", maybe[1]!.size());
    long sum = 0L; for p in ps { sum += p.n; } println(\"{} {}\", sum, ps[0].n);
}",
        "[] 0 3",
    );
}

#[test]
fn what_leaves_a_struct_in_an_array_while_marking_stays() {
    flat_modes(
        "class N { int v; N? next; }
struct S { int id; N? a; String s; N? b; }
N?[] keep(S[] all, int i) { N?[] r = {all[i].a, all[i].b}; all[i] = new S(-1, null, \"\", null); return r; }
int inside(S s) { s.a = new N(s.id, s.b); int k = 0; for i in 0..20 { k += len(new int[50]); } return s.a!.v + s.b!.v + k; }
void main() {
    S[] all = new S[5000];
    for i in 0..5000 { all[i] = new S(i, new N(i, null), \"s\" + i, new N(-i, null)); }
    long sum = 0L;
    for i in 0..5000 {
        N?[] r = keep(all, i);
        int j = 4999 - i;
        if all[j].id >= 0 { all[i] = all[j]; all[j].a = null; }
        S last = all[i];
        N? f = r[0]; if f != null { sum += f.v * 3L; } f = r[1]; if f != null { sum += f.v; }
        if last.b != null { sum += inside(all[i]) + last.b!.v + last.s.length(); }
        all[i] = last;
    }
    S[]? gone = new S[]{all[7], all[4992]}; S at = gone![0]; gone = null;
    println(\"{} {} {}\", sum, at.s, at.id);
}",
        "s4992 4992",
    );
}

// Whether the lists and maps of `P` in `src` hold the structs themselves.
fn in_place(src: &str) -> bool {
    let m = features::with_edition(true, || super::build(&front(src).unwrap()));
    let ids = super::places::in_lists(&m);
    ids.iter()
        .any(|id| Ty::Struct(*id) == Ty::struct_named("P"))
}

// `flat_modes` of a program that prints exactly `lines`.
fn flat_lines(src: &str, lines: &str) {
    flat_modes(src, &format!("\"{}\"", lines.replace('\n', "\\n")));
}

#[test]
fn structs_in_lists_and_maps_are_values() {
    let src = "struct In { byte b; String s; }
struct P { int n; In in1; void up() { this.n += 1; } }
P mk(int i) { return new P(i, new In((byte) i, \"s\" + i)); }
void show(P p) { println(\"{} {} {}\", p.n, p.in1.b, p.in1.s); }
void main() {
    List<P> l = new List<P>();
    for i in 0..5 { l.add(mk(i)); }
    P first = l[0]; l[0].n = 50; l[0].in1.s += \"!\"; l[0].up(); show(first); show(l.get(0));
    l.set(1, l[0]); l[0].n = 60; show(l[1]); l.add(l[1]); l[1].n = 61; show(l[5]);
    P t = l[2]; l.set(2, l[3]); l.set(3, t); show(l[2]); show(l[3]);
    l.insert(1, l[4]); l[1].n = 70; show(l[1]); show(l[5]); P gone = l.removeAt(1); l[1].n = 71; show(gone);
    match l.pop() { Some(p) => { show(p); } None => { println(\"none\"); } } println(\"{}\", l.size());
    P[] all = l.toArray(); all[0].n = -1; show(l[0]); int sum = 0; for p in l { sum += p.n; } println(\"sum {}\", sum);
    Map<int, P> m = new Map<int, P>(); P none = mk(9);
    for i in 0..12 { m.put(i, mk(i * 10)); } m.put(3, l[0]); l[0].n = 5; show(m.getOrDefault(3, none));
    P got = m.getOrDefault(4, none); got.n += 1; show(m.getOrDefault(4, none)); m.put(4, got); got.n = 0; show(m.getOrDefault(4, none));
    P miss = m.getOrDefault(99, none); miss.n = 1; show(none);
    for i in 0..9 { m.remove(i); } show(m.getOrDefault(10, none)); println(\"{} {}\", m.size(), m.values()[2].in1.s);
    l.clear(); l.add(none); show(l[0]);
}";
    // Worked out by hand.
    flat_lines(
        src,
        "0 0 s0\n51 0 s0!\n51 0 s0!\n51 0 s0!\n3 3 s3\n2 2 s2\n70 4 s4\n4 4 s4\n70 4 s4\n51 0 s0!\n5\n60 0 s0!\nsum 140\n60 0 s0!\n40 40 s40\n41 40 s40\n9 9 s9\n100 100 s100\n3 s110\n9 9 s9\n",
    );
    assert!(in_place(src));
}

#[test]
fn places_in_a_list_that_changes_keep_their_struct() {
    let src = "struct P {
    int x; int y;
    void grow(List<P> xs) { for i in 0..50 { xs.add(new P(i, i)); } this.x += 100; }
    void drop(List<P> xs) { xs.removeAt(0); this.x += 1000; }
}
int more(List<P> xs) { for i in 0..50 { xs.add(new P(i, i)); } return 5; }
int less(List<P> xs) { xs.removeAt(0); return 6; }
int swap(List<P> xs) { xs.set(0, new P(3, 3)); return 7; }
void main() {
    List<P> xs = new List<P>(); xs.add(new P(11, 2));
    xs[0].grow(xs); println(\"{} {}\", xs[0].x, xs.size());
    xs[0].y = more(xs); println(\"{} {}\", xs[0].y, xs.size());
    xs[0].drop(xs); println(\"{} {}\", xs[0].x, xs[1].x);
    xs[0].y = less(xs); println(\"{} {}\", xs[0].y, xs[1].y);
    xs[0].y = swap(xs); println(\"{} {}\", xs[0].x, xs[0].y);
}";
    flat_lines(src, "111 51\n5 101\n0 1\n1 2\n3 3\n");
    assert!(!in_place(src));
}

#[test]
fn only_places_used_after_a_change_keep_structs_out_of_lists() {
    let with = |body: &str| {
        in_place(&format!(
            "struct P {{ int x; int y; int sum() {{ return this.x + this.y; }} }}
int more(List<P> l) {{ l.add(new P(1, 1)); return 1; }}
P top(List<P> l) {{ return l[0]; }}
void main() {{ List<P> l = new List<P>(); l.add(new P(1, 2)); Map<int, P> m = new Map<int, P>(); {body} }}"
        ))
    };
    for body in [
        "l[0].x = 4; more(l); l[0].x = 5;",
        "P p = l[0]; more(l); p.x = 5; l.add(p);",
        "for i in 0..9 { l[i].x += l[i].sum(); l.add(l[i]); }",
        "P p = top(l); more(l); p.x += 1; m.put(1, l[0]);",
        "int k = more(l); l[0].x = k; m.put(1, m.getOrDefault(2, l[0]));",
        // The variable is a copy.
        "for p in l { if p.x > 0 { l.add(new P(0, 0)); } println(\"{}\", p.y); }",
    ] {
        assert!(with(body), "{body}");
    }
    for body in [
        "l[0].x = more(l);",
        "l[0].x += l[0].y * more(l);",
        "int k = l[0].x; l[0].y = k + more(l);",
        "m.getOrDefault(1, l[0]); l[0].y = more(l);",
    ] {
        assert!(!with(body), "{body}");
    }
}

#[test]
fn what_leaves_a_struct_in_a_list_while_marking_stays() {
    flat_modes(
        "class N { int v; }
struct S { int id; N a; String s; }
S mk(int i) { return new S(i, new N(i), \"s\" + i); }
int work(int k) { int n = 0; for i in 0..k { n += len(new int[60]); } return n; }
void main() {
    List<S> l = new List<S>(); Map<int, S> m = new Map<int, S>(); long sum = 0L;
    for i in 0..3000 { l.add(mk(i)); m.put(i % 700, l[i]); }
    for i in 0..3000 {
        S old = l[i]; l.set(i, mk(-i)); work(3); sum += old.a.v + old.s.length();
        if i % 40 == 0 { S out = l.removeAt(i / 2); l.insert(i / 3, out); sum += out.a.v; }
        S was = m.getOrDefault(i % 700, old); m.put(i % 700, l[i]); work(2); sum += was.a.v * 3L + was.s.length();
        if i % 90 == 0 { m.remove(i % 700); }
    }
    for s in l { sum += s.a.v * 7L + s.id; } for s in m.values() { sum += s.a.v + s.s.length(); }
    l.clear(); println(\"end {}\", sum != 0L);
}",
        "end true",
    );
}

#[test]
fn errors_at_structs_in_arrays_are_the_same() {
    for (body, code) in [
        ("println(\"{}\", ps[2].n);", "Q0403"),
        ("ps[-1].n = 1;", "Q0403"),
        ("ps[2] = new P(1);", "Q0403"),
        ("ps[k()] = q();", "Q0402"),
        ("P[] big = new P[1 << 30];", "Q0"),
    ] {
        flat_modes(
            &format!("struct P {{ int n; }} int k() {{ return 5; }} P q() {{ int z = 0; return new P(1 / z); }} void main() {{ P[] ps = new P[2]; {body} }}"),
            code,
        );
    }
}

#[test]
fn structs_in_fields_are_places_with_values() {
    flat_modes(
        "struct In { byte b; double d; String s; void up() { this.b += 100; this.s += \"^\"; } }
struct Pair { In a; In b; int[] xs; Pair swapped() { return new Pair(this.b, this.a, this.xs); } }
struct Big { Pair p; Pair q; Pair r; }
struct Zero { }
class C {
    int n; In i; Zero z; Pair p; Big big; C? next;
    In take() { In old = this.i; this.i = new In((byte) 7, 7.5, \"taken\"); return old; }
    void both(In x) { this.i = x; this.i.s += \"+\"; x.s += \"-\"; println(\"{} {}\", this.i.s, x.s); }
}
class D extends C { In more; String all() { return this.more.s + this.i.s + this.p.b.s; } }
enum E { None, One(byte b, In i), Two(Pair p) }
In make(int k) { return new In((byte) k, k * 0.5, \"s\" + k); }
String text(In i) { return i.s + \":\" + i.b + \":\" + i.d; }
void main() {
    Big[] blank = new Big[1];
    C c = new C(1, make(1), new Zero(), new Pair(make(2), make(3), new int[]{4}), blank[0], null);
    println(\"{} {} {}\", text(c.i), text(c.p.a), text(c.p.b));
    println(\"[{}] {}\", c.big.q.b.s, len(c.big.r.xs));
    In kept = c.i; c.i.up(); c.i.d = 9.0; println(\"{} {}\", text(kept), text(c.i));
    In was = c.take(); println(\"{} {}\", text(was), text(c.i));
    c.both(c.i); c.both(kept); println(\"{}\", text(kept));
    Pair p = c.p; c.p = c.p.swapped(); c.p.xs[0] += 1; println(\"{} {} {} {}\", text(p.a), text(c.p.a), text(c.p.b), p.xs[0]);
    c.p.a = c.p.b; c.p.b.up(); c.p = c.p; println(\"{} {}\", text(c.p.a), text(c.p.b));
    c.big.q = c.p; c.big.q.a.up(); println(\"{} {}\", text(c.big.q.a), text(c.p.a));
    C[] cs = {c, new C(2, c.i, new Zero(), c.p, c.big, c)}; cs[1].i.up(); cs[1].next!.i.b = (byte) 1;
    println(\"{} {}\", text(cs[0].i), text(cs[1].i));
    D d = new D(3, make(5), new Zero(), p, blank[0], c, make(6)); C up = d; up.i.s = \"up\"; println(\"{}\", d.all());
    E e = E.One((byte) 3, d.more); d.more.up();
    match e { None => { } One(b, i) => { println(\"{} {} {}\", b, text(i), text(d.more)); } Two(q) => { } }
    match E.Two(c.p) { Two(q) => { c.p.a.s = \"later\"; println(\"{}\", text(q.a)); } _ => { } }
    Pair[] ps = new Pair[3]; ps[1] = p; ps[2].b = p.a; ps[1].a.up(); println(\"{} {} {}\", text(ps[1].a), text(p.a), text(ps[2].b));
    ps[0].xs = new int[]{1}; println(\"{} {}\", len(ps[0].xs), len(ps[2].xs));
    List<Pair> l = new List<Pair>(); l.add(ps[1]); ps[1].b.s = \"gone\"; Pair first = l[0]; println(\"{}\", text(first.b));
}",
        "[] 0",
    );
}

#[test]
fn struct_keys_with_structs_inside_are_found() {
    flat_modes(
        "struct In { int a; String s; }
struct Key { In i; int k; }
Key key(int n) { return new Key(new In(n % 7, \"k\" + n), n / 3); }
void main() {
    Map<Key, int> m = new Map<Key, int>();
    for n in 0..60 { m.put(key(n), n); }
    Key k = key(41); k.i.s += \"\"; int found = 0;
    for n in 0..60 { if m.containsKey(key(n)) { found += 1; } }
    Key[] ks = {k}; println(\"{} {} {}\", found, m.containsKey(ks[0]), m.size());
    k.i.a = 100; println(\"{} {}\", m.containsKey(k), m.containsKey(ks[0]));
}",
        "60 true 60",
    );
}

#[test]
fn what_leaves_a_struct_in_a_field_while_marking_stays() {
    flat_modes(
        "class N { int v; N? next; }
struct S { int id; N? a; String s; N? b; }
class H { S s; S[] more; H? next; }
N? lose(H h) { N? a = h.s.a; h.s = new S(-1, null, \"\", null); return a; }
void main() {
    H? all = null;
    for i in 0..4000 { all = new H(new S(i, new N(i, null), \"s\" + i, new N(-i, null)), new S[1], all); }
    long sum = 0L; H? h = all;
    while h != null {
        S mine = h.s; h.more[0] = h.s; N? a = lose(h); int k = 0;
        for i in 0..5 { k += len(new int[60]); }
        if a != null { sum += a.v + k; }
        sum += mine.b!.v * 2L + h.more[0].b!.v + mine.s.length() + h.more[0].s.length();
        h.s = mine; h = h.next;
    }
    S last = all!.s; all = null; for i in 0..50 { last.id += len(new int[100]); }
    println(\"{} {} {}\", sum, last.s, last.a!.v);
}",
        "s3999 3999",
    );
}

#[test]
fn places_that_are_kept_become_objects() {
    let fields: String = (0..20).map(|i| format!("long f{i}; ")).collect();
    let zeros = vec!["0L"; 20].join(", ");
    let src = format!(
        "struct Small {{ byte b; short s; }}
struct Wide {{ {fields}String name; Small tail; byte end; }}
struct Name implements Named {{ String s; int n; String name() {{ return this.s + this.n; }} void more() {{ this.n += 1; }} }}
interface Named {{ String name(); }}
class Holder {{ Wide wide; Name name; Named any; Holder? next; }}
enum Kept {{ Nothing, Both(Name n, Wide w, Small s) }}
Wide wide(int k) {{ Wide w = new Wide({zeros}, \"w\" + k, new Small((byte) k, (short) (k * 300)), (byte) (k + 1)); w.f0 = k; w.f19 = k * 7L; return w; }}
String text(Wide w) {{ return w.name + \":\" + w.f0 + \":\" + w.f19 + \":\" + w.tail.s + \":\" + w.end; }}
Named box(Name n) {{ return n; }}
void keep(List<Name> l, List<Wide> ws, Name n, Wide w) {{ l.add(n); l.set(0, n); ws.add(w); n.more(); w.f0 += 1L; }}
Name pick(Name a, Name b, boolean first) {{ if first {{ return a; }} return b; }}
void put(Holder h, Wide[] all, Name[] names, int i) {{ h.wide = all[i]; all[i].f19 = -1L; h.name = names[i]; h.any = names[i]; names[i].more(); all[i] = h.wide; h.wide.tail.b = (byte) 99; }}
void main() {{
    Wide[] all = new Wide[4]; Name[] names = new Name[4];
    for i in 0..4 {{ all[i] = wide(i); names[i] = new Name(\"n\", i); }}
    Holder h = new Holder(all[1], names[1], names[2], null);
    List<Name> l = new List<Name>(); List<Wide> ws = new List<Wide>();
    long sum = 0L;
    for r in 0..300 {{
        put(h, all, names, r % 4);
        keep(l, ws, names[r % 4], all[(r + 1) % 4]); keep(l, ws, h.name, h.wide);
        Named b = box(names[(r + 2) % 4]); names[(r + 2) % 4].more(); sum += b.name().length();
        Name p = pick(h.name, names[0], r % 2 == 0); p.more(); sum += p.n + h.name.n;
        Kept k = Kept.Both(names[3], all[2], all[1].tail); all[2].f0 += 5L; names[3].more();
        match k {{ Nothing => {{ }} Both(n, w, s) => {{ sum += n.n + w.f0 + s.s; }} }}
        h = new Holder(all[r % 4], names[r % 4], h.any, h);
        if r % 50 == 0 {{ h.next = null; l = new List<Name>(); ws = new List<Wide>(); l.add(p); }}
    }}
    println(\"{{}} {{}} {{}} {{}}\", sum, l.size(), ws.size(), h.any.name());
    for i in 0..4 {{ println(\"{{}} {{}}\", text(all[i]), names[i].name()); }}
    println(\"{{}} {{}} {{}} {{}}\", text(h.wide), h.wide.tail.b, text(ws[ws.size() - 1]), l[l.size() - 1].name());
}}"
    );
    flat_modes(&src, " 99 ");
}

#[test]
fn structs_in_a_native_frame_are_values_too() {
    flat_modes(
        "class N { int v; }
struct V { double x; double y; V plus(V o) { return new V(this.x + o.x, this.y + o.y); } void turn() { double t = this.x; this.x = this.y; this.y = t + 1.0; } }
struct R { N n; String s; V v; int k; }
class Box { V at; R r; }
interface Seen { double see(); }
struct Eye implements Seen { V v; double see() { return this.v.x; } }
V last(V a, int n) { V best = a; for i in 0..n { V next = best.plus(new V(i, 1.0)); if i % 3 == 0 { best = next; next.x = -1.0; } next.turn(); } return best; }
V either(V a, V b, int k) { V c = b; if k == 0 { return a; } if k == 1 { return b; } c.x += 1.0; return c; }
V deep(V a, int k) { V mine = a; mine.x += k; if k == 0 { return mine; } V low = deep(mine, k - 1); mine.y += low.x; return mine; }
R made(int k) { R r = new R(new N(k), \"r\" + k, new V(k, 0.5), k); R old = r; for i in 0..20 { r = new R(new N(old.n.v + 1), old.s + i % 2, r.v.plus(old.v), i); if i % 5 == 0 { old = r; } int[] waste = new int[40]; waste[0] = i; old.k += waste[0]; } r.s += \"!\"; r.v.x += old.k; return r; }
void swap(V[] xs, Box b) { V t = xs[0]; xs[0] = xs[1]; xs[1] = b.at; b.at = t; V a = xs[0]; V c = xs[1]; for i in 0..3 { V u = a; a = c; c = u; c.x += i; } xs[0] = a; b.r.v = c; }
void show(V v) { println(\"{} {}\", v.x, v.y); }
void main() {
    show(last(new V(1.0, 2.0), 10)); V p = new V(3.0, 4.0); V q = new V(5.0, 6.0);
    for k in 0..3 { V e = either(p, q, k); e.y = 0.0; show(e); } show(p); show(q);
    show(deep(p, 6)); show(p);
    long sum = 0L; List<R> kept = new List<R>();
    for i in 0..40 { R r = made(i); kept.add(r); r.n.v += 1; r.v.x = 0.0; sum += r.k + r.s.length(); }
    for r in kept { sum += r.n.v; } show(kept[7].v); println(\"{} {}\", sum, kept[39].s);
    V[] xs = {p, q}; Box b = new Box(new V(8.0, 9.0), made(3)); for i in 0..5 { swap(xs, b); } show(xs[0]); show(xs[1]); show(b.at); show(b.r.v);
    double all = 0.0; for i in 0..30 { V w = new V(i, i * 2.0); Seen s = new Eye(w); Seen t = new Eye(w.plus(w)); w.x = 100.0; all += s.see() + t.see(); } println(\"{}\", all);
}",
        "5.0 6.0",
    );
}

#[test]
#[cfg(feature = "jit")]
fn structs_that_stay_in_a_function_are_not_allocated() {
    let src = "struct V { double x; double y; V plus(V o) { return new V(this.x + o.x, this.y + o.y); } }
class Body { V at; V by; }
double run(Body b, V[] xs, int n) { for i in 0..n { V old = b.at; b.at = b.at.plus(b.by); V d = new V(old.y, old.x); xs[i % 4] = d; b.by = xs[(i + 1) % 4]; } return b.at.x; }
void main() { println(\"{}\", run(new Body(new V(1.0, 2.0), new V(0.5, 0.25)), new V[4], 300000)); }";
    features::hold_flat(Some(true));
    let stats = stats_on(Engine::Jit, src, "");
    features::hold_flat(None);
    assert_eq!(stats.cycles, 0, "{stats:?}");
    assert!(stats.held < 4 << 20, "{stats:?}");
}

#[test]
fn structs_made_again_do_not_change_older_ones() {
    flat_modes(
        "struct V { double x; double y; }
struct P { V a; V b; String s; }
struct F { long a; long b; long c; long d; long e; long f; long g; long h; long i; long j; long k; long l; long m; long n; }
V id(V v) { return v; }
P flip(P p) { return new P(p.b, p.a, p.s); }
P grow(P p, int k) { return new P(new V(p.b.x + k, p.a.y), id(p.a), p.s + k); }
class Node { P p; Node? next; }
long down(F f, int k) {
    if k == 0 { return f.a + f.n; }
    F g = new F(f.b, f.c, f.d, f.e, f.f, f.g, f.h, f.i, f.j, f.k, f.l, f.m, f.n, f.a + 1L);
    F h = g; h.a += 1L; F i = h; i.b += 1L; F j = i; j.c += 1L;
    return down(g, k - 1) + h.a % 3L + i.b % 5L + j.c % 7L;
}
void show(P p) { println(\"{} {} {} {} {}\", p.a.x, p.a.y, p.b.x, p.b.y, p.s); }
void main() {
    P p = new P(new V(1.0, 2.0), new V(3.0, 4.0), \"s\");
    P prev = p; P best = p; V held = p.a;
    for i in 0..7 {
        P now = new P(p.b, p.a, \"n\" + i);
        if i == 2 { best = now; }
        if i == 4 { held = now.b; }
        prev = p; p = now;
        p = new P(p.b, new V(p.a.x + 1.0, p.b.y), p.s);
        p = flip(p); p = grow(p, i); p = flip(flip(p));
    }
    show(p); show(prev); show(best); println(\"{} {}\", held.x, held.y);
    Node? all = null; P q = p;
    for i in 0..500 { all = new Node(q, all); q = grow(flip(q), i % 3); if q.s.length() > 40 { q.s = \"r\" + i; } }
    int n = 0; double sum = 0.0; int chars = 0; Node? c = all;
    while c != null { n += 1; sum += c.p.a.x + c.p.b.y; chars += c.p.s.length(); c = c.next; }
    println(\"{} {} {}\", n, sum, chars);
    println(\"{}\", down(new F(1L, 2L, 3L, 4L, 5L, 6L, 7L, 8L, 9L, 10L, 11L, 12L, 13L, 14L), 150));
    V[] xs = new V[4]; V cur = new V(0.0, 0.0);
    for i in 0..12 { V old = cur; cur = new V(old.y + 1.0, old.x); xs[i % 4] = cur; if i % 3 == 0 { cur = xs[(i + 3) % 4]; cur.x += 0.5; } if old.x > 3.0 { xs[0] = old; } }
    for v in xs { println(\"{} {}\", v.x, v.y); } println(\"{} {}\", cur.x, cur.y);
}",
        "939",
    );
}

#[test]
fn fields_known_in_a_frame_follow_every_write() {
    flat_modes(
        "struct In { byte b; float f; String s; boolean ok; void up() { this.b += (byte) 1; this.s += \"^\"; this.f *= 1.1f; } In same() { return this; } }
struct Out { int n; In a; short k; In b; void swap() { In t = this.a; this.a = this.b; this.b = t; } int sum() { return this.n + this.a.b + this.b.b + this.k; } }
class Keep { Out o; In i; String s; }
In mk(int i, float f) { return new In((byte) i, f, \"i\" + i, i % 2 == 0); }
void change(Out o) { o.a.b = (byte) -5; o.n += 7; o.b = new In((byte) 9, 0.1f, \"nine\", true); }
void show(In i) { println(\"{} {} {} {}\", i.b, i.f, i.s, i.ok); }
void main() {
    float third = 1.0f / 3.0f; Keep keep = new Keep(new Out(0, mk(0, third), (short) 0, mk(1, third)), mk(2, third), \"\");
    for r in 0..6 {
        In a = new In((byte) (100 + r * 9), third * r, \"a\" + r, r > 2); In b = a; b.up(); show(a); show(b);
        Out o = new Out(r * 1000000007, a, (short) (r * 9999), b); int before = o.sum(); o.swap(); show(o.a); show(o.b);
        a.f = 2.5f; o.a.s = \"set\"; show(o.a); show(a); println(\"{} {} {}\", before, o.sum(), o.k);
        change(o); show(o.a); show(o.b); println(\"{} {}\", o.n, o.sum());
        In inner = o.b; o.b.ok = false; inner.s = inner.s + o.b.s; show(inner); show(o.b); show(o.b.same());
        keep.o = o; keep.i = o.a; o.a = keep.i; o.n = -1; keep.i.up(); println(\"{} {}\", keep.o.n, keep.o.a.s + keep.i.s + o.a.s);
        keep.o.a = new In((byte) 1, keep.i.f, keep.i.s, a.ok); keep.o = new Out(keep.o.n, keep.o.b, o.k, keep.o.a); show(keep.o.a); show(keep.o.b);
        In c = b; if r % 2 == 0 { c = a; } c.b = (byte) 77; if r > 3 { a.s = c.s + \"!\"; } show(a); show(b); show(c);
        double wide = a.f; wide += new In((byte) 300, (float) 0.1, \"\", true).f; println(\"{} {}\", wide, new In((byte) 300, 0.7f, \"t\", false).b);
    }
}",
        "setset^set",
    );
}

#[test]
fn elements_checked_once_are_those_of_the_array_and_index_of_now() {
    flat_modes(
        "struct V { double x; int k; }
class Row { int[] xs; V[] vs; Row? next; }
int[] fresh(int k) { int[] r = new int[4]; for i in 0..4 { r[i] = k + i; } return r; }
long mix(int[] a, int[] b, Row row, int i, int j) {
    long s = a[i] * 3L + b[j]; int[] t = a; a = b; s += a[i] * 5L + t[i]; b = t; int k = i; i = j; j = k; s += a[i] * 7L + b[j] + a[j];
    a[i] += 1; s += a[i]; a[i] = a[j]; s += a[i] - t[k];
    row.xs[i] = 9; int[] old = row.xs; row.xs = fresh(i); s += row.xs[i] * 11L + old[i]; old = fresh(j); s += old[i];
    row.vs[i].k = 4; V v = row.vs[i]; V[] was = row.vs; row.vs = new V[4]; row.vs[i].x = 0.5; s += row.vs[i].k + was[i].k * 13L + v.k; v.k = 8; row.vs[i] = v; was = row.vs; s += was[i].k;
    int[] w = fresh(1); w[2] = 6; int x = w[2]; w = fresh(x); for q in 0..3 { w[q] += w[q + 1]; w = fresh(w[q]); } return s + w[3] + x;
}
int find(int[] a, int i) { int n = a[i]; i = n; if n > 2 { a = new int[n]; } return a[i - 1] + a[i]; }
void main() {
    long all = 0L; Row row = new Row(fresh(0), new V[4], null);
    for r in 0..60 { all = all * 3L + mix(fresh(r), fresh(r * 2), row, r % 4, (r + 1) % 4); Row? up = row; if r % 9 == 0 { up = null; } row = new Row(row.xs, row.vs, up); }
    println(\"{} {}\", all, find(new int[]{1, 2, 3}, 1)); println(\"{}\", find(new int[]{5, 6}, 0));
}",
        "Q0403",
    );
}

#[test]
fn loops_without_checks_do_what_the_others_do() {
    flat_lines(
        "struct V { int k; double x; }
int pick(int[] a, int i, int n) { if n > 3 { return a[n - 1 - i]; } return -1; }
int upto(int[] a, int from, int to, int step) {
    int s = 0;
    for i in from..to { if a[i * step] < 0 { continue; } if a[i * step] == 77 { break; } s += a[i * step] + pick(a, i, to); if s > 1000 { return -s; } a[i * step] += 1; }
    return s;
}
int turned(int n) { int[] a = new int[n]; int[] b = new int[n]; for i in 0..n { a[i] = i; b[n - 1 - i] = i * 2; } int s = 0; for i in 0..n { int[] t = a; a = b; b = t; s += a[i] - b[n - i - 1]; } return s; }
int wraps(int[] a, int big) { int s = 0; for i in 0..12 { s = s * 3 + a[i * big * 4 + i]; } return s; }
int moved(int[] a, int n) { int s = 0; int off = 0; for i in 0..n { s += a[i + off] * (i + 1); if i == 9 { off = -5; } } return s; }
long grid(int n, int m) { long[] g = new long[n * m]; V[] vs = new V[m]; for r in 0..n { for c in 0..m { g[r * m + c] = r * 100 + c; vs[c].k += r; vs[c].x += g[r * m + c]; } } long s = 0L; for c in 0..m { s += vs[c].k * 3 + (long) vs[c].x + g[(n - 1) * m + c]; } return s; }
void main() {
    int[] a = new int[24]; for i in 0..24 { a[i] = i; }
    println(\"{} {}\", upto(a, 0, 12, 1), upto(a, 0, 12, 2)); println(\"{}\", a[2]);
    a[8] = -4; a[10] = 77; println(\"{}\", upto(a, 0, 12, 1));
    println(\"{} {}\", turned(10), turned(11)); println(\"{}\", wraps(a, 1073741824)); println(\"{}\", moved(a, 20));
    println(\"{} {}\", grid(3, 10), grid(9, 3));
    int none = 0; for i in 5..-5 { none += a[i]; } for i in 2147483630..2147483647 { none += i - 2147483630; } for i in -2147483648..-2147483638 { none += 1; } println(\"{}\", none);
}",
        // Worked out by a Python program.
        "138 220\n4\n180\n0 5\n863370\n2958\n5270 13554\n146\n",
    );
}

#[test]
fn a_loop_fails_in_the_same_iteration() {
    for (body, code) in [
        ("for i in 0..12 { println(\"{}\", i); a[i] += 1; }", "Q0403"),
        (
            "for i in -1..12 { a[i + 1] = a[i + 1] / (i - 5); }",
            "Q0402",
        ),
        (
            "for i in 0..10 { a[i] = i; } for i in 0..10 { println(\"{}\", a[9 - i * 2]); }",
            "Q0403",
        ),
        ("int n = 11; for i in 0..n { a[n - 2 - i] = i; }", "Q0403"),
        (
            "int k = 2147483647; for i in 0..9 { println(\"{}\", i); a[i + k] = 1; }",
            "Q0403",
        ),
        (
            "checked { for i in 0..9 { println(\"{}\", i); a[i * 600000000] = 1; } }",
            "Q04",
        ),
        (
            "for i in 0..10 { if i == 8 { a = new int[4]; } a[i] = 1; }",
            "Q0403",
        ),
    ] {
        flat_modes(
            &format!("void main() {{ int[] a = new int[10]; {body} }}"),
            code,
        );
    }
}

#[test]
fn loops_are_made_twice_where_every_index_follows_the_variable() {
    let twice = |body: &str| {
        let src = format!("void f(int[] a, int[] b, int n, int k) {{ {body} }} void main() {{ f(new int[9], new int[9], 9, 1); }}");
        let m = features::with_edition(true, || super::build(&front(&src).unwrap()));
        let f = &m.funcs[m.index["f"] as usize];
        super::ranges::split(f).map_or(0, |(_, l)| l.guards[0].items.len())
    };
    for (body, items) in [
        ("for i in 0..n { a[i] = b[i]; }", 2),
        ("for i in 0..n { a[i] = a[i] + 1; a[i * k + 1] = i; }", 2),
        (
            "for j in 0..n { for i in 0..n { a[j * k + i] = b[n - i]; } }",
            2,
        ),
        ("for i in 0..n { a[i * i] = 0; }", 0),
        ("for i in 0..n { a[b[i]] = 0; }", 1),
        ("for i in 0..n { a[i] = 0; a = b; }", 0),
        ("for i in 0..n { a[k] = 0; k += 1; }", 0),
        ("int i = 0; while i < n { a[i] = 0; i += 1; }", 0),
    ] {
        assert_eq!(twice(body), items, "{body}");
    }
}

#[test]
fn maps_are_searched_the_same_by_native_code() {
    all_modes(
        "class Node { int v; }
struct P { int a; double b; }
int look(Map<int, int> m, int k) { return m.getOrDefault(k, -1) + m.size(); }
void main() {
    Map<int, int> m = new Map<int, int>(); Map<String, float> f = new Map<String, float>(); Map<boolean, byte> b = new Map<boolean, byte>();
    Map<int, Node> n = new Map<int, Node>(); Map<String, P> p = new Map<String, P>(); Map<byte, double> d = new Map<byte, double>(); Map<int, String> w = new Map<int, String>();
    println(\"{} {} {}\", m.isEmpty(), look(m, 3), m.containsKey(0));
    for i in 0..200 {
        int k = i * 7919 % 41 - 20; m.put(k, m.getOrDefault(k, 0) + i); f.put(\"k\" + i % 13, f.getOrDefault(\"k\" + i % 13, 0.1f) * 1.01f); b.put(i % 3 == 0, (byte) (b.getOrDefault(i % 3 == 0, (byte) 120) + 1));
        Node now = n.getOrDefault(k, new Node(i)); now.v += 1; n.put(k, now); n.put(k + 1, new Node(k)); d.put((byte) (i * 3), d.getOrDefault((byte) (i * 3), 1) + 0.5); w.put(k, w.getOrDefault(k, \"\") + i % 10);
        P q = p.getOrDefault(\"p\" + i % 5, new P(i, 0.5)); q.a += 1; p.put(\"p\" + i % 5, q); q.a = -9; if i % 50 == 49 { m.remove(k); w.clear(); }
    }
    long all = 0L; for k in m.keys() { all = all * 31L + k * 7L + look(m, k); } println(\"{} {} {}\", all, m.size(), m.containsKey(0));
    double s = 0.0; for k in f.keys() { s += f.getOrDefault(k, 0.0f); } for k in d.keys() { s += d.getOrDefault(k, 0.0); } println(\"{} {} {}\", s, b.getOrDefault(true, (byte) 0), b.getOrDefault(false, (byte) 0));
    int t = 0; for k in n.keys() { t += n.getOrDefault(k, new Node(0)).v; } for k in p.keys() { t += p.getOrDefault(k, new P(0, 0.0)).a; } println(\"{} {} {}\", t, w.getOrDefault(5, \"none\"), w.isEmpty());
}",
        "true -1 false",
    );
}
