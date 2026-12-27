use super::*;
use crate::circuit::Op;
use crate::rng::SplitMix64;
use crate::unitary::relative_phase;

const HEAD: &str = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\n";

fn read(body: &str) -> Circuit {
    Circuit::from_qasm(&format!("{HEAD}{body}")).unwrap_or_else(|e| panic!("{e}\n{body}"))
}

// The statements of a circuit, without the header and declarations.
fn statements(c: &Circuit) -> Vec<String> {
    let text = c.to_qasm();
    let body = text.split_once("] q;\n").unwrap().1;
    let lines = body.lines().filter(|l| !l.starts_with("bit["));
    lines.map(|l| l.trim().to_string()).collect()
}

fn check(body: &str, want: &[&str]) {
    assert_eq!(statements(&read(body)), want, "{body}");
}

fn failure(text: &str) -> String {
    match Circuit::from_qasm(text) {
        Ok(c) => panic!("read as\n{}\nfrom\n{text}", c.to_qasm()),
        Err(e) => e.to_string(),
    }
}

// The error of a program of one statement on the third line.
fn refused(body: &str, part: &str) {
    let e = failure(&format!("{HEAD}qubit[4] q; bit[4] c;\n{body}"));
    assert!(e.contains(part), "{body}: {e}");
}

pub(crate) struct Random(pub(crate) SplitMix64);

impl Random {
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.0.next_u64() % n as u64) as usize
    }

    fn angle(&mut self) -> f64 {
        match self.below(6) {
            0 => FRAC_PI_2 * self.below(9) as f64 - PI,
            _ => (self.below(2_000_001) as f64 / 1e6 - 1.0) * 4.0,
        }
    }

    // Any gate, sometimes inverted or with more controls than its name has.
    pub(crate) fn gate(&mut self, n: usize) -> Op {
        let all: Vec<StandardGate> = StandardGate::all()
            .filter(|g| g.num_qubits() <= n)
            .collect();
        let g = all[self.below(all.len())];
        let mut order: Vec<usize> = (0..n).collect();
        for i in 0..n {
            order.swap(i, i + self.below(n - i));
        }
        let angles: Vec<f64> = (0..g.num_angles()).map(|_| self.angle()).collect();
        let (own, rest) = order.split_at(g.num_qubits());
        let mut op = g.op(&angles, own);
        if self.below(3) == 0 {
            op = inverse(vec![op]).remove(0);
        }
        if self.below(3) == 0 && !rest.is_empty() {
            op = op.controlled(&rest[..=self.below(rest.len())]);
        }
        op
    }
}

pub(crate) fn circuit(n: usize, bits: usize, ops: Vec<Op>) -> Circuit {
    let mut c = Circuit::new();
    c.grow(n);
    c.n_bits = bits;
    c.ops = ops;
    c
}

