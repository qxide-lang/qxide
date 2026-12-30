// Where the qubits of a program start on a device.

use super::device::Device;
use crate::rng::SplitMix64;

/// How often each pair of program qubits meets in a two-qubit gate.
pub(super) type Meetings = Vec<Vec<(usize, u32)>>;

/// Places in which every pair that meets is connected, if a search of limited length finds them.
pub(super) fn exact(
    meet: &Meetings,
    device: &Device,
    part: &[usize],
    steps: usize,
) -> Option<Vec<usize>> {
    // Each qubit comes after one that it meets, those with the most placed neighbors first.
    let n = meet.len();
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut placed = vec![0usize; n];
    let mut done = vec![false; n];
    for _ in 0..n {
        let next = (0..n)
            .filter(|&q| !done[q])
            .max_by_key(|&q| (placed[q], meet[q].len()))?;
        if meet[next].is_empty() {
            break;
        }
        done[next] = true;
        order.push(next);
        for &(r, _) in &meet[next] {
            placed[r] += 1;
        }
    }
    let widest = part
        .iter()
        .map(|&p| device.near[p].len())
        .max()
        .unwrap_or(0);
    if order.iter().any(|&q| meet[q].len() > widest) {
        return None;
    }
    let mut at = vec![NONE; n];
    let mut used = vec![false; device.num_qubits()];
    // One list of places left to try for each qubit in `order`.
    let mut stack: Vec<Vec<usize>> = Vec::new();
    let candidates = |k: usize, at: &[usize], used: &[bool]| -> Vec<usize> {
        let q = order[k];
        let others: Vec<usize> = meet[q]
            .iter()
            .map(|&(r, _)| at[r])
            .filter(|&p| p != NONE)
            .collect();
        let open = meet[q].len() - others.len();
        let fits = |&p: &usize| {
            !used[p]
                && others.iter().all(|&o| device.connected(o, p))
                && device.near[p].iter().filter(|&&r| !used[r]).count() >= open
        };
        let from = others.first().map_or(part, |&o| &device.near[o]);
        let mut list: Vec<usize> = from.iter().copied().filter(fits).collect();
        // The last one is tried first: prefer places with few free neighbors, to leave no holes.
        list.sort_by_key(|&p| {
            std::cmp::Reverse(device.near[p].iter().filter(|&&r| !used[r]).count())
        });
        list
    };
    if !order.is_empty() {
        stack.push(candidates(0, &at, &used));
    }
    for _ in 0..steps {
        let k = stack.len();
        if k == 0 {
            break;
        }
        let q = order[k - 1];
        if at[q] != NONE {
            used[at[q]] = false;
            at[q] = NONE;
        }
        let Some(p) = stack[k - 1].pop() else {
            stack.pop();
            continue;
        };
        at[q] = p;
        used[p] = true;
        if k == order.len() {
            let mut free = part.iter().copied().filter(|&p| !used[p]);
            for p in at.iter_mut().filter(|p| **p == NONE) {
                *p = free.next()?;
            }
            return Some(at);
        }
        stack.push(candidates(k, &at, &used));
    }
    if order.is_empty() {
        return Some(part[..n].to_vec());
    }
    None
}

/// Qubits that meet often close together, around a random place.
pub(super) fn greedy(
    meet: &Meetings,
    device: &Device,
    part: &[usize],
    r: &mut SplitMix64,
) -> Vec<usize> {
    let n = meet.len();
    let mut at = vec![usize::MAX; n];
    let mut free = vec![false; device.num_qubits()];
    part.iter().for_each(|&p| free[p] = true);
    // How strongly each open qubit is tied to those that have a place.
    let mut pull = vec![0u32; n];
    let center = part[(r.next_u64() % part.len() as u64) as usize];
    for _ in 0..n {
        let weight = |q: usize| meet[q].iter().map(|m| m.1).sum::<u32>();
        let open = (0..n).filter(|&q| at[q] == usize::MAX);
        let q = open
            .max_by_key(|&q| (pull[q], weight(q)))
            .expect("an open qubit");
        let far = |p: usize| -> f64 {
            let to = |&(r, w): &(usize, u32)| {
                let d = if at[r] == usize::MAX {
                    0
                } else {
                    device.dist(p, at[r])
                };
                f64::from(d) * f64::from(w)
            };
            let own: f64 = meet[q].iter().map(to).sum();
            own + 0.01 * f64::from(device.dist(p, center))
        };
        let places = part.iter().copied().filter(|&p| free[p]);
        let p = places
            .map(|p| (far(p), p))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let p = p.expect("the part has room").1;
        at[q] = p;
        free[p] = false;
        for &(r, w) in &meet[q] {
            pull[r] = pull[r].saturating_add(w);
        }
    }
    at
}

const NONE: usize = usize::MAX;

/// Device qubits in a row, each connected to the next, as many as a short random search finds.
pub(super) fn long_path(device: &Device, part: &[usize], r: &mut SplitMix64) -> Vec<usize> {
    let mut line = Line::new(device, vec![part[below(r, part.len())]]);
    for _ in 0..4000 {
        if line.on.len() == part.len() {
            break;
        }
        for _ in 0..2 {
            while let Some(p) = line.free_near(line.on[line.on.len() - 1], r) {
                line.place[p] = line.on.len();
                line.on.push(p);
            }
            line.on.reverse();
            line.number();
        }
        let Some((from, ear, to)) = line.ear(r) else {
            continue;
        };
        // The way over the ear replaces the part of the line between its ends.
        let (i, j) = (from.min(to), from.max(to));
        if ear.len() + 1 >= j - i {
            let ear: Vec<usize> = if from < to {
                ear
            } else {
                ear.into_iter().rev().collect()
            };
            line.on.splice(i + 1..j, ear);
            line.number();
        }
    }
    line.on
}

