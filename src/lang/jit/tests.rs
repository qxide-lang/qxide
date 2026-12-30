// JIT tests: which functions compile, edge cases of native arithmetic, every step-limit position
// and cancellation polls in native code, each against the tree-walking interpreter.

use std::cell::Cell;

use super::super::engine::{self, Engine};
use super::super::ir::exec::Native;
use super::super::stdlib::{Host, HostValue, StdResult};
use super::super::{front, qasm_with, run_with, Failure, Limits};
use super::*;

fn module(src: &str) -> Module {
    let p = front(src).unwrap_or_else(|e| panic!("{e:?}"));
    super::super::ir::build(&p)
}

fn text(r: Result<String, Failure>) -> String {
    match r {
        Ok(s) => format!("ok\n{s}"),
        Err(Failure(d)) => format!("error\n{d}"),
    }
}

fn outputs(engine: Engine, src: &str, limits: Limits) -> (String, String) {
    engine::with(engine, || {
        (
            text(run_with("t.qx", src, 1, 0, limits)),
            text(qasm_with("t.qx", src, &limits)),
        )
    })
}

fn same(src: &str, limits: Limits) -> String {
    let ast = outputs(Engine::Ast, src, limits);
    assert_eq!(ast, outputs(Engine::Ir, src, limits), "ir on\n{src}");
    assert_eq!(ast, outputs(Engine::Jit, src, limits), "jit on\n{src}");
    ast.0
}

