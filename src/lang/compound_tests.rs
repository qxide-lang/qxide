// The order of `a[i] op= v` and `p.x op= v` (docs/design/qx-language.md 19.3) in both editions, on
// every engine. The expected values are Java's.

use super::edition_tests::{on, run};
use super::engine::Engine;

const ORDER: &str = "struct P { int x; double d; String s; P2 q; int walk(int n) { if n == 0 { return 0; } this.x += this.walk(n - 1) + n; return 1; } }
struct P2 { int y; }
int setA(int[] a) { a[0] = 100; return 1; }
int setP(P p) { p.x = 100; p.d = 9.0; p.s = \"z\"; p.q.y = 50; return 1; }
String text(P p) { p.s = \"z\"; return \"b\"; }
int next(int[] n) { n[0] += 1; return n[0]; }
int array() { int[] a = {5}; a[0] += setA(a); return a[0]; }
int minus() { int[] a = {5}; a[0] -= 2 * (3 + setA(a)); return a[0]; }
int nested() { int[][] a = {{1, 2}, {3, 4}}; a[1][0] += setA(a[1]); return a[1][0]; }
int once() { int[] n = {0}; int[] a = {0, 10, 20, 30}; a[next(n)] += next(n); return a[1] * 100 + n[0]; }
int swap() { int[][] a = {{1}, {2}}; int[] first = a[0]; a[0][0] += move(a); return first[0] * 10 + a[0][0]; }
int move(int[][] a) { a[0] = a[1]; return 5; }
P make() { return new P(5, 1.5, \"a\", new P2(7)); }
int field() { P p = make(); p.x += setP(p); return p.x; }
double number() { P p = make(); p.d *= setP(p) + 1; return p.d; }
String str() { P p = make(); p.s += text(p); return p.s; }
int inner() { P p = make(); p.q.y += setP(p); return p.q.y; }
int walk() { P p = make(); p.x = 0; int r = p.walk(4); return p.x; }
int method() { List<int> xs = new List<int>(); xs.add(3); int[] a = {5}; a[0] += xs.removeAt(0); return a[0]; }
void main() {
    println(\"{} {} {} {} {}\", array(), minus(), nested(), once(), swap());
    println(\"{} {} {} {} {} {}\", field(), number(), str(), inner(), walk(), method());
}";

const WANT: [&str; 2] = ["6 -3 4 1202 62", "6 3.0 ab 8 5 8"];

#[test]
fn a_compound_store_reads_the_old_value_first() {
    let modern = run(ORDER);
    let outs = [Engine::Ast, Engine::Ir].map(|e| on(e, ORDER));
    assert_eq!(outs[0], outs[1]);
    for line in WANT {
        assert!(modern.contains(line), "2026: want {line}\n{modern}");
        assert!(outs[0].contains(line), "want {line}\n{}", outs[0]);
    }
}

#[cfg(feature = "jit")]
#[test]
fn compound_stores_agree_on_native_code() {
    let out = on(Engine::Jit, ORDER);
    assert_eq!(on(Engine::Ast, ORDER), out);
    assert!(WANT.iter().all(|w| out.contains(w)), "{out}");
}
