// The standard gates: their names, their matrices, and the operations `adjoint` and `control`
// are made of. Every gate beyond the first twelve is one `Op::Matrix`: a base gate with a matrix,
// the qubits it acts on and any number of controls, so no simulator needs a case per gate.

use crate::statevector::{matrix as gate_matrix, C};
use crate::{Circuit, Gate, Op, Qubit};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

// (name, qubits, angles)
type Row = (&'static str, usize, usize);

// The standard gates of Qiskit 2.6 under their Qiskit names, with `c3x`, `c4x` and `gphase` for
// `C3XGate`, `C4XGate` and `GlobalPhaseGate` (tests/data/standard_gates.txt has their matrices).
const TABLE: &[Row] = &[
    ("h", 1, 0),
    ("x", 1, 0),
    ("z", 1, 0),
    ("s", 1, 0),
    ("sdg", 1, 0),
    ("t", 1, 0),
    ("tdg", 1, 0),
    ("rx", 1, 1),
    ("ry", 1, 1),
    ("rz", 1, 1),
    ("cx", 2, 0),
    ("ccx", 3, 0),
    ("id", 1, 0),
    ("y", 1, 0),
    ("sx", 1, 0),
    ("sxdg", 1, 0),
    ("p", 1, 1),
    ("r", 1, 2),
    ("u", 1, 3),
    ("u1", 1, 1),
    ("u2", 1, 2),
    ("u3", 1, 3),
    ("cy", 2, 0),
    ("cz", 2, 0),
    ("ch", 2, 0),
    ("cs", 2, 0),
    ("csdg", 2, 0),
    ("csx", 2, 0),
    ("cp", 2, 1),
    ("cu1", 2, 1),
    ("crx", 2, 1),
    ("cry", 2, 1),
    ("crz", 2, 1),
    ("cu", 2, 4),
    ("cu3", 2, 3),
    ("swap", 2, 0),
    ("iswap", 2, 0),
    ("dcx", 2, 0),
    ("ecr", 2, 0),
    ("rxx", 2, 1),
    ("ryy", 2, 1),
    ("rzz", 2, 1),
    ("rzx", 2, 1),
    ("xx_minus_yy", 2, 2),
    ("xx_plus_yy", 2, 2),
    ("ccz", 3, 0),
    ("cswap", 3, 0),
    ("rccx", 3, 0),
    ("c3x", 4, 0),
    ("c3sx", 4, 0),
    ("rcccx", 4, 0),
    ("c4x", 5, 0),
    ("gphase", 0, 1),
];

/// A standard gate, looked up by its OpenQASM or Qiskit name. Apply it with
/// [`Circuit::standard_gate`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StandardGate(&'static Row);

impl std::fmt::Debug for StandardGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl StandardGate {
    /// Every standard gate.
    pub fn all() -> impl Iterator<Item = StandardGate> {
        TABLE.iter().map(StandardGate)
    }

    /// The gate called `name`, such as `cz`, `swap` or `rzz`.
    pub fn from_name(name: &str) -> Option<StandardGate> {
        TABLE.iter().find(|g| g.0 == name).map(StandardGate)
    }

    /// The name of the gate.
    pub fn name(self) -> &'static str {
        self.0 .0
    }

    /// How many qubits it acts on. Controls come first; `gphase` acts on none.
    pub fn num_qubits(self) -> usize {
        self.0 .1
    }

    /// How many angles it takes, in radians.
    pub fn num_angles(self) -> usize {
        self.0 .2
    }

    pub(crate) fn op(self, angles: &[f64], qubits: &[usize]) -> Op {
        let (base, n) = self.parts(angles);
        Op::matrix(base, qubits[..n].to_vec(), qubits[n..].to_vec())
    }

    // The base gate and how many controls come before its targets.
    fn parts(self, a: &[f64]) -> (Base, usize) {
        use Base::*;
        match self.name() {
            "h" => (One(Gate::H), 0),
            "x" => (One(Gate::X), 0),
            "z" => (One(Gate::Z), 0),
            "s" => (One(Gate::S), 0),
            "sdg" => (One(Gate::Sdg), 0),
            "t" => (One(Gate::T), 0),
            "tdg" => (One(Gate::Tdg), 0),
            "rx" => (One(Gate::Rx(a[0])), 0),
            "ry" => (One(Gate::Ry(a[0])), 0),
            "rz" => (One(Gate::Rz(a[0])), 0),
            "cx" => (One(Gate::X), 1),
            "ccx" => (One(Gate::X), 2),
            "id" => (Id, 0),
            "y" => (Y, 0),
            "sx" => (Sx, 0),
            "sxdg" => (Sxdg, 0),
            "p" | "u1" => (P(a[0]), 0),
            "r" => (R(a[0], a[1]), 0),
            "u" | "u3" => (U(a[0], a[1], a[2], 0.0), 0),
            "u2" => (U(FRAC_PI_2, a[0], a[1], 0.0), 0),
            "cy" => (Y, 1),
            "cz" => (One(Gate::Z), 1),
            "ch" => (One(Gate::H), 1),
            "cs" => (One(Gate::S), 1),
            "csdg" => (One(Gate::Sdg), 1),
            "csx" => (Sx, 1),
            "cp" | "cu1" => (P(a[0]), 1),
            "crx" => (One(Gate::Rx(a[0])), 1),
            "cry" => (One(Gate::Ry(a[0])), 1),
            "crz" => (One(Gate::Rz(a[0])), 1),
            "cu" => (U(a[0], a[1], a[2], a[3]), 1),
            "cu3" => (U(a[0], a[1], a[2], 0.0), 1),
            "swap" => (Swap, 0),
            "iswap" => (Iswap, 0),
            "dcx" => (Dcx, 0),
            "ecr" => (Ecr, 0),
            "rxx" => (Rxx(a[0]), 0),
            "ryy" => (Ryy(a[0]), 0),
            "rzz" => (Rzz(a[0]), 0),
            "rzx" => (Rzx(a[0]), 0),
            "xx_minus_yy" => (XxMinusYy(a[0], a[1]), 0),
            "xx_plus_yy" => (XxPlusYy(a[0], a[1]), 0),
            "ccz" => (One(Gate::Z), 2),
            "cswap" => (Swap, 1),
            "rccx" => (Rccx, 0),
            "c3x" => (One(Gate::X), 3),
            "c3sx" => (Sx, 3),
            "rcccx" => (Rcccx, 0),
            "c4x" => (One(Gate::X), 4),
            "gphase" => (GPhase(a[0]), 0),
            other => unreachable!("no gate `{other}`"),
        }
    }
}

