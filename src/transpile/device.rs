use std::collections::VecDeque;

/// The qubits of a device and the pairs of them that a two-qubit gate can act on.
#[derive(Debug, Clone)]
pub struct Device {
    pub(super) near: Vec<Vec<usize>>,
    // Every connected pair once, and for each of its qubits the place of the other in `near`.
    pub(super) pairs: Vec<[(usize, usize); 2]>,
    // Steps between two qubits, `n * a + b`; `FAR` if there is no way.
    dist: Vec<u16>,
}

pub(super) const FAR: u16 = u16::MAX;

impl Device {
    /// A device with qubits `0..qubits` and these connected pairs, in either order.
    ///
    /// # Panics
    ///
    /// If a pair names a qubit that the device does not have, or the same qubit twice.
    pub fn new(qubits: usize, pairs: impl IntoIterator<Item = (usize, usize)>) -> Device {
        let mut near = vec![Vec::new(); qubits];
        for (a, b) in pairs {
            assert!(a < qubits && b < qubits && a != b, "no such pair: {a}, {b}");
            if !near[a].contains(&b) {
                near[a].push(b);
                near[b].push(a);
            }
        }
        let mut dist = vec![FAR; qubits * qubits];
        let mut queue = VecDeque::new();
        for (from, row) in dist.chunks_mut(qubits.max(1)).enumerate() {
            row[from] = 0;
            queue.push_back(from);
            while let Some(a) = queue.pop_front() {
                for &b in &near[a] {
                    if row[b] == FAR {
                        row[b] = row[a] + 1;
                        queue.push_back(b);
                    }
                }
            }
        }
        let place = |a: usize, b: usize| near[a].iter().position(|&x| x == b).expect("a neighbor");
        let pairs = (0..qubits)
            .flat_map(|a| {
                near[a]
                    .iter()
                    .filter(move |&&b| a < b)
                    .map(move |&b| (a, b))
            })
            .map(|(a, b)| [(a, place(a, b)), (b, place(b, a))])
            .collect();
        Device { near, pairs, dist }
    }

    /// Qubits in a row.
    pub fn line(qubits: usize) -> Device {
        Device::new(qubits, (1..qubits).map(|q| (q - 1, q)))
    }

    /// Qubits in a rectangle, numbered row by row.
    pub fn grid(rows: usize, columns: usize) -> Device {
        let right = (0..rows * columns).filter(|q| (q + 1) % columns != 0);
        let down = columns..rows * columns;
        let pairs = right
            .map(|q| (q, q + 1))
            .chain(down.map(|q| (q - columns, q)));
        Device::new(rows * columns, pairs)
    }

    /// Every qubit connected to every other.
    pub fn all_to_all(qubits: usize) -> Device {
        Device::new(
            qubits,
            (0..qubits).flat_map(|b| (0..b).map(move |a| (a, b))),
        )
    }

    /// The number of qubits.
    pub fn num_qubits(&self) -> usize {
        self.near.len()
    }

    /// Whether a two-qubit gate can act on this pair.
    pub fn connected(&self, a: usize, b: usize) -> bool {
        self.dist(a, b) == 1
    }

    pub(super) fn dist(&self, a: usize, b: usize) -> u16 {
        self.dist[a * self.near.len() + b]
    }

    // The largest set of qubits that are all connected with each other over some path.
    pub(super) fn largest_part(&self) -> Vec<usize> {
        let n = self.near.len();
        let part = |a: usize| (0..n).filter(move |&b| self.dist(a, b) != FAR);
        let first = (0..n).filter(|&a| part(a).next() == Some(a));
        let best = first.max_by_key(|&a| part(a).count());
        best.map_or(Vec::new(), |a| part(a).collect())
    }
}
