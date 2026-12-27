// Circuits: qubits, bits, registers, the recorded operations (`Op`) and the methods that record
// them. qasm.rs writes a circuit as OpenQASM 3, sim.rs runs it.

use crate::gates::MatrixOp;
use crate::{groups, DEFAULT_MEMORY_LIMIT};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_CIRCUIT_ID: AtomicUsize = AtomicUsize::new(0);

/// A single qubit in a circuit. Cannot be copied.
#[derive(Debug)]
pub struct Qubit {
    pub(crate) circuit: usize,
    pub(crate) index: usize,
}

/// A classical bit slot that stores a measurement outcome. Because it holds classical information, it can be freely copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bit {
    pub(crate) circuit: usize,
    pub(crate) index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Gate {
    H,
    X,
    Z,
    S,
    T,
    Sdg,
    Tdg,
    Rx(f64),
    Ry(f64),
    Rz(f64),
}

impl Gate {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Gate::H => "h",
            Gate::X => "x",
            Gate::Z => "z",
            Gate::S => "s",
            Gate::T => "t",
            Gate::Sdg => "sdg",
            Gate::Tdg => "tdg",
            Gate::Rx(_) => "rx",
            Gate::Ry(_) => "ry",
            Gate::Rz(_) => "rz",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Op {
    Gate(Gate, usize),
    Cx(usize, usize),
    Ccx(usize, usize, usize),
    // Every other gate (gates.rs).
    Matrix(Box<MatrixOp>),
    Measure {
        qubit: usize,
        bit: usize,
    },
    Reset(usize),
    If {
        bit: usize,
        value: bool,
        body: Vec<Op>,
    },
}

/// A circuit that records quantum operations in sequence.
#[derive(Debug)]
pub struct Circuit {
    pub(crate) id: usize,
    pub(crate) n_qubits: usize,
    pub(crate) n_bits: usize,
    pub(crate) ops: Vec<Op>,
    // Physical slots freed by measurement; reused (after a reset) by the next `qubit()`.
    pub(crate) free: std::collections::VecDeque<usize>,
    // Nesting level of `if_one`/`if_zero` bodies currently being recorded.
    pub(crate) depth: usize,
    // Nesting level of `adjoint`/`control` bodies currently being recorded.
    pub(crate) reversible: usize,
    pub(crate) memory_limit: u64,
    pub(crate) groups: groups::Groups,
    // Per slot: how many open `with_ancilla` scopes restrict it to control/diagonal use.
    pub(crate) locked: Vec<u32>,
}

impl Default for Circuit {
    fn default() -> Self {
        Self::new()
    }
}

impl Circuit {
    pub fn new() -> Self {
        Self {
            id: NEXT_CIRCUIT_ID.fetch_add(1, Ordering::Relaxed),
            n_qubits: 0,
            n_bits: 0,
            ops: Vec::new(),
            free: std::collections::VecDeque::new(),
            depth: 0,
            reversible: 0,
            memory_limit: DEFAULT_MEMORY_LIMIT,
            groups: groups::Groups::default(),
            locked: Vec::new(),
        }
    }

    /// Creates a new qubit in the |0⟩ state.
    pub fn qubit(&mut self) -> Qubit {
        self.assert_reversible("taking a new qubit");
        // Inside a branch the reset would be conditional, so only reuse slots at top level.
        let reuse = if self.depth == 0 {
            self.free.pop_front()
        } else {
            None
        };
        let index = match reuse {
            Some(i) => {
                self.ops.push(Op::Reset(i));
                i
            }
            None => {
                self.n_qubits += 1;
                self.groups.add_slot();
                self.locked.push(0);
                self.n_qubits - 1
            }
        };
        Qubit {
            circuit: self.id,
            index,
        }
    }

    /// How many qubits the circuit uses, counting a slot that is reused only once.
    pub fn num_qubits(&self) -> usize {
        self.n_qubits
    }

    /// Every classical bit of the circuit, in the order of the register `c` in its OpenQASM.
    pub fn bits(&self) -> BitReg {
        let circuit = self.id;
        let bits = (0..self.n_bits).map(|index| Bit { circuit, index });
        BitReg {
            bits: bits.collect(),
        }
    }

