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

fn devices() -> Vec<Device> {
    let ring = Device::new(6, (0..6).map(|q| (q, (q + 1) % 6)));
    let star = Device::new(5, (1..5).map(|q| (0, q)));
    vec![
        Device::line(5),
        Device::grid(2, 3),
        Device::all_to_all(5),
        ring,
        star,
    ]
}

fn assert_connected(ops: &[Op], device: &Device) {
    for op in ops {
        match op {
            Op::Cx(a, b) => assert!(device.connected(*a, *b), "cx {a}, {b}"),
            Op::If { body, .. } => assert_connected(body, device),
            Op::Ccx(..) => panic!("a ccx is left"),
            _ => {}
        }
    }
}

// The program with its qubits on the places where the compiled circuit starts and ends.
fn on_device(c: &Circuit, d: &Compiled, device: &Device) -> Circuit {
    let ops = c.ops.iter().map(|op| moved(op, &d.start)).collect();
    let mut want = circuit(device.num_qubits(), c.n_bits, ops);
    // Swaps that take every qubit from its start to its end.
    let mut at = d.start.clone();
    for q in 0..at.len() {
        let (from, to) = (at[q], d.end[q]);
        if from != to {
            let swap = Op::matrix(crate::gates::Base::Swap, vec![], vec![from, to]);
            want.ops.push(swap);
            for p in &mut at {
                *p = if *p == from {
                    to
                } else if *p == to {
                    from
                } else {
                    *p
                };
            }
        }
    }
    want
}

fn assert_compiled(c: &Circuit, d: &Compiled, device: &Device, what: &str) {
    assert_connected(&d.circuit.ops, device);
    let n = device.num_qubits();
    let want = on_device(c, d, device);
    // Device qubits without a program qubit are only moved around; compare from states where
    // they are 0, for every state of the program's qubits.
    let (x, y) = (unitary(&want.ops, n), unitary(&d.circuit.ops, n));
    let free: usize = (0..n)
        .filter(|p| !d.start.contains(p))
        .map(|p| 1 << p)
        .sum();
    let used: Vec<usize> = (0..1 << n).filter(|k| k & free == 0).collect();
    let part = |m: &State| -> State {
        used.iter()
            .flat_map(|k| m[k << n..(k + 1) << n].to_vec())
            .collect()
    };
    assert!(
        crate::unitary::relative_phase(&part(&x), &part(&y)).is_some(),
        "{what}\n{}",
        c.to_qasm()
    );
}

fn moved(op: &Op, to: &[usize]) -> Op {
    let all = |v: &[usize]| v.iter().map(|&q| to[q]).collect();
    match op {
        Op::Gate(g, q) => Op::Gate(*g, to[*q]),
        Op::Cx(a, b) => Op::Cx(to[*a], to[*b]),
        Op::Ccx(a, b, t) => Op::Ccx(to[*a], to[*b], to[*t]),
        Op::Matrix(m) => Op::matrix(m.base, all(&m.controls), all(&m.targets)),
        Op::Measure { qubit, bit } => Op::Measure {
            qubit: to[*qubit],
            bit: *bit,
        },
        Op::Reset(q) => Op::Reset(to[*q]),
        Op::If { bit, value, body } => Op::If {
            bit: *bit,
            value: *value,
            body: body.iter().map(|op| moved(op, to)).collect(),
        },
    }
}

#[test]
fn a_thousand_circuits_keep_their_matrix_on_a_device() {
    let mut r = Random(SplitMix64(4711));
    let devices = devices();
    for k in 0..1000 {
        let device = &devices[k % devices.len()];
        let n = 1 + r.below(5);
        let ops = (0..1 + r.below(25)).map(|_| r.gate(n)).collect();
        let c = circuit(n, 0, ops);
        let d = c.compile_within(device, 0.0).unwrap();
        assert_compiled(&c, &d, device, &format!("circuit {k}"));
    }
}

#[test]
fn a_device_without_enough_connected_qubits_is_an_error() {
    let c = circuit(3, 0, vec![Op::Cx(0, 2)]);
    let split = Device::new(4, [(0, 1), (2, 3)]);
    let e = c.compile(&split).unwrap_err();
    assert_eq!((e.needed, e.connected), (3, 2));
}
// The connections of current IBM devices: rows of qubits, joined by single qubits between them.
fn heavy_hex(rows: usize, columns: usize) -> Device {
    let mut pairs = Vec::new();
    let mut joint = rows * columns;
    for row in 0..rows {
        let at = |c: usize| row * columns + c;
        pairs.extend((1..columns).map(|c| (at(c - 1), at(c))));
        if row + 1 < rows {
            for c in (row % 2 * 2..columns).step_by(4) {
                pairs.extend([(at(c), joint), (joint, at(c) + columns)]);
                joint += 1;
            }
        }
    }
    Device::new(joint, pairs)
}

