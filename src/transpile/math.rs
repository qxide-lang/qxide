// Matrices of one and two qubits, and the canonical (KAK) form of a two-qubit gate, which says
// how many CX gates it needs. In a two-qubit matrix the first qubit is the low bit of an index.

use crate::statevector::C;
use std::f64::consts::FRAC_PI_2;

pub(super) type M2 = [[C; 2]; 2];
pub(super) type M4 = [[C; 4]; 4];
pub(super) type V3 = [f64; 3];

/// Smaller differences are rounding errors.
pub(super) const EPS: f64 = 1e-9;

/// On a device, rotations of a pair by less than this can be left out: one of them costs less than
/// 1e-9 of average gate fidelity, as the loss for an angle θ is θ²/5.
pub(super) const TINY: f64 = 7e-5;

/// But many of them can add up, so the angles left out of one circuit sum to at most this. No
/// state then changes by more than half of it.
pub(super) const TINY_SUM: f64 = 0.01;

pub(super) const fn c(re: f64, im: f64) -> C {
    C { re, im }
}

const O: C = C::ZERO;
const E: C = C::ONE;
pub(super) const ID: M2 = [[E, O], [O, E]];

pub(super) fn conj(z: C) -> C {
    c(z.re, -z.im)
}

pub(super) fn mul<const N: usize>(a: &[[C; N]; N], b: &[[C; N]; N]) -> [[C; N]; N] {
    let mut m = [[O; N]; N];
    for (row, x) in m.iter_mut().zip(a) {
        for (k, &v) in x.iter().enumerate() {
            for (out, &w) in row.iter_mut().zip(&b[k]) {
                *out = *out + v * w;
            }
        }
    }
    m
}

pub(super) fn dagger<const N: usize>(a: &[[C; N]; N]) -> [[C; N]; N] {
    let mut m = [[O; N]; N];
    for i in 0..N {
        for j in 0..N {
            m[i][j] = conj(a[j][i]);
        }
    }
    m
}

fn transpose(a: &M4) -> M4 {
    let mut m = *a;
    for i in 0..4 {
        for j in 0..4 {
            m[i][j] = a[j][i];
        }
    }
    m
}

/// `a` on the first qubit and `b` on the second.
pub(super) fn kron(a: &M2, b: &M2) -> M4 {
    let mut m = [[O; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            m[i][j] = b[i >> 1][j >> 1] * a[i & 1][j & 1];
        }
    }
    m
}

/// exp(-iθ/2 n·σ) for a unit vector n.
pub(super) fn rotation(n: V3, theta: f64) -> M2 {
    let (s, k) = (theta / 2.0).sin_cos();
    [
        [c(k, -s * n[2]), c(-s * n[1], -s * n[0])],
        [c(s * n[1], -s * n[0]), c(k, s * n[2])],
    ]
}

/// m with (n·σ)·u = u·(m·σ): the axis that `n` has before the gate `u`.
pub(super) fn axis_before(u: &M2, n: V3) -> V3 {
    let p: M2 = [
        [c(n[2], 0.0), c(n[0], -n[1])],
        [c(n[0], n[1]), c(-n[2], 0.0)],
    ];
    let m = mul(&dagger(u), &mul(&p, u));
    let v = [m[1][0].re, m[1][0].im, (m[0][0].re - m[1][1].re) / 2.0];
    // The axes that circuits are full of come out exact, so errors cannot add up over them.
    let snap = |x: f64| {
        let near = x.round();
        if (x - near).abs() < 1e-12 {
            near
        } else {
            x
        }
    };
    let v = v.map(snap);
    let len = dot(v, v).sqrt();
    v.map(|x| x / len)
}

pub(super) fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// 1 or -1 if two unit vectors are parallel.
pub(super) fn parallel(a: V3, b: V3) -> Option<f64> {
    let d = dot(a, b);
    // Near a parallel pair the dot product is flat, so compare the vectors themselves.
    let s = d.signum();
    let far = (0..3).any(|i| (a[i] - s * b[i]).abs() > EPS);
    (!far).then_some(s)
}

/// exp(-iθ/2 (m·σ)⊗(n·σ)), m on the first qubit.
pub(super) fn pair_rotation(m: V3, n: V3, theta: f64) -> M4 {
    let (s, k) = (theta / 2.0).sin_cos();
    let pauli = |v: V3| -> M2 {
        [
            [c(v[2], 0.0), c(v[0], -v[1])],
            [c(v[0], v[1]), c(-v[2], 0.0)],
        ]
    };
    let mut u = kron(&pauli(m), &pauli(n));
    for (i, row) in u.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            *x = c(0.0, -s) * *x + if i == j { c(k, 0.0) } else { O };
        }
    }
    u
}

