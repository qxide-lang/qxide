// Moves the qubits of a program over a device with swaps until each gate acts on a connected
// pair. This is the SABRE method (Li, Ding and Xie, arXiv:1809.02573) with two changes: gates that
// commute may run in any order, and a swap costs what it adds after merging with the gate before
// it on the same pair, which is often one `cx` and not three.

use super::device::Device;
use super::items::{block, cost, relabel, simplify, swap, Item};
use super::place::{exact, greedy, Meetings};
use crate::rng::SplitMix64;

/// The items in the order in which they can run. On each wire they form groups; the items of a
/// group commute, and wait for all items of the group before.
struct Plan {
    // For every wire, its items and where its groups end.
    wires: Vec<(Vec<u32>, Vec<u32>)>,
    nodes: Vec<Node>,
    n: usize,
}

struct Node {
    wires: Vec<u32>,
    // The qubits and the cost of a two-qubit gate.
    pair: Option<([usize; 2], u8)>,
}

impl Plan {
    fn new(items: &[Item], n: usize, bits: usize) -> Plan {
        let mut wires = vec![(Vec::new(), Vec::new()); n + bits];
        let mut axes = vec![None; n + bits];
        let mut nodes = Vec::with_capacity(items.len());
        for (k, item) in items.iter().enumerate() {
            let mut own: Vec<u32> = Vec::new();
            item.wires(n, &mut |w| {
                if !own.contains(&(w as u32)) {
                    own.push(w as u32);
                }
            });
            for &w in &own {
                let w = w as usize;
                let axis = item.axis(w);
                let (list, ends) = &mut wires[w];
                let joins = matches!((axis, axes[w]), (Some(a), Some(b))
                    if super::math::parallel(a, b).is_some());
                if !joins {
                    if !list.is_empty() {
                        ends.push(list.len() as u32);
                    }
                    axes[w] = axis;
                }
                list.push(k as u32);
            }
            let pair = match item {
                Item::Block(b) => Some((b.q, b.cost as u8)),
                _ => None,
            };
            nodes.push(Node { wires: own, pair });
        }
        for (list, ends) in &mut wires {
            ends.push(list.len() as u32);
        }
        Plan { wires, nodes, n }
    }

    // The same items from the end to the start.
    fn reversed(&self) -> Plan {
        let turn = |(list, ends): &(Vec<u32>, Vec<u32>)| {
            let len = list.len() as u32;
            let mut starts: Vec<u32> = ends.iter().rev().skip(1).map(|e| len - e).collect();
            starts.push(len);
            (list.iter().rev().copied().collect(), starts)
        };
        let node = |n: &Node| Node {
            wires: n.wires.clone(),
            pair: n.pair,
        };
        Plan {
            wires: self.wires.iter().map(turn).collect(),
            nodes: self.nodes.iter().map(node).collect(),
            n: self.n,
        }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Run(u32),
    Swap(usize, usize),
}

/// How far ahead a swap is judged, and how much each later gate counts.
#[derive(Clone, Copy)]
struct Taste {
    ahead: usize,
    fade: f64,
    price: f64,
}

struct Router<'a> {
    plan: &'a Plan,
    device: &'a Device,
    taste: Taste,
    // Where each program qubit is, and which one is on each device qubit.
    at: Vec<usize>,
    who: Vec<usize>,
    // Per wire: the current group, and how many of its items have not run.
    group: Vec<u32>,
    left: Vec<u32>,
    waits: Vec<u32>,
    ran: Vec<bool>,
    ready: Vec<u32>,
    front: Vec<u32>,
    // The next two-qubit gates on each qubit: the partner and the weight. Rebuilt when stale.
    next: Vec<Vec<(usize, f64)>>,
    stale: Vec<bool>,
    // The last pair on each device qubit: the other qubit, whether it swapped, and its cost.
    tail: Vec<(usize, bool, u8)>,
    steps: Vec<Step>,
    cost: i64,
}

const NOBODY: usize = usize::MAX;

fn pair_cost((_, swapped, cost): (usize, bool, u8)) -> i64 {
    match (swapped, cost) {
        (false, c) => i64::from(c),
        (true, 1) => 2,
        (true, _) => 3,
    }
}

