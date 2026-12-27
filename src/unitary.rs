// The matrix of a small circuit, computed directly from the matrices of its gates. The OpenQASM
// reader uses it to recognize definitions of standard gates, and the tests of every rewriting pass
// to compare circuits. It shares no code with the simulators, so each checks the other.

use crate::circuit::Op;
use crate::gates::Base;
use crate::statevector::C;
use crate::Gate;

/// The matrix of `ops` on `n` qubits, column by column: entries `k * 2^n ..` are what the circuit
/// makes of the basis state `k`. `ops` must hold gates only.
pub(crate) fn unitary(ops: &[Op], n: usize) -> Vec<C> {
    let dim = 1usize << n;
    let mut m = vec![C::ZERO; dim * dim];
    for k in 0..dim {
        m[k * dim + k] = C::ONE;
    }
    for op in ops {
        apply(op, &mut m);
    }
    m
}

// `m` is read as states side by side, so the qubits of `op` are the low bits of an index.
fn apply(op: &Op, m: &mut [C]) {
    let (base, controls, targets) = match op {
        Op::Gate(g, q) => (Base::One(*g), vec![], vec![*q]),
        Op::Cx(c, t) => (Base::One(Gate::X), vec![*c], vec![*t]),
        Op::Ccx(a, b, t) => (Base::One(Gate::X), vec![*a, *b], vec![*t]),
        Op::Matrix(m) => (m.base, m.controls.clone(), m.targets.clone()),
        Op::Measure { .. } | Op::Reset(_) | Op::If { .. } => panic!("{op:?} has no matrix"),
    };
    let gate = base.matrix();
    let on: usize = controls.iter().map(|q| 1 << q).sum();
    let mask: usize = targets.iter().map(|q| 1 << q).sum();
    let dim = 1 << targets.len();
    let place = |k: usize| -> usize {
        let bits = targets.iter().enumerate();
        bits.map(|(j, q)| (k >> j & 1) << q).sum()
    };
    let places: Vec<usize> = (0..dim).map(place).collect();
    let mut old = vec![C::ZERO; dim];
    for i in (0..m.len()).filter(|i| i & on == on && i & mask == 0) {
        for (o, p) in old.iter_mut().zip(&places) {
            *o = m[i | p];
        }
        for (row, p) in places.iter().enumerate() {
            let entries = gate[row * dim..].iter().zip(&old);
            m[i | p] = entries.fold(C::ZERO, |sum, (&g, &v)| sum + g * v);
        }
    }
}

/// Whether two matrices are equal, global phase included.
pub(crate) fn same(a: &[C], b: &[C]) -> bool {
    let close = |(x, y): (&C, &C)| (x.re - y.re).hypot(x.im - y.im) < 1e-9;
    a.len() == b.len() && a.iter().zip(b).all(close)
}

/// The phase that `b` has relative to `a`, if that is all that sets them apart.
#[cfg(test)]
pub(crate) fn relative_phase(a: &[C], b: &[C]) -> Option<f64> {
    // The trace of a†b points in the direction of the phase, and is longest for equal matrices.
    let conj = |c: &C| C {
        re: c.re,
        im: -c.im,
    };
    let trace = a
        .iter()
        .zip(b)
        .fold(C::ZERO, |sum, (x, &y)| sum + conj(x) * y);
    let phase = trace.im.atan2(trace.re);
    let turned: Vec<C> = a.iter().map(|&x| x * C::cis(phase)).collect();
    same(&turned, b).then_some(phase)
}