/// The gate `k1 · exp(-i/2 (x XX + y YY + z ZZ)) · k0` up to a global phase, with every angle in
/// [-π/2, π/2]. An angle that is 0 up to rounding is exactly 0, and so for ±π/2.
#[derive(Debug, Clone, Copy)]
pub(super) struct Kak {
    // Gates before the rotation and after it, first qubit first.
    pub(super) before: [M2; 2],
    pub(super) after: [M2; 2],
    pub(super) angles: V3,
}

impl Kak {
    /// How many CX gates the gate needs.
    pub(super) fn cost(&self) -> usize {
        let zeros = self.angles.iter().filter(|a| **a == 0.0).count();
        match zeros {
            3 => 0,
            2 if self.angles.iter().any(|a| a.abs() == FRAC_PI_2) => 1,
            2 | 1 => 2,
            _ => 3,
        }
    }
}

// The columns are the Bell states with phases that make local gates real.
fn magic() -> M4 {
    let r = std::f64::consts::FRAC_1_SQRT_2;
    [
        [c(r, 0.0), O, O, c(0.0, r)],
        [O, c(0.0, r), c(r, 0.0), O],
        [O, c(0.0, r), c(-r, 0.0), O],
        [c(r, 0.0), O, O, c(0.0, -r)],
    ]
}

pub(super) fn kak(u: &M4) -> Kak {
    let q = magic();
    let m = mul(&dagger(&q), &mul(u, &q));
    // m = o1 · d · o2 with real orthogonal o1 and o2, so mᵀm = o2ᵀ · d² · o2.
    let square = mul(&transpose(&m), &m);
    let p = diagonalize(&square);
    let real = |p: &[[f64; 4]; 4]| p.map(|row| row.map(|x| c(x, 0.0)));
    let o2t = real(&p);
    let mut d2 = [O; 4];
    let t = mul(&transpose(&o2t), &mul(&square, &o2t));
    for i in 0..4 {
        d2[i] = t[i][i];
    }
    let mut phases = d2.map(|z| z.im.atan2(z.re) / 2.0);
    // o1 = m · o2ᵀ · d⁻¹ is real; its determinant must be 1, which a sign of d can arrange.
    let first = |phases: &[f64; 4]| {
        let mut o1 = mul(&m, &o2t);
        for row in &mut o1 {
            for (x, &a) in row.iter_mut().zip(phases) {
                *x = *x * C::cis(-a);
            }
        }
        o1
    };
    let mut o1 = first(&phases);
    // Up to a common phase of the whole gate, which is taken out before.
    let lead =
        o1.iter()
            .flatten()
            .copied()
            .fold(O, |a, b| if b.norm_sqr() > a.norm_sqr() { b } else { a });
    if lead.re.abs() < lead.im.abs() {
        phases = phases.map(|a| a + FRAC_PI_2);
        o1 = first(&phases);
    }
    if det(&o1) < 0.0 {
        phases[0] += std::f64::consts::PI;
        o1 = first(&phases);
    }
    let local = |m: &M4| split_local(&mul(&q, &mul(m, &dagger(&q))));
    let mut after = local(&o1);
    let before = local(&transpose(&o2t));
    // The Bell states are the eigenvectors of XX, YY and ZZ with these signs.
    let [a, b, g, e] = phases;
    let angles = [
        -(a + b - g - e) / 2.0,
        -(-a + b - g + e) / 2.0,
        -(a - b - g + e) / 2.0,
    ];
    let mut out = [0.0; 3];
    for (i, angle) in angles.into_iter().enumerate() {
        // A rotation by π about XX is a local X on both qubits.
        let turns = (angle / std::f64::consts::PI).round();
        let mut rest = angle - turns * std::f64::consts::PI;
        if turns.rem_euclid(2.0) == 1.0 {
            let mut n = [0.0; 3];
            n[i] = 1.0;
            let half = rotation(n, std::f64::consts::PI);
            after = after.map(|k| mul(&k, &half));
        }
        for exact in [0.0, FRAC_PI_2, -FRAC_PI_2] {
            if (rest - exact).abs() < EPS {
                rest = exact;
            }
        }
        out[i] = rest;
    }
    Kak {
        before,
        after,
        angles: out,
    }
}

