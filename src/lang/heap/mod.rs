// The traced heap (docs/design/heap.md): objects of 8-byte headers and 16-byte cells that never
// move, freed by marking what the roots reach and sweeping the rest. Marking runs a little at a
// time while the program allocates: `barrier` keeps whatever was reachable when it began, and
// objects made meanwhile are born marked. Only `collect` looks at roots, so allocating never
// frees an object the caller still holds.

use std::alloc::{alloc, alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use super::interp::Value;

pub mod shapes;
#[cfg(test)]
mod tests;

/// The address of an object's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ref(pub u64);

/// Index of a `Shape`; 0 is no object.
pub type ShapeId = u32;

/// Bytes before an object's fields or elements: the shape, then the length of an array or text.
pub const HEADER: usize = 8;

/// A struct stored inside the object `owner`: its fields are where they would be if an object of
/// type `ty` began `at` bytes after `owner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub owner: Ref,
    pub at: u32,
    pub ty: super::ast::TyId,
}

/// Where an object keeps references.
#[derive(Debug, Clone)]
pub enum Refs {
    // Numbers or text: never looked into.
    None,
    // At these byte offsets from the header.
    At(Box<[u32]>),
    // Every element is one.
    Elements,
    // The elements are structs of `size` bytes, each with references at these offsets from its
    // own start.
    Strided { size: u32, at: Box<[u32]> },
    // In the Rust value that the word after the header points at.
    Host,
}

/// A Rust value owned by an object: dropped with it.
pub trait Host {
    fn trace(&self, see: &mut dyn FnMut(Ref));

    /// The value of an object the `ir` engine made (src/lang/ir/objects.rs).
    fn value(&self) -> Option<&Value> {
        None
    }
}

type HostBox = Box<dyn Host>;

/// Shows its argument every reference held outside of objects.
pub type Roots<'a> = &'a mut dyn FnMut(&mut dyn FnMut(Ref));

/// Words of native stacks, which may point into objects or be anything else.
pub type Words<'a> = &'a mut dyn Iterator<Item = u64>;

const BLOCK: usize = 256 << 10;
/// Every object begins at a multiple of this.
pub const GRAIN: usize = 16;
// A block begins with `Block`, then one state byte per cell, up to `CELLS`.
const CELLS: usize = 16 << 10;
const STATES: usize = 64;
const LARGEST: usize = 8 << 10;
const SIZES: [u32; 28] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 2048, 2560, 3072, 4096, 6144, 8192,
];

// The first run of a size takes this many bytes, and each one after it twice as many as the one
// before: handing out a run writes to all of it, and most programs make few objects of most sizes.
const FIRST_RUN: usize = 16 << 10;

// The states of a cell. A cell given to a run is `OLD` or `MARKED` before its object exists; its
// header is 0 until then.
const FREE: u8 = 0;
const OLD: u8 = 1;
const MARKED: u8 = 2;

// What freed cells hold in the stress mode.
const POISON: u8 = 0xDB;

struct Block {
    cell: u32,
    cells: u32,
    size: u8,
    // Whether some object of it is a `Refs::Host`.
    hosts: bool,
    // Whether its states are those of the last finished marking.
    stale: bool,
}

const _: () = assert!(std::mem::size_of::<Block>() <= STATES);

#[repr(C)]
struct Size {
    // The free cells being handed out, `cur..end`. Native code reads and moves `cur` (`View`).
    cur: usize,
    end: usize,
    // Blocks of this size, the one to look at next and the cell in it.
    blocks: Vec<usize>,
    next: usize,
    cell: usize,
    // The most bytes the next run takes.
    run: usize,
}

struct Large {
    bytes: usize,
    state: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Phase {
    // Sweeping what the last marking left, or done with it.
    Idle = 0,
    Marking = 1,
}

/// Where native code finds the parts of a heap it uses itself. Good while the heap stays where
/// it is.
#[derive(Clone, Copy)]
#[cfg(feature = "jit")]
pub struct View {
    /// Of the free cells of each size (`Heap::cell`): the next one, then the end of the run.
    pub sizes: *mut u8,
    /// Not 0 while references must be shown to `barrier` before they are overwritten.
    pub marking: *const u8,
}

/// What the heap did, for tests and measurements.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub cycles: u64,
    /// Bytes of the objects the last marking kept, and those made during it.
    pub live: usize,
    /// Bytes of all blocks and large objects.
    pub held: usize,
}