    // Slots for `n` qubits in all, for circuits that are not recorded through `Qubit`s.
    pub(crate) fn grow(&mut self, n: usize) {
        while self.n_qubits < n {
            self.n_qubits += 1;
            self.groups.add_slot();
            self.locked.push(0);
        }
    }

    // The entanglement groups after `op` at top level.
    pub(crate) fn join_groups(&mut self, op: &Op) {
        match op {
            Op::Measure { qubit, .. } | Op::Reset(qubit) => self.groups.detach(*qubit),
            Op::If { body, .. } => {
                for op in body {
                    if !matches!(op, Op::Reset(_)) {
                        self.join_groups(op);
                    }
                }
            }
            _ => {
                let mut first = None;
                op.each_qubit(&mut |q| self.groups.union(*first.get_or_insert(q), q));
            }
        }
    }

    pub(crate) fn own(&self, q: &Qubit) -> usize {
        // Catch the one mistake the type system cannot prevent (a qubit from another circuit) at runtime.
        assert_eq!(q.circuit, self.id, "used a qubit from another circuit");
        q.index
    }

    pub(crate) fn gate(&mut self, g: Gate, q: &mut Qubit) {
        let i = self.own(q);
        self.push_gate(g, i);
    }

    pub(crate) fn push_gate(&mut self, g: Gate, i: usize) {
        // Diagonal gates keep the computational-basis value, so they are fine on locked slots.
        if !g.is_diagonal() {
            self.check_unlocked(i);
        }
        self.ops.push(Op::Gate(g, i));
    }

    // Runtime half of the `with_ancilla` contract; catches what interior mutability lets past the borrow checker.
    pub(crate) fn check_unlocked(&self, slot: usize) {
        assert!(self.locked[slot] == 0, "in the apply phase of with_ancilla, qubits used by compute cannot be used in operations other than control or diagonal phase gates");
    }

    /// Hadamard gate: puts |0⟩ into a superposition of |0⟩ and |1⟩.
    pub fn h(&mut self, q: &mut Qubit) {
        self.gate(Gate::H, q);
    }

    /// Pauli X (quantum NOT).
    pub fn x(&mut self, q: &mut Qubit) {
        self.gate(Gate::X, q);
    }

    /// Pauli Z (phase flip).
    pub fn z(&mut self, q: &mut Qubit) {
        self.gate(Gate::Z, q);
    }

    /// S gate: square root of Z, applying a phase of i to |1⟩ (equivalent to P(π/2)).
    pub fn s(&mut self, q: &mut Qubit) {
        self.gate(Gate::S, q);
    }

    /// T gate: square root of S, applying a phase of e^{iπ/4} to |1⟩.
    pub fn t(&mut self, q: &mut Qubit) {
        self.gate(Gate::T, q);
    }

    /// S† (S-dagger) gate: inverse of S and OpenQASM 3 `sdg`, applying a phase of -i to |1⟩ (equivalent to P(-π/2)).
    pub fn sdg(&mut self, q: &mut Qubit) {
        self.gate(Gate::Sdg, q);
    }

    /// T† (T-dagger) gate: inverse of T and OpenQASM 3 `tdg`, applying a phase of e^{-iπ/4} to |1⟩.
    pub fn tdg(&mut self, q: &mut Qubit) {
        self.gate(Gate::Tdg, q);
    }

    /// Rotates around the X axis by `theta` radians (exp(-iθX/2), equivalent to OpenQASM 3 `rx`).
    ///
    /// # Panics
    ///
    /// Panics if `theta` is NaN or infinite, since such an angle would make the simulated state NaN and cannot be written as OpenQASM.
    pub fn rx(&mut self, q: &mut Qubit, theta: f64) {
        check_angle("rx", theta);
        self.gate(Gate::Rx(theta), q);
    }

    /// Rotates around the Y axis by `theta` radians (exp(-iθY/2)).
    ///
    /// # Panics
    ///
    /// Panics if `theta` is NaN or infinite, since such an angle would make the simulated state NaN and cannot be written as OpenQASM.
    pub fn ry(&mut self, q: &mut Qubit, theta: f64) {
        check_angle("ry", theta);
        self.gate(Gate::Ry(theta), q);
    }

