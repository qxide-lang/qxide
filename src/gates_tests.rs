use super::*;
use crate::{stabilizer, statevector, Backend};

// The matrices Qiskit gives (ci/gate_fixtures.py), as (gate, angles, matrix).
fn fixture() -> Vec<(StandardGate, Vec<f64>, Vec<C>)> {
    let text = include_str!("../tests/data/standard_gates.txt");
    let lines = text.lines().filter(|l| !l.starts_with('#'));
    lines
        .map(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            let gate = StandardGate::from_name(w[0]).unwrap_or_else(|| panic!("no {}", w[0]));
            assert_eq!(gate.num_qubits().to_string(), w[1], "{}", w[0]);
            let num = |s: &str| s.parse::<f64>().unwrap();
            let angles: Vec<f64> = match w[2] {
                "-" => Vec::new(),
                a => a.split(',').map(num).collect(),
            };
            let entry = |s: &&str| {
                let (re, im) = s.split_once(',').unwrap();
                C {
                    re: num(re),
                    im: num(im),
                }
            };
            (gate, angles, w[3..].iter().map(entry).collect())
        })
        .collect()
}

// Column `k` of the matrix of `ops`: what they make of the basis state `k`.
fn column(ops: &[Op], n: usize, k: usize) -> Vec<C> {
    let flips = (0..n).filter(|q| k >> q & 1 == 1);
    let mut all: Vec<Op> = flips.map(|q| Op::Gate(Gate::X, q)).collect();
    all.extend_from_slice(ops);
    statevector::amplitudes(&all, n)
}

fn unitary(ops: &[Op], n: usize) -> Vec<Vec<C>> {
    (0..1 << n).map(|k| column(ops, n, k)).collect()
}

fn distance(a: C, b: C) -> f64 {
    (a.re - b.re).hypot(a.im - b.im)
}

fn assert_same(a: &[Vec<C>], b: &[Vec<C>], what: &str) {
    for (x, y) in a.iter().flatten().zip(b.iter().flatten()) {
        assert!(distance(*x, *y) < 1e-12, "{what}: {x:?} != {y:?}");
    }
}

// Multiplies `a` by the phase that `b` has relative to it.
fn aligned(mut a: Vec<Vec<C>>, b: &[Vec<C>]) -> Vec<Vec<C>> {
    let (x, y) =
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .fold((C::ZERO, C::ZERO), |best, (x, y)| {
                if x.norm_sqr() > best.0.norm_sqr() + 1e-9 {
                    (*x, *y)
                } else {
                    best
                }
            });
    let phase = C::cis(y.im.atan2(y.re) - x.im.atan2(x.re));
    a.iter_mut().flatten().for_each(|v| *v = *v * phase);
    a
}

// `gate` on the first qubits of a circuit of `n`.
fn circuit(gate: StandardGate, angles: &[f64], n: usize) -> Circuit {
    let mut c = Circuit::new();
    let mut r = c.qreg(n);
    let mut qs: Vec<&mut Qubit> = r.iter_mut().take(gate.num_qubits()).collect();
    c.standard_gate(gate, &mut qs, angles);
    c
}

#[test]
fn every_gate_has_the_matrix_qiskit_gives() {
    let fixture = fixture();
    assert_eq!(fixture.len() + 1, TABLE.len());
    for (gate, angles, want) in &fixture {
        let n = gate.num_qubits();
        let got = unitary(&circuit(*gate, angles, n).ops, n);
        // `want` is row by row, `got` column by column.
        let want: Vec<Vec<C>> = (0..1 << n)
            .map(|k| (0..1 << n).map(|row| want[(row << n) + k]).collect())
            .collect();
        assert_same(&got, &want, gate.name());
    }
    let c = circuit(StandardGate::from_name("gphase").unwrap(), &[0.7], 1);
    assert!(distance(column(&c.ops, 1, 0)[0], C::cis(0.7)) < 1e-12);
}

#[test]
fn adjoint_undoes_every_gate() {
    for gate in StandardGate::all() {
        let angles = &[0.7, -1.3, 2.1, 0.4][..gate.num_angles()];
        let n = gate.num_qubits().max(1);
        let ops = circuit(gate, angles, n).ops;
        let both = [ops.clone(), inverse(ops)].concat();
        assert_same(&unitary(&both, n), &unitary(&[], n), gate.name());
    }
}