pub struct Heap {
    shapes: Rc<[Refs]>,
    class: Box<[u8; LARGEST / GRAIN + 1]>,
    sizes: Vec<Size>,
    known: HashSet<usize>,
    lowest: usize,
    highest: usize,
    empty: Vec<usize>,
    sweep: Vec<usize>,
    large: BTreeMap<usize, Large>,
    // Marked objects whose references are still to be followed, from element `.1` on.
    gray: Vec<(Ref, u32)>,
    phase: Phase,
    // Bytes allocated since the last cycle began, and when the next one is due.
    since: usize,
    goal: usize,
    least: usize,
    marked: usize,
    // Bytes allocated but not yet paid for with marking.
    debt: usize,
    stress: bool,
    // Whether freed cells are overwritten.
    poison: bool,
    pub stats: Stats,
}

// Bytes looked at per byte allocated, so that marking ends long before the heap doubles.
const PACE: usize = 3;
// Marking is not worth starting for less.
const SLICE: usize = 32 << 10;
// Elements of one array followed at a time.
const CHUNK: usize = 2048;

fn block_layout() -> Layout {
    Layout::from_size_align(BLOCK, BLOCK).expect("block layout")
}

fn large_layout(bytes: usize) -> Layout {
    Layout::from_size_align(bytes, GRAIN).expect("object layout")
}

impl Heap {
    /// A heap for objects of `shapes`: shape 0 is not used. It asks for its first collection
    /// after `least` bytes. With `stress` it always asks, and freed cells are overwritten.
    pub fn new(shapes: Vec<Refs>, least: usize, stress: bool) -> Heap {
        let mut class = Box::new([0u8; LARGEST / GRAIN + 1]);
        let mut k = 0;
        for (n, c) in class.iter_mut().enumerate() {
            if n * GRAIN > SIZES[k] as usize {
                k += 1;
            }
            *c = k as u8;
        }
        Heap {
            shapes: shapes.into(),
            class,
            sizes: SIZES
                .iter()
                .map(|_| Size {
                    cur: 0,
                    end: 0,
                    blocks: Vec::new(),
                    next: 0,
                    cell: 0,
                    run: FIRST_RUN,
                })
                .collect(),
            known: HashSet::new(),
            lowest: usize::MAX,
            highest: 0,
            empty: Vec::new(),
            sweep: Vec::new(),
            large: BTreeMap::new(),
            gray: Vec::new(),
            phase: Phase::Idle,
            since: 0,
            goal: least,
            least,
            marked: 0,
            debt: 0,
            stress,
            poison: stress,
            stats: Stats::default(),
        }
    }

    /// Overwrites freed cells from now on (tests).
    pub fn poison(&mut self) {
        self.poison = true;
    }

    /// Marks one object, or begins a cycle if none is under way: called at every safe point, it
    /// keeps the heap marking nearly all the time (tests).
    pub fn creep(&mut self, roots: Roots, words: Words) {
        if self.phase == Phase::Marking {
            self.mark(1);
        } else {
            self.since = self.goal;
            self.collect(roots, words);
        }
    }

    #[cfg(feature = "jit")]
    pub fn view(&mut self) -> View {
        View {
            sizes: self.sizes.as_mut_ptr().cast(),
            marking: std::ptr::from_ref(&self.phase).cast(),
        }
    }

    /// For an object of `body` bytes after its header: where `View::sizes` has its free cells, and
    /// the size of one. `None` if it gets no cell.
    #[cfg(feature = "jit")]
    pub fn cell(body: usize) -> Option<(usize, usize)> {
        let k = SIZES.iter().position(|s| *s as usize >= body + HEADER)?;
        Some((k * std::mem::size_of::<Size>(), SIZES[k] as usize))
    }

    /// Whether the caller should `collect` at its next safe point.
    pub fn due(&self) -> bool {
        self.stress || self.debt >= SLICE || (self.phase == Phase::Idle && self.since >= self.goal)
    }

    /// Whether `barrier` has something to do.
    pub fn marking(&self) -> bool {
        self.phase == Phase::Marking
    }