#[test]
fn long_paths_and_rings_are_found_on_a_device() {
    let device = heavy_hex(7, 15);
    let part = device.largest_part();
    let row = |p: &[usize]| p.windows(2).all(|w| device.connected(w[0], w[1]));
    for seed in 0..4 {
        let path = place::long_path(&device, &part, &mut SplitMix64(seed));
        assert!(
            row(&path) && path.len() >= 95,
            "{} of {}",
            path.len(),
            part.len()
        );
        let ring = place::ring_of(100, &device, &part, &mut SplitMix64(seed)).unwrap();
        assert!(ring.len() == 100 && row(&ring) && device.connected(ring[0], ring[99]));
        let mut own = ring.clone();
        own.sort_unstable();
        own.dedup();
        assert_eq!(own.len(), 100);
    }
}

#[test]
fn rotations_too_small_for_a_device_are_left_out() {
    let ops = vec![
        Op::Gate(crate::Gate::H, 0),
        Op::matrix(crate::gates::Base::Rzz(5e-5), vec![], vec![0, 1]),
    ];
    let c = circuit(2, 0, ops);
    assert_eq!(cx_count(&c.optimize().ops), 2);
    assert_eq!(
        cx_count(&c.compile(&Device::line(2)).unwrap().circuit.ops),
        0
    );
}

#[test]
fn deeply_nested_branches_take_linear_time() {
    let mut op = Op::Cx(0, 1);
    for bit in 0..60 {
        op = Op::If {
            bit,
            value: bit % 2 == 0,
            body: vec![op],
        };
    }
    let c = circuit(3, 60, vec![op]);
    assert_eq!(c.compile(&Device::line(3)).unwrap().circuit.ops.len(), 1);
}

// Small steps add up, whether they meet directly or with other gates in between.
#[test]
fn many_small_rotations_are_not_lost() {
    let step = || Op::matrix(crate::gates::Base::Rzz(5e-5), vec![], vec![0, 1]);
    for between in [None, Some(Op::Gate(crate::Gate::Rx(5e-5), 0))] {
        let ops = (0..2000)
            .flat_map(|_| [Some(step()), between.clone()])
            .flatten();
        let c = circuit(2, 0, ops.collect());
        let d = c.compile(&Device::line(2)).unwrap();
        let off = distance(&c, &circuit(2, 0, d.circuit.ops));
        assert!(off < 0.006, "{off}");
    }
}

#[test]
fn measured_circuits_keep_their_outcomes_on_a_device() {
    let mut r = Random(SplitMix64(909));
    let devices = [
        Device::line(4),
        Device::new(4, (1..4).map(|q| (0, q))),
        Device::grid(2, 2),
    ];
    let mut moves = 0;
    for k in 0..1000 {
        let device = &devices[k % devices.len()];
        let ops: Vec<Op> = (0..12)
            .map(|_| match r.below(10) {
                0 | 1 => Op::Measure {
                    qubit: r.below(3),
                    bit: r.below(2),
                },
                2 if r.below(2) == 0 => Op::Reset(r.below(3)),
                3 | 4 => Op::If {
                    bit: r.below(2),
                    value: r.below(2) == 0,
                    body: (0..1 + r.below(3)).map(|_| r.gate(3)).collect(),
                },
                _ => r.gate(3),
            })
            .collect();
        let before: Vec<Op> = (0..6).map(|_| r.gate(3)).collect();
        let c = circuit(3, 2, ops);
        let d = c.compile_within(device, 0.0).unwrap();
        assert_connected(&d.circuit.ops, device);
        moves += usize::from(d.start != d.end);
        // The state before the circuit, on the places where the qubits start.
        let before: Vec<Op> = before.iter().map(|op| moved(op, &d.start)).collect();
        let start: State = unitary(&before, 4)[..16].to_vec();
        let want = on_device(&c, &d, device);
        for (x, y) in densities(&want, &start)
            .iter()
            .zip(densities(&d.circuit, &start))
        {
            for (x, y) in x.iter().zip(y) {
                let off = (x.re - y.re).hypot(x.im - y.im);
                assert!(off < 1e-8, "circuit {k}: {off}\n{}", c.to_qasm());
            }
        }
    }
    assert!(moves > 200, "{moves}");
}

// Steps on different pairs that cannot be merged are left out only up to a total.
#[test]
fn rotations_left_out_have_a_total() {
    let mut ops = Vec::new();
    for _ in 0..500 {
        for (a, b) in [(0, 1), (1, 2), (0, 2)] {
            ops.push(Op::matrix(
                crate::gates::Base::Rzz(6e-5),
                vec![],
                vec![a, b],
            ));
            ops.push(Op::matrix(
                crate::gates::Base::Rxx(6e-5),
                vec![],
                vec![b, a],
            ));
        }
    }
    let c = circuit(3, 0, ops);
    let d = c.compile(&Device::all_to_all(3)).unwrap();
    let want = on_device(&c, &d, &Device::all_to_all(3));
    let off = distance(&want, &d.circuit);
    assert!(off < 0.006, "{off}");
}