/// A gate with a matrix and no controls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Base {
    // One of the gates that `Op::Gate` holds when it has no controls.
    One(Gate),
    Id,
    Y,
    Sx,
    Sxdg,
    // diag(1, e^{iθ})
    P(f64),
    // A turn by θ around the axis cos(φ)·X + sin(φ)·Y.
    R(f64, f64),
    // e^{iγ}·U(θ, φ, λ), with U as in Qiskit (its first entry is cos(θ/2)); γ is last.
    U(f64, f64, f64, f64),
    // e^{iθ} on no qubit at all.
    GPhase(f64),
    Swap,
    Iswap,
    Iswapdg,
    Dcx,
    Ecr,
    Rxx(f64),
    Ryy(f64),
    Rzz(f64),
    // exp(-iθ/2 X⊗Z): Z on the first qubit, X on the second.
    Rzx(f64),
    XxMinusYy(f64, f64),
    XxPlusYy(f64, f64),
    Rccx,
    Rcccx,
    Rcccxdg,
}

/// `base` on `targets` where every qubit of `controls` is |1⟩. Made by `Op::matrix`, which keeps
/// each gate in one form.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MatrixOp {
    pub(crate) base: Base,
    pub(crate) controls: Vec<usize>,
    // The first target is the least significant bit of a matrix index.
    pub(crate) targets: Vec<usize>,
}

const fn re(x: f64) -> C {
    C { re: x, im: 0.0 }
}

const fn im(y: f64) -> C {
    C { re: 0.0, im: y }
}

const O: C = C::ZERO;
const E: C = C::ONE;

impl Base {
    pub(crate) fn num_targets(self) -> usize {
        use Base::*;
        match self {
            GPhase(_) => 0,
            One(_) | Id | Y | Sx | Sxdg | P(_) | R(..) | U(..) => 1,
            Swap | Iswap | Iswapdg | Dcx | Ecr | Rxx(_) | Ryy(_) | Rzz(_) | Rzx(_)
            | XxMinusYy(..) | XxPlusYy(..) => 2,
            Rccx => 3,
            Rcccx | Rcccxdg => 4,
        }
    }