#[test]
fn a_thousand_written_circuits_are_read_back() {
    let mut r = Random(SplitMix64(20261227));
    for k in 0..1000 {
        let n = 1 + r.below(6);
        let ops: Vec<Op> = (0..1 + r.below(24)).map(|_| r.gate(n)).collect();
        let c = circuit(n, 0, ops);
        let text = c.to_qasm();
        let back = Circuit::from_qasm(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        let (a, b) = (unitary(&c.ops, n), unitary(&back.ops, n));
        assert!(relative_phase(&a, &b).is_some(), "circuit {k}\n{text}");
        assert_eq!(back.to_qasm(), text, "circuit {k}");
    }
}

#[test]
fn measurements_resets_and_branches_are_read_back() {
    fn body(r: &mut Random, n: usize, depth: usize) -> Vec<Op> {
        let mut ops = Vec::new();
        for _ in 0..1 + r.below(5) {
            ops.push(match r.below(8) {
                0 if depth == 0 => Op::Measure {
                    qubit: r.below(n),
                    bit: r.below(3),
                },
                1 => Op::Reset(r.below(n)),
                2 if depth < 3 => Op::If {
                    bit: r.below(3),
                    value: r.below(2) == 1,
                    body: body(r, n, depth + 1),
                },
                _ => r.gate(n),
            });
        }
        ops
    }
    let mut r = Random(SplitMix64(5));
    for _ in 0..500 {
        let n = 2 + r.below(4);
        let ops = body(&mut r, n, 0);
        let text = circuit(n, 3, ops).to_qasm();
        let back = Circuit::from_qasm(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(back.to_qasm(), text);
        assert_eq!(back.bits().len(), 3);
    }
}

#[test]
fn registers_are_taken_element_by_element() {
    check(
        "qubit[2] q; qubit a; qreg r[2]; h q; cx q, r; cx a, q; ccx q, a, r; x q[-1]; y r[0:1];",
        &[
            "h q[0];",
            "h q[1];",
            "cx q[0], q[3];",
            "cx q[1], q[4];",
            "cx q[2], q[0];",
            "cx q[2], q[1];",
            "ccx q[0], q[2], q[3];",
            "ccx q[1], q[2], q[4];",
            "x q[1];",
            "y q[3];",
            "y q[4];",
        ],
    );
    check(
        "qubit[6] q; let a = q[0:2:4]; let b = q[{5, 1}] ++ a[1:]; x a; z b[0]; z b; h q[4:-2:1]; s q[-2:-1];",
        &[
            "x q[0];", "x q[2];", "x q[4];", "z q[5];", "z q[5];", "z q[1];", "z q[2];",
            "z q[4];", "h q[4];", "h q[2];", "s q[4];", "s q[5];",
        ],
    );
}

#[test]
fn physical_qubits_keep_their_numbers() {
    check("h $2; cx $2, $0;", &["h q[2];", "cx q[2], q[0];"]);
    assert_eq!(read("h $2;").num_qubits(), 3);
}

#[test]
fn modifiers_take_controls_from_the_left() {
    check(
        "qubit[4] q;
         ctrl @ x q[0], q[1]; ctrl(2) @ x q[0], q[1], q[2]; ctrl @ ctrl @ s q[3], q[0], q[1];
         negctrl @ ctrl @ x q[0], q[1], q[2]; inv @ s q[0]; inv @ ctrl @ rx(0.5) q[0], q[1];
         ctrl @ gphase(0.5) q[1]; ctrl(2) @ gphase(0.5) q[1], q[0]; pow(2) @ sx q[0];
         pow(-2) @ t q[0]; pow(0.5) @ z q[0]; pow(1/2.) @ crz(1) q[0], q[1]; pow(0) @ x q[0];
         gphase(pi);",
        &[
            "cx q[0], q[1];",
            "ccx q[0], q[1], q[2];",
            "ctrl(2) @ s q[3], q[0], q[1];",
            "x q[0];",
            "ccx q[0], q[1], q[2];",
            "x q[0];",
            "sdg q[0];",
            "crx(-0.5) q[0], q[1];",
            "p(0.5) q[1];",
            "cp(0.5) q[1], q[0];",
            "sx q[0];",
            "sx q[0];",
            "tdg q[0];",
            "tdg q[0];",
            "p(1.5707963267948966) q[0];",
            "crz(0.5) q[0], q[1];",
            "gphase(3.141592653589793);",
        ],
    );
}

// The roots of the specification: `pow(0.5) @ z` is `s`, `pow(0.5) @ x` is `sx`, and so on.
#[test]
fn fractional_powers_are_principal() {
    let matrix = |text: &str| unitary(&read(&format!("qubit[2] q; {text}")).ops, 2);
    for (power, gate) in [
        ("pow(0.5) @ z q[0];", "s q[0];"),
        ("pow(0.5) @ s q[0];", "t q[0];"),
        ("pow(-0.25) @ z q[0];", "tdg q[0];"),
        ("pow(0.5) @ x q[0];", "sx q[0];"),
        ("pow(0.5) @ p(7) q[0];", "p(7/2.0 - pi) q[0];"),
        ("pow(0.5) @ ctrl @ x q[0], q[1];", "ctrl @ sx q[0], q[1];"),
        ("pow(0.5) @ y q[0]; pow(0.5) @ y q[0];", "y q[0];"),
        ("pow(1.5) @ sx q[0]; pow(0.5) @ sx q[0];", "x q[0];"),
        ("pow(0.5) @ gphase(7);", "gphase(3.5 - pi);"),
    ] {
        assert!(same(&matrix(power), &matrix(gate)), "{power}");
    }
    refused("pow(0.5) @ h q[0];", "4:1: only a rotation");
    refused("pow(0.5) @ rx(7) q[0];", "fractional power");
}

// The specification gives `U`, `u2` and `u3` other phases than Qiskit does; a control shows them.
#[test]
fn the_phases_of_the_u_gates_follow_the_specification() {
    let matrix = |text: &str| unitary(&read(&format!("qubit[2] q; {text}")).ops, 2);
    for (a, b) in [
        (
            "ctrl @ x q[0], q[1];",
            "ctrl @ U(pi, 0, pi) q[0], q[1]; ctrl @ gphase(-pi/2) q[0];",
        ),
        (
            "ch q[0], q[1];",
            "ctrl @ U(pi/2, 0, pi) q[0], q[1]; ctrl @ gphase(-pi/4) q[0];",
        ),
        (
            "crx(0.7) q[0], q[1];",
            "ctrl @ U(0.7, -pi/2, pi/2) q[0], q[1]; ctrl @ gphase(-0.35) q[0];",
        ),
        (
            "crz(0.7) q[0], q[1];",
            "ctrl @ gphase(-0.35) q[0]; ctrl @ U(0, 0, 0.7) q[0], q[1];",
        ),
        (
            "cu(0.1, 0.2, 0.3, 0.4) q[0], q[1];",
            "p(0.4 - 0.05) q[0]; ctrl @ U(0.1, 0.2, 0.3) q[0], q[1];",
        ),
        (
            "ctrl @ u3(0.1, 0.2, 0.3) q[0], q[1];",
            "ctrl @ gphase(-0.3) q[0]; ctrl @ U(0.1, 0.2, 0.3) q[0], q[1];",
        ),
        (
            "ctrl @ u2(0.2, 0.3) q[0], q[1];",
            "ctrl @ u3(pi/2, 0.2, 0.3) q[0], q[1];",
        ),
        ("CX q[0], q[1];", "cx q[0], q[1];"),
        (
            "cphase(0.3) q[0], q[1]; phase(0.2) q[0];",
            "ctrl @ u1(0.3) q[0], q[1]; p(0.2) q[0];",
        ),
    ] {
        assert!(same(&matrix(a), &matrix(b)), "{a}\n{b}");
    }
}

#[test]
fn definitions_are_expanded_where_they_are_called() {
    check(
        "const float third = pi / 3;
         gate turn(a, b) q, r { rx(a + b) q; cx q, r; rz(-a * 2) r; for int i in [1:2] { rz(i * third) q; } }
         gate twice(a) q, r { turn(a, 1) r, q; inv @ turn(a, 1) q, r; barrier q, r; }
         qubit[3] q; twice(0.5) q[0], q[2]; ctrl @ turn(1, 0) q[1], q[0], q[2];",
        &[
            "rx(1.5) q[2];",
            "cx q[2], q[0];",
            "rz(-1.0) q[0];",
            "rz(1.0471975511965976) q[2];",
            "rz(2.0943951023931953) q[2];",
            "rz(-2.0943951023931953) q[0];",
            "rz(-1.0471975511965976) q[0];",
            "rz(1.0) q[2];",
            "cx q[0], q[2];",
            "rx(-1.5) q[0];",
            "crx(1.0) q[1], q[0];",
            "ccx q[1], q[0], q[2];",
            "crz(-2.0) q[1], q[2];",
            "crz(1.0471975511965976) q[1], q[0];",
            "crz(2.0943951023931953) q[1], q[0];",
        ],
    );
    // A definition of a standard gate is that gate only if the matrix agrees, phase included.
    let swap =
        "gate iswap a, b { s a; s b; h a; cx a, b; cx b, a; h b; } qubit[2] q; iswap q[0], q[1];";
    check(swap, &["iswap q[0], q[1];"]);
    let other = "gate sxdg a { s a; h a; s a; } qubit q; sxdg q;";
    check(other, &["s q[0];", "h q[0];", "s q[0];"]);
}

#[test]
fn a_definition_sees_only_what_came_before_it() {
    let text = "gate a q { b q; } gate b q { x q; } qubit q; a q;";
    assert!(failure(&format!("{HEAD}{text}")).contains("no gate called `b`"));
    let text = "gate a q { a q; } qubit q; a q;";
    assert!(failure(&format!("{HEAD}{text}")).contains("no gate called `a`"));
    // A later definition replaces the name, but not in the bodies before it.
    check(
        "gate a q { x q; } gate b q { a q; } gate a q { y q; } qubit q; b q; a q;",
        &["x q[0];", "y q[0];"],
    );
    refused("gate g a { x q[0]; }", "there is no qubit called `q`");
    refused(
        "gate g a { measure a; }",
        "`measure` cannot be used in the definition of a gate",
    );
    refused(
        "gate g a { if (c[0]) x a; }",
        "cannot be used in the definition",
    );
}

#[test]
fn conditions_become_nested_branches() {
    check(
        "qubit q; bit[2] c; if (c[0]) x q; if (!c[1]) { y q; } else { z q; h q; }
         if (c == 2) x q; if (c[0] == true && c[1] != 1) x q; if (c == \"01\") y q; if (c == 9) x q;",
        &[
            "if (c[0] == true) {",
            "x q[0];",
            "}",
            "if (c[1] == false) {",
            "y q[0];",
            "}",
            "if (c[1] == true) {",
            "z q[0];",
            "h q[0];",
            "}",
            "if (c[0] == false) {",
            "if (c[1] == true) {",
            "x q[0];",
            "}",
            "}",
            "if (c[0] == true) {",
            "if (c[1] == false) {",
            "x q[0];",
            "}",
            "}",
            "if (c[0] == true) {",
            "if (c[1] == false) {",
            "y q[0];",
            "}",
            "}",
        ],
    );
}

#[test]
fn a_register_is_compared_with_a_number_of_any_size() {
    // 2^64 + 2 on 66 bits: bits 1 and 64.
    let c = read("bit[66] c; qubit q; if (c == 18446744073709551618) x q; if (c == 99999999999999999999999) y q;");
    let text = c.to_qasm();
    let ones: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("== true"))
        .map(str::trim)
        .collect();
    assert_eq!(ones, ["if (c[1] == true) {", "if (c[64] == true) {"]);
    assert_eq!(text.matches("== false").count(), 64);
    assert!(!text.contains("y q[0]"), "this value never fits: {text}");
}

// Every condition, on every value of the bits, runs the body it should and no other.
#[test]
fn conditions_agree_with_a_truth_table() {
    type Test = fn(bool, bool, bool) -> bool;
    let tests: [(&str, Test); 7] = [
        ("c[0] || c[1]", |a, b, _| a || b),
        ("c[0] && c[1] || !c[2]", |a, b, c| a && b || !c),
        ("!(c[0] && (c[1] || c[2]))", |a, b, c| !(a && (b || c))),
        ("c != 5", |a, b, c| !(a && !b && c)),
        ("c == \"110\" || c[0]", |a, b, c| (c && b && !a) || a),
        ("c[0] == false || c[0] == true", |_, _, _| true),
        ("!(c == 8)", |_, _, _| true),
    ];
    for (text, want) in tests {
        for k in 0..8 {
            let set: String = (0..3)
                .filter(|i| k >> i & 1 == 1)
                .map(|i| format!("x q[{i}];"))
                .collect();
            let c = read(&format!(
                "qubit[3] q; bit[3] c; qubit[2] r; bit[2] d; {set} c = measure q;
                 if ({text}) x r[0]; else x r[1]; d = measure r;"
            ));
            let bits = c.bits();
            let shot = c.simulate(1);
            let yes = want(k & 1 == 1, k & 2 == 2, k & 4 == 4);
            assert_eq!(
                (shot.get(bits[3]), shot.get(bits[4])),
                (yes, !yes),
                "{text} with {k}"
            );
        }
    }
}

#[test]
fn measurements_have_every_form() {
    check(
        "qubit[2] q; bit[2] c = measure q; bit d; measure q[1] -> d; c[0] = measure q[1]; bit[2] z = \"00\"; measure q[0]; reset q;",
        &[
            "c[0] = measure q[0];",
            "c[1] = measure q[1];",
            "c[2] = measure q[1];",
            "c[0] = measure q[1];",
            "c[5] = measure q[0];",
            "reset q[0];",
            "reset q[1];",
        ],
    );
}

#[test]
fn numbers_follow_the_rules_of_the_language() {
    let angle = |expr: &str| match &read(&format!("const int n = 7; qubit q; rx({expr}) q;")).ops[..]
    {
        [Op::Gate(Gate::Rx(a), 0)] => *a,
        ops => panic!("{ops:?}"),
    };
    for (expr, want) in [
        ("1/2", 0.0),
        ("n/2", 3.0),
        ("1/2.0", 0.5),
        ("pi/2", FRAC_PI_2),
        ("-pi/4 + 2*τ", 4.0 * PI - PI / 4.0),
        ("-2 ** 2", -4.0),
        ("2 ** -1", 0.5),
        ("2 ** 3 ** 2", 512.0),
        ("n % 4", 3.0),
        ("0x1F + 0b11 + 1_000", 1034.0),
        ("1.5e-3", 1.5e-3),
        (".5 - 1.", -0.5),
        ("sin(pi/2) + sqrt(4) + ln(euler)", 4.0),
        ("(1 - (2 - 3))", 2.0),
        ("-0.0", -0.0),
        ("10 - 3 - 2", 5.0),
    ] {
        assert_eq!(angle(expr).to_bits(), f64::to_bits(want), "{expr}");
    }
}

#[test]
fn loops_are_unrolled() {
    check(
        "qubit[4] q; for int i in [0:2:3] { x q[i]; } for uint[8] i in {3, 1} y q[i];
         for int i in [3:-1:2] for int j in [i:3] z q[j]; for int i in [1:0] { h q[i]; }
         for int i in [0:1] { const int k = i + 1; s q[k]; }",
        &[
            "x q[0];", "x q[2];", "y q[3];", "y q[1];", "z q[3];", "z q[2];", "z q[3];", "s q[1];",
            "s q[2];",
        ],
    );
}

#[test]
fn version_two_programs_are_read() {
    let c = Circuit::from_qasm(
        "OPENQASM 2.0;\ninclude \"qelib1.inc\";\n// QFT\ngate majority a,b,c { cx c,b; cx c,a; ccx a,b,c; }\n\
         qreg q[3];\ncreg c[3];\nu1(1/2*pi) q[0]; cu3(pi/2,0,pi) q[0],q[1]; majority q[0],q[1],q[2];\n\
         barrier q;\nu3(0.1,0.2,0.3) q[1]; measure q -> c;\nif(c==1) x q[0];",
    )
    .unwrap();
    let want = [
        "p(1.5707963267948966) q[0];",
        "cu(1.5707963267948966, 0.0, 3.141592653589793, 0.0) q[0], q[1];",
        "cx q[2], q[1];",
        "cx q[2], q[0];",
        "ccx q[0], q[1], q[2];",
        "u3(0.1, 0.2, 0.3) q[1];",
        "c[0] = measure q[0];",
        "c[1] = measure q[1];",
        "c[2] = measure q[2];",
        "if (c[0] == true) {",
        "if (c[1] == false) {",
        "if (c[2] == false) {",
        "x q[0];",
        "}",
        "}",
        "}",
    ];
    assert_eq!(statements(&c), want);
}

#[test]
fn what_does_not_change_the_circuit_is_skipped() {
    check(
        "pragma vendor something { ;\n#pragma other\n@bind now ( \nqubit[2] q; /* a\n b */ x q[0]; // end\nbarrier q; barrier;\n  ctrl\n @ x q[0], q[1];",
        &["x q[0];", "cx q[0], q[1];"],
    );
}

#[test]
fn unknown_and_unsupported_text_is_refused_with_its_place() {
    for (body, part) in [
        ("foo q[0];", "4:1: there is no gate called `foo`"),
        ("  x q[4];", "4:7: index 4 is outside a register of 4"),
        (
            "cx q[0], q[0];",
            "4:1: a gate cannot use the same qubit twice",
        ),
        ("x q[0]", "4:7: expected `;`, found the end of the text"),
        ("rx q[0];", "`rx` takes 1 angle(s), not 0"),
        ("x(1) q[0];", "`x` takes 0 angle(s), not 1"),
        ("cx q[0];", "`cx` acts on 2 qubit(s), not 1"),
        ("rx(1.0/0) q[0];", "the angle inf of `rx` is not finite"),
        ("rx(1/0) q[0];", "division by zero"),
        ("ctrl(9) @ x q[0];", "9 control(s) need as many qubits"),
        ("cx q[0:1], q[1:3];", "must have the same size"),
        ("x c[0];", "`c` is not a qubit"),
        ("x p;", "there is no qubit called `p`"),
        ("qubit q;", "`q` is declared twice"),
        (
            "while (true) { x q[0]; }",
            "`while` cannot be read into a circuit",
        ),
        ("input float t;", "`input` declarations cannot be read"),
        ("delay[10ns] q[0];", "`delay` cannot be read"),
        (
            "if (c[0]) c[1] = measure q[0];",
            "a measurement inside `if`",
        ),
        ("c[0] = 1;", "other values cannot be stored in a bit"),
        (
            "c = measure q[0];",
            "1 qubit(s) cannot be measured into 4 bit(s)",
        ),
        ("include \"other.inc\";", "can be included"),
        ("x $0;", "both declared and physical qubits"),
        ("x q[0]; ?", "4:9: unexpected character `?`"),
        ("/* x", "this comment is never closed"),
        ("const int k = 0.5;", "not a value of type `int`"),
        (
            "rx(99999999999999999999) q[0];",
            "4:4: the number `99999999999999999999` is too large",
        ),
        ("sxdg q[0];", "there is no gate called `sxdg`"),
    ] {
        refused(body, part);
    }
    assert!(failure("OPENQASM 4.0;").contains("1:10: only OpenQASM 2.0 and 3"));
    assert!(failure("qubit q; x q;").contains("`include \"stdgates.inc\";` defines it"));
}

// A short text cannot ask for endless work or exhaust the stack.
#[test]
fn hostile_texts_stop_early() {
    let deep = |open: &str, close: &str| {
        format!(
            "rx({}1{}) q[0];",
            open.repeat(100_000),
            close.repeat(100_000)
        )
    };
    refused(&deep("(", ")"), "nested too deeply");
    refused(&deep("-", ""), "nested too deeply");
    refused(&deep("2**", ""), "nested too deeply");
    refused(
        &format!("if ({}c[0]) x q[0];", "!".repeat(100_000)),
        "nested too deeply",
    );
    refused(&"if (c[0]) ".repeat(100_000), "nested too deeply");
    refused("for int i in [0:9999999999] x q[0];", "too long");
    refused(
        "for int i in [0:99999] for int j in [0:99999] barrier q;",
        "too many steps",
    );
    refused("pow(1000000000000) @ x q[0];", "too many operations");
    refused("pow(999) @ pow(99999) @ x q[0];", "too many operations");
    refused("ctrl(9223372036854775807) @ x q[0];", "cannot have");
    let mut text = String::from("gate g0 a { x a; x a; }");
    for i in 1..60 {
        text += &format!("gate g{i} a {{ g{} a; g{} a; }}", i - 1, i - 1);
    }
    refused(&text, "too many");
    let many = (0..40).map(|_| "c[0]").collect::<Vec<_>>().join(" && ");
    refused(
        &format!("bit[20] d; if ({many} && d != 0 || d == 1 || d == 2) while"),
        "`while`",
    );
    let wide = "bit[2000] e; if (e == 1 || e == 2 || e == 4 || e == 8) x q[0];";
    refused(wide, "too many cases");
}

// Long texts on one line take time in proportion to their length.
#[test]
fn long_texts_are_read_in_linear_time() {
    let text = format!(
        "{HEAD}qubit q; {}",
        "x q; /* */ rz(-1.5e-3) q; ".repeat(100_000)
    );
    let start = std::time::Instant::now();
    assert_eq!(Circuit::from_qasm(&text).unwrap().ops.len(), 200_000);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn a_circuit_made_from_text_can_be_extended() {
    let mut c = read("qubit[2] q; bit c; h q[0]; cx q[0], q[1]; measure q[0] -> c;");
    assert_eq!((c.num_qubits(), c.bits().len()), (2, 1));
    let mut extra = c.qubit();
    c.x(&mut extra);
    let m = c.measure(extra);
    assert!(c.simulate(3).get(m));
    assert_eq!(c.num_qubits(), 3);
}

#[test]
fn matrix_ops_keep_one_form() {
    // `ctrl @ x` and friends must not become a second spelling of the older operations.
    let c =
        read("qubit[3] q; ctrl @ x q[0], q[1]; ctrl(2) @ x q[0], q[1], q[2]; ctrl(0) @ h q[0];");
    assert!(!c.ops.iter().any(|op| matches!(op, Op::Matrix(_))));
}
