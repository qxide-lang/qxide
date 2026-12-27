use super::*;
use crate::qasm::read::tests::{circuit, Random};
use crate::rng::SplitMix64;
use crate::unitary::unitary;

fn cx_count(ops: &[Op]) -> usize {
    ops.iter().filter(|op| matches!(op, Op::Cx(..))).count()
}

// How far the circuits are from equal, taking out a global phase.
fn distance(a: &Circuit, b: &Circuit) -> f64 {
    let n = a.n_qubits;
    let (x, y) = (unitary(&a.ops, n), unitary(&b.ops, n));
    let k = (0..x.len()).max_by(|&i, &j| x[i].norm_sqr().total_cmp(&x[j].norm_sqr()));
    let k = k.unwrap();
    let phase = math::conj(x[k]) * y[k];
    let turn = crate::statevector::C::cis(phase.im.atan2(phase.re));
    let apart = |(&x, &y): (&crate::statevector::C, &crate::statevector::C)| {
        let x = x * turn;
        (x.re - y.re).hypot(x.im - y.im)
    };
    x.iter().zip(&y).map(apart).fold(0.0, f64::max)
}

fn assert_equivalent(a: &Circuit, b: &Circuit, what: &str) {
    let d = distance(a, b);
    assert!(d < 1e-8, "{what}: {d}\n{}\n{}", a.to_qasm(), b.to_qasm());
}

#[test]
fn every_gate_keeps_its_matrix() {
    let mut r = Random(SplitMix64(31));
    for k in 0..1500 {
        let c = circuit(6, 0, vec![r.gate(6)]);
        assert_equivalent(&c, &c.optimize(), &format!("gate {k}"));
    }
}

#[test]
fn a_thousand_random_circuits_keep_their_matrix() {
    let mut r = Random(SplitMix64(2027));
    for k in 0..1000 {
        let n = 1 + r.below(5);
        let ops = (0..1 + r.below(30)).map(|_| r.gate(n)).collect();
        let c = circuit(n, 0, ops);
        assert_equivalent(&c, &c.optimize(), &format!("circuit {k}"));
    }
}

// Circuits full of gates that commute and cancel, which the merging has to get right.
#[test]
fn a_thousand_clifford_like_circuits_keep_their_matrix() {
    use crate::Gate::*;
    let mut r = Random(SplitMix64(77));
    let (mut before, mut after) = (0, 0);
    for k in 0..1000 {
        let n = 2 + r.below(4);
        let ops: Vec<Op> = (0..60)
            .map(|_| {
                let a = r.below(n);
                let b = (a + 1 + r.below(n - 1)) % n;
                match r.below(12) {
                    0 => Op::Gate(H, a),
                    1 => Op::Gate(S, a),
                    2 => Op::Gate(T, a),
                    3 => Op::Gate(X, a),
                    4 => Op::Gate(Rz(0.3), a),
                    _ => Op::Cx(a, b),
                }
            })
            .collect();
        let c = circuit(n, 0, ops);
        let d = c.optimize();
        assert_equivalent(&c, &d, &format!("circuit {k}"));
        assert!(cx_count(&d.ops) <= cx_count(&c.ops));
        before += cx_count(&c.ops);
        after += cx_count(&d.ops);
    }
    assert!(after * 100 < before * 75, "{after} of {before}");
}

// Close to a pole, φ and λ mean little by themselves; their sum must still be exact.
#[test]
fn angles_are_exact_near_the_poles() {
    use math::{dagger, rotation};
    let z = [0.0, 0.0, 1.0];
    for base in [0.0, std::f64::consts::PI] {
        for tiny in [0.0, 1e-13, 3e-12, 1e-9, 1e-5, 0.3] {
            let u = mul(
                &rotation(z, 0.4),
                &mul(&rotation([0.0, 1.0, 0.0], base + tiny), &rotation(z, 0.9)),
            );
            let (theta, phi, lam) = lower::angles(&u);
            let v = mul(
                &rotation(z, phi),
                &mul(&rotation([0.0, 1.0, 0.0], theta), &rotation(z, lam)),
            );
            let d = mul(&dagger(&u), &v);
            let off = (d[0][0].re - d[1][1].re).hypot(d[0][0].im - d[1][1].im);
            assert!(
                off < 1e-12 && d[0][1].norm_sqr() < 1e-22,
                "{base} {tiny}: {off}"
            );
        }
    }
}