    /// The gate's matrix, row by row (2^n entries each, for n targets).
    pub(crate) fn matrix(self) -> Vec<C> {
        use Base::*;
        // sin and cos of half the angle.
        let half = |t: f64| (t / 2.0).sin_cos();
        match self {
            GPhase(t) => vec![C::cis(t)],
            One(g) => gate_matrix(g).concat(),
            Id => vec![E, O, O, E],
            Y => vec![O, im(-1.0), im(1.0), O],
            Sx | Sxdg => {
                let s = if self == Sx { 0.5 } else { -0.5 };
                let (a, b) = (C { re: 0.5, im: s }, C { re: 0.5, im: -s });
                vec![a, b, b, a]
            }
            P(t) => vec![E, O, O, C::cis(t)],
            R(t, phi) => {
                let (s, c) = half(t);
                let off = |phi: f64| im(-s) * C::cis(phi);
                vec![re(c), off(-phi), off(phi), re(c)]
            }
            U(t, phi, lam, gamma) => {
                let (s, c) = half(t);
                vec![
                    re(c) * C::cis(gamma),
                    re(-s) * C::cis(gamma + lam),
                    re(s) * C::cis(gamma + phi),
                    re(c) * C::cis(gamma + phi + lam),
                ]
            }
            Swap => vec![E, O, O, O, O, O, E, O, O, E, O, O, O, O, O, E],
            Iswap | Iswapdg => {
                let i = im(if self == Iswap { 1.0 } else { -1.0 });
                vec![E, O, O, O, O, O, i, O, O, i, O, O, O, O, O, E]
            }
            Dcx => vec![E, O, O, O, O, O, O, E, O, E, O, O, O, O, E, O],
            Ecr => {
                let r = re(FRAC_1_SQRT_2);
                let (i, j) = (im(FRAC_1_SQRT_2), im(-FRAC_1_SQRT_2));
                vec![O, r, O, i, r, O, j, O, O, i, O, r, j, O, r, O]
            }
            Rxx(t) => {
                let (s, c) = half(t);
                let (c, m) = (re(c), im(-s));
                vec![c, O, O, m, O, c, m, O, O, m, c, O, m, O, O, c]
            }
            Ryy(t) => {
                let (s, c) = half(t);
                let (c, m, p) = (re(c), im(-s), im(s));
                vec![c, O, O, p, O, c, m, O, O, m, c, O, p, O, O, c]
            }
            Rzz(t) => {
                let (m, p) = (C::cis(-t / 2.0), C::cis(t / 2.0));
                vec![m, O, O, O, O, p, O, O, O, O, p, O, O, O, O, m]
            }
            Rzx(t) => {
                let (s, c) = half(t);
                let (c, m, p) = (re(c), im(-s), im(s));
                vec![c, O, m, O, O, c, O, p, m, O, c, O, O, p, O, c]
            }
            XxMinusYy(t, beta) => {
                let (s, c) = half(t);
                let (c, m) = (re(c), im(-s));
                let (up, down) = (m * C::cis(-beta), m * C::cis(beta));
                vec![c, O, O, up, O, E, O, O, O, O, E, O, down, O, O, c]
            }
            XxPlusYy(t, beta) => {
                let (s, c) = half(t);
                let (c, m) = (re(c), im(-s));
                let (up, down) = (m * C::cis(beta), m * C::cis(-beta));
                vec![E, O, O, O, O, c, down, O, O, up, c, O, O, O, O, E]
            }
            // The identity but for these entries (row, column).
            Rccx => sparse(
                8,
                &[
                    (3, 3, O),
                    (7, 7, O),
                    (5, 5, re(-1.0)),
                    (3, 7, im(-1.0)),
                    (7, 3, im(1.0)),
                ],
            ),
            Rcccx | Rcccxdg => {
                // The adjoint conjugates the two diagonal entries; the block of 7 and 15 is real,
                // so there it swaps the signs.
                let s = if self == Rcccx { 1.0 } else { -1.0 };
                sparse(
                    16,
                    &[
                        (7, 7, O),
                        (15, 15, O),
                        (3, 3, im(s)),
                        (11, 11, im(-s)),
                        (7, 15, re(s)),
                        (15, 7, re(-s)),
                    ],
                )
            }
        }
    }

    /// Whether the matrix is diagonal for every angle, so the gate keeps basis states.
    pub(crate) fn is_diagonal(self) -> bool {
        use Base::*;
        match self {
            One(g) => g.is_diagonal(),
            Id | P(_) | GPhase(_) | Rzz(_) => true,
            _ => false,
        }
    }
}