impl<'a> Router<'a> {
    fn new(plan: &'a Plan, device: &'a Device, start: &[usize], taste: Taste) -> Router<'a> {
        let mut who = vec![NOBODY; device.num_qubits()];
        for (q, &p) in start.iter().enumerate() {
            who[p] = q;
        }
        let mut r = Router {
            plan,
            device,
            taste,
            at: start.to_vec(),
            who,
            group: vec![0; plan.wires.len()],
            left: plan.wires.iter().map(|w| w.1[0]).collect(),
            waits: plan.nodes.iter().map(|n| n.wires.len() as u32).collect(),
            ran: vec![false; plan.nodes.len()],
            ready: Vec::new(),
            front: Vec::new(),
            next: vec![Vec::new(); plan.n],
            stale: vec![true; plan.n],
            tail: vec![(NOBODY, false, 0); device.num_qubits()],
            steps: Vec::with_capacity(plan.nodes.len() * 2),
            cost: 0,
        };
        for w in 0..plan.wires.len() {
            r.open(w);
        }
        r
    }

    // The items of the current group of a wire no longer wait for that wire.
    fn open(&mut self, w: usize) {
        let (list, ends) = &self.plan.wires[w];
        let g = self.group[w] as usize;
        let start = if g == 0 { 0 } else { ends[g - 1] };
        for &k in &list[start as usize..ends[g] as usize] {
            self.waits[k as usize] -= 1;
            if self.waits[k as usize] == 0 {
                self.ready.push(k);
            }
        }
    }

    fn run(&mut self, k: u32) {
        self.steps.push(Step::Run(k));
        self.ran[k as usize] = true;
        let node = &self.plan.nodes[k as usize];
        if let Some((q, c)) = node.pair {
            self.touch(self.at[q[0]], self.at[q[1]], false, c);
        } else {
            for &w in &node.wires {
                // A one-qubit gate can join the pair before it; anything else ends the pair.
                if (w as usize) < self.plan.n && node.wires.len() > 1 {
                    self.tail[self.at[w as usize]].0 = NOBODY;
                }
            }
        }
        for &w in &node.wires {
            let w = w as usize;
            if w < self.plan.n {
                self.stale[w] = true;
            }
            self.left[w] -= 1;
            let ends = &self.plan.wires[w].1;
            let g = self.group[w] as usize;
            if self.left[w] == 0 && g + 1 < ends.len() {
                self.group[w] += 1;
                self.left[w] = ends[g + 1] - ends[g];
                self.open(w);
            }
        }
    }

    fn touch(&mut self, a: usize, b: usize, swaps: bool, c: u8) {
        let (new, extra) = self.after(a, b, swaps, c);
        self.cost += extra;
        self.tail[a] = (b, new.1, new.2);
        self.tail[b] = (a, new.1, new.2);
    }

    // The last pair on (a, b) after one more gate, and what the gate adds.
    fn after(&self, a: usize, b: usize, swaps: bool, c: u8) -> ((usize, bool, u8), i64) {
        let old = if self.tail[a].0 == b && self.tail[b].0 == a {
            self.tail[a]
        } else {
            (b, false, 0)
        };
        let new = (b, old.1 ^ swaps, (old.2 + c).min(3));
        (new, pair_cost(new) - pair_cost(old))
    }

    fn swap(&mut self, a: usize, b: usize) {
        self.touch(a, b, true, 0);
        self.steps.push(Step::Swap(a, b));
        self.who.swap(a, b);
        for p in [a, b] {
            if self.who[p] != NOBODY {
                self.at[self.who[p]] = p;
            }
        }
    }

    // Runs everything that can run where the qubits are.
    fn settle(&mut self) -> bool {
        let mut any = false;
        let mut k = 0;
        while k < self.front.len() {
            if self.fits(self.front[k]) {
                let node = self.front.swap_remove(k);
                self.run(node);
                any = true;
            } else {
                k += 1;
            }
        }
        while let Some(k) = self.ready.pop() {
            if self.fits(k) {
                self.run(k);
                any = true;
            } else {
                self.front.push(k);
            }
        }
        any
    }

    fn fits(&self, k: u32) -> bool {
        match self.plan.nodes[k as usize].pair {
            Some(([a, b], _)) => self.device.connected(self.at[a], self.at[b]),
            None => true,
        }
    }

    fn look_ahead(&mut self, q: usize) {
        if !std::mem::take(&mut self.stale[q]) {
            return;
        }
        let (list, ends) = &self.plan.wires[q];
        let g = self.group[q] as usize;
        let start = if g == 0 { 0 } else { ends[g - 1] } as usize;
        let mut weight = 1.0;
        let next = &mut self.next[q];
        next.clear();
        for &k in &list[start..] {
            if next.len() == self.taste.ahead {
                break;
            }
            if self.ran[k as usize] {
                continue;
            }
            if let Some(([a, b], _)) = self.plan.nodes[k as usize].pair {
                // A gate that waits for nothing counts in full, however many others do too.
                let now = self.waits[k as usize] == 0;
                next.push((if a == q { b } else { a }, if now { 1.0 } else { weight }));
                weight *= self.taste.fade;
            }
        }
    }

    // How much closer the coming gates get if a and b trade places; less is better.
    fn judge(&self, a: usize, b: usize) -> f64 {
        let mut sum = 0.0;
        for (from, to) in [(a, b), (b, a)] {
            if self.who[from] == NOBODY {
                continue;
            }
            for &(other, weight) in &self.next[self.who[from]] {
                let p = self.at[other];
                if p != to {
                    let d =
                        i32::from(self.device.dist(to, p)) - i32::from(self.device.dist(from, p));
                    sum += weight * f64::from(d);
                }
            }
        }
        sum + self.taste.price * self.after(a, b, true, 0).1 as f64
    }

    fn finish(mut self, r: &mut SplitMix64) -> (Vec<Step>, Vec<usize>, i64) {
        let mut idle = 0;
        let mut recent = vec![0.0f64; self.device.num_qubits()];
        self.settle();
        while !self.front.is_empty() {
            if idle > 20 + self.plan.n / 4 {
                self.force();
            } else {
                let mut best = (f64::INFINITY, 0, 0);
                for k in 0..self.front.len() {
                    let (q, _) = self.plan.nodes[self.front[k] as usize]
                        .pair
                        .expect("a pair");
                    for q in q {
                        let a = self.at[q];
                        self.look_ahead(q);
                        for &b in &self.device.near[a] {
                            if self.who[b] != NOBODY {
                                self.look_ahead(self.who[b]);
                            }
                            // Qubits that just moved wait a little, so the swaps do not go around.
                            let noise = (r.next_u64() >> 40) as f64 * 1e-10;
                            let s = self.judge(a, b) + recent[a].max(recent[b]) + noise;
                            if s < best.0 {
                                best = (s, a, b);
                            }
                        }
                    }
                }
                let (_, a, b) = best;
                self.swap(a, b);
                recent[a] += 0.05;
                recent[b] += 0.05;
                idle += 1;
            }
            if self.settle() {
                idle = 0;
                recent.fill(0.0);
            }
        }
        (self.steps, self.at, self.cost)
    }

    // Brings the qubits of the closest gate together on a shortest way.
    fn force(&mut self) {
        let pair = |k: &u32| self.plan.nodes[*k as usize].pair.expect("a pair").0;
        let far = |k: &&u32| {
            let [a, b] = pair(k);
            self.device.dist(self.at[a], self.at[b])
        };
        let [a, b] = pair(self.front.iter().min_by_key(far).expect("a waiting gate"));
        while !self.device.connected(self.at[a], self.at[b]) {
            let (p, goal) = (self.at[a], self.at[b]);
            let closer = |&&x: &&usize| self.device.dist(x, goal) < self.device.dist(p, goal);
            let x = *self.device.near[p].iter().find(closer).expect("a way");
            self.swap(p, x);
        }
    }
}

