// Rewrites a circuit into an equivalent one with fewer two-qubit gates.

mod device;
mod items;
mod lower;
mod math;
mod place;
mod route;

pub use device::Device;

use crate::circuit::Op;
use crate::Circuit;
use items::{Block, Item};
use math::{hadamard, kak, mul, synthesize, Part, ID, M2, TINY_SUM};

impl Circuit {
    /// An equivalent circuit with fewer two-qubit gates, made of `cx` and one-qubit gates.
    ///
    /// Gates that cancel or add up are merged, also across gates that they commute with, and
    /// every run of gates on the same two qubits becomes at most three `cx`. The qubits and the
    /// classical bits keep their numbers; a global phase is lost.
    ///
    /// ```
    /// let mut c = qxide::Circuit::new();
    /// let (mut a, mut b) = (c.qubit(), c.qubit());
    /// c.cx(&mut a, &mut b);
    /// c.rz(&mut a, 0.5);
    /// c.cx(&mut a, &mut b);
    /// assert!(!c.optimize().to_qasm().contains("cx"));
    /// ```
    pub fn optimize(&self) -> Circuit {
        let items = items::from_ops(&self.ops, None);
        let items = items::simplify(items, self.n_qubits, self.n_bits);
        self.rebuilt(&items, self.n_qubits)
    }

    /// The circuit for a device where only some pairs of qubits are connected, with few `cx`.
    ///
    /// Every `cx` of the result acts on a connected pair. Program qubits move during the circuit;
    /// [`Compiled`] says where each one starts and ends. Measurements write to the same classical
    /// bits as before.
    ///
    /// Two-qubit rotations that are too small to matter on a device are left out: those by less
    /// than 7e-5, as long as their angles sum to at most 0.01, so that no state changes by more
    /// than 0.005. [`Circuit::optimize`] keeps them.
    ///
    /// ```
    /// use qxide::{Circuit, Device};
    /// let mut c = Circuit::new();
    /// let mut q: Vec<_> = (0..3).map(|_| c.qubit()).collect();
    /// let (a, rest) = q.split_at_mut(1);
    /// c.cx(&mut a[0], &mut rest[1]);
    /// let compiled = c.compile(&Device::line(3))?;
    /// assert_eq!(compiled.start.len(), 3);
    /// # Ok::<(), qxide::DeviceTooSmall>(())
    /// ```
    pub fn compile(&self, device: &Device) -> Result<Compiled, DeviceTooSmall> {
        self.compile_within(device, TINY_SUM)
    }

    fn compile_within(&self, device: &Device, tiny: f64) -> Result<Compiled, DeviceTooSmall> {
        let n = self.n_qubits;
        let part = device.largest_part();
        if part.len() < n {
            return Err(DeviceTooSmall {
                needed: n,
                connected: part.len(),
            });
        }
        // A swap in the program only changes which qubit is meant from there on.
        let mut labels: Vec<usize> = (0..n).collect();
        let items = items::from_ops(&self.ops, Some(&mut labels));
        let items = items::simplify(items, n, self.n_bits);
        let items = items::drop_tiny(items, tiny);
        let items = items::simplify(items, n, self.n_bits);
        let routed = route::route(&items, n, self.n_bits, device, &part);
        Ok(Compiled {
            circuit: self.rebuilt(&routed.items, device.num_qubits()),
            start: routed.start,
            end: labels.iter().map(|&w| routed.end[w]).collect(),
        })
    }

    fn rebuilt(&self, items: &[Item], qubits: usize) -> Circuit {
        let mut out = Circuit::new();
        out.grow(qubits);
        out.n_bits = self.n_bits;
        out.memory_limit = self.memory_limit;
        out.ops = to_ops(items, qubits);
        for op in &out.ops.clone() {
            out.join_groups(op);
        }
        out
    }
}

