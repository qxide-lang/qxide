// The form in which circuits are optimized. One-qubit gates are pushed towards the end of the
// circuit, which turns every two-qubit gate into a block with its own axes. Then gates that cancel
// or add up have equal axes, and gates that commute have parallel ones, whatever was between them.

use super::lower::{lower, Piece};
use super::math::*;
use crate::circuit::Op;

/// How far back a gate looks for one to merge with, on each wire.
const REACH: usize = 200;

/// A two-qubit gate.
#[derive(Debug, Clone)]
pub(super) struct Block {
    pub(super) q: [usize; 2],
    pub(super) u: M4,
    // On each qubit, the axis whose rotations this gate commutes with, if there is one.
    pub(super) axes: [Option<V3>; 2],
    pub(super) cost: usize,
}

// Most items are blocks, so a box would only add an allocation to each.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub(super) enum Item {
    One(usize, M2),
    Block(Block),
    // A measurement or reset.
    Fixed(Op),
    // An `if`, with its body in the same form.
    Branch {
        bit: usize,
        value: bool,
        body: Vec<Item>,
    },
}

impl Item {
    /// The wires this item uses: qubits, then classical bits after all `n` qubits.
    pub(super) fn wires(&self, n: usize, f: &mut impl FnMut(usize)) {
        match self {
            Item::One(q, _) => f(*q),
            Item::Block(b) => b.q.into_iter().for_each(f),
            Item::Fixed(Op::Measure { qubit, bit }) => [*qubit, n + bit].into_iter().for_each(f),
            Item::Fixed(op) => op.each_qubit(f),
            Item::Branch { bit, body, .. } => {
                f(n + bit);
                body.iter().for_each(|i| i.wires(n, f));
            }
        }
    }

    pub(super) fn axis(&self, wire: usize) -> Option<V3> {
        match self {
            Item::Block(b) => b.axes[usize::from(b.q[1] == wire)],
            _ => None,
        }
    }
}

fn flip(u: &M4) -> M4 {
    let mut m = *u;
    let at = |i: usize| [0, 2, 1, 3][i];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            *x = u[at(i)][at(j)];
        }
    }
    m
}

/// The items of a circuit. With `labels`, swaps are not carried out: `labels[q]` is the wire where
/// logical qubit q ends up. Without it, a swap is a gate like any other.
pub(super) fn from_ops(ops: &[Op], mut labels: Option<&mut Vec<usize>>) -> Vec<Item> {
    let mut out = Vec::new();
    let mut pieces = Vec::new();
    for op in ops {
        let at = |q: usize| labels.as_ref().map_or(q, |l| l[q]);
        match op {
            Op::Measure { qubit, bit } => out.push(Item::Fixed(Op::Measure {
                qubit: at(*qubit),
                bit: *bit,
            })),
            Op::Reset(q) => out.push(Item::Fixed(Op::Reset(at(*q)))),
            Op::If { bit, value, body } => {
                // A swap in a branch may not happen, so it stays a gate there.
                let mut body = from_ops(body, None);
                relabel(&mut body, &at);
                out.push(Item::Branch {
                    bit: *bit,
                    value: *value,
                    body,
                });
            }
            gate => {
                pieces.clear();
                lower(gate, &mut pieces);
                for p in &pieces {
                    let at = |q: usize| labels.as_ref().map_or(q, |l| l[q]);
                    match *p {
                        Piece::One(q, u) => out.push(Item::One(at(q), u)),
                        Piece::Turn(q, axes, angle) => {
                            out.push(Item::Block(turn(q.map(at), axes, angle)))
                        }
                        Piece::Two(q, u) => out.push(Item::Block(block(q.map(at), u))),
                        Piece::Swap(a, b) => match &mut labels {
                            Some(l) => l.swap(a, b),
                            None => out.push(Item::Block(block([a, b], swap()))),
                        },
                    }
                }
            }
        }
    }
    out
}