fn sparse(dim: usize, entries: &[(usize, usize, C)]) -> Vec<C> {
    let mut m: Vec<C> = (0..dim * dim)
        .map(|i| if i / dim == i % dim { E } else { O })
        .collect();
    for &(row, col, v) in entries {
        m[row * dim + col] = v;
    }
    m
}

impl Gate {
    pub(crate) fn is_diagonal(self) -> bool {
        matches!(
            self,
            Gate::Z | Gate::S | Gate::Sdg | Gate::T | Gate::Tdg | Gate::Rz(_)
        )
    }

    fn inverse(self) -> Gate {
        match self {
            Gate::H | Gate::X | Gate::Z => self,
            Gate::S => Gate::Sdg,
            Gate::Sdg => Gate::S,
            Gate::T => Gate::Tdg,
            Gate::Tdg => Gate::T,
            Gate::Rx(a) => Gate::Rx(-a),
            Gate::Ry(a) => Gate::Ry(-a),
            Gate::Rz(a) => Gate::Rz(-a),
        }
    }
}

impl MatrixOp {
    /// The gate's name if it is a standard gate, otherwise the name of its base gate.
    pub(crate) fn name(&self) -> &'static str {
        use Base::*;
        match (self.base, self.controls.len()) {
            (One(Gate::X), 3) => "c3x",
            (One(Gate::X), 4) => "c4x",
            (One(Gate::Z), 1) => "cz",
            (One(Gate::Z), 2) => "ccz",
            (One(Gate::H), 1) => "ch",
            (One(Gate::S), 1) => "cs",
            (One(Gate::Sdg), 1) => "csdg",
            (One(Gate::Rx(_)), 1) => "crx",
            (One(Gate::Ry(_)), 1) => "cry",
            (One(Gate::Rz(_)), 1) => "crz",
            (One(g), _) => g.name(),
            (Id, _) => "id",
            (Y, 1) => "cy",
            (Y, _) => "y",
            (Sx, 1) => "csx",
            (Sx, 3) => "c3sx",
            (Sx, _) => "sx",
            (Sxdg, _) => "sxdg",
            (P(_), 1) => "cp",
            (P(_), _) => "p",
            (R(..), _) => "r",
            (U(..), 1) => "cu",
            (U(..), _) => "u",
            (GPhase(_), _) => "gphase",
            (Swap, 1) => "cswap",
            (Swap, _) => "swap",
            (Iswap | Iswapdg, _) => "iswap",
            (Dcx, _) => "dcx",
            (Ecr, _) => "ecr",
            (Rxx(_), _) => "rxx",
            (Ryy(_), _) => "ryy",
            (Rzz(_), _) => "rzz",
            (Rzx(_), _) => "rzx",
            (XxMinusYy(..), _) => "xx_minus_yy",
            (XxPlusYy(..), _) => "xx_plus_yy",
            (Rccx, _) => "rccx",
            (Rcccx | Rcccxdg, _) => "rcccx",
        }
    }

    pub(crate) fn qubits(&self) -> impl Iterator<Item = usize> + '_ {
        self.controls.iter().chain(&self.targets).copied()
    }

    /// The same gate up to a global phase as `h`, `s`, `sdg`, `x`, `z` and `cx`, or `None` if it
    /// is not Clifford. As with the older gates, a rotation never counts as Clifford.
    pub(crate) fn clifford(&self) -> Option<Vec<Op>> {
        use Gate::{Sdg, H, S, X, Z};
        let g = Op::Gate;
        let t = &self.targets;
        Some(match (self.base, &self.controls[..], &t[..]) {
            (Base::Id, _, _) | (Base::GPhase(_), [], _) => Vec::new(),
            (Base::Y, [], &[a]) => vec![g(Z, a), g(X, a)],
            (Base::Sx, [], &[a]) => vec![g(H, a), g(S, a), g(H, a)],
            (Base::Sxdg, [], &[a]) => vec![g(H, a), g(Sdg, a), g(H, a)],
            (Base::Y, &[c], &[a]) => vec![g(Sdg, a), Op::Cx(c, a), g(S, a)],
            (Base::One(Z), &[c], &[a]) => vec![g(H, a), Op::Cx(c, a), g(H, a)],
            (Base::Swap, [], &[a, b]) => vec![Op::Cx(a, b), Op::Cx(b, a), Op::Cx(a, b)],
            (Base::Dcx, [], &[a, b]) => vec![Op::Cx(a, b), Op::Cx(b, a)],
            (Base::Iswap | Base::Iswapdg, [], &[a, b]) => {
                let ops = vec![
                    g(S, a),
                    g(S, b),
                    g(H, a),
                    Op::Cx(a, b),
                    Op::Cx(b, a),
                    g(H, b),
                ];
                if self.base == Base::Iswap {
                    ops
                } else {
                    inverse(ops)
                }
            }
            (Base::Ecr, [], &[a, b]) => {
                vec![g(S, a), g(H, b), g(S, b), g(H, b), Op::Cx(a, b), g(X, a)]
            }
            _ => return None,
        })
    }
}