    /// A new object of `shape` with `body` bytes after its header, all 0, and `len` in the header.
    pub fn alloc(&mut self, shape: ShapeId, len: u32, body: usize) -> Ref {
        debug_assert!(shape != 0 && (shape as usize) < self.shapes.len());
        let bytes = body + HEADER;
        let p = if bytes > LARGEST {
            self.alloc_large(bytes)
        } else {
            let k = self.class[bytes.div_ceil(GRAIN)] as usize;
            if self.sizes[k].cur == self.sizes[k].end {
                self.refill(k);
            }
            let s = &mut self.sizes[k];
            let p = s.cur;
            s.cur += SIZES[k] as usize;
            // SAFETY: `cur..end` are free cells of a block of this size.
            unsafe { std::ptr::write_bytes((p + HEADER) as *mut u8, 0, body) };
            p
        };
        // SAFETY: `p` is the start of at least `HEADER` bytes of its own.
        unsafe { *(p as *mut u64) = u64::from(shape) | u64::from(len) << 32 };
        Ref(p as u64)
    }

    /// An object that owns `host`; `outside` is about how many bytes that takes.
    pub fn alloc_host(&mut self, shape: ShapeId, host: HostBox, outside: usize) -> Ref {
        debug_assert!(matches!(self.shapes[shape as usize], Refs::Host));
        let r = self.alloc(shape, 0, 8);
        let at = Box::into_raw(Box::new(host));
        // SAFETY: the object has room for one word, and lies in a block (it is small).
        unsafe {
            *((r.0 as usize + HEADER) as *mut *mut HostBox) = at;
            (*block_of(r.0 as usize)).hosts = true;
        }
        self.grew(outside);
        r
    }

    /// The value `alloc_host` was given.
    ///
    /// # Safety
    /// `r` is a live object of a `Refs::Host` shape.
    pub unsafe fn host<'a>(r: Ref) -> &'a dyn Host {
        unsafe { &***((r.0 as usize + HEADER) as *const *const HostBox) }
    }

    /// Counts memory a host value took since it was made.
    pub fn grew(&mut self, bytes: usize) {
        self.since += bytes;
        self.debt += bytes;
    }

    /// To be called before a reference in an object is overwritten or dropped: `old` is it, or 0.
    pub fn barrier(&mut self, old: u64) {
        if self.phase == Phase::Marking && old != 0 {
            self.shade(Ref(old));
        }
    }

    /// Frees `r` at once if that is cheap and safe: nothing refers to it, and it was shown to
    /// `barrier`.
    pub fn give_up(&mut self, r: Ref) {
        let p = r.0 as usize;
        if self.phase == Phase::Marking || self.large_mut(p).is_none() {
            return;
        }
        if let Some(l) = self.large.remove(&p) {
            self.stats.held -= l.bytes;
            // SAFETY: allocated with this layout, and no longer referred to.
            unsafe { dealloc(p as *mut u8, large_layout(l.bytes)) };
        }
    }

    /// Does the marking or sweeping that is owed, and begins a cycle if it is time. `roots` shows
    /// every reference the program holds outside of objects, except those among `words`. With
    /// `stress` a whole cycle runs here.
    pub fn collect(&mut self, roots: Roots, words: Words) {
        if self.stress {
            self.finish();
        } else {
            // What `grew` counted: allocating pays for the rest.
            self.pay(0);
            if self.phase == Phase::Marking || self.since < self.goal {
                return;
            }
        }
        while let Some(b) = self.sweep.pop() {
            self.sweep_block(b);
        }
        self.phase = Phase::Marking;
        self.since = 0;
        self.debt = 0;
        self.marked = 0;
        self.stats.cycles += 1;
        // What is left of each run is handed out during the marking.
        for (k, size) in SIZES.iter().enumerate() {
            let (cur, end) = (self.sizes[k].cur, self.sizes[k].end);
            self.set_states(cur, end, *size as usize, MARKED);
        }
        let mut found = Vec::new();
        roots(&mut |r| found.push(r));
        // Every block is swept now, so a word that points at a dead object finds nothing.
        found.extend(words.filter_map(|w| self.object_at(w)));
        for r in found {
            self.shade(r);
        }
        if self.stress {
            self.finish();
            while let Some(b) = self.sweep.pop() {
                self.sweep_block(b);
            }
        }
    }