    /// Rotates around the Z axis by `theta` radians (exp(-iθZ/2)), changing only the phase.
    ///
    /// # Panics
    ///
    /// Panics if `theta` is NaN or infinite, since such an angle would make the simulated state NaN and cannot be written as OpenQASM.
    pub fn rz(&mut self, q: &mut Qubit, theta: f64) {
        check_angle("rz", theta);
        self.gate(Gate::Rz(theta), q);
    }

    /// Controlled NOT: flips target if control is |1⟩.
    /// Because both arguments are `&mut`, the same qubit cannot be passed for both.
    pub fn cx(&mut self, control: &mut Qubit, target: &mut Qubit) {
        let (c, t) = (self.own(control), self.own(target));
        self.push_cx(c, t);
    }

    pub(crate) fn push_cx(&mut self, c: usize, t: usize) {
        self.check_unlocked(t);
        self.groups.union(c, t);
        self.ops.push(Op::Cx(c, t));
    }

    /// Toffoli (CCX, OpenQASM 3 `ccx`): flips `target` only when both control qubits are |1⟩. All three arguments are `&mut`, so passing the same qubit more than once is a compile error; as a non-Clifford gate, it is rejected by the stabilizer backend.
    pub fn ccx(&mut self, control1: &mut Qubit, control2: &mut Qubit, target: &mut Qubit) {
        let (a, b, t) = (self.own(control1), self.own(control2), self.own(target));
        self.push_ccx(a, b, t);
    }

    /// Same gate as `ccx`, but takes the control qubits by shared reference (`&Qubit`), so it can also be used with ancilla or input qubits borrowed as `&Qubit`, such as during the apply phase of `with_ancilla`.
    /// Because shared references can alias, this panics if the same qubit is passed for both control qubits.
    pub fn ccx_ctrl(&mut self, control1: &Qubit, control2: &Qubit, target: &mut Qubit) {
        let (a, b, t) = (self.own(control1), self.own(control2), self.own(target));
        check_distinct_controls(a, b);
        self.push_ccx(a, b, t);
    }

    pub(crate) fn push_ccx(&mut self, a: usize, b: usize, t: usize) {
        self.check_unlocked(t);
        self.groups.union(a, t);
        self.groups.union(b, t);
        self.ops.push(Op::Ccx(a, b, t));
    }

    /// Returns whether two qubits may be entangled, based on entanglement groups tracked at runtime with union-find.
    /// Every `cx`, including those inside `if_one` or `if_zero` bodies, transitively merges the two qubits' groups; measurement and top-level `reset` detach only that qubit while keeping the rest intact, whereas a `reset` inside a branch body may not execute and does not detach it.
    /// The result is a conservative over-approximation: `false` guarantees an unentangled product state, while `true` only means they may be entangled (including cases like a `cx` whose control qubit is `|0⟩`); passing the same qubit twice returns `true`.
    /// Panics if either qubit belongs to a different circuit.
    pub fn may_be_entangled(&self, a: &Qubit, b: &Qubit) -> bool {
        self.groups.same(self.own(a), self.own(b))
    }

    /// Measures the qubit. The qubit is consumed here, leaving a bit referencing the measurement result slot.
    pub fn measure(&mut self, q: Qubit) -> Bit {
        let i = self.own(&q);
        self.check_unlocked(i);
        self.assert_reversible("a measurement");
        // A conditional measurement would leave its bit undefined on the untaken path.
        assert!(
            self.depth == 0,
            "measurement inside a conditional branch is not supported; measure outside the branch instead"
        );
        let b = Bit {
            circuit: self.id,
            index: self.n_bits,
        };
        self.n_bits += 1;
        self.ops.push(Op::Measure {
            qubit: i,
            bit: b.index,
        });
        self.release_clean(i);
        b
    }

    // Returns a slot whose qubit is gone (measured or uncomputed) to the reuse pool.
    pub(crate) fn release_clean(&mut self, slot: usize) {
        self.free.push_back(slot);
        self.groups.detach(slot);
    }