impl Op {
    /// `base` on `targets` under `controls`, as `Op::Gate`, `Op::Cx` or `Op::Ccx` where one of
    /// them is that gate.
    pub(crate) fn matrix(base: Base, mut controls: Vec<usize>, targets: Vec<usize>) -> Op {
        debug_assert_eq!(base.num_targets(), targets.len());
        match (base, &controls[..], &targets[..]) {
            (Base::One(g), [], &[t]) => Op::Gate(g, t),
            (Base::One(Gate::X), &[c], &[t]) => Op::Cx(c, t),
            (Base::One(Gate::X), &[a, b], &[t]) => Op::Ccx(a, b, t),
            // A controlled phase is a phase gate on one of its controls.
            (Base::GPhase(a), [_, ..], _) => {
                let t = controls.pop().expect("a control");
                Op::matrix(Base::P(a), controls, vec![t])
            }
            _ => Op::Matrix(Box::new(MatrixOp {
                base,
                controls,
                targets,
            })),
        }
    }

    /// The qubits of a gate, or of the gates in a branch.
    pub(crate) fn each_qubit(&self, f: &mut impl FnMut(usize)) {
        match self {
            Op::Gate(_, q) | Op::Measure { qubit: q, .. } | Op::Reset(q) => f(*q),
            Op::Cx(a, b) => [*a, *b].into_iter().for_each(f),
            Op::Ccx(a, b, t) => [*a, *b, *t].into_iter().for_each(f),
            Op::Matrix(m) => m.qubits().for_each(f),
            Op::If { body, .. } => body.iter().for_each(|op| op.each_qubit(f)),
        }
    }

    fn inverse(self) -> Op {
        match self {
            Op::Gate(g, q) => Op::Gate(g.inverse(), q),
            Op::Cx(..) | Op::Ccx(..) => self,
            Op::Matrix(m) => {
                let MatrixOp {
                    base,
                    controls,
                    mut targets,
                } = *m;
                use Base::*;
                let base = match base {
                    One(g) => One(g.inverse()),
                    Sx => Sxdg,
                    Sxdg => Sx,
                    P(a) => P(-a),
                    R(t, phi) => R(-t, phi),
                    U(t, phi, lam, gamma) => U(-t, -lam, -phi, -gamma),
                    GPhase(a) => GPhase(-a),
                    Iswap => Iswapdg,
                    Iswapdg => Iswap,
                    // `cx a, b; cx b, a;` backwards is the same gate with a and b exchanged.
                    Dcx => {
                        targets.swap(0, 1);
                        Dcx
                    }
                    Rxx(a) => Rxx(-a),
                    Ryy(a) => Ryy(-a),
                    Rzz(a) => Rzz(-a),
                    Rzx(a) => Rzx(-a),
                    XxMinusYy(t, b) => XxMinusYy(-t, b),
                    XxPlusYy(t, b) => XxPlusYy(-t, b),
                    Rcccx => Rcccxdg,
                    Rcccxdg => Rcccx,
                    Id | Y | Swap | Ecr | Rccx => base,
                };
                Op::matrix(base, controls, targets)
            }
            Op::If { bit, value, body } => Op::If {
                bit,
                value,
                body: inverse(body),
            },
            Op::Measure { .. } | Op::Reset(_) => unreachable!("refused by `assert_reversible`"),
        }
    }