    /// The object that `addr` is in, header included.
    pub fn object_at(&self, addr: u64) -> Option<Ref> {
        let a = addr as usize;
        let base = a & !(BLOCK - 1);
        if (self.lowest..=self.highest).contains(&base) && self.known.contains(&base) {
            let at = a - base;
            if at < CELLS {
                return None;
            }
            // SAFETY: `base` is a block of this heap.
            let b = unsafe { &*(base as *const Block) };
            let i = (at - CELLS) / b.cell as usize;
            let p = base + CELLS + i * b.cell as usize;
            let there = i < b.cells as usize
                && unsafe { *state(base, i) } != FREE
                && unsafe { *(p as *const u64) } != 0;
            // A dead object that is not swept yet may refer to cells that are.
            let dead = b.stale && unsafe { *state(base, i) } != MARKED;
            return (there && !dead).then_some(Ref(p as u64));
        }
        let (&p, l) = self.large.range(..=a).next_back()?;
        (a < p + l.bytes).then_some(Ref(p as u64))
    }

    /// The shape and the length in an object's header.
    ///
    /// # Safety
    /// `r` is a live object.
    pub unsafe fn header(r: Ref) -> (ShapeId, u32) {
        let w = unsafe { *(r.0 as *const u64) };
        (w as u32, (w >> 32) as u32)
    }

    fn alloc_large(&mut self, bytes: usize) -> usize {
        self.pay(bytes);
        // SAFETY: the size is not 0.
        let p = unsafe { alloc_zeroed(large_layout(bytes)) } as usize;
        if p == 0 {
            handle_alloc_error(large_layout(bytes));
        }
        let state = if self.phase == Phase::Marking {
            self.marked += bytes;
            MARKED
        } else {
            OLD
        };
        self.large.insert(p, Large { bytes, state });
        self.stats.held += bytes;
        p
    }

    // Gives size `k` its next run of free cells.
    #[cold]
    #[inline(never)]
    fn refill(&mut self, k: usize) {
        let step = SIZES[k] as usize;
        loop {
            let s = &self.sizes[k];
            let Some(&base) = s.blocks.get(s.next) else {
                let b = self.new_block(k);
                self.sizes[k].blocks.push(b);
                continue;
            };
            // SAFETY: a block of this heap.
            if unsafe { (*(base as *const Block)).stale } {
                self.sweep_block(base);
            }
            let cells = unsafe { (*(base as *const Block)).cells } as usize;
            let mut i = self.sizes[k].cell;
            let most = (self.sizes[k].run / step).max(1);
            // SAFETY: `i` stays below `cells`.
            unsafe {
                while i < cells && *state(base, i) != FREE {
                    i += 1;
                }
                let from = i;
                let cells = cells.min(from + most);
                while i < cells && *state(base, i) == FREE {
                    i += 1;
                }
                if from < i {
                    let (cur, end) = (base + CELLS + from * step, base + CELLS + i * step);
                    let s = &mut self.sizes[k];
                    (s.cur, s.end, s.cell) = (cur, end, i);
                    s.run = (s.run * 2).min(BLOCK);
                    let marking = self.phase == Phase::Marking;
                    self.set_states(cur, end, step, if marking { MARKED } else { OLD });
                    let mut p = cur;
                    while p < end {
                        *(p as *mut u64) = 0;
                        p += step;
                    }
                    if marking {
                        self.marked += end - cur;
                    }
                    self.pay(end - cur);
                    return;
                }
            }
            let s = &mut self.sizes[k];
            s.next += 1;
            s.cell = 0;
        }
    }

    // Counts `bytes` more, and does the marking or sweeping they owe.
    fn pay(&mut self, bytes: usize) {
        self.grew(bytes);
        if self.debt < SLICE {
            return;
        }
        let owed = std::mem::take(&mut self.debt);
        match self.phase {
            Phase::Marking => self.mark(owed.saturating_mul(PACE)),
            Phase::Idle => {
                for _ in 0..(owed * PACE).div_ceil(BLOCK) {
                    let Some(b) = self.sweep.pop() else { break };
                    self.sweep_block(b);
                }
            }
        }
    }

