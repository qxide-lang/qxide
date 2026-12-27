// Takes every gate apart into one-qubit gates and pair rotations, exact up to a global phase.

use super::math::*;
use crate::circuit::Op;
use crate::gates::{Base, MatrixOp};
use crate::statevector::C;
use crate::unitary::unitary;
use crate::Gate;
use std::f64::consts::FRAC_PI_2;

pub(super) const X: V3 = [1.0, 0.0, 0.0];
pub(super) const Z: V3 = [0.0, 0.0, 1.0];

/// What gates are made of.
#[derive(Debug, Clone, Copy)]
pub(super) enum Piece {
    One(usize, M2),
    // exp(-iθ/2 (m·σ)⊗(n·σ)) on two qubits.
    Turn([usize; 2], [V3; 2], f64),
    Two([usize; 2], M4),
    Swap(usize, usize),
}

/// The pieces of a gate, in order of time.
pub(super) fn lower(op: &Op, out: &mut Vec<Piece>) {
    match op {
        Op::Gate(g, q) => out.push(Piece::One(*q, two(Base::One(*g)))),
        Op::Cx(c, t) => cx(*c, *t, out),
        Op::Ccx(a, b, t) => controlled(&[*a, *b], *t, &two(Base::One(Gate::X)), out),
        Op::Matrix(m) => matrix(m, out),
        Op::Measure { .. } | Op::Reset(_) | Op::If { .. } => unreachable!("not a gate"),
    }
}

fn two(b: Base) -> M2 {
    let m = b.matrix();
    [[m[0], m[1]], [m[2], m[3]]]
}

fn cx(c: usize, t: usize, out: &mut Vec<Piece>) {
    out.push(Piece::Turn([c, t], [Z, X], -FRAC_PI_2));
    out.push(Piece::One(c, rotation(Z, FRAC_PI_2)));
    out.push(Piece::One(t, rotation(X, FRAC_PI_2)));
}

fn matrix(m: &MatrixOp, out: &mut Vec<Piece>) {
    let (by, t) = (&m.controls[..], &m.targets[..]);
    match (m.base, t) {
        (Base::GPhase(_), _) | (Base::Id, _) => {}
        (base, &[t]) if by.is_empty() => out.push(Piece::One(t, two(base))),
        (base, &[t]) => controlled(by, t, &two(base), out),
        (Base::Swap, &[a, b]) if by.is_empty() => out.push(Piece::Swap(a, b)),
        (Base::Swap, &[a, b]) => {
            cx(b, a, out);
            let all = [by, &[a]].concat();
            controlled(&all, b, &two(Base::One(Gate::X)), out);
            cx(b, a, out);
        }
        (base, &[a, b]) if by.is_empty() => {
            let m = base.matrix();
            let mut u = [[C::ZERO; 4]; 4];
            for (row, values) in u.iter_mut().zip(m.chunks(4)) {
                row.copy_from_slice(values);
            }
            out.push(Piece::Two([a, b], u));
        }
        (Base::Rccx | Base::Rcccx | Base::Rcccxdg, _) if by.is_empty() => {
            for op in relative_phase_toffoli(m.base, t) {
                lower(&op, out);
            }
        }
        _ => {
            // Control every step of the gate, and the phase that the steps leave out.
            let n = t.len();
            let local: Vec<usize> = (0..n).collect();
            let steps = steps(m.base, &local);
            let made = unitary(&steps, n);
            let want = unitary(&[Op::matrix(m.base, vec![], local)], n);
            let k =
                (0..made.len()).max_by(|&i, &j| want[i].norm_sqr().total_cmp(&want[j].norm_sqr()));
            let k = k.expect("a matrix has entries");
            let phase = want[k] * conj(made[k]);
            for op in steps {
                let op = op.on(t).controlled(by);
                lower(&op, out);
            }
            phase_on(by, phase.im.atan2(phase.re), out);
        }
    }
}

impl Op {
    // The gate with qubit k replaced by `to[k]`.
    fn on(self, to: &[usize]) -> Op {
        let all = |v: Vec<usize>| v.into_iter().map(|q| to[q]).collect();
        match self {
            Op::Gate(g, q) => Op::Gate(g, to[q]),
            Op::Cx(a, b) => Op::Cx(to[a], to[b]),
            Op::Ccx(a, b, t) => Op::Ccx(to[a], to[b], to[t]),
            Op::Matrix(m) => Op::matrix(m.base, all(m.controls), all(m.targets)),
            other => other,
        }
    }
}

// The gate as one-qubit gates and CX, up to a global phase.
fn steps(base: Base, t: &[usize]) -> Vec<Op> {
    if let &[a, b] = t {
        let m = base.matrix();
        let mut u = [[C::ZERO; 4]; 4];
        for (row, values) in u.iter_mut().zip(m.chunks(4)) {
            row.copy_from_slice(values);
        }
        let parts = synthesize(&kak(&u, EPS));
        return parts
            .into_iter()
            .map(|p| match p {
                Part::One(k, u) => one_qubit([a, b][k], &u),
                Part::Cx => Op::Cx(a, b),
            })
            .collect();
    }
    relative_phase_toffoli(base, t)
}

fn relative_phase_toffoli(base: Base, t: &[usize]) -> Vec<Op> {
    let last = t[t.len() - 1];
    let g = |g| Op::Gate(g, last);
    let x = |c: usize| Op::Cx(t[c], last);
    let (h, t, tdg) = (g(Gate::H), g(Gate::T), g(Gate::Tdg));
    let ops = match base {
        Base::Rccx => vec![
            h.clone(),
            t.clone(),
            x(1),
            tdg.clone(),
            x(0),
            t,
            x(1),
            tdg,
            h,
        ],
        _ => vec![
            h.clone(),
            t.clone(),
            x(2),
            tdg.clone(),
            h.clone(),
            x(0),
            t.clone(),
            x(1),
            tdg.clone(),
            x(0),
            t.clone(),
            x(1),
            tdg.clone(),
            h.clone(),
            t,
            x(2),
            tdg,
            h,
        ],
    };
    if base == Base::Rcccxdg {
        crate::gates::inverse(ops)
    } else {
        ops
    }
}