    /// The principal power of a gate, for the gates that have one with a name.
    pub(crate) fn power(&self, k: f64) -> Option<Op> {
        use std::f64::consts::{FRAC_PI_4, PI, TAU};
        use Base::*;
        let (base, controls, targets) = match self {
            Op::Gate(g, q) => (One(*g), vec![], vec![*q]),
            Op::Cx(c, t) => (One(Gate::X), vec![*c], vec![*t]),
            Op::Ccx(a, b, t) => (One(Gate::X), vec![*a, *b], vec![*t]),
            Op::Matrix(m) => (m.base, m.controls.clone(), m.targets.clone()),
            _ => return None,
        };
        // Phases count from -π to π, so that a root turns the shorter way.
        let phase = |a: f64| k * (a - TAU * ((a - PI) / TAU).ceil());
        // A turn by more than 2π in either direction has other principal roots.
        let turn = |a: f64| (a.abs() < TAU).then_some(k * a);
        // x to the power k, for a turn of kπ around its axis.
        let x = |k: f64| U(k * PI, -FRAC_PI_2, FRAC_PI_2, k * FRAC_PI_2);
        let base = match base {
            One(Gate::Z) => P(phase(PI)),
            One(Gate::S) => P(phase(FRAC_PI_2)),
            One(Gate::Sdg) => P(phase(-FRAC_PI_2)),
            One(Gate::T) => P(phase(FRAC_PI_4)),
            One(Gate::Tdg) => P(phase(-FRAC_PI_4)),
            P(a) => P(phase(a)),
            GPhase(a) => GPhase(phase(a)),
            One(Gate::X) => x(k),
            Sx => x(k / 2.0),
            Sxdg => x(-k / 2.0),
            Y => U(k * PI, 0.0, 0.0, k * FRAC_PI_2),
            Id => Id,
            One(Gate::Rx(a)) => One(Gate::Rx(turn(a)?)),
            One(Gate::Ry(a)) => One(Gate::Ry(turn(a)?)),
            One(Gate::Rz(a)) => One(Gate::Rz(turn(a)?)),
            Rxx(a) => Rxx(turn(a)?),
            Ryy(a) => Ryy(turn(a)?),
            Rzz(a) => Rzz(turn(a)?),
            Rzx(a) => Rzx(turn(a)?),
            _ => return None,
        };
        Some(Op::matrix(base, controls, targets))
    }

    pub(crate) fn controlled(self, by: &[usize]) -> Op {
        let with = |own: &[usize]| [by, own].concat();
        match self {
            Op::Gate(g, q) => Op::matrix(Base::One(g), with(&[]), vec![q]),
            Op::Cx(c, t) => Op::matrix(Base::One(Gate::X), with(&[c]), vec![t]),
            Op::Ccx(a, b, t) => Op::matrix(Base::One(Gate::X), with(&[a, b]), vec![t]),
            Op::Matrix(m) => Op::matrix(m.base, with(&m.controls), m.targets),
            Op::If { bit, value, body } => Op::If {
                bit,
                value,
                body: body.into_iter().map(|op| op.controlled(by)).collect(),
            },
            Op::Measure { .. } | Op::Reset(_) => unreachable!("refused by `assert_reversible`"),
        }
    }
}

// The operations that undo `ops`. A branch stays a branch: no bit changes in between, because
// nothing is measured there.
pub(crate) fn inverse(ops: Vec<Op>) -> Vec<Op> {
    ops.into_iter().rev().map(Op::inverse).collect()
}

impl Circuit {
    /// Applies a standard gate. The qubits come in the order of the gate's OpenQASM definition,
    /// controls first.
    ///
    /// ```
    /// use qxide::{Circuit, StandardGate};
    ///
    /// let mut c = Circuit::new();
    /// let mut a = c.qubit();
    /// let mut b = c.qubit();
    /// let cp = StandardGate::from_name("cp").unwrap();
    /// c.standard_gate(cp, &mut [&mut a, &mut b], &[0.5]);
    /// assert!(c.to_qasm().contains("cp(0.5) q[0], q[1];"));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the number of qubits or angles does not fit the gate, or an angle is NaN or
    /// infinite.
    pub fn standard_gate(&mut self, gate: StandardGate, qubits: &mut [&mut Qubit], angles: &[f64]) {
        let name = gate.name();
        assert_eq!(
            qubits.len(),
            gate.num_qubits(),
            "number of qubits of {name}"
        );
        assert_eq!(
            angles.len(),
            gate.num_angles(),
            "number of angles of {name}"
        );
        for &a in angles {
            crate::circuit::check_angle(name, a);
        }
        let qubits: Vec<usize> = qubits.iter().map(|q| self.own(q)).collect();
        match gate.op(angles, &qubits) {
            Op::Gate(g, q) => self.push_gate(g, q),
            Op::Cx(c, t) => self.push_cx(c, t),
            Op::Ccx(a, b, t) => self.push_ccx(a, b, t),
            Op::Matrix(m) => {
                if !m.base.is_diagonal() {
                    m.targets.iter().for_each(|&t| self.check_unlocked(t));
                }
                let qubits: Vec<usize> = m.qubits().collect();
                for w in qubits.windows(2) {
                    self.groups.union(w[0], w[1]);
                }
                self.ops.push(Op::Matrix(m));
            }
            Op::Measure { .. } | Op::Reset(_) | Op::If { .. } => unreachable!(),
        }
    }