/// A routed circuit: its items on device qubits, and where each program qubit starts and ends.
pub(super) struct Routed {
    pub(super) items: Vec<Item>,
    pub(super) start: Vec<usize>,
    pub(super) end: Vec<usize>,
    cost: usize,
}

struct Found {
    start: Vec<usize>,
    steps: Vec<Step>,
    end: Vec<usize>,
    cost: i64,
}

const TASTES: [Taste; 4] = [
    Taste {
        ahead: 12,
        fade: 0.7,
        price: 0.3,
    },
    Taste {
        ahead: 20,
        fade: 0.85,
        price: 0.3,
    },
    Taste {
        ahead: 8,
        fade: 0.5,
        price: 0.5,
    },
    Taste {
        ahead: 20,
        fade: 0.8,
        price: 0.15,
    },
];

/// Routes the items, which must have no more qubits than `part`, a connected part of the device.
pub(super) fn route(
    items: &[Item],
    n: usize,
    bits: usize,
    device: &Device,
    part: &[usize],
    trials: usize,
) -> Routed {
    let mut meet: Meetings = vec![Vec::new(); n];
    count_meetings(items, &mut meet);
    if let Some(start) = exact(&meet, device, part, 20_000 + 50 * n) {
        return emit(items, n, bits, device, &start, None);
    }
    let plan = Plan::new(items, n, bits);
    let back = plan.reversed();
    let trial = |k: usize| -> Found {
        let mut r = SplitMix64(0x5ab7e + k as u64);
        let taste = TASTES[k % TASTES.len()];
        let mut start = greedy(&meet, device, part, &mut r);
        let go = |plan: &Plan, start: &[usize], r: &mut SplitMix64| {
            Router::new(plan, device, start, taste).finish(r)
        };
        let mut best: Option<Found> = None;
        for _ in 0..3 {
            let (steps, end, cost) = go(&plan, &start, &mut r);
            let better = best.as_ref().is_none_or(|b| cost < b.cost);
            let from = std::mem::take(&mut start);
            start = go(&back, &end, &mut r).1;
            if better {
                best = Some(Found {
                    start: from,
                    steps,
                    end,
                    cost,
                });
            }
        }
        best.expect("a pass ran")
    };
    let mut found = spread(trials, &trial);
    found.sort_by_key(|f| f.cost);
    // The estimate is close; the real cost after merging decides between the best few.
    found.truncate(4);
    let real = |k: usize| emit(items, n, bits, device, &found[k].start, Some(&found[k]));
    let done = spread(found.len(), &real);
    done.into_iter()
        .min_by_key(|r| r.cost)
        .expect("a trial ran")
}