/// `u` as one operation, up to a global phase.
pub(super) fn one_qubit(q: usize, u: &M2) -> Op {
    let (theta, phi, lam) = angles(u);
    Op::matrix(Base::U(theta, phi, lam, 0.0), vec![], vec![q])
}

/// θ, φ and λ of `u` as `U(θ, φ, λ)`, up to a global phase.
pub(super) fn angles(u: &M2) -> (f64, f64, f64) {
    let size = |z: C| z.re.hypot(z.im);
    let arg = |z: C| z.im.atan2(z.re);
    let theta = 2.0 * size(u[1][0]).atan2(size(u[0][0]));
    if size(u[1][0]) < 1e-12 {
        return (0.0, 0.0, arg(u[1][1] * conj(u[0][0])));
    }
    if size(u[0][0]) < 1e-12 {
        return (
            std::f64::consts::PI,
            0.0,
            arg(c(-1.0, 0.0) * u[0][1] * conj(u[1][0])),
        );
    }
    // Near a pole φ and λ are only known through their sum or difference, so one of them is taken
    // from that and not from entries that are almost 0.
    let phi = arg(u[1][0] * conj(u[0][0]));
    let lam = if size(u[0][0]) > size(u[1][0]) {
        arg(u[1][1] * conj(u[0][0])) - phi
    } else {
        arg(c(-1.0, 0.0) * u[0][1] * conj(u[1][0])) + phi
    };
    let turns = (lam / std::f64::consts::TAU).round();
    (theta, phi, lam - turns * std::f64::consts::TAU)
}

// `u` on `t` where all of `by` are 1.
fn controlled(by: &[usize], t: usize, u: &M2, out: &mut Vec<Piece>) {
    // u = e^{ia} · exp(-iθ/2 n·σ).
    let det = u[0][0] * u[1][1] + c(-1.0, 0.0) * u[0][1] * u[1][0];
    let a = det.im.atan2(det.re) / 2.0;
    let v = u.map(|row| row.map(|z| z * C::cis(-a)));
    let n = [
        -(v[0][1].im + v[1][0].im) / 2.0,
        (v[1][0].re - v[0][1].re) / 2.0,
        (v[1][1].im - v[0][0].im) / 2.0,
    ];
    let sin = dot(n, n).sqrt();
    let theta = 2.0 * sin.atan2((v[0][0].re + v[1][1].re) / 2.0);
    if sin < 1e-12 {
        // A phase and nothing else; the cosine is 1 or -1.
        return phase_on(by, a + theta / 2.0, out);
    }
    let n = n.map(|x| x / sin);
    if let &[control] = by {
        out.push(Piece::Turn([control, t], [Z, n], -theta / 2.0));
        out.push(Piece::One(t, rotation(n, theta / 2.0)));
        return phase_on(by, a, out);
    }
    // In the basis where n is Z, the gate is a phase on `t` and one on the controls.
    let w = to_z(n);
    out.push(Piece::One(t, w));
    let all = [by, &[t]].concat();
    phase_on(&all, theta, out);
    out.push(Piece::One(t, dagger(&w)));
    phase_on(by, a - theta / 2.0, out);
}

// A gate w with w·(n·σ)·w† = Z.
fn to_z(n: V3) -> M2 {
    let cross = [n[1], -n[0], 0.0];
    let len = dot(cross, cross).sqrt();
    if len < 1e-12 {
        return if n[2] > 0.0 {
            ID
        } else {
            rotation(X, std::f64::consts::PI)
        };
    }
    rotation(cross.map(|x| x / len), len.atan2(n[2]))
}

// e^{ia} on the state where all of `qubits` are 1.
fn phase_on(qubits: &[usize], a: f64, out: &mut Vec<Piece>) {
    let p = |q: usize, a: f64| Piece::One(q, rotation(Z, a));
    match *qubits {
        [] => {}
        _ if a == 0.0 => {}
        [q] => out.push(p(q, a)),
        [q, r] => {
            out.extend([p(q, a / 2.0), p(r, a / 2.0)]);
            out.push(Piece::Turn([q, r], [Z, Z], -a / 2.0));
        }
        // The product of n bits is a sum over the parities of their subsets. For each qubit, the
        // parities in which it comes last are visited in an order that changes one bit at a time.
        _ if qubits.len() <= 6 => {
            let part = a / f64::from(1u32 << (qubits.len() - 1));
            for (j, &last) in qubits.iter().enumerate() {
                for k in 0..1usize << j {
                    let set = k ^ (k >> 1);
                    let sign = if set.count_ones() % 2 == 0 { 1.0 } else { -1.0 };
                    out.push(p(last, sign * part));
                    if j > 0 {
                        let next = k + 1;
                        let bit = (next.trailing_zeros() as usize).min(j - 1);
                        cx(qubits[bit], last, out);
                    }
                }
            }
        }
        [ref rest @ .., q, r] => {
            let flip = |out: &mut Vec<Piece>| controlled(rest, q, &two(Base::One(Gate::X)), out);
            phase_on(&[q, r], a / 2.0, out);
            flip(out);
            phase_on(&[q, r], -a / 2.0, out);
            flip(out);
            phase_on(&[rest, &[r]].concat(), a / 2.0, out);
        }
    }
}
