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
    const NONE: usize = usize::MAX;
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