// A real orthogonal matrix of determinant 1 that makes a symmetric unitary matrix diagonal: its
// real and imaginary parts commute, so Jacobi rotations can reduce both at once.
fn diagonalize(s: &M4) -> [[f64; 4]; 4] {
    let mut re = s.map(|row| row.map(|z| z.re));
    let mut im = s.map(|row| row.map(|z| z.im));
    let mut p = [[0.0; 4]; 4];
    for (i, row) in p.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for _ in 0..30 {
        let mut off = 0.0;
        for i in 0..4 {
            for j in i + 1..4 {
                off += re[i][j] * re[i][j] + im[i][j] * im[i][j];
                // The angle that minimizes the off-diagonal entries of both parts together.
                let (mut num, mut den) = (0.0, 0.0);
                for m in [&re, &im] {
                    let (d, o) = (m[i][i] - m[j][j], 2.0 * m[i][j]);
                    num += 2.0 * d * o;
                    den += d * d - o * o;
                }
                if num.abs() < 1e-300 && den >= 0.0 {
                    continue;
                }
                let (sin, cos) = (num.atan2(den) / 4.0).sin_cos();
                for m in [&mut re, &mut im] {
                    for row in m.iter_mut() {
                        let (x, y) = (row[i], row[j]);
                        row[i] = cos * x + sin * y;
                        row[j] = cos * y - sin * x;
                    }
                    let (above, below) = m.split_at_mut(j);
                    for (a, b) in above[i].iter_mut().zip(&mut below[0]) {
                        (*a, *b) = (cos * *a + sin * *b, cos * *b - sin * *a);
                    }
                }
                for row in &mut p {
                    let (x, y) = (row[i], row[j]);
                    row[i] = cos * x + sin * y;
                    row[j] = cos * y - sin * x;
                }
            }
        }
        if off < 1e-30 {
            break;
        }
    }
    p
}

fn det(m: &M4) -> f64 {
    let r = |i: usize, j: usize| m[i][j].re;
    let minor = |a: usize, b: usize, i: usize, j: usize| r(i, a) * r(j, b) - r(i, b) * r(j, a);
    minor(0, 1, 0, 1) * minor(2, 3, 2, 3) - minor(0, 2, 0, 1) * minor(1, 3, 2, 3)
        + minor(0, 3, 0, 1) * minor(1, 2, 2, 3)
        + minor(1, 2, 0, 1) * minor(0, 3, 2, 3)
        - minor(1, 3, 0, 1) * minor(0, 2, 2, 3)
        + minor(2, 3, 0, 1) * minor(0, 1, 2, 3)
}

// The two gates of a product, first qubit first.
pub(super) fn split_local(m: &M4) -> [M2; 2] {
    let (mut row, mut col) = (0, 0);
    for i in 0..4 {
        for j in 0..4 {
            if m[i][j].norm_sqr() > m[row][col].norm_sqr() {
                (row, col) = (i, j);
            }
        }
    }
    let mut a = ID;
    let mut b = ID;
    for i in 0..2 {
        for j in 0..2 {
            a[i][j] = m[(row & 2) | i][(col & 2) | j];
            b[i][j] = m[(i << 1) | (row & 1)][(j << 1) | (col & 1)];
        }
    }
    [unit(a), unit(b)]
}

/// The unitary matrix of determinant 1 closest to `m`, which is unitary up to rounding errors and
/// a phase.
pub(super) fn unit(m: M2) -> M2 {
    let det = m[0][0] * m[1][1] + c(-1.0, 0.0) * m[0][1] * m[1][0];
    let turn = C::cis(-det.im.atan2(det.re) / 2.0);
    let m = m.map(|row| row.map(|z| z * turn));
    let (a, b) = (
        m[0][0] + conj(m[1][1]),
        m[1][0] + c(-1.0, 0.0) * conj(m[0][1]),
    );
    let len = (a.norm_sqr() + b.norm_sqr()).sqrt();
    let (a, b) = (c(a.re / len, a.im / len), c(b.re / len, b.im / len));
    [[a, c(-b.re, b.im)], [b, conj(a)]]
}

/// A gate of a synthesized pair: a one-qubit gate on qubit 0 or 1, or a CX from 0 to 1.
#[derive(Debug, Clone, Copy)]
pub(super) enum Part {
    One(usize, M2),
    Cx,
}

