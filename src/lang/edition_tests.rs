// The number rules of the 2026 edition (docs/design/edition-2026.md). The expected values follow
// from the Java Language Specification (JLS 4.2, 5.1, 15.17-15.22), not from running Qxide.

use super::engine::{self, Engine};
use super::stdlib::LogOnly;
use super::{build_input, features, Input, Limits};

fn on(e: Engine, src: &str) -> String {
    engine::set(e);
    let (map, built) = build_input(
        &Input::file("t.qx", src),
        &mut LogOnly::default(),
        &Limits::CLI,
    );
    engine::set(Engine::Ast);
    match built {
        Ok((_, e)) => format!("{:?} {}", e.output, e.usage.steps),
        Err(ds) => ds.iter().map(|d| map.render(d, &Limits::CLI)).collect(),
    }
}

// What `src` prints or reports in the 2026 edition: the same on every engine, steps included.
fn run(src: &str) -> String {
    features::with_edition(true, || {
        let want = on(Engine::Ast, src);
        assert_eq!(on(Engine::Ir, src), want, "ir: {src}");
        #[cfg(feature = "jit")]
        assert_eq!(on(Engine::Jit, src), want, "jit: {src}");
        want
    })
}

// Each `(type, expression, text)`: `n`, `m` are `int`, `l` is a `long`, `f` a `float`, `d` a
// `double`, `b` a `byte` and `s` a `short`, all unknown to the compiler.
fn values(cases: &[(&str, &str, &str)]) {
    for (ty, e, want) in cases {
        let src = format!(
            "{ty} g(int n, int m, long l, float f, double d, byte b, short s) {{ return {e}; }}\nvoid main() {{ println(\"<{{}}>\", g(2147483647, -7, 9223372036854775807L, 0.1f, 1e10, -128, 32767)); }}"
        );
        let out = run(&src);
        assert!(
            out.contains(&format!("<{want}>")),
            "{ty} {e}: want {want}\n{out}"
        );
    }
}

#[test]
fn integers_wrap_like_java() {
    values(&[
        ("int", "n + 1", "-2147483648"),
        ("int", "-(n + 1)", "-2147483648"),
        ("int", "(n + 1) / -1", "-2147483648"),
        ("int", "(n + 1) % -1", "0"),
        ("int", "n * n", "1"),
        ("int", "m / 2", "-3"),
        ("int", "m % 2", "-1"),
        ("long", "n + 1", "-2147483648"),
        ("long", "n + 1L", "2147483648"),
        ("long", "l + 1", "-9223372036854775808"),
        ("long", "l * 2", "-2"),
        ("long", "(l + 1) / -1", "-9223372036854775808"),
        ("int", "n << 1", "-2"),
        ("int", "1 << 33", "2"),
        ("int", "1 << -1", "-2147483648"),
        ("int", "m >> 1", "-4"),
        ("int", "m >>> 28", "15"),
        ("int", "m >>> 32", "-7"),
        ("long", "1L << 65", "2"),
        ("long", "(long) m >>> 60", "15"),
        ("int", "b + b", "-256"),
        ("int", "~b", "127"),
        ("int", "s * s", "1073676289"),
        ("int", "31 * (31 * n + 7) + m", "2147482897"),
        ("int", "0xFFFFFFFF", "-1"),
        ("long", "0xFFFFFFFFL", "4294967295"),
        ("int", "0b1010 ^ 0x0F", "5"),
        ("int", "-2147483648", "-2147483648"),
        ("long", "-9223372036854775808L", "-9223372036854775808"),
        ("int", "0x7fff_ffff & n", "2147483647"),
    ]);
}

#[test]
fn casts_and_floats_follow_java() {
    values(&[
        ("int", "(int) l", "-1"),
        ("int", "(int) d", "2147483647"),
        ("long", "(long) d", "10000000000"),
        ("byte", "(byte) 200", "-56"),
        ("byte", "(byte) d", "-1"),
        ("short", "(short) 40000", "-25536"),
        ("short", "(short) n", "-1"),
        ("int", "(int) (0.0 / 0.0)", "0"),
        ("int", "(int) -1.9f", "-1"),
        ("float", "f", "0.1"),
        ("float", "f + 0.2f", "0.3"),
        ("float", "f * 3", "0.3"),
        ("double", "f", "0.10000000149011612"),
        ("double", "f + d", "10000000000.1"),
        ("float", "n", "2147483600.0"),
        ("float", "(float) d", "10000000000.0"),
        ("float", "16777217", "16777216.0"),
        ("float", "1 / 3f", "0.33333334"),
        ("float", "-f", "-0.1"),
        ("boolean", "16777217 == 16777216f", "true"),
        ("boolean", "f == 0.1", "false"),
        ("boolean", "n < l", "true"),
        ("String", "\"\" + f + n", "0.12147483647"),
        ("double", "1d + 2", "3.0"),
    ]);
}

