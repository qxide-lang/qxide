//! Rewrites a circuit into an ISA circuit for one device: only the device's native gates, on
//! physical qubits (`$n`) that the device couples.
//!
//! `Circuit::compile` places and moves the qubits and leaves `cx` and one-qubit gates. This module
//! turns those into `rz`/`sx`/`x` and the device's own `cz`, `ecr` or `cx`, in the direction in
//! which it is calibrated. It reads them from the OpenQASM that `Circuit::to_qasm` prints (see
//! `parse`), never from arbitrary OpenQASM.

use std::collections::{BTreeMap, HashSet};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::fmt::Write as _;

use super::msg;

/// What the device accepts, from its configuration (provider neutral).
#[derive(Debug, Clone)]
pub struct Device {
    pub name: String,
    pub qubits: usize,
    pub basis: Vec<String>,
    /// Directed pairs on which the native two-qubit gate is calibrated.
    pub coupling: Vec<(usize, usize)>,
    /// Instructions besides gates (`measure`, `reset`, `if_else`, ...); `None` if not listed.
    pub instructions: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum G1 {
    H,
    X,
    Z,
    S,
    Sdg,
    T,
    Tdg,
    Rx(f64),
    Ry(f64),
    Rz(f64),
    U(f64, f64, f64),
}

/// One operation of a circuit in OpenQASM (`q[i]` and `c[k]` indices).
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    G1(G1, usize),
    Cx(usize, usize),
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

#[derive(Debug, Clone, PartialEq)]
pub struct Logical {
    pub qubits: usize,
    pub bits: usize,
    pub ops: Vec<Op>,
}

/// One operation of the ISA circuit (physical qubits).
#[derive(Debug, Clone, PartialEq)]
pub enum Native {
    Rz(f64, usize),
    Sx(usize),
    X(usize),
    Two(usize, usize),
    Measure {
        qubit: usize,
        bit: usize,
    },
    Reset(usize),
    If {
        bit: usize,
        value: bool,
        body: Vec<Native>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoQ {
    Cz,
    Ecr,
    Cx,
}

impl TwoQ {
    fn name(self) -> &'static str {
        match self {
            TwoQ::Cz => "cz",
            TwoQ::Ecr => "ecr",
            TwoQ::Cx => "cx",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Isa {
    pub bits: usize,
    pub two: TwoQ,
    pub ops: Vec<Native>,
    /// Physical qubit of each logical qubit before the first operation.
    pub layout: Vec<usize>,
    /// Physical qubit of each logical qubit after the last one (top-level SWAPs move them).
    pub final_layout: Vec<usize>,
}

/// Parses the subset of OpenQASM 3 that `Circuit::to_qasm` prints for a circuit that
/// `Circuit::optimize` or `Circuit::compile` made.
pub fn parse(src: &str) -> Result<Logical, String> {
    let mut lines = src.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut header = |want: &str| match lines.next() {
        Some(l) if l == want => Ok(()),
        other => Err(format!(
            "expected `{want}`, found `{}`",
            other.unwrap_or("")
        )),
    };
    header("OPENQASM 3.0;")?;
    header("include \"stdgates.inc\";")?;
    let mut qubits = None;
    let mut bits = 0;
    let mut stack: Vec<(usize, bool, Vec<Op>)> = Vec::new();
    let mut ops = Vec::new();
    for line in lines {
        if let Some(n) = strip(line, "qubit[", "] q;") {
            qubits = Some(number(n)?);
            continue;
        }
        if let Some(n) = strip(line, "bit[", "] c;") {
            bits = number(n)?;
            continue;
        }
        let n = qubits.ok_or("operation before `qubit[N] q;`")?;
        let q = |s: &str| -> Result<usize, String> {
            let i = number(strip(s.trim(), "q[", "]").ok_or_else(|| format!("bad qubit `{s}`"))?)?;
            (i < n)
                .then_some(i)
                .ok_or_else(|| format!("qubit `{s}` out of range"))
        };
        let c = |s: &str| -> Result<usize, String> {
            let i = number(strip(s.trim(), "c[", "]").ok_or_else(|| format!("bad bit `{s}`"))?)?;
            (i < bits)
                .then_some(i)
                .ok_or_else(|| format!("bit `{s}` out of range"))
        };
        if line == "}" {
            let (bit, value, body) = stack.pop().ok_or("unbalanced `}`")?;
            let outer = stack.last_mut().map_or(&mut ops, |(_, _, b)| b);
            outer.push(Op::If { bit, value, body });
            continue;
        }
        if let Some(cond) = strip(line, "if (", ") {") {
            let (b, v) = cond.split_once(" == ").ok_or("bad condition")?;
            let value = match v {
                "true" => true,
                "false" => false,
                _ => return Err(format!("bad condition value `{v}`")),
            };
            stack.push((c(b)?, value, Vec::new()));
            continue;
        }
        let current = stack.last_mut().map_or(&mut ops, |(_, _, body)| body);
        if let Some(rest) = line.strip_suffix(';') {
            if let Some((b, m)) = rest.split_once(" = measure ") {
                current.push(Op::Measure {
                    bit: c(b)?,
                    qubit: q(m)?,
                });
            } else if let Some(r) = rest.strip_prefix("reset ") {
                current.push(Op::Reset(q(r)?));
            } else {
                // The angles of a gate have spaces between them too.
                let end = rest.find(')').map_or(0, |i| i + 1);
                let space = rest[end..].find(' ').ok_or("bad operation")?;
                let (gate, args) = rest.split_at(end + space);
                let args: Vec<&str> = args.split(',').collect();
                let op = match (gate, args.as_slice()) {
                    ("cx", [a, b]) => Op::Cx(q(a)?, q(b)?),
                    (g, [a]) => Op::G1(gate1(g)?, q(a)?),
                    _ => return Err(format!("bad operation `{line}`")),
                };
                current.push(op);
            }
        } else {
            return Err(format!("unexpected line `{line}`"));
        }
    }
    if !stack.is_empty() {
        return Err("unclosed `if`".into());
    }
    Ok(Logical {
        qubits: qubits.unwrap_or(0),
        bits,
        ops,
    })
}

fn strip<'a>(s: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    s.strip_prefix(prefix)?.strip_suffix(suffix)
}

fn number(s: &str) -> Result<usize, String> {
    s.parse().map_err(|_| format!("bad number `{s}`"))
}

fn gate1(g: &str) -> Result<G1, String> {
    if let Some((name, angle)) = g.strip_suffix(')').and_then(|g| g.split_once('(')) {
        // `{:?}` of an `f64` parses back to the same value.
        let angles: Result<Vec<f64>, _> = angle.split(',').map(|a| a.trim().parse()).collect();
        let angles = angles.map_err(|_| format!("bad angle `{angle}`"))?;
        return match (name, angles.as_slice()) {
            ("rx", &[a]) => Ok(G1::Rx(a)),
            ("ry", &[a]) => Ok(G1::Ry(a)),
            ("rz", &[a]) => Ok(G1::Rz(a)),
            ("u3", &[a, b, c]) => Ok(G1::U(a, b, c)),
            _ => Err(format!("unknown gate `{g}`")),
        };
    }
    Ok(match g {
        "h" => G1::H,
        "x" => G1::X,
        "z" => G1::Z,
        "s" => G1::S,
        "sdg" => G1::Sdg,
        "t" => G1::T,
        "tdg" => G1::Tdg,
        _ => return Err(format!("unknown gate `{g}`")),
    })
}

/// Lowers `circuit` to the native gates and coupling of `dev`.
pub fn lower(circuit: &qxide::Circuit, dev: &Device) -> Result<Isa, String> {
    let qubits = circuit.num_qubits();
    if qubits > dev.qubits {
        return Err(msg::device_too_small(&dev.name, qubits, dev.qubits));
    }
    let pairs = dev.coupling.iter().copied();
    let pairs = pairs.filter(|&(a, b)| a < dev.qubits && b < dev.qubits && a != b);
    let directed: HashSet<(usize, usize)> = pairs.collect();
    let compiled = circuit
        .compile(&qxide::Device::new(dev.qubits, directed.iter().copied()))
        .map_err(|_| msg::not_connected(&dev.name, qubits))?;
    let c = parse(&compiled.circuit.to_qasm()).map_err(|e| format!("internal error: {e}"))?;
    let has = |name: &str| dev.basis.iter().any(|b| b == name);
    let two = if has("cz") {
        TwoQ::Cz
    } else if has("ecr") {
        TwoQ::Ecr
    } else if has("cx") {
        TwoQ::Cx
    } else {
        TwoQ::Cz
    };
    let mut used = Used::default();
    used.scan(&c.ops);
    if used.two && !(has("cz") || has("ecr") || has("cx")) {
        return Err(msg::no_two_qubit_gate(&dev.name, &dev.basis.join(", ")));
    }
    if used.one && !(has("rz") && has("sx")) {
        return Err(msg::no_one_qubit_gates(&dev.name, &dev.basis.join(", ")));
    }
    for (needed, name) in [
        (used.reset, "reset"),
        (used.branch, "if_else"),
        (used.measure, "measure"),
    ] {
        let listed = dev
            .instructions
            .as_ref()
            .is_some_and(|l| l.iter().any(|i| i == name));
        if needed && !listed {
            return Err(msg::unsupported_instruction(&dev.name, name));
        }
    }
    let lower = Lower {
        two,
        directed,
        has_x: has("x"),
    };
    Ok(Isa {
        bits: c.bits,
        two,
        ops: lower.block(&c.ops),
        layout: compiled.start,
        final_layout: compiled.end,
    })
}

#[derive(Default)]
struct Used {
    one: bool,
    two: bool,
    measure: bool,
    reset: bool,
    branch: bool,
}

impl Used {
    fn scan(&mut self, ops: &[Op]) {
        for op in ops {
            match op {
                Op::G1(..) => self.one = true,
                Op::Cx(..) => self.two = true,
                Op::Measure { .. } => self.measure = true,
                Op::Reset(_) => self.reset = true,
                Op::If { body, .. } => {
                    self.branch = true;
                    self.scan(body);
                }
            }
        }
    }
}

/// A one-qubit gate up to a phase: the quaternion (w, x, y, z) stands for w - i(xX + yY + zZ).
#[derive(Clone, Copy)]
struct Turn([f64; 4]);

impl Turn {
    const NONE: Turn = Turn([1.0, 0.0, 0.0, 0.0]);

    fn x(a: f64) -> Turn {
        let (s, c) = (a / 2.0).sin_cos();
        Turn([c, s, 0.0, 0.0])
    }

    fn y(a: f64) -> Turn {
        let (s, c) = (a / 2.0).sin_cos();
        Turn([c, 0.0, s, 0.0])
    }

    fn z(a: f64) -> Turn {
        let (s, c) = (a / 2.0).sin_cos();
        Turn([c, 0.0, 0.0, s])
    }

    fn h() -> Turn {
        let k = std::f64::consts::FRAC_1_SQRT_2;
        Turn([0.0, k, 0.0, k])
    }

    fn of(g: G1) -> Turn {
        match g {
            G1::H => Turn::h(),
            G1::X => Turn::x(PI),
            G1::Z => Turn::z(PI),
            G1::S => Turn::z(FRAC_PI_2),
            G1::Sdg => Turn::z(-FRAC_PI_2),
            G1::T => Turn::z(FRAC_PI_4),
            G1::Tdg => Turn::z(-FRAC_PI_4),
            G1::Rx(a) => Turn::x(a),
            G1::Ry(a) => Turn::y(a),
            G1::Rz(a) => Turn::z(a),
            G1::U(theta, phi, lambda) => Turn::z(lambda).then(Turn::y(theta)).then(Turn::z(phi)),
        }
    }

    fn then(self, next: Turn) -> Turn {
        let ([a, b, c, d], [w, x, y, z]) = (self.0, next.0);
        Turn([
            w * a - x * b - y * c - z * d,
            w * b + x * a + y * d - z * c,
            w * c - x * d + y * a + z * b,
            w * d + x * c - y * b + z * a,
        ])
    }
}

struct Lower {
    two: TwoQ,
    directed: HashSet<(usize, usize)>,
    has_x: bool,
}

// One-qubit gates that still have to be written, by qubit.
type Waiting = BTreeMap<usize, Turn>;

impl Lower {
    fn block(&self, ops: &[Op]) -> Vec<Native> {
        let mut out = Vec::new();
        let mut waiting = Waiting::new();
        for op in ops {
            match *op {
                Op::G1(g, q) => add(&mut waiting, q, Turn::of(g)),
                Op::Cx(a, b) => self.cx(a, b, &mut waiting, &mut out),
                Op::Measure { qubit, bit } => {
                    // A phase before a measurement changes nothing.
                    self.write(qubit, &mut waiting, &mut out);
                    waiting.remove(&qubit);
                    out.push(Native::Measure { qubit, bit });
                }
                Op::Reset(q) => {
                    waiting.remove(&q);
                    out.push(Native::Reset(q));
                }
                Op::If {
                    bit,
                    value,
                    ref body,
                } => {
                    let body = self.block(body);
                    for q in touched(&body) {
                        self.write_all(q, &mut waiting, &mut out);
                    }
                    out.push(Native::If { bit, value, body });
                }
            }
        }
        while let Some((&q, _)) = waiting.first_key_value() {
            self.write_all(q, &mut waiting, &mut out);
        }
        out
    }

    // CNOT between coupled qubits.
    fn cx(&self, c: usize, t: usize, waiting: &mut Waiting, out: &mut Vec<Native>) {
        if self.two == TwoQ::Cz {
            add(waiting, t, Turn::h());
            // What is left after writing is an `rz`, which moves through a `cz`.
            self.write(c, waiting, out);
            self.write(t, waiting, out);
            out.push(Native::Two(c, t));
            add(waiting, t, Turn::h());
            return;
        }
        if !self.directed.contains(&(c, t)) {
            // H⊗H · CX(t, c) · H⊗H = CX(c, t)
            for q in [c, t] {
                add(waiting, q, Turn::h());
            }
            self.forward(t, c, waiting, out);
            for q in [c, t] {
                add(waiting, q, Turn::h());
            }
            return;
        }
        self.forward(c, t, waiting, out);
    }

    // CNOT in the direction of the device.
    fn forward(&self, c: usize, t: usize, waiting: &mut Waiting, out: &mut Vec<Native>) {
        if self.two == TwoQ::Ecr {
            // ECR = X₀ · CX · (S₀ ⊗ SX₁) up to phase, so CX = X₀ · ECR · (S₀† ⊗ SX₁†).
            add(waiting, c, Turn::z(-FRAC_PI_2));
            add(waiting, t, Turn::x(-FRAC_PI_2));
            self.write_all(c, waiting, out);
        } else {
            self.write(c, waiting, out);
        }
        self.write_all(t, waiting, out);
        out.push(Native::Two(c, t));
        if self.two == TwoQ::Ecr {
            add(waiting, c, Turn::x(PI));
        }
    }

    // Writes the gate waiting on `p`, except for an `rz` at its end, which keeps waiting.
    fn write(&self, p: usize, waiting: &mut Waiting, out: &mut Vec<Native>) {
        let Some(Turn([w, x, y, z])) = waiting.remove(&p) else {
            return;
        };
        // RZ(φ) · RY(θ) · RZ(λ)
        let theta = 2.0 * x.hypot(y).atan2(w.hypot(z));
        let (sum, difference) = (2.0 * z.atan2(w), 2.0 * (-x).atan2(y));
        let near = |a: f64| (theta - a).abs() < 1e-10;
        let rest = if near(0.0) {
            sum
        } else if near(PI) {
            if self.has_x {
                out.push(Native::X(p));
            } else {
                out.extend([Native::Sx(p), Native::Sx(p)]);
            }
            difference - PI
        } else {
            let (phi, lambda) = ((sum + difference) / 2.0, (sum - difference) / 2.0);
            if near(FRAC_PI_2) {
                rz(lambda - FRAC_PI_2, p, out);
                out.push(Native::Sx(p));
                phi + FRAC_PI_2
            } else {
                rz(lambda, p, out);
                out.push(Native::Sx(p));
                rz(theta + PI, p, out);
                out.push(Native::Sx(p));
                phi + PI
            }
        };
        waiting.insert(p, Turn::z(rest));
    }

    fn write_all(&self, p: usize, waiting: &mut Waiting, out: &mut Vec<Native>) {
        self.write(p, waiting, out);
        if let Some(Turn([w, _, _, z])) = waiting.remove(&p) {
            rz(2.0 * z.atan2(w), p, out);
        }
    }
}

fn add(waiting: &mut Waiting, q: usize, next: Turn) {
    let turn = waiting.entry(q).or_insert(Turn::NONE);
    *turn = turn.then(next);
}

fn rz(a: f64, p: usize, out: &mut Vec<Native>) {
    let a = angle(a);
    if a.abs() > 1e-12 {
        out.push(Native::Rz(a, p));
    }
}

/// `a` reduced to (-π, π]: RZ(θ + 2π) = -RZ(θ), the same gate up to a global phase.
fn angle(a: f64) -> f64 {
    let r = a.rem_euclid(2.0 * PI);
    if r > PI {
        r - 2.0 * PI
    } else {
        r
    }
}

fn touched(ops: &[Native]) -> Vec<usize> {
    let mut all = Vec::new();
    for op in ops {
        match op {
            Native::Rz(_, p) | Native::Sx(p) | Native::X(p) | Native::Reset(p) => all.push(*p),
            Native::Measure { qubit, .. } => all.push(*qubit),
            Native::Two(a, b) => all.extend([*a, *b]),
            Native::If { body, .. } => all.extend(touched(body)),
        }
    }
    all
}

/// The ISA circuit as OpenQASM 3, in the form `qiskit.qasm3.dumps` prints for ISA circuits.
pub fn to_qasm(isa: &Isa) -> String {
    let mut s = String::from("OPENQASM 3.0;\ninclude \"stdgates.inc\";\n");
    if isa.two == TwoQ::Ecr && uses_two(&isa.ops) {
        // `ecr` is not in stdgates.inc; this is its standard definition.
        s.push_str(
            "gate ecr _gate_q_0, _gate_q_1 {\n  s _gate_q_0;\n  sx _gate_q_1;\n  cx _gate_q_0, _gate_q_1;\n  x _gate_q_0;\n}\n",
        );
    }
    if isa.bits > 0 {
        let _ = writeln!(s, "bit[{}] c;", isa.bits);
    }
    write_ops(&isa.ops, isa.two, 0, &mut s);
    s
}

fn uses_two(ops: &[Native]) -> bool {
    ops.iter().any(|op| match op {
        Native::Two(..) => true,
        Native::If { body, .. } => uses_two(body),
        _ => false,
    })
}

fn write_ops(ops: &[Native], two: TwoQ, depth: usize, s: &mut String) {
    let pad = "  ".repeat(depth);
    for op in ops {
        s.push_str(&pad);
        let _ = match op {
            Native::Rz(a, p) => writeln!(s, "rz({a:?}) ${p};"),
            Native::Sx(p) => writeln!(s, "sx ${p};"),
            Native::X(p) => writeln!(s, "x ${p};"),
            Native::Two(a, b) => writeln!(s, "{} ${a}, ${b};", two.name()),
            Native::Measure { qubit, bit } => writeln!(s, "c[{bit}] = measure ${qubit};"),
            Native::Reset(p) => writeln!(s, "reset ${p};"),
            Native::If { bit, value, body } => {
                let _ = writeln!(s, "if (c[{bit}] == {value}) {{");
                write_ops(body, two, depth + 1, s);
                s.push_str(&pad);
                writeln!(s, "}}")
            }
        };
    }
}

#[cfg(test)]
#[path = "isa_tests.rs"]
mod tests;
