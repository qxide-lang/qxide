// Random programs of the 2026 edition: every engine prints the same and takes the same steps,
// whichever way the heap collects and whether structs lie in place (`features::FLAT`) or not.
//
//   QXIDE_STRESS_SEED=7300 QXIDE_STRESS_CASES=300 \
//       cargo test --features jit --bin qxide random_programs -- --ignored --nocapture

use std::fmt::Write;

use super::super::ast::Ty;
use super::super::edition_tests::run;
use super::super::features::{self, HeapMode};
use super::super::front;

pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

#[derive(Clone, Copy, PartialEq)]
enum T {
    Int,
    Long,
    Real,
    Bool,
    Text,
    Vec,
    Box,
    Node,
    Tag,
}

const ALL: [T; 9] = [
    T::Int,
    T::Long,
    T::Real,
    T::Bool,
    T::Text,
    T::Vec,
    T::Box,
    T::Node,
    T::Tag,
];

// Each function has the variables `i0`..`i2`, `l0`.. and so on, an array and a `List` of vectors
// and of nodes, and two maps. `f` calls nothing below it, so programs end.
const HEAD: &str = "struct Vec implements Scored { int x; double y; String s; int score() { this.x ^= 5; return this.x & 1023; } <U> U keep(U u, int k) { this.x += k; return u; } Vec moved(int k) { this.x += k; return this; } void grow() { this.x = this.x * 3 + 1; this.y += 0.5; } int sum() { return this.x + this.s.length(); } }
struct Box { Vec a; byte b; Node? n; Vec c; void turn() { Vec t = this.a; this.a = this.c; this.c = t; this.b += 1; } }
interface Scored { int score(); default int bump(int k) { return k + this.score(); } default int twice() { return this.bump(1) * 2 + this.bump(2); } default Pick later(int k) { return a -> this.bump(a) + k; } }
interface Pick { int of(int a); default Pick then(Pick p) { return a -> p.of(this.of(a)); } }
interface Sized extends Scored { int size(int k); default int score() { return this.size(3) & 255; } }
enum Hue { Red, Green, Blue, Gray }
struct Spot { Hue h; int n; }
class Shelf<T> { T kept; <U> U swap(T t, U u) { this.kept = t; return u; } <U> Shelf<U> with(U u) { return new Shelf(u); } }
final int LOW = 2; final int HIGH = LOW * 3; final String KEY = \"k\" + LOW;
Hue hue(int i) { match i & 7 { 0 | LOW => { return Hue.Red; } 1 | 3 | HIGH => { return Hue.Green; } 4 => { return Hue.Blue; } _ => { return Hue.Gray; } } }
int warm(Hue h) { match h { Red | Gray => { return 1; } Blue | Green => { return 2; } } }
int text(String s) { match s { KEY | \"k1\" => { return 5; } \"\" => { return 6; } _ => { return s.length(); } } }
int hues(int a, int b) { Map<Hue, int> m = new Map(); Map<Spot, Hue> at = new Map(); for q in 0..12 { Hue h = hue(a + q * b); m.put(h, m.getOrDefault(h, q) + a); at.put(new Spot(h, q % 3), hue(b)); if at.getOrDefault(new Spot(Hue.Red, 1), h) == h { a += 1; } } int s = 0; for h in m.keys() { s = s * 7 + m.getOrDefault(h, 0) + warm(h); } return s + at.size(); }
int scored(Scored s) { return s.twice() + s.bump(4); }
<T extends Scored> int bound(T t, int k) { return t.twice() ^ t.later(k).then(a -> a * 3).of(k); }
class Node implements Sized { int id; Vec at; Node? next; List<Node> kids; Vec[] path; int size(int k) { return this.id + k + this.at.x; } void link(Node o) { this.next = o; this.kids.add(o); if this.kids.size() > 4 { this.kids.clear(); } } }
class Leaf extends Node { Box box; int bump(int k) { return super.bump(k) - this.box.c.score(); } int size(int k) { this.box.turn(); return super.size(k) * 2 + this.box.a.x; } }
enum Tag { None, Num(int n), Pair(Vec v, Node n), Text(String s) }
String cut(String s) { if s.length() > 24 { return s.substring(3, 11); } return s; }
int at(int i, int n) { return (i & 2147483647) % n; }
int longer(List<Vec> l, int k) { if l.size() < 24 { l.insert(0, vec(k)); } else { l.removeAt(0); } return k; }
Vec vec(int i) { return new Vec(i, i * 0.25, \"v\" + i % 10); }
Node node(int i) { if i % 3 == 0 { return new Leaf(i, vec(i), null, new List<Node>(), new Vec[4], new Box(vec(i + 1), (byte) i, null, vec(i + 2))); } return new Node(i, vec(i), null, new List<Node>(), new Vec[4]); }
Box box(int i) { return new Box(vec(i), (byte) i, node(i), vec(i + 1)); }
int tagged(Tag t) { match t { None => { return 1; } Num(n) => { return n; } Pair(v, n) => { return v.x + n.id; } Text(s) => { return s.length(); } } }
long hash(Node? n, int d) { if n == null { return 7L; } if d == 0 { return n.id; } long h = n.id * 31L + n.at.x + n.at.s.length() + (long) n.at.y; for k in n.kids { h = h * 31L + hash(k, d - 1); } for v in n.path { h = h * 7L + v.x; } if n instanceof Leaf l { h += l.box.a.x * 5L + l.box.c.s.length() + l.box.b; } return h * 31L + hash(n.next, d - 1); }
";

struct Gen {
    rng: Rng,
    out: String,
    // Statements left, and how deep the loops are.
    left: usize,
    loops: usize,
    // How many functions the current one may call.
    callees: usize,
}

impl Gen {
    fn pick(&mut self, all: &[&str]) -> String {
        all[self.rng.below(all.len())].to_string()
    }

    fn var(&mut self, t: T) -> String {
        let name = match t {
            T::Int => "i",
            T::Long => "l",
            T::Real => "d",
            T::Bool => "b",
            T::Text => "s",
            T::Vec => "v",
            T::Box => "x",
            T::Node => "n",
            T::Tag => "t",
        };
        format!("{name}{}", self.rng.below(3))
    }

    // An array of four vectors.
    fn vecs(&mut self) -> String {
        match self.rng.below(3) {
            0 => format!("{}.path", self.var(T::Node)),
            _ => "vs".to_string(),
        }
    }

    // A place that holds a `t`, which a method can change.
    fn place(&mut self, t: T) -> String {
        let deep = self.rng.below(3);
        match (t, deep) {
            (T::Vec, 0) => {
                let (a, i) = (self.vecs(), self.expr(T::Int, 1));
                format!("{a}[at({i}, 4)]")
            }
            (T::Vec, 1) => match self.rng.below(3) {
                0 => format!("{}.at", self.var(T::Node)),
                1 => format!("{}.a", self.place(T::Box)),
                _ => format!("{}.c", self.place(T::Box)),
            },
            (T::Box, 0) => {
                let i = self.expr(T::Int, 1);
                format!("xs[at({i}, 3)]")
            }
            _ => self.var(t),
        }
    }

    fn expr(&mut self, t: T, d: usize) -> String {
        if d == 0 {
            return match t {
                T::Int if self.rng.below(3) == 0 => format!("{}", self.rng.below(100)),
                _ => self.var(t),
            };
        }
        let d = d - 1;
        let k = self.rng.below(8);
        match t {
            T::Int => match k {
                0 | 1 => {
                    let op = self.pick(&["+", "-", "*", "&", "|", "^", "<<", ">>", ">>>"]);
                    let (a, b) = (self.expr(t, d), self.expr(t, d));
                    format!("({a} {op} {b})")
                }
                2 => {
                    let (a, b) = (self.expr(t, d), self.expr(t, d));
                    format!("({a} / ({b} | 1))")
                }
                3 => format!("{}.x", self.place(T::Vec)),
                4 => format!("{}.sum()", self.place(T::Vec)),
                5 => {
                    let (n, a) = (self.expr(T::Node, d), self.expr(t, d));
                    match self.rng.below(2) {
                        0 => format!("{n}.size({a})"),
                        _ => format!("as_sized({n}, {a})"),
                    }
                }
                6 => {
                    let (a, b) = (self.expr(t, d), self.expr(t, d));
                    format!("mi.getOrDefault({a} % 16, {b})")
                }
                _ => match self.rng.below(10) {
                    4 => format!("{}.twice()", self.place(T::Vec)),
                    5 => {
                        let of = [T::Vec, T::Node][self.rng.below(2)];
                        format!("scored({})", self.expr(of, d))
                    }
                    6 => {
                        let of = [T::Vec, T::Node][self.rng.below(2)];
                        let (a, k) = (self.expr(of, d), self.expr(t, d));
                        format!("bound({a}, {k})")
                    }
                    7 => {
                        let (a, b) = (self.expr(t, d), self.expr(t, d));
                        format!("hues({a}, {b})")
                    }
                    8 => format!("text({})", self.expr(T::Text, d)),
                    9 => {
                        let (v, a, k) = (self.place(T::Vec), self.expr(t, d), self.expr(t, d));
                        format!("{v}.keep({a}, {k})")
                    }
                    0 => format!("tagged({})", self.expr(T::Tag, d)),
                    1 => format!("{}.length()", self.expr(T::Text, d)),
                    2 => format!("(int) {}", self.expr(T::Real, 0)),
                    _ if self.callees > 0 => {
                        let f = self.rng.below(self.callees);
                        let (a, v) = (self.expr(t, d), self.expr(T::Vec, d));
                        let n = self.expr(T::Node, d);
                        format!("f{f}({a}, {v}, {n})")
                    }
                    _ => "ns.size()".to_string(),
                },
            },
            T::Long => {
                let op = self.pick(&["+", "-", "*", "^"]);
                let (a, b) = (self.expr(t, 0), self.expr(T::Int, d));
                match k {
                    0 => format!("hash({}, 2)", self.expr(T::Node, d)),
                    _ => format!("({a} {op} {b})"),
                }
            }
            T::Real => {
                let op = self.pick(&["+", "-", "*"]);
                let a = self.expr(t, d);
                match k {
                    0 | 1 => format!("{}.y", self.place(T::Vec)),
                    2 => format!("({a} {op} {})", self.expr(T::Int, d)),
                    _ => format!("({a} {op} 0.5)"),
                }
            }
            T::Bool => match k {
                0 | 1 => {
                    let op = self.pick(&["<", ">=", "==", "!="]);
                    let (a, b) = (self.expr(T::Int, d), self.expr(T::Int, d));
                    format!("({a} {op} {b})")
                }
                2 => format!("({} == {})", self.expr(T::Node, 0), self.expr(T::Node, d)),
                3 => format!("({} == {})", self.expr(T::Text, d), self.expr(T::Text, d)),
                4 if self.rng.below(2) == 0 => {
                    let (a, b) = (self.expr(T::Int, d), self.expr(T::Int, d));
                    let op = self.pick(&["==", "!="]);
                    format!("(hue({a}) {op} hue({b}))")
                }
                4 => format!("({} instanceof Leaf)", self.expr(T::Node, d)),
                5 => format!("mn.containsKey({})", self.expr(T::Text, d)),
                6 => format!("!{}", self.expr(t, d)),
                _ => {
                    let op = self.pick(&["&&", "||", "&", "|", "^"]);
                    let (a, b) = (self.expr(t, d), self.expr(t, d));
                    format!("({a} {op} {b})")
                }
            },
            T::Text => match k {
                0 | 1 => {
                    let of = [T::Int, T::Text, T::Bool, T::Long][self.rng.below(4)];
                    let (a, b) = (self.expr(t, d), self.expr(of, d));
                    format!("cut({a} + {b})")
                }
                2 => format!("{}.s", self.place(T::Vec)),
                3 => format!("cut({}.s + \"q\")", self.expr(T::Vec, d)),
                4 => format!("\"k{}\"", self.rng.below(9)),
                _ => format!("(\"k\" + {} % 9)", self.expr(T::Int, d)),
            },
            T::Vec => match k {
                0 | 1 => self.place(t),
                2 => format!("vec({})", self.expr(T::Int, d)),
                3 => {
                    let (v, i) = (self.place(t), self.expr(T::Int, d));
                    format!("{v}.moved({i})")
                }
                4 if self.rng.below(2) == 0 => {
                    let (n, a) = (self.expr(T::Node, d), self.expr(t, d));
                    format!("new Shelf({n}).with(1).swap(2, {a})")
                }
                4 => {
                    let (a, b) = (self.expr(T::Int, d), self.expr(T::Real, d));
                    format!("new Vec({a}, {b}, {})", self.expr(T::Text, d))
                }
                5 => {
                    let (a, b) = (self.expr(T::Text, d), self.expr(t, d));
                    format!("mv.getOrDefault({a}, {b})")
                }
                _ => format!("vl.get(at({}, vl.size()))", self.expr(T::Int, d)),
            },
            T::Box => match k {
                0..=2 => self.place(t),
                3 => format!("box({})", self.expr(T::Int, d)),
                _ => {
                    let (a, b) = (self.expr(T::Vec, d), self.expr(T::Vec, d));
                    format!("new Box({a}, (byte) i0, {}, {b})", self.expr(T::Node, d))
                }
            },
            T::Node => match k {
                0 | 1 => format!("node({})", self.expr(T::Int, d)),
                2 => format!("ns.get(at({}, ns.size()))", self.expr(T::Int, d)),
                3 => {
                    let (a, b) = (self.expr(T::Text, d), self.expr(t, d));
                    format!("mn.getOrDefault({a}, {b})")
                }
                _ => self.var(t),
            },
            T::Tag => match k {
                0 => "Tag.None".to_string(),
                1 | 2 => format!("Tag.Num({})", self.expr(T::Int, d)),
                3 | 4 => {
                    let (a, b) = (self.expr(T::Vec, d), self.expr(T::Node, d));
                    format!("Tag.Pair({a}, {b})")
                }
                5 => format!("Tag.Text({})", self.expr(T::Text, d)),
                _ => self.var(t),
            },
        }
    }

    fn block(&mut self, n: usize) -> String {
        let mut out = String::new();
        for _ in 0..n {
            if self.left == 0 {
                break;
            }
            self.left -= 1;
            let s = self.stmt();
            out += &s;
            out += " ";
        }
        out
    }

    fn stmt(&mut self) -> String {
        let int = |g: &mut Gen| g.expr(T::Int, 2);
        match self.rng.below(20) {
            0..=5 => {
                let t = ALL[self.rng.below(ALL.len())];
                format!("{} = {};", self.var(t), self.expr(t, 2))
            }
            6 | 7 => {
                let t = [T::Vec, T::Box][self.rng.below(2)];
                format!("{} = {};", self.place(t), self.expr(t, 2))
            }
            8 => {
                let op = self.pick(&["=", "+=", "-=", "*=", "^="]);
                format!("{}.x {op} {};", self.place(T::Vec), int(self))
            }
            9 => format!("{}.grow();", self.place(T::Vec)),
            10 => format!("{}.turn();", self.place(T::Box)),
            11 => {
                let (a, b) = (self.expr(T::Node, 1), self.expr(T::Node, 1));
                format!("{a}.link({b});")
            }
            12 => match self.rng.below(9) {
                // The list changes between finding the place and storing there.
                8 => {
                    let (i, k) = (int(self), int(self));
                    format!("vl[at({i}, vl.size())].x = longer(vl, {k});")
                }
                4 => {
                    let i = int(self);
                    let to = self.pick(&["x += ", "x = ", "x ^= "]);
                    format!("vl[at({i}, vl.size())].{to}{};", int(self))
                }
                5 => format!("vl[at({}, vl.size())].grow();", int(self)),
                6 => {
                    let (i, j) = (int(self), int(self));
                    format!("if vl.size() < 24 {{ vl.insert(at({i}, vl.size()), vl[at({j}, vl.size())]); }}")
                }
                7 => format!(
                    "if vl.size() > 2 {{ match vl.pop() {{ Some(p) => {{ {} = p; }} None => {{ }} }} }}",
                    self.var(T::Vec)
                ),
                0 => format!(
                    "ns.add({}); if ns.size() > 20 {{ ns.removeAt(3); }}",
                    self.expr(T::Node, 2)
                ),
                1 => format!(
                    "vl.add({}); if vl.size() > 20 {{ vl.removeAt(2); }}",
                    self.expr(T::Vec, 2)
                ),
                2 => {
                    let i = int(self);
                    format!("vl.set(at({i}, vl.size()), {});", self.expr(T::Vec, 2))
                }
                _ => {
                    let i = int(self);
                    format!("ns.set(at({i}, ns.size()), {});", self.expr(T::Node, 2))
                }
            },
            13 | 14 => match self.rng.below(5) {
                0 => {
                    let i = int(self);
                    format!("mi.put({i} % 16, {});", int(self))
                }
                1 => format!("mi.remove({} % 16);", int(self)),
                2 => {
                    let k = self.expr(T::Text, 1);
                    format!(
                        "mn.put({k}, {}); if mn.size() > 30 {{ mn.clear(); }}",
                        self.expr(T::Node, 2)
                    )
                }
                3 => {
                    let k = self.expr(T::Text, 1);
                    format!(
                        "mv.put({k}, {}); if mv.size() > 30 {{ mv.clear(); }}",
                        self.expr(T::Vec, 2)
                    )
                }
                _ => format!("mn.remove({});", self.expr(T::Text, 1)),
            },
            15 => {
                let c = self.expr(T::Bool, 2);
                let (a, b) = (self.block(3), self.block(2));
                format!("if {c} {{ {a}}} else {{ {b}}}")
            }
            16 | 17 if self.loops < 2 => {
                self.loops += 1;
                let n = 2 + self.rng.below(5);
                let i = self.rng.below(3);
                let body = self.block(4);
                self.loops -= 1;
                format!("for q in 0..{n} {{ i{i} += q; {body}}}")
            }
            18 => {
                let v = self.var(T::Vec);
                let (i, s) = (self.var(T::Int), self.var(T::Text));
                format!("match {} {{ None => {{ {i} += 1; }} Num(n) => {{ {i} ^= n; }} Pair(p, m) => {{ {v} = p; p.grow(); m.at = p; }} Text(z) => {{ {s} = z; }} }}", self.expr(T::Tag, 1))
            }
            _ => format!(
                "{} {}= {};",
                self.var(T::Long),
                self.pick(&["+", "^", "*"]),
                self.expr(T::Long, 2)
            ),
        }
    }

    fn function(&mut self, k: usize) {
        self.callees = k;
        self.left = 24;
        let body = self.block(24);
        let o = &mut self.out;
        let _ = writeln!(o, "int f{k}(int i0, Vec v0, Node n0) {{");
        o.push_str("int i1 = i0 + 1; int i2 = 3; long l0 = 1L; long l1 = i0; long l2 = 9L; double d0 = 0.5; double d1 = i0; double d2 = -1.5; boolean b0 = i0 > 3; boolean b1 = true; boolean b2 = false; String s0 = \"\"; String s1 = \"s\" + i0 % 9; String s2 = v0.s; Vec v1 = v0; Vec v2 = n0.at; Box x0 = box(i0 % 50); Box x1 = x0; Box x2 = new Box(v0, (byte) 1, n0, v2); Node n1 = node(i0 % 40); Node n2 = n0; Tag t0 = Tag.None; Tag t1 = Tag.Num(i0); Tag t2 = Tag.Pair(v0, n0);\n");
        o.push_str("Vec[] vs = new Vec[4]; for q in 0..4 { vs[q] = vec(q); } Box[] xs = fill(3, q -> box(q)); List<Vec> vl = new List<Vec>(); vl.add(v0); vl.add(v2); List<Node> ns = new List<Node>(); ns.add(n0); ns.add(n1); Map<int, int> mi = new Map<int, int>(); Map<String, Node> mn = new Map<String, Node>(); Map<String, Vec> mv = new Map<String, Vec>();\n");
        o.push_str(&body);
        o.push_str("\nlong h = l0 ^ l1 * 3L ^ l2 * 5L; h = h * 31L + i0 + i1 * 3 + i2 * 5 + (long) d0 + (long) d1 + (long) d2 + s0.length() + s1.length() * 2 + s2.length() * 3 + v0.sum() + v1.sum() + v2.sum() + x0.a.x + x1.b + x2.c.x + tagged(t0) + tagged(t1) + tagged(t2); if b0 && !b1 || b2 { h += 1L; }\n");
        o.push_str("for v in vs { h = h * 31L + v.sum(); } for x in xs { h = h * 31L + x.a.sum() + x.b; } for v in vl { h = h * 31L + v.sum(); } for n in ns { h = h * 31L + hash(n, 2); } for k in mi.keys() { h = h * 31L + k * mi.getOrDefault(k, 0); } for n in mn.values() { h = h * 7L + hash(n, 1); } for v in mv.values() { h = h * 7L + v.x; }\n");
        o.push_str("return (int) (h ^ h >>> 32) + (int) hash(n2, 2); }\n");
    }
}

fn program(seed: u64) -> String {
    let mut g = Gen {
        rng: Rng(seed),
        out: HEAD.to_string(),
        left: 0,
        loops: 0,
        callees: 0,
    };
    g.out += "int as_sized(Sized s, int k) { return s.size(k); }\n";
    for k in 0..3 {
        g.function(k);
    }
    g.out += "void main() { int s = 0; for i in 0..4 { s = s * 31 + f2(i, vec(i), node(i + 5)); println(\"{} {}\", s, f0(s % 100, vec(1), node(6))); } }\n";
    g.out
}

fn agree(seed: u64) -> String {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            features::hold_flat(None);
        }
    }
    let _reset = Reset;
    let src = program(seed);
    let mut want: Option<String> = None;
    for flat in [false, true] {
        features::hold_flat(Some(flat));
        for mode in [
            HeapMode::On,
            HeapMode::Always,
            HeapMode::Busy,
            HeapMode::Off,
        ] {
            if flat && mode == HeapMode::Off {
                continue;
            }
            let _heap = features::hold_heap(mode);
            let out = run(&src);
            let want = want.get_or_insert_with(|| out.clone());
            assert_eq!(&out, want, "seed {seed}, {mode:?}, flat {flat}\n{src}");
        }
    }
    want.unwrap_or_default()
}

pub(super) fn setting(name: &str, default: u64) -> u64 {
    let set = std::env::var(name).ok();
    set.and_then(|s| s.parse().ok()).unwrap_or(default)
}

#[test]
fn a_few_random_programs_agree() {
    let outs: Vec<String> = (0..4).map(agree).collect();
    // They run to the end.
    let done = outs.iter().filter(|o| !o.contains("error")).count();
    assert!(done >= 3, "{outs:?}");
}

#[test]
#[ignore = "takes minutes; see the top of this file"]
fn random_programs_agree() {
    let first = setting("QXIDE_STRESS_SEED", 0);
    let cases = setting("QXIDE_STRESS_CASES", 100);
    let (mut failed, mut listed) = (0, 0);
    for seed in first..first + cases {
        failed += usize::from(agree(seed).contains("error"));
        listed += usize::from(lists_hold_structs(seed));
    }
    println!(
        "seeds {first} to {}: {failed} stopped with an error, {listed} with structs in lists",
        first + cases - 1
    );
}

// Whether the lists and maps of the program hold `Vec` in place.
fn lists_hold_structs(seed: u64) -> bool {
    let p = features::with_edition(true, || front(&program(seed)));
    let ids = super::places::in_lists(&super::build(&p.unwrap()));
    ids.iter()
        .any(|id| Ty::Struct(*id) == Ty::struct_named("Vec"))
}

#[test]
fn random_programs_keep_structs_in_lists_and_out_of_them() {
    let held = (0..40).filter(|s| lists_hold_structs(*s)).count();
    assert!((8..=36).contains(&held), "{held} of 40");
}