fn count_meetings(items: &[Item], meet: &mut Meetings) {
    for item in items {
        match item {
            Item::Block(b) => {
                for (a, b) in [(b.q[0], b.q[1]), (b.q[1], b.q[0])] {
                    match meet[a].iter_mut().find(|m| m.0 == b) {
                        Some(m) => m.1 += 1,
                        None => meet[a].push((b, 1)),
                    }
                }
            }
            Item::Branch { body, .. } => count_meetings(body, meet),
            _ => {}
        }
    }
}

// Runs `f(0..n)` on several threads; the results are in order and do not depend on the threads.
fn spread<T: Send>(n: usize, f: &(impl Fn(usize) -> T + Sync)) -> Vec<T> {
    let threads = if cfg!(target_family = "wasm") {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |t| t.get())
            .min(8)
            .min(n)
    };
    if threads < 2 {
        return (0..n).map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut own = Vec::new();
        loop {
            let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if k >= n {
                return own;
            }
            own.push((k, f(k)));
        }
    };
    let mut all: Vec<(usize, T)> = std::thread::scope(|s| {
        let running: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        let join = |t: std::thread::ScopedJoinHandle<'_, _>| t.join().expect("a routing thread");
        running.into_iter().flat_map(join).collect()
    });
    all.sort_by_key(|x| x.0);
    all.into_iter().map(|x| x.1).collect()
}

// The items on their device qubits, merged with the swaps.
fn emit(
    items: &[Item],
    n: usize,
    bits: usize,
    device: &Device,
    start: &[usize],
    way: Option<&Found>,
) -> Routed {
    let mut end = start.to_vec();
    let all: Vec<Step> = (0..items.len() as u32).map(Step::Run).collect();
    let steps = way.map_or(&all, |w| &w.steps);
    let out = replay(items, steps, n, bits, device, &mut end);
    debug_assert!(way.is_none_or(|w| w.end == end));
    let items = simplify(out, device.num_qubits(), bits);
    Routed {
        cost: cost(&items),
        items,
        start: start.to_vec(),
        end,
    }
}

fn replay(
    items: &[Item],
    steps: &[Step],
    n: usize,
    bits: usize,
    device: &Device,
    at: &mut [usize],
) -> Vec<Item> {
    let mut who = vec![NOBODY; device.num_qubits()];
    for (q, &p) in at.iter().enumerate() {
        who[p] = q;
    }
    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        match *step {
            Step::Run(k) => {
                let mut item = items[k as usize].clone();
                match &mut item {
                    Item::Branch { body, .. } => *body = branch(body, n, bits, device, at),
                    other => relabel(std::slice::from_mut(other), &|q| at[q]),
                }
                out.push(item);
            }
            Step::Swap(a, b) => {
                out.push(Item::Block(block([a, b], swap())));
                who.swap(a, b);
                for p in [a, b] {
                    if who[p] != NOBODY {
                        at[who[p]] = p;
                    }
                }
            }
        }
    }
    out
}

// The body of an `if`, routed from the places `at`. As it may not run, it brings all qubits back.
fn branch(body: &[Item], n: usize, bits: usize, device: &Device, at: &[usize]) -> Vec<Item> {
    let plan = Plan::new(body, n, bits);
    let mut r = SplitMix64(1);
    let steps = Router::new(&plan, device, at, TASTES[0]).finish(&mut r).0;
    let mut out = replay(body, &steps, n, bits, device, &mut at.to_vec());
    for step in steps.iter().rev() {
        if let Step::Swap(a, b) = *step {
            out.push(Item::Block(block([a, b], swap())));
        }
    }
    out
}