pub(super) fn relabel(items: &mut [Item], at: &impl Fn(usize) -> usize) {
    for item in items {
        match item {
            Item::One(q, _) => *q = at(*q),
            Item::Block(b) => b.q = b.q.map(at),
            Item::Fixed(Op::Measure { qubit: q, .. } | Op::Reset(q)) => *q = at(*q),
            Item::Fixed(_) => {}
            Item::Branch { body, .. } => relabel(body, at),
        }
    }
}

pub(super) fn swap() -> M4 {
    let (o, e) = (c(0.0, 0.0), c(1.0, 0.0));
    [[e, o, o, o], [o, o, e, o], [o, e, o, o], [o, o, o, e]]
}

pub(super) fn turn(q: [usize; 2], axes: [V3; 2], angle: f64) -> Block {
    // A rotation by π is a gate on each qubit alone, and one by π/2 a single CX.
    let quarter = std::f64::consts::FRAC_PI_2;
    let rest = angle.rem_euclid(2.0 * quarter);
    let near = |x: f64| (rest - x * quarter).abs() < EPS;
    let cost = if near(0.0) || near(2.0) {
        0
    } else if near(1.0) {
        1
    } else {
        2
    };
    Block {
        q,
        u: pair_rotation(axes[0], axes[1], angle),
        axes: axes.map(Some),
        cost,
    }
}

pub(super) fn block(q: [usize; 2], u: M4) -> Block {
    Block {
        q,
        cost: kak(&u).cost(),
        u,
        axes: [None; 2],
    }
}

/// Total number of CX gates that the items need.
pub(super) fn cost(items: &[Item]) -> usize {
    let one = |i: &Item| match i {
        Item::Block(b) => b.cost,
        Item::Branch { body, .. } => cost(body),
        _ => 0,
    };
    items.iter().map(one).sum()
}

/// Merges and cancels until nothing gets better. `n` is the number of qubits.
pub(super) fn simplify(mut items: Vec<Item>, n: usize, bits: usize) -> Vec<Item> {
    // Once and not in every sweep, or nested branches would take exponential time.
    for item in &mut items {
        if let Item::Branch { body, .. } = item {
            *body = simplify(std::mem::take(body), n, bits);
        }
    }
    let mut best = usize::MAX;
    for _ in 0..20 {
        items = sweep(items, n, bits);
        let now = cost(&items);
        if now >= best {
            break;
        }
        best = now;
    }
    items
}

/// Leaves out the smallest rotations of pairs below `TINY`, as long as their angles sum to at most
/// `sum`. The items must be merged before, so that small steps have become the turn they make.
pub(super) fn drop_tiny(items: Vec<Item>, sum: f64) -> Vec<Item> {
    use std::f64::consts::PI;
    // The axes and the angle from 0 to 2π, for blocks that turn by nearly nothing or nearly π.
    let tiny = |item: &Item| {
        let Item::Block(b) = item else {
            return None;
        };
        let axes = [b.axes[0]?, b.axes[1]?];
        let angle = angle_of(&b.u, axes[0], axes[1]).rem_euclid(2.0 * PI);
        let off = (angle - (angle / PI).round() * PI).abs();
        (off < TINY).then_some((off, b.q, axes, angle))
    };
    let mut offs: Vec<f64> = items.iter().filter_map(tiny).map(|t| t.0).collect();
    offs.sort_by(f64::total_cmp);
    let mut total = 0.0;
    let fits = |off: &&f64| {
        total += **off;
        total <= sum
    };
    let Some(limit) = offs.iter().take_while(fits).last().copied() else {
        return items;
    };
    let mut left = sum;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match tiny(&item) {
            Some((off, q, axes, angle)) if off <= limit && off <= left => {
                left -= off;
                // A turn by π is a gate on each qubit alone.
                if (angle / PI).round() == 1.0 {
                    out.extend([0, 1].map(|i| Item::One(q[i], rotation(axes[i], PI))));
                }
            }
            _ => out.push(item),
        }
    }
    out
}

struct Sweep {
    n: usize,
    out: Vec<Option<Item>>,
    // The gate on each qubit that still has to come after everything in `out`. It is made unitary
    // again after every step, or its errors would grow by a factor with each block.
    frame: Vec<M2>,
    // Indices into `out` for each wire, in order.
    on: Vec<Vec<usize>>,
}