    /// Records the inverse of what `body` records: its gates backwards, each one inverted.
    ///
    /// ```
    /// let mut c = qxide::Circuit::new();
    /// let mut q = c.qubit();
    /// c.adjoint(|c| {
    ///     c.h(&mut q);
    ///     c.s(&mut q);
    /// });
    /// assert!(c.to_qasm().ends_with("sdg q[0];\nh q[0];\n"));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `body` takes a new qubit, measures or resets one: those have no inverse.
    pub fn adjoint<R>(&mut self, body: impl FnOnce(&mut Circuit) -> R) -> R {
        let (ops, r) = self.gates_of(body);
        self.ops.extend(inverse(ops));
        r
    }

    /// Records what `body` records, applied only where every qubit of `controls` is |1⟩.
    ///
    /// ```
    /// let mut c = qxide::Circuit::new();
    /// let (a, mut b) = (c.qubit(), c.qubit());
    /// c.control(&[&a], |c| c.x(&mut b));
    /// assert!(c.to_qasm().ends_with("cx q[0], q[1];\n"));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `body` takes a new qubit, measures or resets one, or if a control is given twice
    /// or used by `body`.
    pub fn control<R>(&mut self, controls: &[&Qubit], body: impl FnOnce(&mut Circuit) -> R) -> R {
        let by: Vec<usize> = controls.iter().map(|q| self.own(q)).collect();
        let set: std::collections::HashSet<usize> = by.iter().copied().collect();
        assert_eq!(set.len(), by.len(), "the controls must be distinct");
        let (ops, r) = self.gates_of(body);
        for op in &ops {
            op.each_qubit(&mut |q| {
                assert!(
                    !set.contains(&q),
                    "a control is used by the controlled gates"
                );
                by.iter().for_each(|&c| self.groups.union(c, q));
            });
        }
        // A phase under control relates the controls to each other.
        if !ops.is_empty() {
            by.windows(2).for_each(|w| self.groups.union(w[0], w[1]));
        }
        self.ops
            .extend(ops.into_iter().map(|op| op.controlled(&by)));
        r
    }

    // What `body` records, taken out of the circuit.
    fn gates_of<R>(&mut self, body: impl FnOnce(&mut Circuit) -> R) -> (Vec<Op>, R) {
        let outer = std::mem::take(&mut self.ops);
        self.reversible += 1;
        let r = body(self);
        self.reversible -= 1;
        (std::mem::replace(&mut self.ops, outer), r)
    }

    pub(crate) fn assert_reversible(&self, what: &str) {
        assert!(
            self.reversible == 0,
            "{what} has no inverse, so it cannot run inside `adjoint` or `control`"
        );
    }
}