#[test]
fn pure_classical_functions_compile_and_others_stay_interpreted() {
    let src = "int fib(int n) { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); }
double half(double x) { return x / 2; }
boolean odd(int n) { return n % 2 == 1; }
void nothing(int n) { int k = n; }
int viaFib(int n) { return fib(n) + 1; }
String name(int n) { return \"n\" + n; }
int usesName(int n) { return len(name(n)); }
int gate(Qubit q) { h(q); return 1; }
void main() {
    Qubit q = qubit();
    println(\"{} {} {} {} {} {}\", viaFib(5), half(3.0), odd(3), usesName(4), gate(q), fib(3));
    nothing(1);
    discard(q);
}
";
    let m = module(src);
    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    for f in [
        "fib", "half", "odd", "nothing", "viaFib", "name", "usesName",
    ] {
        assert!(jit.compiles(id(f)), "{f}");
    }
    for f in ["gate", "main"] {
        assert!(!jit.compiles(id(f)), "{f}");
    }
    // Compiling one function compiles the functions it calls too.
    assert!(jit.has(id("viaFib")));
    assert!(jit.entries[id("fib") as usize].is_some());
    assert!(jit.entries[id("half") as usize].is_none());
    assert_eq!(same(src, Limits::CLI), "ok\n6 1.5 true 2 1 2\n");
}

// `while`, `break`, `continue` and compound assignment are plain jumps, so such functions compile.
// `match` on `int`, `boolean` and enum values compiles (enum tags and payloads through `qx_heap`).
#[test]
fn int_and_enum_matches_compile() {
    let src = "enum E { A, B(int n) }
int pick(int n) {
    match n {
        0 => {
            return 10;
        }
        -1 => {
            return 20;
        }
        _ => {
            return n;
        }
    }
}
int unwrap(E e) {
    match e {
        B(n) => {
            return n;
        }
        _ => {
            return 0;
        }
    }
}
void main() {
    println(\"{} {} {} {}\", pick(0), pick(-1), pick(7), unwrap(E.B(3)));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    assert!(jit.compiles(m.index["pick"]));
    assert!(jit.compiles(m.index["unwrap"]));
    assert_eq!(same(src, Limits::CLI), "ok\n10 20 7 3\n");
}

// Instances of generic functions are ordinary functions, so they compile like the others.
#[test]
fn numeric_instances_of_generic_functions_compile() {
    let src = "<T> T pick(boolean c, T a, T b) {
    if c {
        return a;
    }
    return b;
}
<T> T id(T x) {
    return pick(true, x, x);
}
void main() {
    println(\"{} {} {}\", id(3), pick(false, 1, 2.5), id(\"s\"));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in [
        "pick<int>",
        "id<int>",
        "pick<double>",
        "id<String>",
        "pick<String>",
    ] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    assert_eq!(same(src, Limits::CLI), "ok\n3 2.5 s\n");
}

// Methods with a struct or enum receiver compile; functions that call through an interface
// stay interpreted, and dynamic calls run the same in every engine.
#[test]
fn methods_and_interface_calls_run_alongside_native_code() {
    let src = super::super::tests::INTERFACES;
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    let flags: Vec<(&str, bool)> = ["Rect.area", "Light.name", "total<Shape>", "max_of<Money>"]
        .iter()
        .map(|f| (*f, jit.compiles(m.index[*f])))
        .collect();
    // `max_of<Money>` calls `Money.compare` directly once instantiated.
    assert_eq!(
        flags,
        vec![
            ("Rect.area", true),
            ("Light.name", true),
            ("total<Shape>", true),
            ("max_of<Money>", true)
        ]
    );
    let out = same(src, Limits::CLI);
    assert!(out.contains("all: 27.0"), "{out}");
}

#[test]
fn loops_with_break_and_continue_compile() {
    let src = "int collatz(int n) {
    int steps = 0;
    while n != 1 {
        if n % 2 == 0 { n /= 2; } else { n = 3 * n + 1; }
        steps += 1;
    }
    return steps;
}
int evens(int n) {
    int total = 0;
    for i in 0..n {
        if i > 20 { break; }
        if i % 2 == 1 { continue; }
        total += i;
    }
    return total;
}
void main() {
    println(\"{} {}\", collatz(27), evens(100));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in ["collatz", "evens"] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    assert_eq!(same(src, Limits::CLI), "ok\n111 110\n");
}

// Overflow, division, remainder, casts and IEEE 754 corner cases inside compiled functions.
#[test]
fn native_arithmetic_matches_the_interpreter() {
    let ok = [
        (
            "i64",
            "int f(int a, int b) { return a / b + a % b; }",
            "f(-7, 2)",
        ),
        (
            "i64",
            "int f(int a, int b) { return a % b; }",
            "f(-9223372036854775807 - 1, -1)",
        ),
        ("i64", "int f(int a, int b) { return a % b; }", "f(7, -1)"),
        (
            "i64",
            "int f(int a, int b) { return a * b - b; }",
            "f(3037000499, 3037000499)",
        ),
        (
            "f64",
            "double f(double a, double b) { return a % b; }",
            "f(-7.5, 2.0)",
        ),
        (
            "f64",
            "double f(double a, double b) { return a / b; }",
            "f(1.0, 0.0)",
        ),
        (
            "bool",
            "boolean f(double a, double b) { return a != b; }",
            "f(0.0 / 0.0, 0.0 / 0.0)",
        ),
        (
            "bool",
            "boolean f(double a, double b) { return a <= b || a > b; }",
            "f(0.0 / 0.0, 1.0)",
        ),
        (
            "i64",
            "int f(double a, double b) { return (int) (a / b); }",
            "f(0.0, 0.0)",
        ),
        (
            "i64",
            "int f(double a, double b) { return (int) (a / b) + 0; }",
            "f(-1.0, 0.0)",
        ),
        (
            "i64",
            "int f(double a, double b) { return (int) a; }",
            "f(-2.9, 0.0)",
        ),
        (
            "f64",
            "double f(int a, int b) { return (double) a / b + a; }",
            "f(1, 3)",
        ),
        (
            "bool",
            "boolean f(boolean a, boolean b) { return !a == b && (a || !b); }",
            "f(true, false)",
        ),
        (
            "f64",
            "double f(double a, int b) { double x = -a; return x * b; }",
            "f(2.5, 4)",
        ),
    ];
    for (_, def, call) in ok {
        let src = format!("{def}\nvoid main() {{ println(\"{{}}\", {call}); }}\n");
        assert!(same(&src, Limits::CLI).starts_with("ok\n"), "{src}");
    }
    let errors = [
        "int f(int a, int b) { return a + b; }\nvoid main() { println(\"{}\", f(9223372036854775807, 1)); }",
        "int f(int a, int b) { return a - b; }\nvoid main() { println(\"{}\", f(-9223372036854775807, 2)); }",
        "int f(int a, int b) { return a * b; }\nvoid main() { println(\"{}\", f(4611686018427387904, 2)); }",
        "int f(int a, int b) { return a / b; }\nvoid main() { println(\"{}\", f(1, 0)); }",
        "int f(int a, int b) { return a % b; }\nvoid main() { println(\"{}\", f(1, 0)); }",
        "int f(int a, int b) { return a / b; }\nvoid main() { println(\"{}\", f(-9223372036854775807 - 1, -1)); }",
        "int f(int a) { return -a; }\nvoid main() { println(\"{}\", f(-9223372036854775807 - 1)); }",
        // Q0405 from native code, at the call that is one too deep.
        "int f(int n) { return f(n + 1) + 1; }\nvoid main() { println(\"{}\", f(0)); }",
    ];
    for src in errors {
        let out = same(src, Limits::CLI);
        assert!(out.starts_with("error\nerror[Q04"), "{src}\n{out}");
    }
    // Recursion up to the depth limit runs natively.
    let deep = "int down(int n) { if n == 0 { return 0; } return down(n - 1) + 1; }
void main() { println(\"{}\", down(198)); }";
    assert_eq!(same(deep, Limits::CLI), "ok\n198\n");
}

// Native code charges every step at the interpreter's span: for every budget from 0 to the
// program's total, all engines stop at the same place.
#[test]
fn every_step_limit_position_agrees_in_native_code() {
    let src = "int fib(int n) { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); }
double mean(int a, int b) { var s = 0.0; for i in a..b { s = s + i; } return s / (b - a); }
void main() {
    int total = 0;
    for k in 0..3 {
        total = total + fib(k + 3);
    }
    println(\"{} {}\", total, mean(1, 5));
}
";
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    assert!(total > 200, "{total}");
    for max in 0..=total + 1 {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
}

// Stage 3c: `std.math` calls run in native code through `qx_math`, with the interpreters'
// results (NaN, infinities, `-0.0`), errors (`powInt` overflow) and step positions; functions
// that call other std modules compile too (`functions_that_print_or_call_std_compile`).
#[test]
fn std_math_calls_compile() {
    let src = "import std.math;
import std.log;
double wave(double x) { return math.sin(x) * math.exp(-x) + math.hypot(x, 1.0) + math.pow(x, 0.5); }
int ipow(int b, int e) { return math.powInt(b, e) + math.absInt(-b) + math.maxInt(b, e); }
boolean odd(double x) { return math.isNaN(x) || math.isFinite(x) && math.floor(x) != x; }
double edges(double x) { return math.sqrt(x) + math.log(x) + math.min(x, -0.0) + math.atan2(x, -1); }
int note(int n) { log.info(\"n\"); return n; }
void main() {
    double s = 0.0;
    for i in 0..20 {
        s += wave(i * 0.25);
    }
    println(\"{} {} {} {}\", math.round(s * 1e9) / 1e9, ipow(3, 5), odd(2.5), odd(0.0 / 0.0));
    println(\"{} {} {}\", edges(0.0), edges(-1.0), edges(4.0));
    println(\"{}\", ipow(2, 63) > 0);
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    for f in ["wave", "ipow", "odd", "edges", "note"] {
        assert!(jit.compiles(id(f)), "{f}");
    }
    let out = same(src, Limits::CLI);
    assert!(out.starts_with("error\n"), "{out}");
    assert!(out.contains("Q0401"), "{out}");
    let ok = src.replace("println(\"{}\", ipow(2, 63) > 0);", "");
    let out = same(&ok, Limits::CLI);
    assert!(out.starts_with("ok\n"), "{out}");
    // Every step limit stops native code where the interpreters stop.
    let total = engine::with(Engine::Ast, || {
        let p = front(&ok).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    for max in (0..=total + 1).step_by(5).chain([total - 1, total]) {
        same(
            &ok,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
}

struct Polls {
    n: Cell<u64>,
}

impl Host for Polls {
    fn call(&mut self, _: &str, _: &str, _: Vec<HostValue>) -> StdResult {
        Ok(HostValue::Unit)
    }

    fn cancelled(&self) -> bool {
        self.n.set(self.n.get() + 1);
        false
    }
}

// Native code asks the host whether the run was cancelled at the interpreter's points.
#[test]
fn cancellation_polls_agree_in_native_code() {
    let src = "int work(int n) { int s = 0; for i in 0..n { for j in 0..n { s = (s + i * j) % 1000003; } } return s; }
void main() { println(\"{}\", work(300)); }";
    let p = front(src).unwrap();
    let polls = |e: Engine| {
        let mut host = Polls { n: Cell::new(0) };
        let r = engine::elaborate(&p, &mut host, &Limits::CLI, e).map(|e| e.usage.steps);
        (r.unwrap(), host.n.get())
    };
    let ast = polls(Engine::Ast);
    assert!(ast.1 > 100, "{ast:?}");
    assert_eq!(ast, polls(Engine::Ir));
    assert_eq!(ast, polls(Engine::Jit));
}

// A recursive function with `n` locals that stay live across its recursive call.
fn wide_recursion(n: usize, depth: usize) -> String {
    let mut s = String::from("int f(int n) {\n");
    for i in 0..n {
        s.push_str(&format!("    int a{i} = n + {i};\n"));
    }
    s.push_str("    if n == 0 {\n        return 0;\n    }\n    int s = f(n - 1);\n");
    for i in 0..n {
        s.push_str(&format!("    s = (s + a{i}) % 1000003;\n"));
    }
    s.push_str(&format!(
        "    return s;\n}}\nvoid main() {{\n    println(\"{{}}\", f({depth}));\n}}\n"
    ));
    s
}

fn on_stack<T: Send + 'static>(bytes: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(bytes)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

// The largest functions that still compile (`MAX_VALUES`) recurse to the depth limit in a stack
// far smaller than the interpreter thread's (`STACK_SIZE`, 256 MiB).
#[test]
fn deepest_recursion_of_the_widest_compiled_function_fits_the_stack() {
    let mut n = 64;
    loop {
        let m = module(&wide_recursion(n * 2, 1));
        if !supported(&m, &m.funcs[0]) {
            break;
        }
        n *= 2;
    }
    let src = wide_recursion(n, 198);
    let m = module(&src);
    assert!(Jit::new(&m).unwrap().compiles(m.index["f"]), "{n} locals");
    let s = src.clone();
    let want = on_stack(super::super::STACK_SIZE, move || {
        outputs(Engine::Ast, &s, Limits::CLI)
    });
    assert!(want.0.starts_with("ok\n"), "{}", want.0);
    let got = on_stack(16 << 20, move || outputs(Engine::Jit, &src, Limits::CLI));
    assert_eq!(want, got);
}

// Where the calls may go 10,000 deep: a function with a large frame stops with an error before
// the stack ends, and the largest that does not look at the stack fits in what is kept for it.
#[test]
fn native_code_stays_on_the_stack_ten_thousand_calls_deep() {
    let own = |bytes: usize, src: String, engine: Engine| {
        on_stack(bytes, move || {
            stack::own(bytes);
            outputs(engine, &src, Limits::CLI)
        })
    };
    let wide = own(40 << 20, wide_recursion(400, 9_990), Engine::Jit);
    assert!(wide.0.contains("use up the stack"), "{}", wide.0);

    let size = |n: usize| {
        let m = module(&wide_recursion(n, 1));
        m.funcs[0].slots.len() + m.funcs[0].regs.len()
    };
    let n = (1..100).take_while(|n| size(*n) <= stack::SMALL_FRAME);
    let src = wide_recursion(n.last().unwrap(), 9_990);
    let want = own(super::super::STACK_SIZE, src.clone(), Engine::Ir);
    assert!(want.0.starts_with("ok\n"), "{}", want.0);
    assert_eq!(own(33 << 20, src, Engine::Jit), want);
}

// Outside tests, short functions are interpreted until their 16th call; loops and direct
// recursion compile on the first call.
#[test]
fn short_functions_compile_once_they_are_hot() {
    let src = "int sq(int x) { return x * x; }
int sum(int n) { int t = 0; for i in 0..n { t = t + sq(i); } return t; }
int fact(int n) { if n < 2 { return 1; } return n * fact(n - 1); }
void main() { println(\"{} {} {}\", sum(3), sq(2), fact(5)); }";
    let m = module(src);
    set_hot_calls(DEFAULT_HOT_CALLS);
    let mut jit = Jit::new(&m).unwrap();
    let (sq, sum, fact) = (m.index["sq"], m.index["sum"], m.index["fact"]);
    for _ in 1..DEFAULT_HOT_CALLS {
        assert!(!jit.has(sq));
    }
    assert!(jit.has(sq), "compiled on call {DEFAULT_HOT_CALLS}");
    assert!(
        jit.has(sum) && jit.has(fact),
        "a loop and recursion compile at once"
    );
    set_hot_calls(1);
    same(src, Limits::CLI);
}

// After a failed compilation (a Cranelift bug), everything runs in the interpreter.
#[test]
fn a_failed_compilation_falls_back_to_the_interpreter() {
    let src = "int sq(int x) { return x * x; }
int sum(int n) { int t = 0; for i in 0..n { t = t + sq(i); } return t; }
void main() { println(\"{} {}\", sum(10), sq(7)); }";
    let m = module(src);
    let mut jit = Jit::new(&m).unwrap();
    jit.inject_failure = true;
    assert!(!jit.has(m.index["sum"]));
    assert!(!jit.has(m.index["sq"]), "nothing compiles after a failure");
    let mut jit = Jit::new(&m).unwrap();
    jit.inject_failure = true;
    let p = front(src).unwrap();
    let mut host = super::super::stdlib::LogOnly::default();
    let (e, _) = super::super::ir::exec::run_with(
        &m,
        "main",
        Vec::new(),
        &mut host,
        &Limits::CLI,
        Some(&mut jit),
    )
    .unwrap();
    let mut host = super::super::stdlib::LogOnly::default();
    let want = super::super::interp::elaborate(&p, &mut host, &Limits::CLI).unwrap();
    assert_eq!(format!("{:?}", e.output), format!("{:?}", want.output));
    assert_eq!(e.usage.steps, want.usage.steps);
}

// Bit operators compile to native instructions; a shift amount outside 0..=63 stops the run at
// the same place with the same error as in the interpreters.
#[test]
fn bit_operators_compile() {
    let src = "int mix(int x, int k) { return (x << 3 ^ x >>> 2 | ~x & 255) >> k; }
int pop(int x) { int n = 0; int v = x; while v != 0 { n += v & 1; v = v >>> 1; } return n; }
void main() {
    println(\"{} {} {} {}\", mix(12345, 1), mix(-7, 63), pop(-1), pop(1 << 40));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in ["mix", "pop"] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    assert_eq!(same(src, Limits::CLI), "ok\n50915 -1 64 1\n");
    let bad = "int sh(int x, int k) { return x << k; }
void main() {
    println(\"{}\", sh(1, 3) + sh(1, 64));
}
";
    let out = same(bad, Limits::CLI);
    assert!(out.contains("Q0420"), "{out}");
}

// Roadmap 3c: strings, arrays, structs, enums and `List`/`Map` in native code, against both
// interpreters (results, errors and every step-limit position).
#[test]
fn reference_values_compile() {
    let src = "struct P {
    double x;
    int[] hits;
}
enum Shape { Circle(double r), Square(double side), Dot }
int sieve(int n) {
    boolean[] c = new boolean[n + 1];
    int count = 0;
    for i in 2..n + 1 {
        if !c[i] {
            count += 1;
            int j = i * i;
            while j <= n {
                c[j] = true;
                j += i;
            }
        }
    }
    return count;
}
double area(Shape s) {
    match s {
        Circle(r) => {
            return 3.0 * r * r;
        }
        Square(side) => {
            return side * side;
        }
        _ => {
            return 0.0;
        }
    }
}
P step(P p, int k) {
    p.x += 0.5 * k;
    p.hits[k % len(p.hits)] += 1;
    return p;
}
String label(int n) {
    String s = \"n\";
    for i in 0..n {
        s = s + i % 10;
    }
    return s + \"/\" + s.length();
}
int grid(int n) {
    int[][] g = new int[n][n];
    for i in 0..n {
        for j in 0..n {
            g[i][j] = i * j;
        }
    }
    int[] row = g[n - 1];
    return row[n - 1] + len(g);
}
int listed(int n) {
    List<int> xs = new List<int>();
    for i in 0..n {
        xs.add(i * i);
    }
    return xs.size() + xs.get(n - 1);
}
void main() {
    P p = new P(0.0, new int[3]);
    for k in 0..7 {
        p = step(p, k);
    }
    double total = area(Shape.Circle(1.5)) + area(Shape.Square(2.0)) + area(Shape.Dot);
    println(\"{} {} {} {}\", sieve(500), p.x, p.hits[0] + p.hits[1] * 10 + p.hits[2] * 100, total);
    println(\"{} {} {}\", label(12), grid(9), listed(20));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in ["sieve", "area", "step", "label", "grid", "listed"] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    assert!(jit.compiles(m.index["main"]));
    let out = same(src, Limits::CLI);
    assert_eq!(out, "ok\n95 10.5 223 10.75\nn012345678901/13 73 381\n");
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    for max in (0..=total + 1).step_by(101).chain([total - 1, total]) {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    // Run-time errors inside native code: an index, overflow in a compound store, a string limit.
    for (bad, code) in [
        ("int f(int[] a) { return a[3]; } void main() { println(\"{}\", f(new int[3])); }", "Q0403"),
        ("void f(int[] a) { a[0] += 9223372036854775807; } void main() { int[] a = {1}; f(a); println(\"{}\", a[0]); }", "Q0401"),
        ("int f(int n) { int[] a = new int[n]; return len(a); } void main() { println(\"{}\", f(-1)); }", "Q04"),
        ("String f(String s) { for i in 0..80 { s = s + s; } return s; } void main() { println(\"{}\", f(\"ab\").length()); }", "Q04"),
    ] {
        let out = same(bad, Limits::CLI);
        assert!(out.starts_with("error\n") && out.contains(code), "{bad}\n{out}");
    }
}

// Every count native code takes of a reference is given back: on return, on a run-time error,
// and for values it stored in structs or handed to other native functions.
// `int`, `double` and `boolean` array elements and struct fields are loaded and stored by native
// code (`qx_elem`, `qx_field`), with the interpreters' results, errors and step positions;
// out-of-bounds indexes, overflow, other value types and a step limit in reach take `qx_heap`.
#[test]
fn primitive_array_elements_run_in_native_code() {
    let src = "struct P { int n; double x; boolean on; String s; }
double fields(int k) {
    P p = new P(1, 0.5, false, \"a\");
    for i in 0..k {
        p.n += i; p.n *= 2; p.n ^= 3; p.n -= 1; p.x += p.n; p.x /= 3.0; p.x %= 5.0;
        p.on = !p.on; p.s += \"b\"; p.x *= p.x; p.x -= 0.5;
    }
    if p.on { p.x = 2; }
    return p.x + p.n + len(p.s);
}
int ints(int n) {
    int[] a = new int[n];
    for i in 0..n { a[i] = i * 3; }
    for i in 0..n {
        a[i] += 2; a[i] -= 1; a[i] *= 2; a[i] &= 1023; a[i] |= 4; a[i] ^= 1; a[i] /= 3; a[i] %= 7;
        a[i] <<= 1;
    }
    int s = 0;
    for i in 0..n { s += a[i]; }
    return s;
}
double doubles(int n) {
    double[] d = new double[n];
    for i in 0..n { d[i] = i * 0.5; d[i] += 1; d[i] /= 2.0; d[i] %= 3.0; d[i] -= 0.25; d[i] *= 1.5; }
    double s = 0.0;
    for i in 0..n { s += d[i]; }
    return s;
}
int bools(int n) {
    boolean[] b = new boolean[n];
    for i in 0..n { b[i] = i % 3 == 0; }
    int k = 0;
    for i in 0..n { if b[i] { k += 1; } }
    return k;
}
void main() {
    println(\"{} {} {} {}\", ints(3), doubles(3), bools(4), fields(3));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in ["ints", "doubles", "bools", "fields"] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    assert!(total > 300, "{total}");
    for max in 0..=total + 1 {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    let fail = |body: &str| {
        let src = format!(
            "struct Q {{ int n; }}\nint f(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", f(1)); }}"
        );
        let out = same(&src, Limits::CLI);
        assert!(out.starts_with("error"), "{out}");
    };
    fail("int[] a = new int[2]; a[0] = 4611686018427387904; a[0] += a[0]; return a[0];");
    fail("int[] a = new int[2]; a[1] = -4611686018427387904; a[1] *= 3; return a[1];");
    fail("int[] a = new int[2]; return a[n + 1];");
    fail("double[] d = new double[2]; d[n - 2] = 1.0; return 0;");
    fail("boolean[] b = new boolean[n]; b[n] = true; return 0;");
    fail("int[] a = new int[0]; a[0] += 1; return 0;");
    fail("Q q = new Q(4611686018427387904); q.n *= 2; return q.n;");
}

// Slots keep the buffer of their array and the addresses of their struct's fields while they hold
// the value (`SlotCache`), also when the slot is set again in a loop; elements that are arrays or
// structs come from `qx_elem_ref`; `sqrt` and `abs` are one native instruction (`floor`, `ceil`,
// `trunc` go through `qx_math`). All with the interpreters' results, errors and step positions.
#[test]
fn cached_slots_reference_elements_and_native_math_agree() {
    let src = "import std.math;
struct V { double x; int n; }
double walk(int k) {
    V[] vs = new V[k];
    for i in 0..k { vs[i] = new V(i * 1.5, i); }
    int[][] grid = new int[k][k];
    double s = 0.0;
    for i in 0..k {
        V v = vs[i];
        int[] row = grid[i];
        for j in 0..k {
            row[j] = i * j;
            v.x += row[j];
            v.n *= 2;
        }
        v = vs[k - 1 - i];
        v.x -= 0.5;
        row = grid[k - 1 - i];
        row[0] += 7;
        s += math.sqrt(v.x) + math.floor(-v.x) + math.ceil(v.x) + math.trunc(-1.5) + math.abs(-v.x);
        s += math.sqrt(-1.0 * i) + math.sqrt(i);
    }
    int[] pick = grid[0];
    V w = vs[0];
    if k > 1 { pick = grid[1]; w = vs[1]; }
    pick[0] += 3;
    w.x *= 2.0;
    for i in 0..k { s += vs[i].x + vs[i].n + grid[i][0]; }
    return s;
}
void main() {
    println(\"{}\", walk(2));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    assert!(jit.compiles(m.index["walk"]));
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    assert!(total > 300, "{total}");
    for max in 0..=total + 1 {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    let fail = |body: &str| {
        let src = format!(
            "struct Q {{ int n; }}\nint f(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", f(1)); }}"
        );
        let out = same(&src, Limits::CLI);
        assert!(out.starts_with("error"), "{out}");
    };
    fail("int[] a = new int[2]; int s = 0; for i in 0..3 { s += a[i]; } return s;");
    fail("int[] a = new int[2]; for i in 0..3 { a[i] = i; } return 0;");
    fail("Q[] qs = new Q[2]; qs[0] = new Q(1); Q q = qs[0]; q.n = 4611686018427387904; q.n += q.n; return 0;");
    fail("int[][] g = new int[2][2]; int[] r = g[n + 1]; return r[0];");
}

// `std.math.wrapping*` are single native instructions: the interpreters' results at the edges of
// `int`, and a hash loop that wraps on every step.
#[test]
fn wrapping_arithmetic_matches_the_interpreter() {
    let src = "import std.math;
int edges(int a, int b) {
    int s = math.wrappingAdd(a, b);
    s = s ^ math.wrappingSub(a, b);
    return s ^ math.wrappingMul(a, b);
}
int hash(int n) {
    int h = -3750763034362895579;
    for i in 0..n {
        h = math.wrappingMul(h ^ i, 1099511628211);
        h = math.wrappingSub(math.wrappingAdd(h, h), i);
    }
    return h;
}
void main() {
    int max = 9223372036854775807;
    int min = -max - 1;
    int[] xs = {min, min + 1, -1, 0, 1, 2, max - 1, max};
    for a in xs {
        for b in xs {
            println(\"{}\", edges(a, b));
        }
    }
    println(\"{}\", hash(1000));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    assert!(jit.compiles(m.index["edges"]) && jit.compiles(m.index["hash"]));
    assert!(same(src, Limits::CLI).starts_with("ok"));
}

// The `Rc` layout check passes here, so the count tests below run the inline counting.
#[test]
fn reference_counts_are_updated_inline() {
    assert!(rc_counts_inline());
}

// `--no-budget` (`Limits::without_budget`): every engine prints what it prints with the budget,
// the same runtime errors, and a loop past the CLI step limit runs to the end.
#[test]
fn programs_run_the_same_without_the_step_budget() {
    let tests = super::super::tests::ARRAYS;
    for src in [
        tests,
        super::super::tests::STRUCTS,
        super::super::tests::ENUMS,
    ] {
        let want = outputs(Engine::Ast, src, Limits::CLI);
        for e in [Engine::Ast, Engine::Ir, Engine::Jit] {
            assert_eq!(
                outputs(e, src, Limits::CLI.without_budget()),
                want,
                "{e:?}\n{src}"
            );
        }
    }
    let fail = "int f(int[] a) { return a[3]; }\nvoid main() { println(\"{}\", f(new int[2])); }";
    let want = outputs(Engine::Ast, fail, Limits::CLI);
    assert!(want.0.starts_with("error"));
    for e in [Engine::Ast, Engine::Ir, Engine::Jit] {
        assert_eq!(
            outputs(e, fail, Limits::CLI.without_budget()),
            want,
            "{e:?}"
        );
    }
    let long = "int spin(int n) { int s = 0; for i in 0..n { s = (s + i) % 7; } return s; }\nvoid main() { println(\"{}\", spin(40000)); }";
    let small = Limits {
        max_steps: 10_000,
        ..Limits::CLI
    };
    assert!(outputs(Engine::Jit, long, small).0.starts_with("error"));
    let want = outputs(Engine::Ast, long, Limits::CLI).0;
    assert!(want.starts_with("ok"), "{want}");
    for e in [Engine::Ast, Engine::Ir, Engine::Jit] {
        assert_eq!(outputs(e, long, small.without_budget()).0, want, "{e:?}");
    }
    // One huge allocation is still `Q0413` (`NO_BUDGET_WORK`), not an aborted process.
    let huge = "int[] make(int n) { return new int[n]; }\nvoid main() { println(\"{}\", len(make(4000000000000))); }";
    for e in [Engine::Ast, Engine::Ir, Engine::Jit] {
        let out = outputs(e, huge, Limits::CLI.without_budget()).0;
        assert!(
            out.starts_with("error") && out.contains("Q0413"),
            "{e:?} {out}"
        );
    }
}

// `a[i].f` read and written in place (`qx_elem_field`, `element_sets`): the interpreters'
// results, errors and step positions, also when a step limit falls between the `Index` and the
// `SetField` or an `int` field overflows there.
#[test]
fn element_fields_are_read_and_written_in_place() {
    let src = "import std.math;
struct B { double x; double v; int n; boolean on; }
double run(int k) {
    B[] bs = new B[k];
    for i in 0..k { bs[i] = new B(i * 1.0, 0.5, i, false); }
    for t in 0..2 {
        for i in 0..k {
            bs[i].x += 0.25 * bs[i].v + math.sqrt(bs[i].x);
            bs[i].v *= 1.5;
            bs[i].n += i * 3;
            bs[i].n -= 1;
            bs[i].on = bs[i].n > 2;
            bs[i].x = bs[i].x / 2.0;
        }
    }
    double s = 0.0;
    for i in 0..k { s += bs[i].x + bs[i].v + bs[i].n; if bs[i].on { s += 1.0; } }
    return s;
}
void main() {
    println(\"{}\", run(1));
}
";
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    assert!(total > 300, "{total}");
    for max in 0..=total + 1 {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    let fail = |body: &str| {
        let src = format!(
            "struct Q {{ int n; double x; }}\nint f(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", f(1)); }}"
        );
        let out = same(&src, Limits::CLI);
        assert!(out.starts_with("error"), "{out}");
    };
    fail("Q[] qs = new Q[2]; qs[1].n = 4611686018427387904; qs[1].n += qs[1].n; return 0;");
    fail("Q[] qs = new Q[2]; qs[n + 1].x += 1.0; return 0;");
    fail("Q[] qs = new Q[2]; double y = qs[n + 1].x; return 0;");
}

// Elements that are references and struct fields read at addresses native code computes
// (`layout::Layout`): every kind of element, fields of every width, an `int` stored into a `double`
// field and element, values replaced behind a cached slot, and the errors. The same program also runs with
// the layout and inline counts turned off, as on a toolchain where the probes fail.
const IN_PLACE: &str = "struct P { double x; boolean on; int n; String s; int[] xs; boolean off; }
enum E { A, B(int k), C(P p, double d) }
double all(int k) {
    P[] ps = new P[k];
    E[] es = new E[k];
    int[][] grid = new int[k][2];
    List<int>[] ls = new List<int>[k];
    for i in 0..k {
        ps[i] = new P(i, i % 2 == 0, i, \"s\" + i, grid[i], false);
        if i > 0 { es[i] = E.C(ps[i], 0.5); } else { es[i] = E.B(7); }
        List<int> l = ls[i];
        l.add(i);
    }
    double s = 0.0;
    double[] ds = new double[k];
    for i in 0..k {
        P p = ps[i];
        p.x = 3;
        p.x += 1;
        p.x -= p.n;
        ds[i] = 2;
        ds[i] += 1;
        p.off = !p.on;
        p.n += 5;
        p.xs[1] = p.n;
        ps[i] = new P(1.0, p.off, p.n, p.s, p.xs, p.on);
        P q = ps[i];
        q.x += p.x;
        int[] row = grid[i];
        if q.on && !q.off { s += 100.0; }
        s += q.x + p.x + row[1] + len(q.s) + ds[i] + ls[i].size();
        E e = es[i];
        match e {
            A => { s += 1.0; }
            B(n) => { s += n; }
            C(r, d) => { r.x *= 2.0; s += r.x + d; }
        }
    }
    return s;
}
void main() {
    println(\"{}\", all(2));
}
";

#[test]
fn values_are_read_in_place_with_the_interpreters_results() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    assert!(layout::Layout::probe().is_some());
    let m = module(IN_PLACE);
    let id = m.index["all"];
    let want = same(IN_PLACE, Limits::CLI);
    for with_layout in [true, false] {
        for budget in [true, false] {
            let mut jit = Jit::with_budget(&m, budget).expect("Cranelift supports this machine");
            if !with_layout {
                jit.layout = None;
                jit.inline_rc = false;
            }
            assert!(jit.has(id));
            let limits = if budget {
                Limits::CLI
            } else {
                Limits::CLI.without_budget()
            };
            let mut host = super::super::stdlib::LogOnly::default();
            let mut machine = Machine::new(&mut host, &limits, m.layouts.clone());
            let got = jit
                .call(id, vec![Value::Int(2)], &mut machine, None)
                .unwrap();
            let Value::Double(x) = got else {
                panic!("{got:?}");
            };
            assert_eq!(want, format!("ok\n{x:?}\n"), "{with_layout} {budget}");
        }
    }
    for max in (0..1200).step_by(7) {
        same(
            IN_PLACE,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    for body in [
        "Q[] qs = new Q[2]; Q q = qs[n + 1]; return q.n;",
        "Q[] qs = new Q[2]; Q q = qs[-n]; return q.n;",
        "Q[] qs = new Q[0]; for i in 0..n { Q q = qs[i]; q.n = 1; } return 0;",
        "int[][] g = new int[2][2]; int s = 0; for i in 0..3 { int[] r = g[i]; s += r[0]; } return s;",
    ] {
        let src = format!(
            "struct Q {{ int n; }}\nint f(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", f(1)); }}"
        );
        assert!(same(&src, Limits::CLI).contains("Q0403"), "{body}");
    }
    // Stores with an operation: the result or the error, whatever step runs out first.
    for (body, want) in [
        ("int[] a = {9, 4}; a[n] /= 3; a[0] %= 5; return a[0] * 10 + a[1];", "ok\n41\n"),
        ("int[] a = {9, 4}; a[n] /= n - 1; return a[1];", "Q0402"),
        ("int[] a = {9, 4}; a[n] %= n - 1; return a[1];", "Q0402"),
        ("int[] a = {1, 4611686018427387904}; a[n] *= 2; return a[1];", "Q0401"),
        ("int[] a = {1, 4611686018427387904}; a[n + 1] *= 2; return a[1];", "Q0403"),
        ("Q q = new Q(4611686018427387904, 1.0); q.n += q.n; return q.n;", "Q0401"),
        ("Q q = new Q(7, 1.0); q.n /= n - 1; return q.n;", "Q0402"),
        ("Q q = new Q(7, 1.5); q.d *= 2; q.d /= n + 1; q.n -= 9; return q.n + (int) (q.d * 2.0);", "ok\n1\n"),
        ("Q[] qs = new Q[2]; qs[n].d += 2.5; qs[n].n -= 3; return qs[n].n + (int) (qs[n].d * 2.0);", "ok\n2\n"),
        ("Q[] qs = new Q[2]; qs[n].n = 4611686018427387904; qs[n].n *= 2; return 0;", "Q0401"),
        ("Q[] qs = new Q[2]; qs[n + 1].d = 1.0; return 0;", "Q0403"),
    ] {
        let src = format!(
            "struct Q {{ int n; double d; }}\nint f(int n) {{ {body} }}\nvoid main() {{ println(\"{{}}\", f(1)); }}"
        );
        let out = same(&src, Limits::CLI);
        assert!(out.contains(want), "{body}\n{out}");
        let free = Limits::CLI.without_budget();
        assert_eq!(outputs(Engine::Jit, &src, free).0, out, "{body}");
        // An array of two structs alone charges about 800 steps.
        for max in (0..900).step_by(13) {
            same(
                &src,
                Limits {
                    max_steps: max,
                    ..Limits::CLI
                },
            );
        }
    }
}

#[test]
fn reference_counts_balance_in_native_code() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    use super::super::array::ArrayData;
    use std::cell::RefCell;
    let src = "struct Box2 { int[] xs; String s; }
int[] keep(int[] a, String t, int n) {
    int[] b = a;
    Box2 box = new Box2(b, t + n);
    int[] c = box.xs;
    if n > 0 {
        c[0] = n;
        return keep(c, box.s, n - 1);
    }
    return c;
}
int fails(int[] a, String t) {
    Box2 box = new Box2(a, t);
    int[] b = box.xs;
    return b[5] + len(t);
}
int[] fresh(int n) {
    int[] a = new int[n];
    int[] b = a;
    return b;
}
String echo(String s) {
    return s;
}
int[] churn(int[] a, String t, int n) {
    int[] cur = a;
    String s = t;
    for i in 0..n {
        cur = fresh(1);
        cur = a;
        s = s + \"x\";
        fresh(2);
        echo(s);
        if i == 3 {
            break;
        }
    }
    for i in 0..n {
        Box2 b = new Box2(cur, s);
        if i == 2 {
            return b.xs;
        }
    }
    return a;
}
void main() {
    int[] a = new int[2];
    println(\"{} {}\", keep(a, \"t\", 3)[0], fresh(2)[0] + fails(a, \"t\") + len(churn(a, \"t\", 9)));
}
";
    let m = module(src);
    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    for f in ["keep", "fails", "fresh", "churn"] {
        assert!(jit.has(id(f)), "{f}");
    }
    let arr = Rc::new(RefCell::new(ArrayData::Int(vec![0, 0])));
    let text: Rc<str> = Rc::from("t");
    let mut host = super::super::stdlib::LogOnly::default();
    let mut machine = Machine::new(&mut host, &Limits::CLI, m.layouts.clone());
    let args = || {
        vec![
            Value::Array(arr.clone()),
            Value::Str(text.clone()),
            Value::Int(3),
        ]
    };
    let back = jit.call(id("keep"), args(), &mut machine, None).unwrap();
    let Value::Array(same_arr) = back else {
        panic!("{back:?}");
    };
    assert!(Rc::ptr_eq(&same_arr, &arr));
    drop(same_arr);
    assert_eq!(Rc::strong_count(&arr), 1);
    assert_eq!(Rc::strong_count(&text), 1);
    let err = jit
        .call(id("fails"), args()[..2].to_vec(), &mut machine, None)
        .unwrap_err();
    assert_eq!(err.code, Code::IndexOutOfBounds);
    assert_eq!(Rc::strong_count(&arr), 1);
    assert_eq!(Rc::strong_count(&text), 1);
    let Value::Array(made) = jit
        .call(id("fresh"), vec![Value::Int(4)], &mut machine, None)
        .unwrap()
    else {
        panic!("not an array");
    };
    assert_eq!(Rc::strong_count(&made), 1);
    assert_eq!(made.borrow().len(), 4);
    // Reassigned in a loop, left by `break` and by `return` inside a loop, results discarded.
    let back = jit.call(id("churn"), args(), &mut machine, None).unwrap();
    assert!(matches!(&back, Value::Array(r) if Rc::ptr_eq(r, &arr)));
    drop(back);
    assert_eq!(Rc::strong_count(&arr), 1);
    assert_eq!(Rc::strong_count(&text), 1);
    assert!(same(src, Limits::CLI).contains("Q0403"));
}

// References that change hands at their last use (`moved_regs`) and enums built and read in place:
// stores, arguments, results and payloads, values defined before a loop and used inside it, a value used
// twice, and errors raised while a moved value is on its way. Every count comes back to one.
#[test]
fn moved_references_balance_in_native_code() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    use super::super::array::ArrayData;
    use std::cell::RefCell;
    let src = "enum T { Leaf, Node(T l, T r), Val(int[] xs, String s, int n, double d, boolean b) }
struct S { T t; int[] xs; }
T make(int[] a, String s, int n) {
    if n == 0 { return T.Val(a, s, 3, 4, true); }
    if n == 1 { return T.Leaf; }
    return T.Node(make(a, s, n - 1), make(a, s, n - 2));
}
double sum(T t, int at) {
    match t {
        Leaf => { return 1.0; }
        Node(l, r) => { return sum(l, at) + sum(r, at) + sum(l, at); }
        Val(xs, s, n, d, b) => {
            if b { return xs[at] + len(s) + n + d; }
            return 0.0;
        }
    }
}
int[] pick(int[] a, int[] b) { return b; }
double work(int[] a, String s, int at) {
    double out = 0.0;
    T kept = make(a, s, 4);
    int[] same = pick(a, a);
    for i in 0..3 {
        S v = new S(kept, same);
        v.t = make(v.xs, s + i, i);
        T twice = T.Node(v.t, v.t);
        out += sum(twice, at) + sum(kept, at);
        same = pick(new int[1], v.xs);
    }
    return out;
}
void main() {
    int[] a = {5, 6};
    println(\"{}\", work(a, \"t\", 1));
    println(\"{}\", work(a, \"t\", 2));
}
";
    let m = module(src);
    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    for f in ["make", "sum", "pick", "work"] {
        assert!(jit.has(id(f)), "{f}");
    }
    let moved = |n: &str| {
        let f = &m.funcs[id(n) as usize];
        let r = moved_regs(&m, f, &borrowed_loads(f));
        r.iter().filter(|x| **x).count()
    };
    assert!(moved("make") > 0 && moved("work") > 0);
    let arr = Rc::new(RefCell::new(ArrayData::Int(vec![5, 6])));
    let text: Rc<str> = Rc::from("t");
    let mut host = super::super::stdlib::LogOnly::default();
    let mut machine = Machine::new(&mut host, &Limits::CLI, m.layouts.clone());
    let args = |last| {
        vec![
            Value::Array(arr.clone()),
            Value::Str(text.clone()),
            Value::Int(last),
        ]
    };
    jit.call(id("work"), args(1), &mut machine, None).unwrap();
    assert_eq!((Rc::strong_count(&arr), Rc::strong_count(&text)), (1, 1));
    let err = jit
        .call(id("work"), args(2), &mut machine, None)
        .unwrap_err();
    assert_eq!(err.code, Code::IndexOutOfBounds);
    assert_eq!((Rc::strong_count(&arr), Rc::strong_count(&text)), (1, 1));
    let tree = jit.call(id("make"), args(3), &mut machine, None).unwrap();
    let Value::Enum(root) = &tree else {
        panic!("{tree:?}");
    };
    assert_eq!(Rc::strong_count(root), 1);
    assert!(Rc::strong_count(&arr) > 1);
    drop(tree);
    assert_eq!((Rc::strong_count(&arr), Rc::strong_count(&text)), (1, 1));
    // The depth limit, the step limits and every engine's result.
    let err = jit
        .call(id("make"), args(250), &mut machine, None)
        .unwrap_err();
    assert_eq!(err.code, Code::RecursionLimit);
    assert_eq!((Rc::strong_count(&arr), Rc::strong_count(&text)), (1, 1));
    assert!(same(src, Limits::CLI).contains("Q0403"));
    for max in (0..12_000).step_by(97) {
        let small = Limits {
            max_steps: max,
            ..Limits::CLI
        };
        same(src, small);
        let mut host = super::super::stdlib::LogOnly::default();
        let mut machine = Machine::new(&mut host, &small, m.layouts.clone());
        let _ = jit.call(id("work"), args(1), &mut machine, None);
        drop(machine);
        assert_eq!((Rc::strong_count(&arr), Rc::strong_count(&text)), (1, 1));
    }
}

// Interface values in native code (roadmap 3c): upcasts, calls through an interface on structs and
// enums, interface-typed arrays, fields and `List` elements, run-time errors inside a dynamically
// called method, every step-limit position, and balanced reference counts.
#[test]
fn interface_values_compile() {
    let src = "interface Shape {
    int area();
    Shape grown(int k);
}
struct Sq implements Shape {
    int side;
    int area() {
        return this.side * this.side;
    }
    Shape grown(int k) {
        return new Sq(this.side * k);
    }
}
enum Tile implements Shape {
    Empty,
    Bar(int len);
    int area() {
        match this {
            Empty => {
                return 0;
            }
            Bar(len) => {
                return len;
            }
        }
    }
    Shape grown(int k) {
        match this {
            Empty => {
                return Tile.Bar(k);
            }
            Bar(len) => {
                return Tile.Bar(len * k);
            }
        }
    }
}
struct Holder {
    Shape s;
    int n;
}
int total(Shape[] xs) {
    int t = 0;
    for x in xs {
        t += x.area();
    }
    return t;
}
Shape pick(int i) {
    if i % 3 == 0 {
        return new Sq(i);
    }
    if i % 3 == 1 {
        return Tile.Bar(i);
    }
    return Tile.Empty;
}
int grow(int n, int k) {
    List<Shape> xs = new List<Shape>();
    Holder h = new Holder(pick(n), n);
    for i in 0..n {
        Shape s = pick(i).grown(k);
        xs.add(s);
        h.s = s;
    }
    int t = h.s.area();
    for x in xs {
        t += x.area();
    }
    return t;
}
int big(int k) {
    Shape s = new Sq(k);
    return s.area();
}
void main() {
    Shape[] xs = {pick(2), pick(3), pick(4), pick(0)};
    xs[3] = pick(5);
    println(\"{} {} {}\", total(xs), grow(7, 3), big(5));
}
";
    let m = module(src);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in [
        "Sq.area",
        "Tile.area",
        "Sq.grown",
        "Tile.grown",
        "total",
        "pick",
        "grow",
        "big",
    ] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    let out = same(src, Limits::CLI);
    assert_eq!(out, "ok\n13 750 25\n");
    let total = engine::with(Engine::Ast, || {
        let p = front(src).unwrap();
        let mut host = super::super::stdlib::LogOnly::default();
        super::super::interp::elaborate(&p, &mut host, &Limits::CLI)
            .unwrap()
            .usage
            .steps
    });
    for max in (0..=total + 1).step_by(7).chain([total - 1, total]) {
        same(
            src,
            Limits {
                max_steps: max,
                ..Limits::CLI
            },
        );
    }
    // Overflow inside a method reached through an interface value.
    let bad = src.replace("big(5)", "big(4000000000)");
    let out = same(&bad, Limits::CLI);
    assert!(out.starts_with("error\n") && out.contains("Q0401"), "{out}");
}

// A struct passed in as an interface value, boxed, unboxed for each call and handed back: every
// count is returned, also on a run-time error.
#[test]
fn interface_reference_counts_balance() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    let src = "interface Named {
    int id();
}
struct P implements Named {
    int n;
    int id() {
        return this.n;
    }
}
P make(int n) {
    return new P(n);
}
Named twice(Named a, int k) {
    Named b = a;
    int s = 0;
    for i in 0..k {
        s += b.id();
        b = a;
    }
    if k > 2 {
        return twice(b, k - 1);
    }
    return b;
}
int fails(Named a) {
    return a.id() / 0;
}
void main() {
    println(\"{}\", twice(make(3), 4).id() + fails(make(1)));
}
";
    let m = module(src);
    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    for f in ["make", "twice", "fails", "P.id"] {
        assert!(jit.has(id(f)), "{f}");
    }
    let mut host = super::super::stdlib::LogOnly::default();
    let mut machine = Machine::new(&mut host, &Limits::CLI, m.layouts.clone());
    let Value::Struct(p) = jit
        .call(id("make"), vec![Value::Int(3)], &mut machine, None)
        .unwrap()
    else {
        panic!("not a struct");
    };
    assert_eq!(Rc::strong_count(&p), 1);
    let back = jit
        .call(
            id("twice"),
            vec![Value::Struct(p.clone()), Value::Int(4)],
            &mut machine,
            None,
        )
        .unwrap();
    assert!(
        matches!(&back, Value::Struct(r) if Rc::ptr_eq(r, &p)),
        "{back:?}"
    );
    drop(back);
    assert_eq!(Rc::strong_count(&p), 1);
    let err = jit
        .call(
            id("fails"),
            vec![Value::Struct(p.clone())],
            &mut machine,
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::DivByZero);
    assert_eq!(Rc::strong_count(&p), 1);
    assert!(same(src, Limits::CLI).contains("Q0402"));
}

// Narrow elements and fields of the 2026 edition in native code: loads extend, stores cut off,
// and a failing access or `checked` store reports what the interpreters report.
#[test]
fn narrow_numbers_compile_and_match_the_interpreters() {
    let src = "struct P { byte b; short s; int i; float f; long l; }
int hash(byte[] d, int n) { int h = 0; for i in 0..n { h = 31 * h + d[i]; d[i] += 77; d[i] ^= 9; } return h; }
int shorts(short[] d, int n) { int h = 7; for i in 0..n { d[i] = (short) (h * i); d[i] *= 3; h ^= d[i] << 3; } return h >>> 1; }
int ints(int[] d, int n) { int h = 1; for i in 1..n { d[i] = d[i - 1] * 1664525 + 1013904223; d[i] <<= 1; h += d[i] % 1000; } return h; }
float floats(float[] d, int n) { float h = 0; for i in 0..n { d[i] = i / 3f; d[i] += 0.1; d[i] *= 1.5f; h += d[i] * d[i] - (float) i; } return h; }
long longs(long[] d, int n) { long h = 1; for i in 0..n { d[i] = h; d[i] *= 6364136223846793005L; h += d[i] ^ (d[i] >>> 7); } return h; }
int fields(P p, int n) { for i in 0..n { p.b += 13; p.s *= 7; p.i -= 1000000007; p.f += 0.1; p.f *= 1.01f; p.l = p.l * 31 + p.b; } return p.b + p.s + p.i; }
int elems(P[] a, int n) { for i in 0..n { int k = i % len(a); a[k].b += 13; a[k].s *= 7; a[k].i -= 1000000007; a[k].f += 0.1; a[k].f *= 1.01f; a[k].l += a[k].b; a[k].b -= 1; } return a[0].b + a[1].s + a[0].i; }
int nested(int[][] g, int n) { int t = 0; for y in 0..n { for x in 0..n { g[y][x] = y * 65537 + x; g[y][x] *= g[x][y] + 3; t += g[y][x]; } } return t; }
int out(byte[] d, int k) { d[k] = 5; return d[k]; }
int tight(byte[] d, int k) { checked { d[0] = 100; d[0] += k; } return d[0]; }
int tightField(P p, int k) { checked { p.s = 32000; p.s += k; } return p.s; }
void main() {
    byte[] b = {1, -2, 127, -128};
    P p = new P(1, 2, 3, 4, 5); P[] ps = {new P(1, 1, 1, 1, 1), new P(2, 2, 2, 2, 2)};
    println(\"{} {} {}\", hash(b, 4), hash(b, 4), b[3]);
    println(\"{} {}\", shorts(new short[50], 50), ints(new int[50], 50));
    println(\"{} {}\", floats(new float[50], 50), longs(new long[50], 50));
    println(\"{} {} {}\", fields(p, 40), p.f, p.l);
    println(\"{} {} {}\", elems(ps, 41), ps[0].f, ps[1].l);
    println(\"{}\", nested(new int[9][9], 9));
    println(\"{} {}\", tight(b, 27), tightField(p, 767));
    println(\"{}\", CALL);
}";
    crate::lang::features::with_edition(true, || {
        for (call, end) in [
            ("out(b, 3)", "\n5\n"),
            ("out(b, 4)", "Q0403"),
            ("out(b, -1)", "Q0403"),
            ("tight(b, 28)", "Q0401"),
            ("tightField(p, 768)", "Q0401"),
        ] {
            let src = src.replace("CALL", call);
            let m = module(&src);
            let jit = Jit::new(&m).unwrap();
            for f in [
                "hash",
                "shorts",
                "ints",
                "floats",
                "longs",
                "fields",
                "elems",
                "nested",
                "out",
                "tight",
                "tightField",
            ] {
                assert!(jit.compiles(m.index[f]), "{f}");
            }
            for budget in [Limits::CLI, Limits::CLI.without_budget()] {
                let got = same(&src, budget);
                assert!(got.contains(end), "{call}: {got}");
            }
        }
    });
}

// `h.data[i]`: the array is read from the struct that holds it without a count of its own, also
// through more structs and arrays, and never when the index can replace it.
#[test]
fn arrays_in_fields_are_read_in_place() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    use super::super::array::ArrayData;
    use std::cell::RefCell;
    let src = "struct H { int[] data; double[][] rows; boolean[] on; String[] names; int n; void h2(int k) { this.n += k; } }
struct W { H h; H[] all; }
int swap(H h, int k) { h.data = new int[4]; h.data[1] = 50; return k; }
int sum(W w, int n) {
    int s = 0;
    for i in 0..n {
        s += w.h.data[i % len(w.h.data)] + w.all[i % 2].data[1] + w.all[1].n;
        w.h.data[i % 2] += i;
        w.all[0].rows[1][i % 2] += 0.5;
        w.h.on[0] = !w.h.on[0];
        if w.h.on[0] { s += len(w.h.names[1]) + len(w.h.rows[1]); }
        w.all[1].h2(i);
    }
    return s;
}
int late(H h, int k) { h.data[1] = 7; int a = h.data[swap(h, k)]; return a * 100 + h.data[1]; }
int store(H h, int k) { h.data[k] = swap(h, k); return h.data[k]; }
int get(H h, int k) { return h.data[k]; }
void main() {
    H h = new H(new int[]{1, 2, 3}, new double[2][2], new boolean[1], new String[]{\"a\", \"bcd\"}, 4);
    H g = new H(new int[]{5, 6}, new double[2][2], new boolean[1], new String[]{\"x\", \"y\"}, 9);
    W w = new W(h, new H[]{h, g});
    println(\"{} {} {} {}\", sum(w, 9), h.data[0], h.rows[1][0], g.n);
    println(\"{} {} {}\", late(h, 1), store(h, 2), get(h, 3));
    println(\"{}\", get(h, 4));
}
";
    let out = same(src, Limits::CLI);
    assert!(
        out.contains("Q0402") || out.contains("out of bounds"),
        "{out}"
    );
    let whole = src.replace("println(\"{}\", get(h, 4));", "");
    let out = same(&whole, Limits::CLI);
    assert!(out.starts_with("ok\n"), "{out}");
    // `late`: the array is taken before the index is computed, as in Java.
    assert!(out.contains("\n750 0 0\n"), "{out}");
    for max in (0..2600).step_by(7) {
        let limits = Limits {
            max_steps: max,
            ..Limits::CLI
        };
        same(&whole, limits);
    }
    let m = module(&whole);
    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    let id = |n: &str| m.index[n];
    let parts = |n: &str| {
        let f = &m.funcs[id(n) as usize];
        let found = borrowed_parts(f, &mut borrowed_loads(f));
        found.iter().filter(|x| **x).count()
    };
    assert!(parts("sum") >= 10, "{}", parts("sum"));
    assert_eq!((parts("get"), parts("store")), (1, 1));
    assert!(jit.has(id("get")));
    let arr = Rc::new(RefCell::new(ArrayData::Int(vec![5, 6])));
    let empty = || Value::Array(Rc::new(RefCell::new(ArrayData::Other(Vec::new()))));
    let on = Value::Array(Rc::new(RefCell::new(ArrayData::Bool(Vec::new()))));
    let fields = vec![
        Value::Array(arr.clone()),
        empty(),
        on,
        empty(),
        Value::Int(0),
    ];
    let IrTy::Struct(ty) = m.funcs[id("get") as usize].slots[0].ty else {
        panic!("struct parameter");
    };
    let h = super::super::record::new_value(ty, fields);
    let mut host = super::super::stdlib::LogOnly::default();
    let mut machine = Machine::new(&mut host, &Limits::CLI, m.layouts.clone());
    let mut get = |k| {
        jit.call(
            id("get"),
            vec![h.clone(), Value::Int(k)],
            &mut machine,
            None,
        )
    };
    assert!(matches!(get(1), Ok(Value::Int(6))));
    assert_eq!(get(2).unwrap_err().code, Code::IndexOutOfBounds);
    assert_eq!(get(-1).unwrap_err().code, Code::IndexOutOfBounds);
    assert_eq!(Rc::strong_count(&arr), 2);
}

// The same for the narrow arrays and fields of the 2026 edition.
#[test]
fn narrow_arrays_in_fields_are_read_in_place() {
    let out = super::super::edition_tests::run(
        "struct P { short s; float f; } class H { byte[] b; short[] s; int[] i; float[] f; long[] l; P p; }
int go(H h, int n) { int t = 0; for k in 0..n { h.b[k % 3] += 100; h.s[1] += 30000; h.i[0] += 2000000000; h.f[1] += 0.1f; h.l[0] += 5000000000L; h.p.s += 20000; h.p.f += 0.1f; t += h.b[k % 3] + h.s[1] + h.i[0] + len(h.b) + h.p.s; } return t; }
void main() { H h = new H(new byte[3], new short[2], new int[1], new float[2], new long[1], new P(1, 0.5f)); int t = go(h, 5);
 println(\"{} {} {} {} {} {} {}\", h.b[0], h.s[1], h.i[0], h.f[1], h.l[0], h.p.s, h.p.f == 0.5f + 0.1f + 0.1f + 0.1f + 0.1f + 0.1f); }",
    );
    // -56 = 200 - 256, 18928 = 150000 - 2 * 65536, 1410065408 = 10^10 mod 2^32,
    // -31071 = 100001 - 2 * 65536.
    assert!(
        out.contains("-56 18928 1410065408 0.5 25000000000 -31071 true"),
        "{out}"
    );
}

// `println` and `std` calls run the interpreter's code, and the function around them is native.
#[test]
fn functions_that_print_or_call_std_compile() {
    let src = "import std.log;
import std.json;
import std.math;
struct P { int n; }
int leaf(int x) { if x < 0 { println(\"bad {}\", x); } return (x * 3 + 1) % 1000; }
int hot(int n, boolean show) {
    int s = 0;
    for i in 0..n { s = leaf(s + i); if show && i % 4 == 0 { println(\"{{{}}} {} {} {}\", s, 0.5 * i, \"t\" + i, s > 3); } }
    log.info(\"sum \" + s);
    return s;
}
String text(P p) { Json j = json.ofInt(p.n); p.n += 1; return json.stringify(j) + math.floor(2.5); }
void main() {
    P p = new P(4);
    for k in 0..2 { println(\"{} {}\", hot(9, k == 1), text(p)); }
    println(\"{}\", leaf(-5));
    println(\"{}\", 1 / (p.n - 6));
}
";
    let whole = src.replace("println(\"{}\", 1 / (p.n - 6));", "");
    let out = same(src, Limits::CLI);
    assert!(out.starts_with("error"), "{out}");
    let out = same(&whole, Limits::CLI);
    assert!(out.starts_with("ok\n") && out.contains("bad -5\n"), "{out}");
    let m = module(&whole);
    let jit = Jit::new(&m).expect("Cranelift supports this machine");
    for f in ["leaf", "hot", "text", "main"] {
        assert!(jit.compiles(m.index[f]), "{f}");
    }
    for max in (0..3000).step_by(11) {
        let limits = Limits {
            max_steps: max,
            ..Limits::CLI
        };
        same(&whole, limits);
    }
}

// Small functions are copied into their callers (`inline`): results, diagnostics, every step-limit
// position, the call-depth limit inside a copy, and reference counts stay those of real calls.
#[test]
fn small_calls_are_copied_into_their_callers() {
    // Counts of the values of the reference counted heap.
    let _heap = features::hold_heap(HeapMode::Off);
    use super::super::array::ArrayData;
    use std::cell::RefCell;
    let src = "struct V { double x; double y; int[] tag; }
double sq(double x) { return x * x; }
double norm(V v) { return sq(v.x) + sq(v.y); }
V add(V a, V b) { return new V(a.x + b.x, a.y + b.y, a.tag); }
V half(V a) { a = add(a, a); a.x = a.x / 4.0; return a; }
int grade(int n) { if n < 3 { return 0; } if n % 2 == 0 { return n / 2; } int[] t = {n, n + 1}; return t[1]; }
int at(int[] a, int i) { return a[grade(i) % 3 + i / 50]; }
int[] pick(int[] a, int[] b, boolean first) { if first { return a; } return b; }
void bump(int[] a, int i) { if i > 5 { return; } a[i % 2] += i; }
boolean even(int n) { if n == 0 { return true; } return odd(n - 1); }
boolean odd(int n) { if n == 0 { return false; } return even(n - 1); }
int three(int n) { return n + 1; }
int two(int n) { return three(n) + 1; }
int one(int n) { return two(n) + 1; }
int down(int n) { if n == 0 { return one(0); } return down(n - 1); }
double work(int[] a, int n, int bad) {
    V v = new V(1.0, 2.0, a);
    double s = 0.0;
    for i in 0..n {
        V w = half(add(v, v));
        s += norm(w) + at(pick(a, w.tag, i % 2 == 0), i + bad) - sq(sq(0.5 * i));
        bump(v.tag, i);
        v = add(half(v), half(v));
    }
    return s;
}
void main() {
    int[] a = {5, 6, 7};
    println(\"{} {} {}\", work(a, 7, 0), a[0], a[1]);
    println(\"{} {} {}\", down(DEPTH), even(9), odd(9));
    println(\"{}\", work(a, 3, 150));
}
";
    let at = |n: i32| src.replace("DEPTH", &n.to_string());
    let whole = at(20).replace("    println(\"{}\", work(a, 3, 150));\n", "");
    let out = same(&whole, Limits::CLI);
    assert!(out.starts_with("ok\n"), "{out}");
    assert!(same(&at(20), Limits::CLI).contains("Q0403"));
    // The limit falls on `down`, `one`, `two`, `three` or nowhere.
    let ends: Vec<bool> = (190..203)
        .map(|n| same(&at(n), Limits::CLI).contains("Q0405"))
        .collect();
    assert!(!ends[0] && ends[12], "{ends:?}");

    let m = module(&whole);
    let id = |n: &str| m.index[n];
    let calls = |f: &Func| {
        let all = f.blocks.iter().flat_map(|b| &b.insts);
        all.filter(|i| matches!(i, Inst::Call { .. })).count()
    };
    for f in ["norm", "half", "at", "one"] {
        let copied = inline::expand(&m, id(f), true).expect("small calls");
        assert_eq!(calls(&copied), 0, "{f}: {:?}", copied.blocks);
    }
    // Copying stops before the references of `work` no longer fit in registers.
    let copied = inline::expand(&m, id("work"), true).expect("small calls");
    assert!(calls(&copied) < 4, "{:?}", copied.blocks);
    assert!(owned_refs(&copied, &borrowed_loads(&copied)) <= MAX_SSA_REFS);
    // A recursive call stays a call, and so does one back into a function being copied.
    assert_eq!(
        calls(&inline::expand(&m, id("down"), true).expect("`one`")),
        1
    );
    assert_eq!(
        calls(&inline::expand(&m, id("even"), true).expect("`odd`")),
        1
    );
    assert!(inline::expand(&m, id("three"), true).is_none());

    let mut jit = Jit::new(&m).expect("Cranelift supports this machine");
    assert!(jit.has(id("work")));
    assert!(jit.entries[id("sq") as usize].is_none());
    let arr = Rc::new(RefCell::new(ArrayData::Int(vec![5, 6, 7])));
    let args = |bad| vec![Value::Array(arr.clone()), Value::Int(4), Value::Int(bad)];
    let steps = |n| Limits {
        max_steps: n,
        ..Limits::CLI
    };
    let short = whole.replace("a, 7, 0", "a, 3, 0");
    let total = engine::with(Engine::Ast, || {
        let mut host = super::super::stdlib::LogOnly::default();
        let p = front(&short).unwrap();
        let done = super::super::interp::elaborate(&p, &mut host, &Limits::CLI);
        done.unwrap().usage.steps
    });
    let out = same(&short, steps(total));
    assert!(out.starts_with("ok"), "{out}");
    for max in (0..total).step_by(total as usize / 150) {
        let limits = steps(max);
        same(&short, limits);
        for bad in [0, 150] {
            let mut host = super::super::stdlib::LogOnly::default();
            let mut machine = Machine::new(&mut host, &limits, m.layouts.clone());
            let r = jit.call(id("work"), args(bad), &mut machine, None);
            assert!(r.is_err() || max > 100);
            drop((r, machine));
            assert_eq!(Rc::strong_count(&arr), 1, "{max} {bad}");
        }
    }
}