    fn new_block(&mut self, k: usize) -> usize {
        let p = self.empty.pop().unwrap_or_else(|| {
            // SAFETY: the layout is not empty.
            let p = unsafe { alloc(block_layout()) } as usize;
            if p == 0 {
                handle_alloc_error(block_layout());
            }
            self.stats.held += BLOCK;
            p
        });
        self.known.insert(p);
        self.lowest = self.lowest.min(p);
        self.highest = self.highest.max(p);
        let cells = (BLOCK - CELLS) / SIZES[k] as usize;
        let cells = cells.min(CELLS - STATES);
        // SAFETY: the block is `BLOCK` bytes of its own.
        unsafe {
            std::ptr::write_bytes(p as *mut u8, FREE, CELLS);
            *(p as *mut Block) = Block {
                cell: SIZES[k],
                cells: cells as u32,
                size: k as u8,
                hosts: false,
                stale: false,
            };
        }
        p
    }

    fn set_states(&mut self, cur: usize, end: usize, step: usize, to: u8) {
        if cur == end {
            return;
        }
        let base = cur & !(BLOCK - 1);
        let i = (cur - base - CELLS) / step;
        // SAFETY: `cur..end` are cells of the block at `base`.
        unsafe { std::ptr::write_bytes(state(base, i), to, (end - cur) / step) };
    }

    // Marks an object and leaves its references for `mark`. The marking loop is as fast as this is:
    // left to the compiler, a change elsewhere made `binarytrees` a quarter slower.
    #[inline(always)]
    fn shade(&mut self, r: Ref) {
        let p = r.0 as usize;
        let bytes = if let Some(l) = self.large_mut(p) {
            if l.state == MARKED {
                return;
            }
            l.state = MARKED;
            l.bytes
        } else {
            // SAFETY: an object of this heap that is not large lies in a block.
            unsafe {
                let b = block_of(p);
                let step = (*b).cell as usize;
                let s = state(b as usize, (p - b as usize - CELLS) / step);
                if *s == MARKED {
                    return;
                }
                *s = MARKED;
                step
            }
        };
        self.marked += bytes;
        // SAFETY: `r` is an object of this heap.
        let shape = unsafe { Heap::header(r) }.0;
        if !matches!(self.shapes[shape as usize], Refs::None) {
            self.gray.push((r, 0));
        }
    }

    // The entry of `p` if it is a large object. Those begin at any multiple of `GRAIN`, but never
    // in a block of this heap.
    #[inline(always)]
    fn large_mut(&mut self, p: usize) -> Option<&mut Large> {
        if self.large.is_empty() || self.known.contains(&(p & !(BLOCK - 1))) {
            return None;
        }
        self.large.get_mut(&p)
    }

    // Follows references until about `budget` bytes are looked at, or all are.
    fn mark(&mut self, mut budget: usize) {
        let shapes = self.shapes.clone();
        while let Some((r, from)) = self.gray.pop() {
            // SAFETY: gray objects are live, and their shape says where references are.
            let seen = unsafe {
                let (shape, len) = Heap::header(r);
                let word = |at: usize| *((r.0 as usize + at) as *const u64);
                let see = |heap: &mut Heap, w: u64| {
                    if w != 0 {
                        heap.shade(Ref(w));
                    }
                };
                match &shapes[shape as usize] {
                    Refs::None => 0,
                    Refs::At(at) => {
                        for o in at.iter() {
                            see(self, word(*o as usize));
                        }
                        at.len()
                    }
                    Refs::Elements => {
                        let end = (from as usize + CHUNK).min(len as usize);
                        if end < len as usize {
                            self.gray.push((r, end as u32));
                        }
                        for i in from as usize..end {
                            see(self, word(HEADER + 8 * i));
                        }
                        end - from as usize
                    }
                    Refs::Strided { size, at } => {
                        let from = from as usize;
                        let end = (from + (CHUNK / at.len().max(1)).max(1)).min(len as usize);
                        if end < len as usize {
                            self.gray.push((r, end as u32));
                        }
                        for i in from..end {
                            let elem = HEADER + *size as usize * i;
                            for o in at.iter() {
                                see(self, word(elem + *o as usize));
                            }
                        }
                        (end - from) * at.len()
                    }
                    Refs::Host => {
                        let mut n = 0;
                        Heap::host(r).trace(&mut |x| {
                            n += 1;
                            see(self, x.0);
                        });
                        n
                    }
                }
            };
            let cost = 32 + 8 * seen;
            if budget <= cost && !self.gray.is_empty() {
                return;
            }
            budget = budget.saturating_sub(cost);
        }
        self.end_marking();
    }

