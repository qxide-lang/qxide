// Standard gates, `adjoint` and `control` in `.qx` programs. Debug builds run every program on all
// engines and compare circuits, steps and estimates (engine.rs); the QASM written here is worked
// out by hand, so a mistake the engines share shows too.

use super::interp::Elaborated;
use super::tests::{codes, main_body, run_ok};
use super::{build, check_input, qasm, Input};

// The statements of the QASM of `src`, without its header.
fn gates(src: &str) -> Vec<String> {
    let text = qasm("t.qx", src).unwrap_or_else(|e| panic!("{}", e.0));
    let body = text.split_once("] q;\n").unwrap().1;
    let lines = body.lines().filter(|l| !l.starts_with("bit["));
    lines.map(str::to_string).collect()
}

fn elaborated(src: &str) -> Elaborated {
    build(src).unwrap_or_else(|e| panic!("{}", e[0].message)).1
}

fn failure(src: &str) -> String {
    check_input(&Input::file("t.qx", src)).unwrap_err().0
}

const ROTATE: &str = "void rot(Qubit a, Qubit b, double t) { h(a); s(a); rx(b, t); cx(a, b); }\n";

#[test]
fn new_gates_take_qubits_then_angles() {
    let src = main_body(
        "QReg r = qreg(4); y(r[0]); cz(r[0], r[1]); swap(r[1], r[2]); cp(r[0], r[2], 0.5);
         u(r[3], 1, 2.0, 3.0); cu(r[0], r[1], 0.1, 0.2, 0.3, 0.4); sxdg(r[0]); gphase(0.25);
         c3x(r[0], r[1], r[2], r[3]); rzz(r[0], r[1], 0.5); u2(r[0], 0.5, 1.5); discard(r);",
    );
    let want = [
        "y q[0];",
        "cz q[0], q[1];",
        "swap q[1], q[2];",
        "cp(0.5) q[0], q[2];",
        "u3(1.0, 2.0, 3.0) q[3];",
        "cu(0.1, 0.2, 0.3, 0.4) q[0], q[1];",
        "inv @ sx q[0];",
        "gphase(0.25);",
        "ctrl(3) @ x q[0], q[1], q[2], q[3];",
        "rzz(0.5) q[0], q[1];",
        "u3(1.5707963267948966, 0.5, 1.5) q[0];",
    ];
    assert_eq!(gates(&src), want);
}

#[test]
fn a_function_of_the_program_replaces_a_gate() {
    let src =
        "void swap(Qubit a, Qubit b) { cx(a, b); }\nint y(int n) { return n + 1; }\nvoid main() {
        Qubit a = qubit(); Qubit b = qubit(); swap(a, b); if y(1) == 2 { x(a); }
        adjoint swap(a, b); discard(a); discard(b); }";
    assert_eq!(gates(src), ["cx q[0], q[1];", "x q[0];", "cx q[0], q[1];"]);
}

#[test]
fn adjoint_runs_the_gates_backwards_and_inverted() {
    let src = format!("{ROTATE}void main() {{ QReg r = qreg(2); adjoint rot(r[0], r[1], 0.5); adjoint t(r[0]); discard(r); }}");
    let want = [
        "cx q[0], q[1];",
        "rx(-0.5) q[1];",
        "sdg q[0];",
        "h q[0];",
        "tdg q[0];",
    ];
    assert_eq!(gates(&src), want);
}

#[test]
fn control_adds_its_qubits_to_every_gate() {
    let src = format!("{ROTATE}void main() {{ QReg r = qreg(2); QReg c = qreg(2);
        control(c[0]) rot(r[0], r[1], 0.5); control(c) x(r[0]); control(c, r[1]) adjoint s(r[0]);
        adjoint control(c[1]) adjoint t(r[0]); control(c[0]) gphase(0.5); discard(r); discard(c); }}");
    let want = [
        "ch q[2], q[0];",
        "ctrl @ s q[2], q[0];",
        "crx(0.5) q[2], q[1];",
        "ccx q[2], q[0], q[1];",
        "ccx q[2], q[3], q[0];",
        "ctrl(3) @ sdg q[2], q[3], q[1], q[0];",
        "ctrl @ t q[3], q[0];",
        "p(0.5) q[2];",
    ];
    assert_eq!(gates(&src), want);
}