fn sweep(items: Vec<Item>, n: usize, bits: usize) -> Vec<Item> {
    let mut s = Sweep {
        n,
        out: Vec::with_capacity(items.len()),
        frame: vec![ID; n],
        on: vec![Vec::new(); n + bits],
    };
    for item in items {
        match item {
            Item::One(q, u) => s.frame[q] = unit(mul(&u, &s.frame[q])),
            Item::Block(b) => s.block(b),
            Item::Branch { body, .. } if body.is_empty() => {}
            fixed => s.fixed(fixed),
        }
    }
    for q in 0..n {
        s.flush(q);
    }
    let mut out: Vec<Item> = s.out.into_iter().flatten().collect();
    drop_diagonal(&mut out, n, bits);
    out
}

fn is_identity(u: &M2) -> bool {
    let close = |a: crate::statevector::C| a.norm_sqr() < 1e-20;
    let d = c(u[0][0].re - u[1][1].re, u[0][0].im - u[1][1].im);
    close(u[0][1]) && close(u[1][0]) && close(d)
}

impl Sweep {
    fn push(&mut self, item: Item) {
        let k = self.out.len();
        let on = &mut self.on;
        item.wires(self.n, &mut |w| {
            if on[w].last() != Some(&k) {
                on[w].push(k);
            }
        });
        self.out.push(Some(item));
    }

    fn flush(&mut self, q: usize) {
        let u = std::mem::replace(&mut self.frame[q], ID);
        if !is_identity(&u) {
            self.push(Item::One(q, u));
        }
    }

    fn fixed(&mut self, item: Item) {
        let mut qubits = Vec::new();
        item.wires(self.n, &mut |w| {
            if w < self.n && !qubits.contains(&w) {
                qubits.push(w);
            }
        });
        for q in qubits {
            self.flush(q);
        }
        self.push(item);
    }

    fn block(&mut self, b: Block) {
        let [p, q] = b.q;
        // b after the frames is the frames after b', and b' = local · rotations about axes.
        let b = if let [Some(m), Some(n)] = b.axes {
            let axes = [
                axis_before(&self.frame[p], m),
                axis_before(&self.frame[q], n),
            ];
            let turned = turn(b.q, axes, angle_of(&b.u, m, n));
            if turned.cost == 0 {
                self.local(b.q, split_local(&b.u));
                return;
            }
            turned
        } else {
            let f = kron(&self.frame[p], &self.frame[q]);
            let u = mul(&dagger(&f), &mul(&b.u, &f));
            let k = kak(&u);
            let local = [0, 1].map(|i| mul(&k.after[i], &k.before[i]));
            for (i, w) in [p, q].into_iter().enumerate() {
                self.frame[w] = unit(mul(&self.frame[w], &local[i]));
            }
            let some: Vec<usize> = (0..3).filter(|&i| k.angles[i] != 0.0).collect();
            match some[..] {
                [] => return,
                [i] => {
                    let mut e = [0.0; 3];
                    e[i] = 1.0;
                    let axes = [axis_before(&k.before[0], e), axis_before(&k.before[1], e)];
                    turn(b.q, axes, k.angles[i])
                }
                _ => {
                    let l = kron(&local[0], &local[1]);
                    Block {
                        q: b.q,
                        u: mul(&dagger(&l), &u),
                        axes: [None; 2],
                        cost: k.cost(),
                    }
                }
            }
        };
        let Some((at, forward)) = self.partner(&b) else {
            return self.push(Item::Block(b));
        };
        let Some(Item::Block(first)) = &self.out[at] else {
            unreachable!("partners are blocks")
        };
        let u = if first.q == b.q { b.u } else { flip(&b.u) };
        let u = mul(&u, &first.u);
        let same = |i: usize| {
            let j = if first.q == b.q { i } else { 1 - i };
            Some(parallel(first.axes[i]?, b.axes[j]?)? > 0.0)
        };
        let merged = match (same(0), same(1)) {
            (Some(x), Some(y)) => {
                let axes = first.axes.map(|a| a.expect("a rotation"));
                let sign = if x == y { 1.0 } else { -1.0 };
                let own = b.axes.map(|a| a.expect("a rotation"));
                let angle =
                    angle_of(&first.u, axes[0], axes[1]) + sign * angle_of(&b.u, own[0], own[1]);
                turn(first.q, axes, angle)
            }
            _ => block(first.q, u),
        };
        if forward {
            self.out[at] = None;
            for w in b.q {
                self.on[w].retain(|&i| i != at);
            }
            self.push(Item::Block(merged));
        } else {
            self.out[at] = Some(Item::Block(merged));
        }
    }