    fn finish(&mut self) {
        if self.phase == Phase::Marking {
            self.mark(usize::MAX);
        }
    }

    // Everything reachable is marked: the rest is garbage from here on.
    fn end_marking(&mut self) {
        self.phase = Phase::Idle;
        self.stats.live = self.marked;
        self.goal = self.marked.max(self.least);
        self.since = 0;
        for s in &mut self.sizes {
            (s.next, s.cell) = (0, 0);
            for &b in &s.blocks {
                // SAFETY: a block of this heap.
                unsafe { (*(b as *mut Block)).stale = true };
                self.sweep.push(b);
            }
        }
        let shapes = &self.shapes;
        let held = &mut self.stats.held;
        self.large.retain(|&p, l| {
            let live = l.state == MARKED;
            l.state = OLD;
            if !live {
                *held -= l.bytes;
                // SAFETY: allocated with this layout, and nothing refers to it any more.
                unsafe {
                    debug_assert!(!matches!(
                        shapes[Heap::header(Ref(p as u64)).0 as usize],
                        Refs::Host
                    ));
                    dealloc(p as *mut u8, large_layout(l.bytes));
                }
            }
            live
        });
    }

    // Frees the unmarked cells of a block; an empty one goes back to `empty`.
    fn sweep_block(&mut self, base: usize) {
        // SAFETY: a block of this heap; `i` is below its number of cells.
        unsafe {
            let b = base as *mut Block;
            if !self.known.contains(&base) || !(*b).stale {
                return;
            }
            (*b).stale = false;
            let step = (*b).cell as usize;
            let mut used = false;
            for i in 0..(*b).cells as usize {
                let s = state(base, i);
                match *s {
                    MARKED => {
                        *s = OLD;
                        used = true;
                    }
                    OLD => {
                        let p = base + CELLS + i * step;
                        if (*b).hosts {
                            self.drop_host(p);
                        }
                        *s = FREE;
                        if self.poison {
                            std::ptr::write_bytes(p as *mut u8, POISON, step);
                        }
                    }
                    _ => {}
                }
            }
            let k = (*b).size as usize;
            if used {
                return;
            }
            // `refill` holds an index into the list: only blocks after it leave.
            let first = self.sizes[k].next + 1;
            let mut later = self.sizes[k].blocks.iter().skip(first);
            if let Some(n) = later.position(|&x| x == base) {
                let n = n + first;
                self.sizes[k].blocks.swap_remove(n);
                self.known.remove(&base);
                if self.empty.len() * 4 > self.known.len() + 16 {
                    dealloc(base as *mut u8, block_layout());
                    self.stats.held -= BLOCK;
                } else {
                    self.empty.push(base);
                }
            }
        }
    }

    // SAFETY: `p` is a dead cell that has not been freed.
    unsafe fn drop_host(&mut self, p: usize) {
        unsafe {
            let shape = *(p as *const u64) as u32;
            if shape != 0 && matches!(self.shapes[shape as usize], Refs::Host) {
                drop(Box::from_raw(*((p + HEADER) as *const *mut HostBox)));
            }
        }
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        // SAFETY: nothing outlives the heap; every block and large object is freed once.
        unsafe {
            for &base in &self.known.clone() {
                let b = base as *const Block;
                for i in 0..(*b).cells as usize {
                    if (*b).hosts && *state(base, i) != FREE {
                        self.drop_host(base + CELLS + i * (*b).cell as usize);
                    }
                }
                dealloc(base as *mut u8, block_layout());
            }
            for &base in &self.empty {
                dealloc(base as *mut u8, block_layout());
            }
            for (&p, l) in &self.large {
                dealloc(p as *mut u8, large_layout(l.bytes));
            }
        }
    }
}

#[inline(always)]
fn block_of(p: usize) -> *mut Block {
    (p & !(BLOCK - 1)) as *mut Block
}

// SAFETY: `base` is a block and `i` below its number of cells.
#[inline(always)]
unsafe fn state(base: usize, i: usize) -> *mut u8 {
    (base + STATES + i) as *mut u8
}
