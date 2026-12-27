// OpenQASM 3 output; read.rs is the other direction.

use crate::{Circuit, Gate, Op};
use std::collections::BTreeSet;

pub(crate) mod read;
pub use read::QasmError;

impl Gate {
    pub(crate) fn qasm(self) -> String {
        match self {
            Gate::Rx(a) | Gate::Ry(a) | Gate::Rz(a) => format!("{}({a:?})", self.name()),
            _ => self.name().into(),
        }
    }
}

impl Circuit {
    /// Exports the circuit as an OpenQASM 3 string.
    pub fn to_qasm(&self) -> String {
        let mut s = String::from("OPENQASM 3.0;\ninclude \"stdgates.inc\";\n");
        let mut definitions = BTreeSet::new();
        define(&self.ops, &mut definitions);
        for d in definitions {
            s += d;
            s.push('\n');
        }
        s += &format!("qubit[{}] q;\n", self.n_qubits);
        if self.n_bits > 0 {
            s += &format!("bit[{}] c;\n", self.n_bits);
        }
        write_qasm(&self.ops, 0, &mut s);
        s
    }
}

// The definitions of the gates that are not in `stdgates.inc`.
fn define(ops: &[Op], out: &mut BTreeSet<&'static str>) {
    for op in ops {
        match op {
            Op::Matrix(m) => out.extend(m.qasm_definition()),
            Op::If { body, .. } => define(body, out),
            _ => {}
        }
    }
}

fn write_qasm(ops: &[Op], depth: usize, s: &mut String) {
    let pad = "  ".repeat(depth);
    for op in ops {
        s.push_str(&pad);
        match op {
            Op::Gate(g, i) => *s += &format!("{} q[{i}];\n", g.qasm()),
            Op::Cx(a, b) => *s += &format!("cx q[{a}], q[{b}];\n"),
            Op::Ccx(a, b, t) => *s += &format!("ccx q[{a}], q[{b}], q[{t}];\n"),
            Op::Matrix(m) => *s += &format!("{};\n", m.qasm()),
            Op::Measure { qubit, bit } => *s += &format!("c[{bit}] = measure q[{qubit}];\n"),
            Op::Reset(i) => *s += &format!("reset q[{i}];\n"),
            Op::If { bit, value, body } => {
                // Qiskit's importer only accepts `bit == const bool` for single-bit conditions.
                *s += &format!("if (c[{bit}] == {value}) {{\n");
                write_qasm(body, depth + 1, s);
                *s += &pad;
                *s += "}\n";
            }
        }
    }
}
