// The number rules of the 2026 edition (docs/design/edition-2026.md). The expected values follow
// from the Java Language Specification (JLS 4.2, 5.1, 15.17-15.22), not from running Qxide.

use super::engine::{self, Engine};
use super::stdlib::LogOnly;
use super::{build_input, features, Input, Limits};

pub fn on(e: Engine, src: &str) -> String {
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
pub fn run(src: &str) -> String {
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
    let head = "interface Op { int at(int a); } interface Two { int a(); int b(); } interface Q { void on(Qubit q); } interface Task { void run(); }\n";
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
        ("Task t = () -> { Qubit q = qubit(); h(q); };", "Q0302"),
        ("Task t = () -> { Qubit q = qubit(); h(q); return; };", "Q0302"),
        // Called where a measurement decides: what a lambda does counts.
        ("Q f = p -> { println(\"{}\", 1); }; Qubit q = qubit(); Qubit r = qubit(); Bit b = measure(q); if b { f.on(r); } discard(r);", "Q0314"),
    ] {
        let out = run(&format!("{head}void main() {{ {body} }}"));
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
    // The body's `return`s and paths concern its own qubits, not those around it.
    let live = run(&format!("{head}void main() {{ Qubit q = qubit(); Op f = a -> a + 1; Op g = a -> {{ if a > 1 {{ return 5; }} return 6; }}; Task t = () -> {{ Qubit r = qubit(); h(r); Bit c = measure(r); return; }}; discard(q); t.run(); println(\"{{}} {{}}\", f.at(1), g.at(2)); }}"));
    assert!(live.contains("2 5"), "{live}");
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
    for key in m.keys() { Pos k = key; k.x += 100; println(\"k{} {}\", k.x, k.y); }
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
    // Without `println`, native code runs it.
    let count = run("struct Pos { int x; int y; }
int walk(Map<Pos, int> m, int n) { Pos p = new Pos(0, 0); for i in 0..n { m.put(p, m.getOrDefault(p, 0) + 1); p.x = (p.x + i) % 5; p.y ^= 1; }
    int s = 0; for k in m.keys() { s = s * 7 + k.x * 3 + k.y + m.getOrDefault(k, 0); } return s; }
void main() { println(\"{}\", walk(new Map<Pos, int>(), 100)); }");
    assert!(count.contains("Text("), "{count}");
    for fields in ["double d;", "float f;", "int[] a;", "E e;", "Bad2 b;"] {
        let out = run(&format!("enum E {{ A, B(int n) }} struct Bad2 {{ List<int> l; }} struct Bad {{ int x; {fields} }} void main() {{ Map<Bad, int> m = new Map(); }}"));
        assert!(out.contains("Q0230"), "{fields}\n{out}");
    }
}

// Known outputs of Java itself: the first values of `new Random(42)` and `new Random(0)`
// (`nextInt(100)` worked out from the algorithm in the Java documentation), the value of Ken Perlin's reference `ImprovedNoise.noise(3.14, 42, 7)`, and `"hello".hashCode()`.
#[test]
fn java_code_gives_the_values_of_java() {
    let out = run("struct Random { long seed;
    int next(int bits) { this.seed = this.seed * 0x5DEECE66DL + 0xBL & (1L << 48) - 1; return (int) (this.seed >>> 48 - bits); }
    int nextInt(int bound) {
        int r = this.next(31); int m = bound - 1;
        if (bound & m) == 0 { return (int) (bound * (long) r >> 31); }
        int u = r; r = u % bound;
        while u - r + m < 0 { u = this.next(31); r = u % bound; }
        return r;
    }
    double nextDouble() { return (((long) this.next(26) << 27) + this.next(27)) * 1.1102230246251565E-16; }
}
Random random(long seed) { return new Random((seed ^ 0x5DEECE66DL) & (1L << 48) - 1); }
double fade(double t) { return t * t * t * (t * (t * 6 - 15) + 10); }
double lerp(double t, double a, double b) { return a + t * (b - a); }
double grad(int hash, double x, double y, double z) {
    int h = hash & 15; double u = y; if h < 8 { u = x; }
    double v = z; if h < 4 { v = y; } else if h == 12 || h == 14 { v = x; }
    if (h & 1) != 0 { u = -u; } if (h & 2) != 0 { v = -v; } return u + v;
}
double noise(int[] p, double x, double y, double z) {
    int xi = (int) x & 255; int yi = (int) y & 255; int zi = (int) z & 255;
    x -= (int) x; y -= (int) y; z -= (int) z;
    double u = fade(x); double v = fade(y); double w = fade(z);
    int a = p[xi] + yi; int aa = p[a] + zi; int ab = p[a + 1] + zi;
    int b = p[xi + 1] + yi; int ba = p[b] + zi; int bb = p[b + 1] + zi;
    return lerp(w, lerp(v, lerp(u, grad(p[aa], x, y, z), grad(p[ba], x - 1, y, z)),
            lerp(u, grad(p[ab], x, y - 1, z), grad(p[bb], x - 1, y - 1, z))),
        lerp(v, lerp(u, grad(p[aa + 1], x, y, z - 1), grad(p[ba + 1], x - 1, y, z - 1)),
            lerp(u, grad(p[ab + 1], x, y - 1, z - 1), grad(p[bb + 1], x - 1, y - 1, z - 1))));
}
void main() {
    Random r = random(42L); println(\"{} {} {}\", r.next(32), r.next(32), r.next(32));
    r = random(0L); println(\"{} {}\", r.next(32), r.next(32));
    r = random(42L); println(\"{} {} {} {} {}\", r.nextInt(100), r.nextInt(100), r.nextInt(100), r.nextInt(100), r.nextInt(100));
    println(\"{}\", random(42L).nextDouble());
    int[] base = {151,160,137,91,90,15,131,13,201,95,96,53,194,233,7,225,140,36,103,30,69,142,8,99,37,240,21,10,23,190,6,148,247,120,234,75,0,26,197,62,94,252,219,203,117,35,11,32,57,177,33,88,237,149,56,87,174,20,125,136,171,168,68,175,74,165,71,134,139,48,27,166,77,146,158,231,83,111,229,122,60,211,133,230,220,105,92,41,55,46,245,40,244,102,143,54,65,25,63,161,1,216,80,73,209,76,132,187,208,89,18,169,200,196,135,130,116,188,159,86,164,100,109,198,173,186,3,64,52,217,226,250,124,123,5,202,38,147,118,126,255,82,85,212,207,206,59,227,47,16,58,17,182,189,28,42,223,183,170,213,119,248,152,2,44,154,163,70,221,153,101,155,167,43,172,9,129,22,39,253,19,98,108,110,79,113,224,232,178,185,112,104,218,246,97,228,251,34,242,193,238,210,144,12,191,179,162,241,81,51,145,235,249,14,239,107,49,192,214,31,181,199,106,157,184,84,204,176,115,121,50,45,127,4,150,254,138,236,205,93,222,114,67,29,24,72,243,141,128,195,78,66,215,61,156,180};
    int[] p = new int[512]; for i in 0..512 { p[i] = base[i & 255]; }
    println(\"{}\", noise(p, 3.14, 42, 7));
    int hash = 0; for c in \"hello\".chars() { hash = 31 * hash + 97 + \"abcdefghijklmnopqrstuvwxyz\".indexOf(c); } println(\"{}\", hash);
}");
    for line in [
        "-1170105035 234785527 -1360544799",
        "-1155484576 -723955400",
        "30 63 48 84 70",
        "0.7275636800328681",
        "0.13691995878400012",
        "99162322",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
}

#[test]
fn an_nbt_reader_and_writer_round_trips() {
    let out = run(include_str!("../../tests/port/nbt.qx"));
    for line in [
        "hello world.name = Bananrama",
        "1 values, 33 bytes, same true",
        "Level.longTest = 9223372036854775807L",
        "Level.shortTest = 32767s",
        "Level.floatTest = 0.49823147f",
        "Level.doubleTest = 0.4931287132182315d",
        "Level.negative = -128b",
        "Level.bytes = 1000 elements",
        "Level.heights = 2 elements, sum 4294967295",
        "Level.Pos[2] = 1e300d",
        "values, 1",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    assert_eq!(out.matches("same true").count(), 2, "{out}");
    // The bits of `floatTest` and `doubleTest` in the format's own example.
    let bits = run("import std.math; void main() { println(\"{} {} {} {}\", math.floatToIntBits(0.49823147f), math.doubleToLongBits(0.4931287132182315), math.floatToIntBits(-0.0f), (float) math.intBitsToFloat(-1082130432)); }");
    assert!(
        bits.contains(&format!(
            "{} {} -2147483648 -1.0",
            0x3EFF_1832, 0x3FDF_8F6B_BBFF_6A5E_i64
        )),
        "{bits}"
    );
}

// A cast that changes nothing at run time disappears; what stood in it must still be found.
#[test]
fn casts_keep_calls_and_values_apart() {
    let out = run("final int K = 3; interface Op { int at(int a); } struct P<T> { T v; T get() { return this.v; } }
<T> T same(T x) { return x; }
void main() {
    P<int> p = new P(5); Op f = a -> (int) (long) K + a; int[] xs = {7};
    long a = (long) p.get() << 33; long b = (long) same(6) + (long) p.v; long c = (long) f.at(1) * (long) K;
    long d = (long) xs[0] + (long) new P(8).v + (long) -p.get() + (long) len(xs);
    println(\"{} {} {} {}\", a, b, c, d);
}");
    assert!(out.contains("42949672960 11 12 11"), "{out}");
}

// JLS 15.15.4: the negation of the smallest `int` is itself.
#[test]
fn negating_the_smallest_int_literal_wraps() {
    let out = run("final int K = -(-2147483648);
int wrapped() { return -(-2147483648); }
boolean negative() { return -(-2147483648) < 0; }
int half() { return -(-2147483648) / 2; }
long wide() { return -(-2147483648); }
double real() { return -(-2147483648); }
int thrice() { return -(-(-2147483648)); }
long fits() { return -(-2147483648L); }
void main() { println(\"{} {} {} {}\", wrapped(), negative(), half(), wide()); println(\"{} {} {} {}\", real(), thrice(), fits(), K); int x = -(-2147483648); println(\"{} {}\", x, x > 0); }");
    for line in [
        "-2147483648 true -1073741824 -2147483648",
        "-2147483648.0 -2147483648 2147483648 -2147483648",
        "-2147483648 false",
    ] {
        assert!(out.contains(line), "want {line}\n{out}");
    }
    for body in [
        "checked { return -(-2147483648); }",
        "checked { long n = -(-2147483648); return 1; }",
    ] {
        let out = run(&format!(
            "int f() {{ {body} }}\nvoid main() {{ println(\"{{}}\", f()); }}"
        ));
        assert!(out.contains("Q0401"), "{body}: {out}");
    }
}

#[test]
fn only_numbers_parse_as_double() {
    let out = run("double read(String s) {
    match s.tryParseDouble() { Ok(v) => { return v; } Err(e) => { return -777.0; } }
}
void main() {
    String[] good = {\"1\", \"-1.5\", \"+2.5e3\", \" 1E-2 \", \".5\", \"5.\"}; double s = 0.0; for t in good { s += read(t); } println(\"{}\", s);
    String[] bad = {\"inf\", \"-Infinity\", \"nan\", \"NaN\", \"\", \"-\", \"e5\", \"1e\", \"1.2.3\", \"0x10\", \"1_0\", \"1f\"}; int n = 0; for t in bad { if read(t) == -777.0 { n += 1; } } println(\"{} of {}\", n, len(bad));
}");
    assert!(out.contains("2505.01\\n12 of 12"), "{out}");
    let out = run("void main() { println(\"{}\", \"inf\".parseDouble()); }");
    assert!(out.contains("Q0419"), "{out}");
}

#[test]
fn a_field_may_be_a_later_class_or_null() {
    let src = "struct Slot { Node? of; int n; }\nenum Find { No, Yes(Node? of) }\nclass Tree { Node? root; }\nclass Node { int id; Node? next; }\nvoid main() { Tree t = new Tree(null); println(\"{}\", t.root == null); t.root = new Node(4, null); Slot s = new Slot(t.root, 2); Node? n = s.of; if n != null { println(\"{}\", n.id + s.n); } }";
    let out = run(src);
    assert!(out.contains(r"true\n6\n"), "{out}");
}

#[test]
fn try_parse_int_gives_an_int_and_try_parse_long_a_long() {
    let src = "String i(String s) { match s.tryParseInt() { Ok(v) => { int n = v; return \"\" + (n + 1); } Err(e) => { return e; } } }
String l(String s) { match s.tryParseLong() { Ok(v) => { long n = v; return \"\" + (n + 1); } Err(e) => { return e; } } }
Result<int, String> twice(String s) { int n = s.tryParseInt()?; return Result.Ok(n * 2); }
void main() { println(\"{};{};{};{}\", i(\" 41\"), i(\"2147483647\"), i(\"2147483648\"), i(\"x\")); println(\"{};{};{}\", l(\"2147483648\"), l(\"9223372036854775808\"), l(\"-5\")); println(\"{} {}\", twice(\"21\").orElse(0), twice(\"3000000000\").isErr()); println(\"{}\", \"77\".parseLong() + 1L); }";
    let out = run(src);
    for want in [
        "42;-2147483648;cannot parse `2147483648` as `int`;cannot parse `x` as `int`",
        "2147483649;cannot parse `9223372036854775808` as `long`;-4",
        "42 true",
        "78",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let out = run("void main() { println(\"{}\", \"x\".parseLong()); }");
    assert!(out.contains("Q0419") && out.contains("as `long`"), "{out}");
    // An `int` is not a `long` in a `Result`.
    let out = run("void main() { Result<long, String> r = \"1\".tryParseInt(); }");
    assert!(out.contains("Q0204"), "{out}");
}

#[test]
fn the_first_edition_parses_64_bits_and_has_no_parse_long() {
    features::with_edition(false, || {
        let out = on(
            Engine::Ast,
            "void main() { println(\"{}\", \"3000000000\".tryParseInt().orElse(0)); }",
        );
        assert!(out.contains("3000000000"), "{out}");
        for m in ["parseLong", "tryParseLong"] {
            let out = on(
                Engine::Ast,
                &format!("void main() {{ var x = \"1\".{m}(); }}"),
            );
            assert!(out.contains("Q0220"), "{m}: {out}");
        }
    });
}

#[test]
fn booleans_have_bitwise_operators() {
    // JLS 15.22.2: both sides run.
    let src = "class Flags { boolean on; int n; boolean hit() { this.n += 1; return true; } }
void main() {
    boolean[] of = new boolean[]{false, true};
    for a in of { for b in of { println(\"{} {} {} {}\", a & b, a | b, a ^ b, !a & b | a ^ b); } }
    Flags f = new Flags(true, 0);
    boolean r = of[0] & f.hit() | f.hit();
    boolean s = of[0] && f.hit() || of[1] || f.hit();
    println(\"{} {} {}\", r, s, f.n);
    boolean v = true; v &= f.hit(); v ^= of[1]; v |= of[0];
    f.on &= v; f.on |= f.hit(); f.on ^= of[0];
    of[0] |= f.on; of[1] ^= true; of[1] &= f.hit();
    println(\"{} {} {} {} {}\", v, f.on, of[0], of[1], f.n);
    println(\"{} {}\", (of[0] == of[1]) & of[1], of[0] == (of[1] & of[0]));
    int q = 0; for i in 0..1000 { boolean odd = i % 2 == 1; if odd ^ (i > 500) { q += 1; } if odd & i % 3 == 0 { q += 1000; } }
    println(\"{}\", q);
}";
    let src = src.replace("odd & i % 3 == 0", "odd & (i % 3 == 0)");
    let out = run(&src);
    let want = r"false false false false\nfalse true true true\nfalse true true true\ntrue true false false\ntrue true 2\nfalse true true false 5\nfalse false\n";
    assert!(out.contains(want), "{out}");
    let q: i64 = (0..1000)
        .map(|i| i64::from((i % 2 == 1) ^ (i > 500)) + 1000 * i64::from(i % 2 == 1 && i % 3 == 0))
        .sum();
    assert!(out.contains(&format!("{q}")), "{q}: {out}");
}

#[test]
fn bitwise_booleans_are_checked() {
    let reports = |body: &str| {
        run(&format!(
            "void main() {{ boolean a = true; boolean b = false; int n = 1; {body} }}"
        ))
    };
    for body in [
        "boolean c = a & n;",
        "boolean c = a << b;",
        "boolean c = ~a;",
        "int c = a & b;",
        "a &= n;",
        "n &= a;",
        "a <<= b;",
        // Java reads `(a == b) & a`.
        "boolean c = a == b & a;",
        "boolean c = a & b != a;",
        "boolean c = a ^ b == a | b;",
    ] {
        let out = reports(body);
        assert!(out.contains("Q0204"), "{body}: {out}");
    }
    for body in [
        "boolean c = a == (b & a);",
        "boolean c = (a ^ b) != a;",
        "boolean c = a & b && a | b;",
        "boolean c = n == (n & 3);",
    ] {
        let out = reports(body);
        assert!(!out.contains("error"), "{body}: {out}");
    }
    features::with_edition(false, || {
        for body in ["boolean c = a & b;", "a |= b;"] {
            let out = on(
                Engine::Ast,
                &format!("void main() {{ boolean a = true; boolean b = false; {body} }}"),
            );
            assert!(out.contains("Q0204"), "{body}: {out}");
        }
    });
}

#[test]
fn a_constant_may_combine_booleans() {
    let out = run("final boolean A = true; final boolean B = A & false | A ^ false; void main() { println(\"{}\", B); }");
    assert!(out.contains("true"), "{out}");
}

#[test]
fn a_match_arm_has_several_patterns() {
    let src = "enum Dir { North, South, East, West, Up(int n), Down(int n) }
int turn(Dir d) { match d { North | South => { return 1; } Dir.East | West => { return 2; } Up(_) | Down(_) => { return 3; } } }
int num(int n) { match n { 1 | 2 | 3 => { return 10; } -1 | 7 => { return 20; } 8 => { return 30; } _ => { return 0; } } }
int text(String s) { match s { \"a\" | \"b\" => { return 1; } \"\" => { return 2; } _ => { return 3; } } }
int both(boolean b) { match b { true | false => { return 4; } } }
int last(long n) { match n { 5 => { return 1; } 6 | _ => { return 2; } } }
void main() {
    println(\"{} {} {} {}\", turn(Dir.South), turn(Dir.East), turn(Dir.West), turn(Dir.Down(4)));
    for n in -2..10 { println(\"{}\", num(n)); }
    println(\"{} {} {} {} {} {}\", text(\"b\"), text(\"\"), text(\"c\"), both(false), last(6L), last(5L));
    int s = 0; for i in 0..1000 { match i % 5 { 0 | 2 => { s += 1; } 4 => { continue; } _ => { s += 100; } } } println(\"{}\", s);
}";
    let out = run(src);
    let want = r"1 2 2 3\n0\n20\n0\n10\n10\n10\n0\n0\n0\n20\n30\n0\n1 2 3 4 2 1\n40400\n";
    assert!(out.contains(want), "{out}");
    // It costs what as many arms would.
    let one = run("void main() { match 3 { 1 | 2 | 3 => { println(\"a\"); } _ => { } } }");
    let three =
        run("void main() { match 3 { 1 => { } 2 => { } 3 => { println(\"a\"); } _ => { } } }");
    assert_eq!(one, three);
}

#[test]
fn a_pattern_may_name_a_constant() {
    let src = "final int STONE = 1; final int DIRT = STONE + 2; final int LOW = -STONE; final String NAME = \"a\" + \"b\"; final String NONE = \"\"; final boolean YES = true; final long BIG = 1L << 40; final byte B = 9;
enum Kind { STONE, DIRT }
int id(int n) { match n { STONE | DIRT => { return 10; } LOW => { return 20; } 2 => { return 30; } B => { return 40; } _ => { return 0; } } }
int small(byte b) { match b { DIRT => { return 1; } _ => { return 2; } } }
int wide(long n) { match n { BIG => { return 1; } DIRT => { return 2; } _ => { return 3; } } }
int text(String s) { match s { NAME => { return 1; } NONE | \"c\" => { return 2; } _ => { return 3; } } }
int flag(boolean b) { match b { YES => { return 1; } _ => { return 2; } } }
int kind(Kind k) { match k { STONE => { return 1; } DIRT => { return 2; } } }
interface Op { int at(int n); }
void main() {
    println(\"{} {} {} {} {} {}\", id(1), id(3), id(-1), id(2), id(9), id(5));
    println(\"{} {} {} {} {}\", small(3), small(4), wide(1L << 40), wide(3), wide(1));
    println(\"{} {} {} {} {}\", text(\"ab\"), text(\"\"), text(\"c\"), text(\"d\"), flag(true));
    println(\"{} {}\", kind(Kind.STONE), kind(Kind.DIRT));
    Op f = n -> { match n { DIRT => { return 7; } _ => { return 8; } } }; println(\"{} {}\", f.at(3), f.at(1));
}";
    let out = run(src);
    let want = r"10 10 20 30 40 0\n1 2 1 2 3\n1 2 2 3 1\n1 2\n7 8\n";
    assert!(out.contains(want), "{out}");
}

#[test]
fn mistakes_in_patterns_are_errors() {
    let head = "final int A = 1; final int A2 = 1; final long L = 1; final String S = \"s\"; final double D = 1.0; enum E { X, Y(int n), Z }";
    let of = |body: &str| {
        run(&format!(
            "{head} void main() {{ int n = 1; E e = E.X; {body} }}"
        ))
    };
    for (body, want) in [
        ("match n { A => { } A2 => { } _ => { } }", "Q0229"),
        ("match n { 1 => { } A => { } _ => { } }", "Q0229"),
        ("match n { A | 1 => { } _ => { } }", "Q0229"),
        ("match n { 1 | 1 => { } _ => { } }", "Q0229"),
        ("match n { _ | 1 => { } }", "Q0229"),
        ("match e { X | X => { } _ => { } }", "Q0229"),
        ("match n { L => { } _ => { } }", "Q0229"),
        ("match n { S => { } _ => { } }", "Q0229"),
        ("match 1.0 { D => { } _ => { } }", "Q0229"),
        ("match n { NOPE => { } _ => { } }", "final int NOPE"),
        (
            "int k = 1; match n { k => { } _ => { } }",
            "is a variable here",
        ),
        (
            "int A = 2; match n { A => { } _ => { } }",
            "is a variable here",
        ),
        ("match e { Y(k) | X => { } _ => { } }", "write `_`"),
        ("match e { X | A => { } _ => { } }", "Q0229"),
        ("match e { X | Z => { } }", "`Y`"),
        ("match n { 1 | 2 => { } }", "`_`"),
        ("match n { 1 | => { } _ => { } }", "Q01"),
    ] {
        let out = of(body);
        assert!(out.contains(want), "{body}: want {want}\n{out}");
    }
    features::with_edition(false, || {
        let out = on(
            Engine::Ast,
            "void main() { match 1 { 1 | 2 => { } _ => { } } }",
        );
        assert!(out.contains("Q01"), "{out}");
    });
}

#[test]
fn enums_without_payloads_compare_and_are_keys() {
    let src = "interface Named { String name(); }
enum Block implements Named { Air, Stone, Dirt; String name() { match this { Air => { return \"air\"; } Stone => { return \"stone\"; } Dirt => { return \"dirt\"; } } } }
enum Face { Up, Down } struct Key { Face f; int n; } class Cell { Block b; }
enum One<T> { Only }
int count(Block[] bs, Block want) { int n = 0; for b in bs { if b == want { n += 1; } if b != want && b != Block.Air { n += 100; } } return n; }
int walk(int n) { Map<Block, int> m = new Map(); Block[] all = {Block.Dirt, Block.Air, Block.Stone}; for i in 0..n { Block b = all[i * i % 3]; m.put(b, m.getOrDefault(b, 0) + i); }
    int s = 0; for k in m.keys() { s = s * 1000 + m.getOrDefault(k, 0); if k == Block.Air { s += 1; } } return s; }
void main() {
    Block[] bs = new Block[5]; bs[1] = Block.Stone; bs[2] = Block.Dirt; bs[4] = bs[1];
    println(\"{} {} {}\", count(bs, Block.Stone), count(bs, Block.Air), bs[1] == bs[4]);
    Cell c = new Cell(Block.Dirt); println(\"{} {}\", c.b == Block.Dirt, c.b != bs[2]);
    Map<Block, String> m = new Map(); m.put(Block.Dirt, \"d\"); m.put(Block.Stone, \"s\"); m.put(Block.Dirt, \"e\");
    println(\"{} {} {} {}\", m.size(), m.getOrDefault(Block.Dirt, \"-\"), m.getOrDefault(Block.Air, \"-\"), m.containsKey(Block.Stone));
    for k in m.keys() { println(\"{}\", k.name()); }
    m.remove(Block.Dirt); println(\"{} {}\", m.size(), m.containsKey(Block.Dirt));
    Map<Key, int> d = new Map(); for i in 0..20 { d.put(new Key(Face.Up, i), i); d.put(new Key(Face.Down, i), -i); }
    println(\"{} {} {}\", d.size(), d.getOrDefault(new Key(Face.Down, 7), 0), d.getOrDefault(new Key(Face.Up, 7), 0));
    One<int> o = One.Only; println(\"{} {}\", walk(30), o == o);
    List<Block> l = new List(); l.add(Block.Stone); println(\"{} {}\", l.get(0) == Block.Stone, l[0] == Block.Air);
}";
    let out = run(src);
    let mut sums = [0i64; 2];
    for i in 0..30 {
        sums[usize::from(i % 3 != 0)] += i;
    }
    let walk = format!("{}", sums[0] * 1000 + sums[1] + 1);
    let want = format!(
        r"102 302 true\ntrue false\n2 e - true\ndirt\nstone\n1 false\n40 -7 7\n{walk} true\ntrue false\n"
    );
    assert!(out.contains(&want), "{want}\n{out}");
    let head = "enum A { X, Y } enum B { X, Y } enum P { N, V(int n) } enum G<T> { N, V(T t) }";
    for (body, want) in [
        ("boolean b = A.X == B.X;", "Q0204"),
        ("boolean b = P.N == P.N;", "Q0204"),
        ("boolean b = A.X < A.Y;", "Q0204"),
        ("boolean b = A.X == 0;", "Q0204"),
        ("Map<P, int> m = new Map();", "Q0230"),
        ("Map<G<int>, int> m = new Map();", "Q0230"),
    ] {
        let out = run(&format!("{head} void main() {{ {body} }}"));
        assert!(out.contains(want), "{body}: {out}");
    }
    features::with_edition(false, || {
        for body in ["boolean b = A.X == A.X;", "Map<A, int> m = new Map();"] {
            let out = on(Engine::Ast, &format!("{head} void main() {{ {body} }}"));
            assert!(out.contains("error"), "{body}: {out}");
        }
    });
}

#[test]
fn a_constant_may_join_text_and_numbers() {
    let out = run("final int N = 2; final String A = \"k\" + N; final String B = N + \"-\" + 1.5f + true + 2.0 + 7L; final boolean C = A == \"k2\"; final boolean D = A != \"k\" + 2; void main() { println(\"{} {} {} {}\", A, B, C, D); println(\"{}\", N + \"-\" + 1.5f + true + 2.0 + 7L); }");
    assert!(
        out.contains(r"k2 2-1.5true2.07 true false\n2-1.5true2.07\n"),
        "{out}"
    );
}