#[test]
fn narrow_arrays_and_fields_keep_their_width() {
    let out = run("struct P { byte b; short s; int i; float f; long l; }
int[] fill(int n) { int[] a = new int[n]; for i in 0..n { a[i] = i * 1000000007; } return a; }
void main() {
    int[] a = fill(4);
    a[3] += 2000000000;
    a[2] >>>= 4;
    byte[] b = {1, -128, 127};
    b[2] += 1;
    b[1] -= 1;
    b[0] <<= 7;
    float[] f = {0.1f, 2, 3};
    f[0] += 0.2;
    f[1] /= 3;
    short[][] g = new short[2][2];
    g[1][1] = 7;
    g[1][1] *= 10000;
    P p = new P(1, 2, 3, 4, 5);
    p.b += 127; p.s *= 20000; p.i -= 5; p.f += 0.1; p.l <<= 62;
    byte v = 100; v += 100; int w = 5; w += 3000000000L; float u = 1; u += 0.1;
    println(\"{} {} {} {}\", a[1], a[2], a[3], len(a));
    println(\"{} {} {} {} {}\", b[0], b[1], b[2], f[0], f[1]);
    println(\"{} {} {} {} {} {}\", g[1][1], p.b, p.s, p.i, p.f, p.l);
    println(\"{} {} {}\", v, w, u);
}");
    // 3 * 1000000007 = 3000000021 -> -1294967275, + 2000000000 = 705032725.
    for line in [
        "1000000007 125000000 705032725 4",
        "-128 127 -128 0.3 0.6666667",
        "4464 -128 -25536 -2 4.1 4611686018427387904",
        "-56 -1294967291 1.1",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
}

#[test]
fn checked_blocks_report_overflow() {
    for (body, want) in [
        ("checked { return n + 1; }", "Q0401"),
        ("checked { return n * n; }", "Q0401"),
        ("checked { return -(n + 0 - n - 2147483647 - 1); }", "Q0401"),
        ("checked { return (int) (n + 1L); }", "Q0401"),
        ("checked { byte b = (byte) n; return b; }", "Q0401"),
        ("checked { byte b = 100; b += 100; return b; }", "Q0401"),
        (
            "checked { int[] a = {n}; a[0] += 1; return a[0]; }",
            "Q0401",
        ),
        (
            "checked { long l = 9223372036854775807L; l += 1; return 0; }",
            "Q0401",
        ),
        ("checked { return f(1) + n - n; }", "-2147483648"),
        ("checked { return f(2) + 5; }", "-2147483642"),
        ("checked { return n << 1; }", "-2"),
        ("checked { int x = n; } return n + 1;", "-2147483648"),
        ("return n / (n - n);", "Q0402"),
        ("checked { return n % (n - n); }", "Q0402"),
    ] {
        let src = format!(
            "int f(int k) {{ return 2147483647 + k; }}\nint g(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", g(2147483647)); }}"
        );
        let out = run(&src);
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
}

#[test]
fn wrong_types_are_reported_with_java_names() {
    for (body, want) in [
        ("int x = 5L;", "expected `int`, found `long`"),
        ("float f = 1.5;", "expected `float`, found `double`"),
        ("byte b = 128;", "expected `byte`, found `int`"),
        (
            "byte b = 1; byte c = b + b;",
            "expected `byte`, found `int`",
        ),
        ("int x = 2147483648;", "Q0104"),
        ("int x = 0x1FFFFFFFF;", "Q0104"),
        ("int x = 1; x += 1.5;", "expected `int`, found `double`"),
        ("long[] a = new int[2];", "expected `long[]`, found `int[]`"),
        (
            "List<int> a = new List<long>();",
            "expected `List<int>`, found `List<long>`",
        ),
    ] {
        let out = run(&format!("void main() {{ {body} }}"));
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
}

#[test]
fn library_lengths_are_int() {
    let out = run("void main() {
    List<int> xs = new List<int>(); xs.add(7); xs.add(-1);
    int n = xs.size() + len(\"abc\") + \"hello\".indexOf(\"l\") + \"xy\".length();
    int p = \"41\".parseInt(); long q = \"9000000000\".parseLong();
    Map<short, float> m = new Map<short, float>(); m.put(3, 2); float v = 0; match m.get(3) { Option.Some(x) => { v = x; } Option.None => {} } int t = 0;
    for x in xs { t += x; } for i in 0..n { t += i; }
    match p { 41 => { t += 1000; } _ => {} }
    println(\"{} {} {} {} {}\", n, p, q, t, v);
}");
    // n = 2 + 3 + 2 + 2; t = 7 - 1 + (0 + ... + 8) + 1000.
    assert!(out.contains("9 41 9000000000 1042 2.0"), "{out}");
    let big = run("void main() { println(\"{}\", \"3000000000\".parseInt()); }");
    assert!(big.contains("Q0401"), "{big}");
}

#[test]
fn the_first_edition_is_unchanged() {
    features::with_edition(false, || {
        assert!(on(Engine::Ast, "void main() { long x = 1; }").contains("Q0"));
        assert!(on(Engine::Ast, "void main() { println(\"{}\", 0x10); }").contains("Q01"));
        assert!(on(
            Engine::Ast,
            "void main() { int checked = 2147483647; println(\"{}\", checked + 1); }"
        )
        .contains("2147483648"));
    });
}

#[test]
fn constants_are_computed_once_and_become_values() {
    let out = run("final int SEA = 63; final long SEED = 0x5DEECE66DL; final float STEP = 1 / 3f;
final byte AIR = 0; final int AREA = SIDE * SIDE; final int SIDE = 1 << 4;
final String NAME = \"a\" + \"b\"; final boolean BIG = AREA > 100 && SEA != 3; final int WRAP = 2147483647 + SEA;
int above(int y) { return y - SEA; }
int hidden(int SEA) { SEA += 1; return SEA; }
void main() {
    byte[] row = new byte[SIDE]; row[3] = AIR; float f = SEA;
    println(\"{} {} {} {}\", above(70), hidden(1), len(row), f);
    println(\"{} {} {} {} {} {}\", SEED, STEP, NAME + AREA, BIG, WRAP, -SEA);
    for i in SEA..SEA + 2 { println(\"{}\", i); }
}");
    for line in [
        "7 2 16 63.0",
        "25214903917 0.33333334 ab256 true -2147483586 -63",
        "63\\n",
        "64\\n",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    for (src, want) in [
        ("final int A = B; final int B = A; void main() {}", "Q0234"),
        ("final int A = 1 / 0; void main() {}", "Q0402"),
        (
            "int f() { return 1; } final int A = f(); void main() {}",
            "Q0234",
        ),
        ("final int[] A = {1}; void main() {}", "Q0234"),
        ("final int A = 5L; void main() {}", "Q0204"),
        ("final int A = 1; void main() { A = 2; }", "Q0201"),
        (
            "final int A = 1; void main() { println(\"{}\", A()); }",
            "Q0202",
        ),
        ("final int A = 1; final int A = 2; void main() {}", "Q0205"),
        ("final int main = 1;", "Q0234"),
        ("final int A = Z; void main() {}", "Q0201"),
    ] {
        let out = run(src);
        assert!(out.contains(want), "{src}: want {want}\n{out}");
    }
}

#[test]
fn lambdas_become_values_of_one_method_interfaces() {
    let out = run("interface Op { int at(int a, int b); } interface Fn<A, B> { B apply(A x); } interface Task { void run(); }
final int BASE = 100;
struct Noise { int seed; Op op() { int k = 3; return (a, b) -> this.seed * k + a + b; } }
int fold(int[] xs, Op f) { int t = 0; for x in xs { t = f.at(t, x); } return t; }
Op twice(Op f) { return (a, b) -> f.at(f.at(a, b), b); }
Op pick(boolean c) { if c { return (a, b) -> a - b; } return (a, b) -> { if a > b { return a; } return b; }; }
<T> Fn<T, T[]> pair(T other) { return x -> { T[] r = {x, other}; return r; }; }
void main() {
    int[] xs = {1, 2, 3}; int step = 2147483647; float f = 0.1f;
    Op add = (a, b) -> a + b;
    println(\"{} {}\", fold(xs, add), fold(xs, (a, b) -> a * 31 + b));
    println(\"{} {}\", twice(add).at(1, 2), new Noise(5).op().at(1, 1));
    println(\"{} {} {}\", pick(true).at(1, 5), pick(false).at(1, 5), pick(false).at(9, 5));
    Fn<int, float> g = x -> x * f; Fn<int, String> h = x -> \"v\" + (x + BASE);
    println(\"{} {}\", g.apply(3), h.apply(step - step));
    Fn<int, Fn<int, int>> curry = x -> y -> x * 10 + y + step;
    println(\"{} {}\", curry.apply(4).apply(2), pair(7).apply(8)[0]);
    Task t = () -> { xs[0] += 41; xs[1] = step; }; t.run(); Task u = () -> t.run(); u.run();
    println(\"{} {}\", xs[0], xs[1]);
    List<Op> ops = new List<Op>(); for i in 0..3 { ops.add((a, b) -> i * a + b); }
    println(\"{} {}\", ops.get(1).at(5, 1), ops.get(2).at(5, 1));
}");
    for line in [
        "6 1026",
        "5 17",
        "-4 5 9",
        "0.3 v100",
        "-2147483607 8",
        "83 2147483647",
        "6 11",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    let head = "interface Op { int at(int a); } interface Two { int a(); int b(); } interface Q { void on(Qubit q); }\n";
    for (body, want) in [
        ("var f = a -> a;", "Q0235"),
        ("int f = a -> a;", "Q0235"),
        ("Two f = () -> 1;", "Q0235"),
        ("Op f = (a, b) -> a;", "Q0235"),
        ("Op f = a -> 1.5;", "Q0204"),
        ("Op f = a -> { if a > 1 { return 1; } };", "Q0213"),
        ("int k = 1; Op f = a -> a + k; k = 2;", "Q0235"),
        ("int k = 1; Op f = a -> { k += 1; return k; };", "Q0235"),
        ("Qubit q = qubit(); Q f = p -> h(q); reset(q);", "Q0235"),
        ("Qubit q = qubit(); Op f = a -> { h(q); return a; }; discard(q);", "Q0235"),
        ("Qubit q = qubit(); Bit b = measure(q); Op f = a -> { if b { } return a; };", "Q0235"),
        ("QReg r = qreg(2); Q f = p -> cx(r[0], p); BitReg b = measure(r);", "Q0235"),
        ("BitReg b = measure(qreg(2)); Op f = a -> b.asInt();", "Q0235"),
        // Called where a measurement decides: what a lambda does counts.
        ("Q f = p -> { println(\"{}\", 1); }; Qubit q = qubit(); Qubit r = qubit(); Bit b = measure(q); if b { f.on(r); } discard(r);", "Q0314"),
    ] {
        let out = run(&format!("{head}void main() {{ {body} }}"));
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
    // Through another function too, and a lambda of gates alone may run there.
    let call = "void go(Q f, Qubit q) { f.on(q); } void main() { Q f = p -> BODY; Qubit q = qubit(); Qubit r = qubit(); Bit b = measure(q); if b { go(f, r); f.on(r); } discard(r); println(\"ok\"); }";
    let bad = run(&format!(
        "{head}{}",
        call.replace("BODY", "{ println(\"{}\", 1); }")
    ));
    assert_eq!(bad.matches("Q0314").count(), 2, "{bad}");
    let good = run(&format!("{head}{}", call.replace("BODY", "h(p)")));
    assert!(good.contains("ok"), "{good}");
}

#[test]
fn structs_are_map_keys_by_value() {
    let out = run("struct Home { Map<Pos, int> at; } struct Pos { int x; short y; } struct Key { Pos p; String dim; boolean b; }
struct Two<A, B> { A a; B b; }
void main() {
    Map<Pos, int> m = new Map(); Pos p = new Pos(1, (short) 2);
    m.put(p, 10); p.x = 5; m.put(p, 20); m.put(new Pos(1, (short) 2), 11);
    println(\"{} {} {}\", m.size(), m.getOrDefault(new Pos(1, (short) 2), 0), m.getOrDefault(new Pos(5, (short) 2), 0));
    for k in m.keys() { k.x += 100; println(\"k{} {}\", k.x, k.y); }
    println(\"{} {}\", m.containsKey(new Pos(101, (short) 2)), m.containsKey(new Pos(1, (short) 3)));
    m.remove(new Pos(1, (short) 2)); println(\"size {}\", m.size());
    Map<Key, String> deep = new Map(); deep.put(new Key(p, \"end\", true), \"found\");
    println(\"{} {}\", deep.getOrDefault(new Key(new Pos(5, (short) 2), \"end\", true), \"no\"), deep.getOrDefault(new Key(p, \"end\", false), \"no\"));
    Map<Two<int, String>, int> g = new Map(); g.put(new Two(1, \"a\"), 7); println(\"g{}\", g.getOrDefault(new Two(1, \"a\"), 0));
    Home h = new Home(m); println(\"h{}\", h.at.getOrDefault(p, 0));
}");
    for line in [
        "2 11 20",
        "k101 2",
        "k105 2",
        "false false",
        "size 1",
        "found no",
        "g7",
        "h20",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    for fields in ["double d;", "float f;", "int[] a;", "E e;", "Bad2 b;"] {
        let out = run(&format!("enum E {{ A, B }} struct Bad2 {{ List<int> l; }} struct Bad {{ int x; {fields} }} void main() {{ Map<Bad, int> m = new Map(); }}"));
        assert!(out.contains("Q0230"), "{fields}\n{out}");
    }
}