    /// Allocates a register (`QReg`) of `n` new qubits initialized to |0⟩ at once.
    pub fn qreg(&mut self, n: usize) -> QReg {
        QReg {
            qubits: (0..n).map(|_| self.qubit()).collect(),
        }
    }

    /// Measures and consumes all qubits in the register, returning a `BitReg` of result bits in the same order.
    pub fn measure_reg(&mut self, reg: QReg) -> BitReg {
        BitReg {
            bits: reg.into_iter().map(|q| self.measure(q)).collect(),
        }
    }

    /// Resets a qubit to |0⟩ mid-circuit for reuse without consuming it, unlike `measure`. `qubit()` also automatically resets and reuses previously measured slots.
    pub fn reset(&mut self, q: &mut Qubit) {
        let i = self.own(q);
        self.check_unlocked(i);
        self.assert_reversible("`reset`");
        self.ops.push(Op::Reset(i));
        // A reset inside a branch body may not run, so it cannot break any correlation.
        if self.depth == 0 {
            self.groups.detach(i);
        }
    }

    /// Classical feed-forward (quantum-classical coupling) that executes `body` only when the measured bit is 1. `measure` cannot be used inside it.
    pub fn if_one(&mut self, b: Bit, body: impl FnOnce(&mut Circuit)) {
        self.branch(b, true, body);
    }

    /// Executes the operations in `body` only when the measured bit is 0.
    pub fn if_zero(&mut self, b: Bit, body: impl FnOnce(&mut Circuit)) {
        self.branch(b, false, body);
    }

    pub(crate) fn branch(&mut self, b: Bit, value: bool, body: impl FnOnce(&mut Circuit)) {
        check_bit(self.id, b);
        // Record the body into a fresh op list, then splice it in as one conditional op.
        let outer = std::mem::take(&mut self.ops);
        self.depth += 1;
        body(self);
        self.depth -= 1;
        let body = std::mem::replace(&mut self.ops, outer);
        self.ops.push(Op::If {
            bit: b.index,
            value,
            body,
        });
    }
}

// Shared-reference controls can alias; OpenQASM rejects a gate with a repeated qubit.
// NaN/inf would make every amplitude NaN and print `rx(NaN)`, which OpenQASM cannot parse.
pub(crate) fn check_angle(gate: &str, theta: f64) {
    assert!(
        theta.is_finite(),
        "the rotation angle of {gate} must be finite, got {theta}"
    );
}

pub(crate) fn check_distinct_controls(a: usize, b: usize) {
    assert_ne!(a, b, "the two control qubits of ccx must be distinct");
}

pub(crate) fn check_bit(circuit: usize, b: Bit) {
    assert_eq!(b.circuit, circuit, "bit belongs to a different circuit");
}

/// A register holding multiple qubits. Like `Qubit`, it cannot be copied, and it supports indexing and iteration like a slice.
#[derive(Debug)]
pub struct QReg {
    qubits: Vec<Qubit>,
}

impl std::ops::Deref for QReg {
    type Target = [Qubit];
    fn deref(&self) -> &[Qubit] {
        &self.qubits
    }
}

impl std::ops::DerefMut for QReg {
    fn deref_mut(&mut self) -> &mut [Qubit] {
        &mut self.qubits
    }
}

impl IntoIterator for QReg {
    type Item = Qubit;
    type IntoIter = std::vec::IntoIter<Qubit>;
    fn into_iter(self) -> Self::IntoIter {
        self.qubits.into_iter()
    }
}

impl<'a> IntoIterator for &'a mut QReg {
    type Item = &'a mut Qubit;
    type IntoIter = std::slice::IterMut<'a, Qubit>;
    fn into_iter(self) -> Self::IntoIter {
        self.qubits.iter_mut()
    }
}

/// A classical bit register that holds measurement results. Because it represents classical information, it can be freely copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitReg {
    bits: Vec<Bit>,
}

impl std::ops::Deref for BitReg {
    type Target = [Bit];
    fn deref(&self) -> &[Bit] {
        &self.bits
    }
}

impl From<Vec<Bit>> for BitReg {
    fn from(bits: Vec<Bit>) -> Self {
        Self { bits }
    }
}