#[test]
fn control_applies_every_gate_only_where_all_controls_are_one() {
    for gate in StandardGate::all() {
        let angles = &[0.7, -1.3, 2.1, 0.4][..gate.num_angles()];
        let k = gate.num_qubits();
        let mut c = Circuit::new();
        let mut r = c.qreg(k + 2);
        let (qs, by) = r.split_at_mut(k);
        c.control(&[&by[0], &by[1]], |c| {
            let mut qs: Vec<&mut Qubit> = qs.iter_mut().collect();
            c.standard_gate(gate, &mut qs, angles);
        });
        let n = k + 2;
        let plain = unitary(&circuit(gate, angles, k.max(1)).ops, k.max(1));
        for (col, got) in unitary(&c.ops, n).iter().enumerate() {
            for (row, v) in got.iter().enumerate() {
                let (hi, lo) = (col >> k, (1 << k) - 1);
                let want = match hi == row >> k {
                    true if hi == 3 => plain[col & lo][row & lo],
                    true if col == row => C::ONE,
                    _ => C::ZERO,
                };
                assert!(distance(*v, want) < 1e-12, "{} {col} {row}", gate.name());
            }
        }
    }
}

#[test]
fn clifford_forms_match_the_matrices_up_to_a_phase() {
    let mut seen = Vec::new();
    for gate in StandardGate::all() {
        let n = gate.num_qubits();
        for back in [false, true] {
            let mut ops = circuit(gate, &[0.7, -1.3, 2.1, 0.4][..gate.num_angles()], n).ops;
            if back {
                ops = inverse(ops);
            }
            let Some(Op::Matrix(m)) = ops.first() else {
                continue;
            };
            let Some(steps) = m.clifford() else { continue };
            assert!(stabilizer::first_non_clifford(&steps).is_none());
            let want = unitary(&ops, n.max(1));
            let got = aligned(unitary(&steps, n.max(1)), &want);
            assert_same(&got, &want, gate.name());
            seen.push(gate.name());
        }
    }
    seen.dedup();
    let want = [
        "id", "y", "sx", "sxdg", "cy", "cz", "swap", "iswap", "dcx", "ecr", "gphase",
    ];
    assert_eq!(seen, want);
}

#[test]
fn clifford_circuits_with_new_gates_run_on_the_tableau() {
    let mut c = Circuit::new();
    let mut r = c.qreg(40);
    let gate = |n: &str| StandardGate::from_name(n).unwrap();
    c.h(&mut r[0]);
    for i in 1..40 {
        let [a, b] = r.get_disjoint_mut([i - 1, i]).unwrap();
        c.h(b);
        c.standard_gate(gate("cz"), &mut [a, b], &[]);
        c.h(b);
    }
    let bits = c.measure_reg(r);
    assert_eq!(c.select_backend(), Backend::Stabilizer);
    let v = c.simulate_with(Backend::Auto, 3).unwrap().value(&bits);
    assert!(v == 0 || v == (1 << 40) - 1, "{v}");
}

#[test]
fn small_controlled_gates_keep_their_plain_form() {
    let mut c = Circuit::new();
    let (a, b, mut t) = (c.qubit(), c.qubit(), c.qubit());
    c.control(&[&a], |c| c.x(&mut t));
    c.control(&[&a, &b], |c| c.x(&mut t));
    c.control(&[&a], |c| c.control(&[&b], |c| c.x(&mut t)));
    assert_eq!(c.ops, [Op::Cx(0, 2), Op::Ccx(0, 1, 2), Op::Ccx(0, 1, 2)]);
    assert!(c.may_be_entangled(&a, &t));
}

#[test]
fn branches_can_be_inverted_and_controlled() {
    let mut c = Circuit::new();
    let (m, a, mut t) = (c.qubit(), c.qubit(), c.qubit());
    let bit = c.measure(m);
    c.adjoint(|c| {
        c.h(&mut t);
        c.control(&[&a], |c| c.if_one(bit, |c| c.s(&mut t)));
    });
    let text = c.to_qasm();
    let want = "if (c[0] == true) {\n  ctrl @ sdg q[1], q[2];\n}\nh q[2];\n";
    assert!(text.ends_with(want), "{text}");
}

#[test]
#[should_panic(expected = "a control is used")]
fn a_control_cannot_be_a_target() {
    let mut c = Circuit::new();
    let a = c.qubit();
    let cell = std::cell::RefCell::new(a);
    // Interior mutability gets past the borrow checker, so this is checked at run time.
    let shared = unsafe { &*cell.as_ptr() };
    c.control(&[shared], |c| c.h(&mut cell.borrow_mut()));
}

#[test]
#[should_panic(expected = "has no inverse")]
fn a_measurement_has_no_inverse() {
    let mut c = Circuit::new();
    let q = c.qubit();
    c.adjoint(|c| c.measure(q));
}

#[test]
#[should_panic(expected = "must be finite")]
fn angles_must_be_finite() {
    circuit(StandardGate::from_name("cp").unwrap(), &[f64::NAN], 2);
}