// OpenQASM 3 text. Names of `stdgates.inc` are used as they are, other gates get a definition.
impl MatrixOp {
    /// The definition this gate needs in front of the program.
    // Angles are named in alphabetical order: Qiskit's importer (qiskit-qasm3-import 0.6) fills
    // them in that order, whatever order the definition lists them in.
    pub(crate) fn qasm_definition(&self) -> Option<&'static str> {
        use Base::*;
        Some(match self.base {
            R(..) => "gate r(t, w) a { rz(-w) a; rx(t) a; rz(w) a; }",
            Iswap | Iswapdg => "gate iswap a, b { s a; s b; h a; cx a, b; cx b, a; h b; }",
            Dcx => "gate dcx a, b { cx a, b; cx b, a; }",
            Ecr => "gate ecr a, b { h b; cx a, b; rz(pi/4) b; cx a, b; x a; cx a, b; rz(-pi/4) b; cx a, b; h b; }",
            Rxx(_) => "gate rxx(t) a, b { h a; h b; cx a, b; rz(t) b; cx a, b; h b; h a; }",
            Ryy(_) => "gate ryy(t) a, b { rx(pi/2) a; rx(pi/2) b; cx a, b; rz(t) b; cx a, b; rx(-pi/2) a; rx(-pi/2) b; }",
            Rzz(_) => "gate rzz(t) a, b { cx a, b; rz(t) b; cx a, b; }",
            Rzx(_) => "gate rzx(t) a, b { h b; cx a, b; rz(t) b; cx a, b; h b; }",
            // exp(-iθ/4 (XX ± YY)) between turns of one qubit by β.
            XxMinusYy(..) => "gate xx_minus_yy(t, w) a, b { rz(-w) b; h a; h b; cx a, b; rz(t/2) b; cx a, b; h b; h a; rx(pi/2) a; rx(pi/2) b; cx a, b; rz(-t/2) b; cx a, b; rx(-pi/2) a; rx(-pi/2) b; rz(w) b; }",
            XxPlusYy(..) => "gate xx_plus_yy(t, w) a, b { rz(w) a; h a; h b; cx a, b; rz(t/2) b; cx a, b; h b; h a; rx(pi/2) a; rx(pi/2) b; cx a, b; rz(t/2) b; cx a, b; rx(-pi/2) a; rx(-pi/2) b; rz(-w) a; }",
            Rccx => "gate rccx a, b, c { h c; t c; cx b, c; tdg c; cx a, c; t c; cx b, c; tdg c; h c; }",
            Rcccx | Rcccxdg => "gate rcccx a, b, c, d { h d; t d; cx c, d; tdg d; h d; cx a, d; t d; cx b, d; tdg d; cx a, d; t d; cx b, d; tdg d; h d; t d; cx c, d; tdg d; h d; }",
            One(_) | Id | Y | Sx | Sxdg | P(_) | U(..) | GPhase(_) | Swap => return None,
        })
    }

    pub(crate) fn qasm(&self) -> String {
        use Base::*;
        // The statement's name, how many controls that name already has, and its angles.
        let k = self.controls.len();
        let own = usize::from(k > 0);
        let (name, has, angles): (&str, usize, Vec<f64>) = match self.base {
            // `u3` leaves out γ, which is only a global phase here; under control `cu` has it.
            U(t, phi, lam, _) if k == 0 => ("u3", 0, vec![t, phi, lam]),
            U(t, phi, lam, gamma) => ("cu", 1, vec![t, phi, lam, gamma]),
            One(Gate::Rx(a)) => (["rx", "crx"][own], own, vec![a]),
            One(Gate::Ry(a)) => (["ry", "cry"][own], own, vec![a]),
            One(Gate::Rz(a)) => (["rz", "crz"][own], own, vec![a]),
            P(a) => (["p", "cp"][own], own, vec![a]),
            One(Gate::H) => (["h", "ch"][own], own, vec![]),
            One(Gate::Z) => (["z", "cz"][own], own, vec![]),
            Y => (["y", "cy"][own], own, vec![]),
            Swap => (["swap", "cswap"][own], own, vec![]),
            Sxdg => ("inv @ sx", 0, vec![]),
            Iswapdg => ("inv @ iswap", 0, vec![]),
            Rcccxdg => ("inv @ rcccx", 0, vec![]),
            GPhase(a) | Rxx(a) | Ryy(a) | Rzz(a) | Rzx(a) => (self.name(), 0, vec![a]),
            R(a, b) | XxMinusYy(a, b) | XxPlusYy(a, b) => (self.name(), 0, vec![a, b]),
            One(g) => (g.name(), 0, vec![]),
            Sx => ("sx", 0, vec![]),
            Id | Iswap | Dcx | Ecr | Rccx | Rcccx => (self.name(), 0, vec![]),
        };
        let mut s = match k - has {
            0 => String::new(),
            1 => "ctrl @ ".to_string(),
            n => format!("ctrl({n}) @ "),
        };
        s += name;
        if !angles.is_empty() {
            let texts: Vec<String> = angles.iter().map(|a| format!("{a:?}")).collect();
            s += &format!("({})", texts.join(", "));
        }
        for (i, q) in self.qubits().enumerate() {
            s += if i == 0 { " " } else { ", " };
            s += &format!("q[{q}]");
        }
        s
    }
}

#[cfg(test)]
#[path = "gates_tests.rs"]
mod tests;