    // A gate without rotations, in front of the frames as they were.
    fn local(&mut self, q: [usize; 2], k: [M2; 2]) {
        for (w, u) in q.into_iter().zip(k) {
            self.frame[w] = unit(mul(&u, &self.frame[w]));
        }
    }

    // An earlier block on the same qubits that `b` can be merged with, and whether that one moves
    // forward to `b` instead of `b` back to it.
    fn partner(&self, b: &Block) -> Option<(usize, bool)> {
        let find = |w: usize| {
            let list = &self.on[w];
            list.iter().rev().take(REACH).copied().find(|&i| {
                matches!(&self.out[i], Some(Item::Block(o)) if o.q == b.q || o.q == [b.q[1], b.q[0]])
            })
        };
        let at = find(b.q[0]).filter(|&i| find(b.q[1]) == Some(i))?;
        let Some(Item::Block(first)) = &self.out[at] else {
            return None;
        };
        let passes = |axis: Option<V3>, w: usize| {
            let between = self.on[w].iter().rev().take_while(|&&i| i != at);
            between.into_iter().all(|&i| {
                let other = self.out[i].as_ref().and_then(|o| o.axis(w));
                matches!((axis, other), (Some(x), Some(y)) if parallel(x, y).is_some())
            })
        };
        let all = |x: &Block| passes(x.axes[0], x.q[0]) && passes(x.axes[1], x.q[1]);
        if all(b) {
            Some((at, false))
        } else if all(first) {
            Some((at, true))
        } else {
            None
        }
    }
}

// θ of exp(-iθ/2 (m·σ)⊗(n·σ)): the matrix is cos(θ/2) - i sin(θ/2) P with P² = 1 and trace 0.
fn angle_of(u: &M4, m: V3, n: V3) -> f64 {
    let cos = (0..4).map(|i| u[i][i].re).sum::<f64>() / 4.0;
    let p = pair_rotation(m, n, std::f64::consts::PI);
    // p = -iP, so the trace of p†u is 4 sin(θ/2).
    let mut sin = 0.0;
    for i in 0..4 {
        for j in 0..4 {
            sin += (conj(p[i][j]) * u[i][j]).re;
        }
    }
    2.0 * (sin / 4.0).atan2(cos)
}

// Removes rotations that are diagonal in the basis in which both qubits are measured next.
fn drop_diagonal(items: &mut Vec<Item>, n: usize, bits: usize) {
    let mut seen: Vec<Option<V3>> = vec![None; n + bits];
    let mut keep = vec![true; items.len()];
    for (k, item) in items.iter().enumerate().rev() {
        match item {
            Item::Fixed(Op::Measure { qubit, .. }) => seen[*qubit] = Some([0.0, 0.0, 1.0]),
            Item::One(q, u) => seen[*q] = seen[*q].map(|a| axis_before(u, a)),
            Item::Block(b) => {
                let fits = [0, 1].map(|i| match (b.axes[i], seen[b.q[i]]) {
                    (Some(x), Some(y)) => parallel(x, y).is_some(),
                    _ => false,
                });
                if fits == [true, true] {
                    keep[k] = false;
                    continue;
                }
                for i in 0..2 {
                    if !fits[i] {
                        seen[b.q[i]] = None;
                    }
                }
            }
            other => other.wires(n, &mut |w| seen[w] = None),
        }
    }
    let mut k = 0;
    items.retain(|_| {
        k += 1;
        keep[k - 1]
    });
}