/// The fewest CX gates and one-qubit gates that make up `k`, in order of time.
pub(super) fn synthesize(k: &Kak) -> Vec<Part> {
    const X: V3 = [1.0, 0.0, 0.0];
    const Z: V3 = [0.0, 0.0, 1.0];
    let mut out = vec![Part::One(0, k.before[0]), Part::One(1, k.before[1])];
    let mut after = k.after;
    // A turn of both qubits that moves axis `from` to X and `other` to Z.
    let basis = |from: usize, other: usize| -> M2 {
        let mut axes = [[0.0; 3]; 3];
        axes[0][from] = 1.0;
        axes[2][other] = 1.0;
        let y = [
            axes[2][1] * axes[0][2] - axes[2][2] * axes[0][1],
            axes[2][2] * axes[0][0] - axes[2][0] * axes[0][2],
            axes[2][0] * axes[0][1] - axes[2][1] * axes[0][0],
        ];
        axes[1] = y;
        from_axes(axes)
    };
    let a = k.angles;
    match k.cost() {
        0 => {}
        1 => {
            // Qubit 0 takes the axis to Z and qubit 1 to X. A CX is exp(iπ/4 ZX) with a quarter
            // turn of each qubit; the other sign differs by Z and X.
            let i = a.iter().position(|&x| x != 0.0).expect("an angle");
            let (t0, t1) = (basis((i + 1) % 3, i), basis(i, (i + 1) % 3));
            out.extend([Part::One(0, t0), Part::One(1, t1), Part::Cx]);
            let quarter = a[i].signum() * FRAC_PI_2;
            after = [
                mul(&after[0], &mul(&dagger(&t0), &rotation(Z, quarter))),
                mul(&after[1], &mul(&dagger(&t1), &rotation(X, quarter))),
            ];
        }
        2 => {
            // CX takes XX to X on its control and ZZ to Z on its target.
            let zero = (0..3).position(|i| a[i] == 0.0).expect("a zero");
            let (i, j) = ((zero + 1) % 3, (zero + 2) % 3);
            let t = basis(i, j);
            out.extend([Part::One(0, t), Part::One(1, t), Part::Cx]);
            out.push(Part::One(0, rotation(X, a[i])));
            out.push(Part::One(1, rotation(Z, a[j])));
            out.push(Part::Cx);
            after = after.map(|k| mul(&k, &dagger(&t)));
        }
        _ => {
            out.extend(three(a));
        }
    }
    out.extend([Part::One(0, after[0]), Part::One(1, after[1])]);
    out
}

// exp(-i/2 (x XX + y YY + z ZZ)) with three CX, after Vatan and Williams (quant-ph/0308006).
fn three([x, y, z]: V3) -> Vec<Part> {
    const Y: V3 = [0.0, 1.0, 0.0];
    const Z: V3 = [0.0, 0.0, 1.0];
    let h = |q: usize| Part::One(q, hadamard());
    // A CX from qubit 1 to qubit 0.
    let back = || [h(0), h(1), Part::Cx, h(0), h(1)];
    let mut out = vec![Part::One(1, rotation(Z, -FRAC_PI_2))];
    out.extend(back());
    out.push(Part::One(0, rotation(Z, FRAC_PI_2 + z)));
    out.push(Part::One(1, rotation(Y, -FRAC_PI_2 - x)));
    out.push(Part::Cx);
    out.push(Part::One(1, rotation(Y, y + FRAC_PI_2)));
    out.extend(back());
    out.push(Part::One(0, rotation(Z, FRAC_PI_2)));
    out
}

pub(super) fn hadamard() -> M2 {
    let r = std::f64::consts::FRAC_1_SQRT_2;
    [[c(r, 0.0), c(r, 0.0)], [c(r, 0.0), c(-r, 0.0)]]
}

// The gate u with u·(axes[k]·σ)·u† = σ_k, for right-handed orthonormal axes.
fn from_axes(axes: [V3; 3]) -> M2 {
    // The rotation matrix with these rows, as a unit quaternion.
    let m = axes;
    let mut best = [0.0; 4];
    let candidates = [
        [
            1.0 + m[0][0] + m[1][1] + m[2][2],
            m[2][1] - m[1][2],
            m[0][2] - m[2][0],
            m[1][0] - m[0][1],
        ],
        [
            m[2][1] - m[1][2],
            1.0 + m[0][0] - m[1][1] - m[2][2],
            m[0][1] + m[1][0],
            m[0][2] + m[2][0],
        ],
        [
            m[0][2] - m[2][0],
            m[0][1] + m[1][0],
            1.0 - m[0][0] + m[1][1] - m[2][2],
            m[1][2] + m[2][1],
        ],
        [
            m[1][0] - m[0][1],
            m[0][2] + m[2][0],
            m[1][2] + m[2][1],
            1.0 - m[0][0] - m[1][1] + m[2][2],
        ],
    ];
    let size = |q: &[f64; 4]| q.iter().map(|x| x * x).sum::<f64>();
    for q in candidates {
        if size(&q) > size(&best) {
            best = q;
        }
    }
    let len = size(&best).sqrt();
    let [w, x, y, z] = best.map(|v| v / len);
    [[c(w, -z), c(-y, -x)], [c(y, -x), c(w, z)]]
}

#[cfg(test)]
#[path = "math_tests.rs"]
mod tests;