// Classical code runs once and forward; loops, branches on classical values and on earlier
// measurements, and nested modifiers all work inside.
#[test]
fn adjoint_covers_loops_calls_and_branches() {
    let src = "void inner(Qubit q, int k) { rz(q, 0.5 * k); }
void f(QReg r, Bit m, int[] seen) {
    for i in 0..len(r) { if i % 2 == 0 { h(r[i]); } else { adjoint inner(r[i], i); } seen[0] += 1; }
    if seen[0] == 2 { if m { s(r[0]); } else { t(r[0]); } }
}
void main() { Qubit q = qubit(); Bit m = measure(q); QReg r = qreg(2); int[] seen = {0};
    adjoint f(r, m, seen); println(\"{}\", seen[0]); discard(r); }";
    let want = [
        "c[0] = measure q[0];",
        "reset q[0];",
        "if (c[0] == false) {",
        "  tdg q[0];",
        "}",
        "if (c[0] == true) {",
        "  sdg q[0];",
        "}",
        "rz(0.5) q[1];",
        "h q[0];",
    ];
    assert_eq!(gates(src), want);
    assert_eq!(run_ok(src, 1), "2\n");
}

#[test]
fn arguments_are_evaluated_outside_the_modified_call() {
    let src = "double angle(Qubit q) { h(q); return 0.5; }
void main() { QReg r = qreg(3); adjoint rx(r[0], angle(r[1])); control(r[2]) rx(r[0], angle(r[1]));
    adjoint rx(r[0], 1.0 * len(measure(qreg(2)))); discard(r); }";
    let want = [
        "h q[1];",
        "rx(-0.5) q[0];",
        "h q[1];",
        "crx(0.5) q[2], q[0];",
        "c[0] = measure q[3];",
        "c[1] = measure q[4];",
        "rx(-2.0) q[0];",
    ];
    assert_eq!(gates(src), want);
}

#[test]
fn modifiers_work_on_methods_and_in_measured_branches() {
    let src = "interface Op { void act(Qubit q); }
struct Turn implements Op { double t; void act(Qubit q) { ry(q, this.t); } }
void main() { Qubit q = qubit(); Qubit c = qubit(); Qubit a = qubit(); Bit m = measure(a);
    Turn turn = new Turn(0.5); Op op = turn;
    adjoint turn.act(q); if m { control(c) op.act(q); } discard(q); discard(c); }";
    let want = [
        "c[0] = measure q[2];",
        "ry(-0.5) q[0];",
        "if (c[0] == true) {",
        "  cry(0.5) q[1], q[0];",
        "}",
    ];
    assert_eq!(gates(src), want);
}

#[test]
fn the_words_stay_ordinary_names() {
    let src = "int control(int adjoint) { return adjoint + 1; }
void main() { int adjoint = control(1); adjoint = control(adjoint); adjoint += 1; int control = adjoint;
    println(\"{} {}\", adjoint, control); }";
    assert_eq!(run_ok(src, 1), "4 4\n");
}

#[test]
fn only_gates_can_be_inverted_or_controlled() {
    for (decl, call) in [
        ("void f(Qubit q) { reset(q); }", "adjoint f(q);"),
        (
            "void f(Qubit q) { Qubit a = qubit(); discard(a); }",
            "control(c) f(q);",
        ),
        (
            "void g(Qubit q) { reset(q); } void f(Qubit q) { g(q); }",
            "adjoint f(q);",
        ),
        (
            "void f(consume Qubit q) { discard(q); }",
            "Qubit e = qubit(); adjoint f(e);",
        ),
        ("void f(Qubit q) { x(q); }", "adjoint reset(q);"),
        ("void f(Qubit q) { x(q); }", "adjoint println(\"a\");"),
        ("void f(Qubit q) { x(q); }", "control(c) adjoint reset(q);"),
    ] {
        let src = format!("{decl}\nvoid main() {{ Qubit q = qubit(); Qubit c = qubit(); {call} discard(q); discard(c); }}");
        assert_eq!(codes(&src), ["Q0331"], "{call}\n{}", failure(&src));
    }
    let text = failure("void g(Qubit q) { reset(q); }\nvoid f(Qubit q) { g(q); }\nvoid main() { Qubit q = qubit(); adjoint f(q); discard(q); }");
    assert!(text.contains("calls `g`"), "{text}");
}

#[test]
fn a_modifier_needs_a_call() {
    for call in ["adjoint f(q)[0];", "control() x(q);"] {
        let src = main_body(&format!("Qubit q = qubit(); {call} discard(q);"));
        assert_eq!(codes(&src), ["Q0332"], "{call}");
    }
}

#[test]
fn a_control_is_not_an_operand() {
    let head = "void f(QReg r) { h(r[0]); }\nvoid g(Qubit q) { h(q); }\n";
    for call in [
        "control(r[0]) x(r[0]);",
        "control(r[0], r[0]) x(r[1]);",
        "control(r) x(r[1]);",
        "control(r[0]) f(r);",
        "control(r[0]) control(r[1]) g(r[0]);",
        "cz(r[1], r[1]);",
        "swap(r[0], r[0]);",
    ] {
        let src = format!("{head}void main() {{ QReg r = qreg(2); {call} discard(r); }}");
        assert_eq!(codes(&src), ["Q0303"], "{call}");
    }
    // Indices known only at run time.
    for call in [
        "control(r[i]) x(r[j]);",
        "control(r[i], r[j]) x(r[1]);",
        "control(r[i]) control(r[j]) x(r[1]);",
        "control(r[i]) g(r[j]);",
        "control(r[i]) cz(r[j], r[1]);",
        "cz(r[i], r[j]);",
    ] {
        let src = format!(
            "{head}void main() {{ QReg r = qreg(2); int i = 0; int j = 0; {call} discard(r); }}"
        );
        let err = qasm("t.qx", &src).unwrap_err().0;
        assert!(err.contains("Q0303"), "{call}: {err}");
    }
}

#[test]
fn gate_operands_are_checked() {
    let body = |s: &str| {
        main_body(&format!(
            "Qubit q = qubit(); Qubit p = qubit(); {s} discard(q); discard(p);"
        ))
    };
    assert_eq!(codes(&body("cz(q);")), ["Q0203"]);
    assert_eq!(codes(&body("cp(q, p, true);")), ["Q0204"]);
    assert_eq!(codes(&body("cz(q, 1);")), ["Q0204"]);
    assert_eq!(
        codes(&body(
            "Bit b = measure(qubit()); if b { cz(q, p); swap(q, p); }"
        )),
        [""; 0]
    );
    let src = body("double z = 0.0; cp(q, p, 1.0 / z);");
    let err = qasm("t.qx", &src).unwrap_err().0;
    assert!(err.contains("Q0411") && err.contains("`cp`"), "{err}");
}

// The size of the QASM is estimated before it is written, so the estimate must not be too small.
#[test]
fn the_size_estimate_covers_the_text() {
    let mut body = String::from("QReg r = qreg(5); QReg c = qreg(12);\n");
    for g in qxide::StandardGate::all() {
        let qubits = (0..g.num_qubits()).map(|i| format!("r[{i}]"));
        let angles = (0..g.num_angles()).map(|_| "-0.00000123456789012345".to_string());
        let args: Vec<String> = qubits.chain(angles).collect();
        let call = format!("{}({});", g.name(), args.join(", "));
        body +=
            &format!("{call} adjoint {call} control(c) {call} control(c) control(r[4]) s(r[0]);\n");
        if g.num_qubits() < 5 {
            body += &format!("control(r[4]) adjoint {call}\n");
        }
    }
    let src = main_body(&(body + "discard(r); discard(c);"));
    let program = elaborated(&src);
    let text = program.circuit.to_qasm();
    assert!(
        program.qasm_bytes >= text.len() as u64,
        "{} < {}",
        program.qasm_bytes,
        text.len()
    );
}

#[test]
fn nested_regions_are_charged_for_the_work_they_repeat() {
    let src = "void f(Qubit q, int n) { if n == 0 { for i in 0..1000 { x(q); } } else { adjoint f(q, n - 1); } }
void main() { Qubit q = qubit(); f(q, 150); discard(q); }";
    let steps = |s: &str| elaborated(s).usage.steps;
    let plain = steps(&src.replace("adjoint", ""));
    assert!(steps(src) > plain + 150_000);
}

#[test]
fn controlled_swap_test_measures_the_overlap() {
    // Equal states: the ancilla of a swap test is always 0.
    let src = main_body(
        "QReg r = qreg(3); ry(r[1], 0.7); ry(r[2], 0.7); h(r[0]); control(r[0]) swap(r[1], r[2]); h(r[0]);
         BitReg b = measure(r); if b[0] { println(\"differ\"); }",
    );
    // `println` is refused under a measured bit, so read the bit instead.
    let src = src.replace("if b[0] { println(\"differ\"); }", "println(\"{}\", b[0]);");
    for seed in 0..40 {
        let out = super::run("t.qx", &src, 1, seed);
        assert_eq!(out.unwrap_or_else(|e| panic!("{}", e.0)), "0\n");
    }
}