/// A ring of `n` device qubits, each connected to the next and the last to the first.
pub(super) fn ring_of(
    n: usize,
    device: &Device,
    part: &[usize],
    r: &mut SplitMix64,
) -> Option<Vec<usize>> {
    let mut line = Line::new(device, Vec::new());
    let mut off = usize::MAX;
    for round in 0..20_000 {
        if round % 2000 == 0 || line.on.is_empty() {
            line.on = small_ring(device, part[below(r, part.len())], r)?;
            line.number();
            off = line.on.len().abs_diff(n);
        }
        if line.on.is_empty() {
            continue;
        }
        if off == 0 {
            return Some(line.on);
        }
        let Some((from, mut ear, to)) = line.ear(r) else {
            continue;
        };
        // An ear replaces one of the two ways between its ends.
        line.on.rotate_left(from);
        let to = (to + line.on.len() - from) % line.on.len();
        let (inner, outer) = (to + 1 + ear.len(), line.on.len() - to + 1 + ear.len());
        let keep_inner = inner.abs_diff(n) < outer.abs_diff(n);
        let len = if keep_inner { inner } else { outer };
        if len.abs_diff(n) <= off || below(r, 20) == 0 {
            off = len.abs_diff(n);
            if keep_inner {
                line.on.truncate(to + 1);
                ear.reverse();
                line.on.extend(ear);
            } else {
                line.on.splice(1..to, ear);
            }
        }
        line.number();
    }
    None
}

fn below(r: &mut SplitMix64, n: usize) -> usize {
    (r.next_u64() % n as u64) as usize
}

// Connected device qubits in a row or a ring, and the position of each one in it.
struct Line<'a> {
    device: &'a Device,
    on: Vec<usize>,
    place: Vec<usize>,
}

impl Line<'_> {
    fn new(device: &Device, on: Vec<usize>) -> Line<'_> {
        let place = vec![NONE; device.num_qubits()];
        let mut line = Line { device, on, place };
        line.number();
        line
    }

    fn number(&mut self) {
        self.place.fill(NONE);
        for (k, &p) in self.on.iter().enumerate() {
            self.place[p] = k;
        }
    }

    fn free_near(&self, p: usize, r: &mut SplitMix64) -> Option<usize> {
        let free = self.device.near[p]
            .iter()
            .copied()
            .filter(|&x| self.place[x] == NONE);
        free.min_by_key(|_| r.next_u64())
    }

    // A random way over free places that starts and ends next to the line: the positions of its
    // ends on the line and the places between them.
    fn ear(&mut self, r: &mut SplitMix64) -> Option<(usize, Vec<usize>, usize)> {
        let from = below(r, self.on.len());
        let mut ear = Vec::new();
        let mut end = None;
        let mut p = self.on[from];
        while let (None, Some(next)) = (end, self.free_near(p, r)) {
            p = next;
            // Taken for now, so that the way does not cross itself.
            self.place[p] = NONE - 1;
            ear.push(p);
            let back = self.device.near[p].iter().map(|&x| self.place[x]);
            end = back
                .filter(|&k| k < NONE - 1 && k != from)
                .min_by_key(|_| r.next_u64());
        }
        for &p in &ear {
            self.place[p] = NONE;
        }
        end.map(|to| (from, ear, to))
    }
}

// A shortest ring through a pair at `a`.
fn small_ring(device: &Device, a: usize, r: &mut SplitMix64) -> Option<Vec<usize>> {
    let b = device.near[a]
        .iter()
        .copied()
        .min_by_key(|_| r.next_u64())?;
    let mut from = vec![NONE; device.num_qubits()];
    from[a] = a;
    let mut queue = std::collections::VecDeque::from([a]);
    while let Some(p) = queue.pop_front() {
        for &x in &device.near[p] {
            if from[x] == NONE && (p, x) != (a, b) {
                from[x] = p;
                queue.push_back(x);
            }
        }
    }
    let mut ring = vec![b];
    while ring[ring.len() - 1] != a {
        let p = from[ring[ring.len() - 1]];
        if p == NONE {
            return Some(Vec::new());
        }
        ring.push(p);
    }
    Some(ring)
}

/// The program qubits in the order of a ring, if each one meets exactly the two next to it.
pub(super) fn ring(meet: &Meetings) -> Option<Vec<usize>> {
    if meet.len() < 3 || meet.iter().any(|m| m.len() != 2) {
        return None;
    }
    let mut order = vec![0, meet[0][0].0];
    loop {
        let [.., before, last] = order[..] else {
            unreachable!("two qubits to begin with")
        };
        let next = meet[last].iter().map(|m| m.0).find(|&q| q != before)?;
        if next == 0 {
            return (order.len() == meet.len()).then_some(order);
        }
        order.push(next);
    }
}

/// The qubits in the order of the program along a path, and those that do not fit next to it.
pub(super) fn in_order(n: usize, device: &Device, part: &[usize], path: &[usize]) -> Vec<usize> {
    let mut at: Vec<usize> = path.iter().copied().take(n).collect();
    let mut free = vec![false; device.num_qubits()];
    part.iter().for_each(|&p| free[p] = true);
    at.iter().for_each(|&p| free[p] = false);
    while at.len() < n {
        let last = at[at.len() - 1];
        let open = part.iter().copied().filter(|&p| free[p]);
        let p = open
            .min_by_key(|&p| device.dist(last, p))
            .expect("the part has room");
        free[p] = false;
        at.push(p);
    }
    at
}
