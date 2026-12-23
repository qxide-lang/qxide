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

// The narrow types keep their size when the store is split. Values from the JLS.
#[test]
fn narrow_compound_stores_wrap() {
    let out = run("struct P { short s; byte b; float f; int i; }
short fs() { return (short) 30000; } byte fb() { return (byte) 100; } float ff() { return 0.1f; } int fi() { return 2000000000; }
P p() { return new P((short) 30000, (byte) 100, 0.2f, 2000000000); }
int s1() { P p = p(); p.s += fs(); return p.s; } int b1() { P p = p(); p.b += fb(); return p.b; }
double f1() { P p = p(); p.f += ff(); return p.f; } int i1() { P p = p(); p.i += fi(); return p.i; }
int s2() { short[] a = {(short) 30000}; a[0] += fs(); return a[0]; } int b2() { byte[] a = {(byte) 100}; a[0] += fb(); return a[0]; }
double f2() { float[] a = {0.2f}; a[0] += ff(); return a[0]; } int i2() { int[] a = {2000000000}; a[0] += fi(); return a[0]; }
double gd() { return 0.1; } long gl() { return 5000000000L; }
double f3() { P p = p(); p.f += gd(); return p.f; } int i3() { P p = p(); p.i += gl(); return p.i; }
double f4() { float[] a = {0.2f}; a[0] += gd(); return a[0]; } int i4() { int[] a = {2000000000}; a[0] += gl(); return a[0]; }
void main() { println(\"wide {} {} {} {}\", f3(), i3(), f4(), i4()); println(\"{} {} {} {}\", s1(), b1(), f1(), i1()); println(\"{} {} {} {}\", s2(), b2(), f2(), i2()); }");
    let line = "-5536 -56 0.30000001192092896 -294967296";
    assert_eq!(out.matches(line).count(), 2, "{out}");
    // 7000000000 - 2^33 in 32 bits.
    let wide = "wide 0.30000001192092896 -1589934592 0.30000001192092896 -1589934592";
    assert!(out.contains(wide), "{out}");
    let out = run("byte f() { return (byte) 100; } int g() { byte[] a = {(byte) 100}; checked { a[0] += f(); } return a[0]; } void main() { println(\"{}\", g()); }");
    assert!(out.contains("Q0401"), "{out}");
}

#[test]
fn zero_signs_and_powers_follow_java() {
    let out = run("import std.math;
void main() {
    println(\"{} {} {} {}\", math.max(0.0, -0.0), math.max(-0.0, 0.0), math.min(0.0, -0.0), math.min(-0.0, 0.0));
    println(\"{} {} {}\", math.max(-0.0, -0.0), math.min(-2.5, 3.0), math.max(-2.5, -2.5));
    println(\"p{} {} {} {} {}\", math.powInt(-1, 4294967296L), math.powInt(-1, 4294967297L), math.powInt(1, 4294967296L), math.powInt(0, 0), math.powInt(0, 4294967296L));
}");
    for line in ["0.0 0.0 -0.0 -0.0", "-0.0 -2.5 -2.5", "p1 -1 1 1 0"] {
        assert!(out.contains(line), "want {line}\n{out}");
    }
}

// Many arrays and many instructions that can fail: compiling took nine seconds with 200 rows.
// A regression makes the time grow with the square, so the bound is far from both.
#[cfg(feature = "jit")]
#[test]
fn many_references_compile_quickly() {
    let rows: Vec<String> = (0..200)
        .map(|i| format!("{{{}, {}, {}, {}}}", i, i + 1, i * 2, i % 7))
        .collect();
    let src = format!(
        "int f() {{ int[][] a = {{{}}}; return a[3][2] + a[199][0] + len(a); }}
void main() {{ println(\"{{}}\", f()); }}",
        rows.join(", ")
    );
    let start = std::time::Instant::now();
    let out = on(Engine::Jit, &src);
    let took = start.elapsed();
    assert_eq!(on(Engine::Ast, &src), out);
    assert!(out.contains("405"), "{out}");
    assert!(took.as_secs() < 20, "{took:?}");
}

#[cfg(feature = "jit")]
#[test]
fn many_branches_with_arrays_compile_quickly() {
    let branches: String = (0..120)
        .map(|i| format!("if k == {i} {{ int[] b = {{{i}, 2, 3}}; s += b[k % 3]; }}\n"))
        .collect();
    let src = format!(
        "int f(int k) {{ int s = 0; {branches} return s; }}
int sum() {{ int t = 0; for i in 0..20 {{ t += f(i); }} return t; }}
void main() {{ println(\"{{}}\", sum()); }}"
    );
    let start = std::time::Instant::now();
    let out = on(Engine::Jit, &src);
    let took = start.elapsed();
    assert_eq!(on(Engine::Ast, &src), out);
    assert!(out.contains("95"), "{out}");
    assert!(took.as_secs() < 20, "{took:?}");
}

// `a[i] op= v`: a wrong `i` is reported before anything `v` reports (JLS 15.26.2). `a[i] = v`
// evaluates `v` first (JLS 15.26.1).
#[test]
fn a_compound_store_checks_its_index_first() {
    let program = |store: &str| {
        format!(
            "struct H {{ int[] d; int[][] r; int swap() {{ this.d = new int[0]; return 0; }} }}
int g(int z) {{ return 1 / z; }}
int f(int[] a, String[] s, int i, int z) {{ {store} return a[0]; }}
void main() {{ int[] a = {{1}}; String[] s = {{\"a\"}}; println(\"{{}}\", f(a, s, 5, 0)); }}"
        )
    };
    for (store, want) in [
        ("a[i] += 1 / z;", "Q0403"),
        ("a[i] -= g(z);", "Q0403"),
        ("a[i] *= a[i + 1];", "index is 5"),
        ("a[-1] += a[i];", "index is -1"),
        ("s[i] += 1 / z;", "Q0403"),
        ("a[0] += 1 / z;", "Q0402"),
        ("a[0] /= z;", "Q0402"),
        ("a[i] = 1 / z;", "Q0402"),
        // Paths that are read again for the check, and one that a call may change.
        (
            "H h = new H(a, new int[][]{{1}, {2}}); h.d[i] += 1 / z;",
            "Q0403",
        ),
        (
            "H h = new H(a, new int[][]{{1}, {2}}); h.r[1][i] += 1 / z;",
            "Q0403",
        ),
        (
            "H h = new H(a, new int[][]{{1}, {2}}); h.r[i - 4][i - 5] += 1 / z;",
            "Q0402",
        ),
        (
            "H h = new H(a, new int[][]{{1}, {2}}); h.d[h.swap()] += 1 / z;",
            "Q0402",
        ),
    ] {
        let src = program(store);
        let out = run(&src);
        assert!(out.contains(want), "2026: {store}: want {want}\n{out}");
        let first = on(Engine::Ast, &src);
        assert!(first.contains(want), "{store}: want {want}\n{first}");
        assert_eq!(on(Engine::Ir, &src), first, "{store}");
        #[cfg(feature = "jit")]
        assert_eq!(on(Engine::Jit, &src), first, "{store}");
    }
}

// In `checked`, a shift or bit operation whose result an element or a field cannot hold is an
// error, as it is for a variable. Outside it, the result is cut to the slot.
#[test]
fn checked_covers_bit_operations_into_slots() {
    let program = |body: &str| {
        format!(
            "class P {{ byte b; short s; int i; long l; }}
int one(int[] n) {{ n[0] += 1; return 1; }}
void f(P p, byte[] a, short[] s, int[] i, long[] l, int[] n) {{ {body} }}
void main() {{ byte[] a = {{100}}; short[] s = {{30000}}; int[] i = {{2000000000}}; long[] l = {{4000000000000000000L}}; int[] n = {{0}};
P p = new P(100, 30000, 2000000000, 4000000000000000000L); f(p, a, s, i, l, n);
println(\"{{}} {{}} {{}} {{}} {{}}\", a[0], s[0], i[0], l[0], n[0]); println(\"{{}} {{}} {{}} {{}}\", p.b, p.s, p.i, p.l); }}"
        )
    };
    let run = |body: &str| {
        super::features::set_classes(true);
        let out = run(&program(body));
        super::features::set_classes(false);
        out
    };
    for store in [
        "a[0] <<= 1;",
        "a[0] ^= 1000;",
        "a[0] |= 128;",
        "a[0] = -1; a[0] &= 1000;",
        "a[0] = -1; a[0] >>>= 1;",
        "a[0] <<= one(n);",
        "s[0] <<= 1;",
        "s[0] |= 40000;",
        "i[0] |= 5000000000L;",
        "p.b <<= 1;",
        "p.b |= 1000;",
        "p.s ^= 40000;",
        "p.i ^= 5000000000L;",
        "a[0] += 100;",
    ] {
        let out = run(&format!("checked {{ {store} }}"));
        assert!(out.contains("Q0401"), "{store}\n{out}");
        // Without `checked` they wrap.
        let out = run(store);
        assert!(!out.contains("error"), "{store}\n{out}");
    }
    // These fit; a shift of an `int` drops bits without being an overflow (JLS 15.19).
    let fits = "a[0] >>= 1; a[0] ^= 3; s[0] &= 255; i[0] <<= 1; i[0] |= 1L; l[0] <<= 1; p.b >>= one(n); p.s >>>= 1; p.i <<= 1; p.l |= 1;";
    let checked = run(&format!("checked {{ {fits} }}"));
    assert_eq!(
        checked.split(']').next(),
        run(fits).split(']').next(),
        "{checked}"
    );
    for line in [
        "49 48 -294967295 8000000000000000000 1",
        "50 15000 -294967296 4000000000000000001",
    ] {
        assert!(checked.contains(line), "want {line}\n{checked}");
    }
    for (store, want) in [("a[0] <<= 1;", "-56 "), ("a[0] ^= 1000;", "-116 ")] {
        assert!(run(store).contains(want), "{store}: {}", run(store));
    }
}