/// A circuit that [`Circuit::compile`] made for a device.
#[derive(Debug)]
pub struct Compiled {
    /// The circuit on the qubits of the device.
    pub circuit: Circuit,
    /// The device qubit on which each program qubit starts.
    pub start: Vec<usize>,
    /// The device qubit on which each program qubit ends.
    pub end: Vec<usize>,
}

/// The program needs more qubits than the device has connected with each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceTooSmall {
    pub needed: usize,
    pub connected: usize,
}

impl std::fmt::Display for DeviceTooSmall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let DeviceTooSmall { needed, connected } = self;
        write!(
            f,
            "the circuit has {needed} qubits, but the device has only {connected} connected ones"
        )
    }
}

impl std::error::Error for DeviceTooSmall {}

// Writes the items out as `cx` and one-qubit gates.
fn to_ops(items: &[Item], n: usize) -> Vec<Op> {
    let mut out = Vec::with_capacity(items.len() * 4);
    let mut wait: Vec<M2> = vec![ID; n];
    for item in items {
        match item {
            Item::One(q, u) => wait[*q] = mul(u, &wait[*q]),
            Item::Block(b) => write_block(b, &mut wait, &mut out),
            Item::Fixed(op) => {
                op.each_qubit(&mut |q| flush(q, &mut wait, &mut out));
                out.push(op.clone());
            }
            Item::Branch { bit, value, body } => {
                item.wires(n, &mut |w| {
                    if w < n {
                        flush(w, &mut wait, &mut out);
                    }
                });
                out.push(Op::If {
                    bit: *bit,
                    value: *value,
                    body: to_ops(body, n),
                });
            }
        }
    }
    for q in 0..n {
        flush(q, &mut wait, &mut out);
    }
    out
}

fn flush(q: usize, wait: &mut [M2], out: &mut Vec<Op>) {
    let u = std::mem::replace(&mut wait[q], ID);
    out.extend(named(q, &u));
}

fn write_block(b: &Block, wait: &mut [M2], out: &mut Vec<Op>) {
    let [p, q] = b.q;
    for part in synthesize(&kak(&b.u)) {
        match part {
            Part::One(k, u) => wait[b.q[k]] = mul(&u, &wait[b.q[k]]),
            Part::Cx => {
                flush(p, wait, out);
                flush(q, wait, out);
                out.push(Op::Cx(p, q));
            }
        }
    }
}

// The one-qubit gate `u` under its usual name, or none if it does nothing.
fn named(q: usize, u: &M2) -> Option<Op> {
    use crate::gates::Base;
    use crate::Gate;
    use std::f64::consts::{FRAC_PI_4, PI};
    let (theta, phi, lam) = lower::angles(u);
    let near = |a: f64, b: f64| (a - b).abs() < 1e-10;
    if theta == 0.0 {
        let eighths = lam / FRAC_PI_4;
        if near(eighths, eighths.round()) {
            return match (eighths.round() as i64).rem_euclid(8) {
                0 => None,
                1 => Some(Op::Gate(Gate::T, q)),
                2 => Some(Op::Gate(Gate::S, q)),
                4 => Some(Op::Gate(Gate::Z, q)),
                6 => Some(Op::Gate(Gate::Sdg, q)),
                7 => Some(Op::Gate(Gate::Tdg, q)),
                _ => Some(Op::Gate(Gate::Rz(lam), q)),
            };
        }
        return Some(Op::Gate(Gate::Rz(lam), q));
    }
    let h = mul(&math::dagger(&hadamard()), u);
    if theta == PI && near(lam.abs(), PI) {
        return Some(Op::Gate(Gate::X, q));
    }
    if lower::angles(&h) == (0.0, 0.0, 0.0)
        || near(theta, PI / 2.0) && near(phi, 0.0) && near(lam.abs(), PI)
    {
        return Some(Op::Gate(Gate::H, q));
    }
    Some(Op::matrix(Base::U(theta, phi, lam, 0.0), vec![], vec![q]))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