// Rounding errors may add up over a long circuit, but must not grow by a factor with each gate.
#[test]
fn a_long_circuit_stays_exact() {
    let mut r = Random(SplitMix64(5));
    let ops = (0..3000).map(|_| r.gate(4)).collect();
    let c = circuit(4, 0, ops);
    let d = distance(&c, &c.optimize());
    assert!(d < 1e-8, "{d}");
}

type State = Vec<crate::statevector::C>;

// Every way the measurements and resets of a circuit can turn out, as unnormalized states.
fn branches(ops: &[Op], n: usize, state: State, bits: usize, out: &mut Vec<(usize, State)>) {
    let Some((op, rest)) = ops.split_first() else {
        return out.push((bits, state));
    };
    let part = |q: usize, one: usize| -> State {
        let keep = |(i, &x)| {
            if (i >> q) & 1 == one {
                x
            } else {
                math::c(0.0, 0.0)
            }
        };
        state.iter().enumerate().map(keep).collect()
    };
    match op {
        Op::Measure { qubit, bit } => {
            for one in 0..2 {
                let bits = bits & !(1 << bit) | one << bit;
                branches(rest, n, part(*qubit, one), bits, out);
            }
        }
        Op::Reset(q) => {
            branches(rest, n, part(*q, 0), bits, out);
            let mut one = part(*q, 1);
            for i in 0..one.len() {
                if (i >> q) & 1 == 0 {
                    one.swap(i, i | 1 << q);
                }
            }
            branches(rest, n, one, bits, out);
        }
        Op::If { bit, value, body } => {
            let mut all = if ((bits >> bit) & 1 == 1) == *value {
                body.clone()
            } else {
                Vec::new()
            };
            all.extend_from_slice(rest);
            branches(&all, n, state, bits, out);
        }
        gate => {
            let u = unitary(std::slice::from_ref(gate), n);
            let mut next = vec![math::c(0.0, 0.0); state.len()];
            for (column, &x) in u.chunks(state.len()).zip(&state) {
                for (y, &a) in next.iter_mut().zip(column) {
                    *y = *y + a * x;
                }
            }
            branches(rest, n, next, bits, out);
        }
    }
}

// The density matrix for every value of the classical bits.
fn densities(c: &Circuit, start: &State) -> Vec<State> {
    let size = start.len();
    let mut out = vec![vec![math::c(0.0, 0.0); size * size]; 1 << c.n_bits];
    let mut all = Vec::new();
    branches(&c.ops, c.n_qubits, start.clone(), 0, &mut all);
    for (bits, s) in all {
        for (i, &x) in s.iter().enumerate() {
            for (j, &y) in s.iter().enumerate() {
                let at = &mut out[bits][i * size + j];
                *at = *at + x * math::conj(y);
            }
        }
    }
    out
}

#[test]
fn measured_circuits_keep_their_outcomes() {
    let mut r = Random(SplitMix64(808));
    for k in 0..1000 {
        let mut op = |depth: usize| match r.below(10) {
            0 | 1 => Op::Measure {
                qubit: r.below(3),
                bit: r.below(2),
            },
            2 if r.below(2) == 0 => Op::Reset(r.below(3)),
            3 | 4 if depth == 0 => Op::If {
                bit: r.below(2),
                value: r.below(2) == 0,
                body: (0..1 + r.below(3)).map(|_| r.gate(3)).collect(),
            },
            _ => r.gate(3),
        };
        let ops: Vec<Op> = (0..12).map(|_| op(0)).collect();
        // A state that no gate leaves alone.
        let start: State = unitary(&(0..8).map(|_| r.gate(3)).collect::<Vec<_>>(), 3)[..8].to_vec();
        let c = circuit(3, 2, ops);
        let d = c.optimize();
        for (x, y) in densities(&c, &start).iter().zip(densities(&d, &start)) {
            for (x, y) in x.iter().zip(y) {
                let off = (x.re - y.re).hypot(x.im - y.im);
                assert!(
                    off < 1e-8,
                    "circuit {k}: {off}\n{}\n{}",
                    c.to_qasm(),
                    d.to_qasm()
                );
            }
        }
    }
}

#[test]
fn gates_that_only_turn_a_measured_phase_are_dropped() {
    let mut c = Circuit::new();
    let (mut a, mut b) = (c.qubit(), c.qubit());
    c.h(&mut a);
    c.cx(&mut a, &mut b);
    c.rz(&mut b, 0.3);
    c.cx(&mut a, &mut b);
    c.measure(a);
    c.measure(b);
    assert_eq!(cx_count(&c.optimize().ops), 0);
}
