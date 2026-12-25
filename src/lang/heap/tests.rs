// The heap without an engine: a small program of random stores is run against a model that knows
// what is reachable, with collections in steps and after every operation.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::super::ast::{Ty, TyId};
use super::shapes::{self, Kind, Object, Shapes};
use super::*;

const LEAF: ShapeId = 1; // text or numbers
const PAIR: ShapeId = 2; // two references, then a number
const LIST: ShapeId = 3; // elements
const HOST: ShapeId = 4;
const PARTS: ShapeId = 5; // elements of a number, then two references

fn heap(least: usize, stress: bool) -> Heap {
    let shapes = vec![
        Refs::None,
        Refs::None,
        Refs::At([8, 16].into()),
        Refs::Elements,
        Refs::Host,
        Refs::Strided {
            size: 24,
            at: [8, 16].into(),
        },
    ];
    Heap::new(shapes, least, stress)
}

fn get(r: Ref, at: usize) -> u64 {
    unsafe { *((r.0 as usize + HEADER + 8 * at) as *const u64) }
}

fn put(h: &mut Heap, r: Ref, at: usize, v: u64, reference: bool) {
    if reference {
        h.barrier(get(r, at));
    }
    unsafe { *((r.0 as usize + HEADER + 8 * at) as *mut u64) = v };
}

fn pair(h: &mut Heap, a: u64, b: u64, n: u64) -> Ref {
    let r = h.alloc(PAIR, 0, 24);
    put(h, r, 0, a, true);
    put(h, r, 1, b, true);
    put(h, r, 2, n, false);
    r
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 33) as usize % n
    }
}

// Objects by number: `edges` is what each refers to. The number is stored in the object too.
#[derive(Default)]
struct Model {
    at: HashMap<u64, (Ref, Vec<u64>)>,
    next: u64,
}

impl Model {
    fn reachable(&self, roots: &[u64]) -> HashSet<u64> {
        let mut seen = HashSet::new();
        let mut todo: Vec<u64> = roots.iter().copied().filter(|&n| n != 0).collect();
        while let Some(n) = todo.pop() {
            if seen.insert(n) {
                todo.extend(self.at[&n].1.iter().filter(|&&m| m != 0));
            }
        }
        seen
    }
}

// Stores, drops and allocates at random among 40 roots, then checks every reachable object.
fn random_program(seed: u64, steps: usize, least: usize, stress: bool) -> Stats {
    let mut h = heap(least, stress);
    let mut m = Model::default();
    let mut rng = Rng(seed);
    let mut roots = [0u64; 40];
    let word = |m: &Model, n: u64| if n == 0 { 0 } else { m.at[&n].0 .0 };
    for step in 0..steps {
        let (a, b) = (roots[rng.below(40)], roots[rng.below(40)]);
        let slot = rng.below(40);
        match rng.below(8) {
            0..=3 => {
                let r = pair(&mut h, word(&m, a), word(&m, b), 0);
                m.next += 1;
                put(&mut h, r, 2, m.next, false);
                m.at.insert(m.next, (r, vec![a, b]));
                roots[slot] = m.next;
            }
            4 => {
                // An array of references, now and then a large one.
                let n = if rng.below(20) == 0 {
                    3000
                } else {
                    1 + rng.below(30)
                };
                let r = h.alloc(LIST, n as u32, 8 * n);
                put(&mut h, r, 0, word(&m, a), true);
                put(&mut h, r, n - 1, word(&m, b), true);
                m.next += 1;
                let edges = if n == 1 { vec![b] } else { vec![a, b] };
                m.at.insert(m.next, (r, edges));
                roots[slot] = m.next;
            }
            5 | 6 if a != 0 => {
                let (r, edges) = m.at[&a].clone();
                if unsafe { Heap::header(r) }.0 == PAIR {
                    let side = rng.below(2);
                    put(&mut h, r, side, word(&m, b), true);
                    let mut edges = edges;
                    edges[side] = b;
                    m.at.insert(a, (r, edges));
                } else {
                    // Follow a reference: the root moves into the graph.
                    roots[slot] = edges[0];
                }
            }
            _ => roots[slot] = 0,
        }
        if h.due() {
            let held: Vec<Ref> = roots
                .iter()
                .filter(|&&n| n != 0)
                .map(|n| m.at[n].0)
                .collect();
            h.collect(
                &mut |see| held.iter().for_each(|&r| see(r)),
                &mut std::iter::empty(),
            );
        }
        if step % 512 == 0 || step + 1 == steps {
            let live = m.reachable(&roots);
            m.at.retain(|n, _| live.contains(n));
            for (n, (r, edges)) in &m.at {
                let (shape, len) = unsafe { Heap::header(*r) };
                assert_eq!(h.object_at(r.0), Some(*r), "{n}");
                assert_eq!(h.object_at(r.0 + 9), Some(*r), "{n}");
                let ends = if shape == PAIR {
                    assert_eq!(get(*r, 2), *n);
                    [get(*r, 0), get(*r, 1)]
                } else {
                    assert_eq!(shape, LIST);
                    [get(*r, 0), get(*r, len as usize - 1)]
                };
                assert_eq!(ends[0], word(&m, edges[0]), "{n}");
                assert_eq!(ends[1], word(&m, *edges.last().unwrap()), "{n}");
            }
        }
    }
    h.stats
}

#[test]
fn reachable_objects_stay_and_keep_their_contents() {
    for seed in 0..6 {
        // A cycle about every 100 KB, marked in steps while the program goes on.
        let s = random_program(seed, 60_000, 100 << 10, false);
        assert!(s.cycles > 5, "{s:?}");
        // Garbage in cycles is freed too: the program makes far more than it holds.
        assert!(s.held < 24 << 20, "{s:?}");
        let s = random_program(seed + 100, 1500, 0, true);
        assert_eq!(s.cycles, 1500);
    }
}

// QXIDE_STRESS_SEED=7300 QXIDE_STRESS_CASES=200 cargo test --bin qxide more_reachable -- --ignored
#[test]
#[ignore = "takes a while"]
fn more_reachable_objects_stay() {
    let number = |name: &str| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    let first = number("QXIDE_STRESS_SEED").unwrap_or(0);
    for seed in first..first + number("QXIDE_STRESS_CASES").unwrap_or(20) {
        let s = random_program(seed, 60_000, 100 << 10, false);
        assert!(s.cycles > 5 && s.held < 24 << 20, "seed {seed}: {s:?}");
        random_program(seed, 1500, 0, true);
    }
}

#[test]
fn references_inside_elements_are_followed() {
    // None, one, and more than are looked at in one step.
    for n in [0, 1, CHUNK / 2, CHUNK / 2 + 1, 3 * CHUNK] {
        let mut h = heap(usize::MAX, false);
        let parts = h.alloc(PARTS, n as u32, 24 * n);
        let gone = h.alloc(LEAF, 0, 8);
        put(&mut h, gone, 0, 7, false);
        for i in 0..n {
            // The number looks like a reference and must not count as one.
            put(&mut h, parts, 3 * i, gone.0, false);
            for k in 1..3 {
                let leaf = h.alloc(LEAF, 0, 8);
                put(&mut h, leaf, 0, (3 * i + k) as u64, false);
                put(&mut h, parts, 3 * i + k, leaf.0, true);
            }
        }
        let all = |h: &mut Heap| {
            h.poison();
            h.stress = true;
            h.collect(&mut |see| see(parts), &mut std::iter::empty());
        };
        all(&mut h);
        for i in 0..n {
            for k in 1..3 {
                let leaf = Ref(get(parts, 3 * i + k));
                assert_eq!(get(leaf, 0), (3 * i + k) as u64, "{n} elements");
            }
        }
        assert_ne!(get(gone, 0), 7, "{n} elements");
        // What an element no longer refers to goes, and its neighbours stay.
        if n > 0 {
            let (last, first) = (get(parts, 3 * n - 1), get(parts, 1));
            put(&mut h, parts, 3 * n - 1, 0, true);
            all(&mut h);
            assert_ne!(get(Ref(last), 0), (3 * n - 1) as u64);
            assert_eq!(get(Ref(first), 0), 1);
        }
    }
}

#[test]
fn garbage_that_refers_to_itself_is_freed() {
    let mut h = heap(1 << 20, false);
    for _ in 0..2_000_000 {
        let a = pair(&mut h, 0, 0, 1);
        let b = pair(&mut h, a.0, a.0, 2);
        put(&mut h, a, 0, b.0, true);
        if h.due() {
            h.collect(&mut |_| {}, &mut std::iter::empty());
        }
    }
    assert!(
        h.stats.cycles > 20 && h.stats.held < 8 << 20,
        "{:?}",
        h.stats
    );
}

#[test]
fn what_was_reachable_when_marking_began_stays_until_it_ends() {
    let mut h = heap(0, false);
    // A long chain behind one root. While it is marked, its end moves to a place that was
    // already looked at, and its old place is overwritten.
    let mut head = pair(&mut h, 0, 0, 7);
    let end = head;
    for n in 0..500_000 {
        head = pair(&mut h, head.0, 0, n);
    }
    let holder = pair(&mut h, head.0, 0, 0);
    h.collect(&mut |see| see(holder), &mut std::iter::empty());
    // Far enough to have looked at `holder`, far from the end of the chain.
    for _ in 0..20_000 {
        h.alloc(LEAF, 0, 24);
    }
    assert!(h.marking());
    let mut at = head;
    while get(at, 0) != end.0 {
        at = Ref(get(at, 0));
    }
    put(&mut h, holder, 1, end.0, true);
    put(&mut h, at, 0, 0, true);
    while h.marking() {
        h.alloc(LEAF, 0, 56);
    }
    // One more full cycle's worth of allocation reuses whatever was freed.
    for _ in 0..200_000 {
        let r = h.alloc(LEAF, 0, 24);
        unsafe { std::ptr::write_bytes((r.0 as usize + HEADER) as *mut u8, 0xFF, 24) };
    }
    assert_eq!((get(end, 2), get(holder, 1)), (7, end.0));
}

struct Held(Rc<Cell<i32>>, Vec<Ref>);

impl Host for Held {
    fn trace(&self, see: &mut dyn FnMut(Ref)) {
        self.1.iter().for_each(|&r| see(r));
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[test]
fn host_values_are_traced_and_dropped_once() {
    let count = Rc::new(Cell::new(0));
    let mut h = heap(0, true);
    let make = |h: &mut Heap, refs| {
        count.set(count.get() + 1);
        h.alloc_host(HOST, Box::new(Held(count.clone(), refs)), 100)
    };
    let inner = pair(&mut h, 0, 0, 5);
    let kept = make(&mut h, vec![inner]);
    for _ in 0..100 {
        make(&mut h, Vec::new());
        h.collect(&mut |see| see(kept), &mut std::iter::empty());
        assert_eq!(count.get(), 1);
        assert_eq!(get(inner, 2), 5);
    }
    drop(h);
    assert_eq!(count.get(), 0);
}

#[test]
fn addresses_inside_objects_find_them() {
    let mut h = heap(0, true);
    let small = h.alloc(LEAF, 0, 40);
    let large = h.alloc(LEAF, 0, 100_000);
    for (r, bytes) in [(small, 48), (large, 100_008)] {
        for off in [0, 1, 8, bytes - 1] {
            assert_eq!(h.object_at(r.0 + off), Some(r));
        }
    }
    // Cells that hold nothing, block headers and foreign addresses.
    let block = small.0 & !(BLOCK as u64 - 1);
    for a in [0, 1, small.0 + 48, block, block + 100, large.0 + 100_008] {
        assert_eq!(h.object_at(a), None, "{a:x}");
    }
    h.collect(&mut |see| see(small), &mut std::iter::empty());
    assert_eq!(h.object_at(large.0), None);
    h.collect(&mut |_| {}, &mut std::iter::empty());
    assert_eq!(h.object_at(small.0), None);
}

// cargo test --release --features jit --bin qxide heap::tests::pauses -- --ignored --nocapture
#[test]
#[ignore = "a measurement"]
fn pauses_with_a_million_objects() {
    use std::time::Instant;
    let mut h = heap(32 << 20, false);
    let n = 1 << 20;
    let table = h.alloc(LIST, n as u32, 8 * n);
    let mut rng = Rng(1);
    for i in 0..n {
        let a = get(table, rng.below(i + 1));
        let r = pair(&mut h, a, 0, 1);
        put(&mut h, table, i, r.0, true);
    }
    let (mut worst, mut start) = (0.0f64, 0.0f64);
    let t = Instant::now();
    let rounds = 20_000_000;
    let mut last = Instant::now();
    for i in 0..rounds {
        let at = rng.below(n);
        let a = get(table, rng.below(n));
        let r = pair(&mut h, if i % 4 == 0 { a } else { 0 }, 0, 1);
        put(&mut h, table, at, r.0, true);
        if h.due() {
            let s = Instant::now();
            h.collect(&mut |see| see(table), &mut std::iter::empty());
            start = start.max(s.elapsed().as_secs_f64() * 1e3);
        }
        if i % 64 == 0 {
            let now = Instant::now();
            worst = worst.max((now - last).as_secs_f64() * 1e3);
            last = now;
        }
    }
    let ns = t.elapsed().as_secs_f64() * 1e9 / rounds as f64;
    println!("{ns:.1} ns per object, worst step {worst:.2} ms, worst start {start:.2} ms");
    println!("{:?}", h.stats);
}

fn shapes_of(src: &str) -> (Shapes, Vec<Refs>) {
    placed(src, false)
}

fn placed(src: &str, flat: bool) -> (Shapes, Vec<Refs>) {
    use super::super::{features, front, record::Layouts};
    let p = features::with_edition(true, || front(src));
    Shapes::of(&Layouts::of(&p.unwrap()), flat).unwrap()
}

fn id(t: Ty) -> TyId {
    match t {
        Ty::Struct(id) | Ty::Enum(id) => id,
        _ => panic!("{t:?}"),
    }
}

fn places(o: &Object) -> Vec<u32> {
    o.slots.iter().map(|s| s.at).collect()
}

fn at(refs: &[Refs], o: &Object) -> Vec<u32> {
    match &refs[o.shape as usize] {
        Refs::None => Vec::new(),
        Refs::At(at) => at.to_vec(),
        r => panic!("{r:?}"),
    }
}

#[test]
fn fields_have_one_place_in_a_class_and_below_it() {
    let (all, refs) = shapes_of(
        "class Entity { byte kind; int id; boolean dead; Entity? target; }
class Mob extends Entity { short hp; String name; double x; float y; }
struct Vec3 { float x; float y; float z; }
enum Tag { End, Num(byte n, long v), Items(List<Tag> tags, int[] sizes) }
void main() { }",
    );
    let object = |n: &str| all.object(id(Ty::struct_named(n))).unwrap();
    let (entity, mob, vec3) = (object("Entity"), object("Mob"), object("Vec3"));
    assert_eq!(places(entity), [8, 12, 16, 24]);
    assert_eq!(entity.body, 24);
    assert_eq!(at(&refs, entity), [24]);
    assert_eq!(places(mob), [8, 12, 16, 24, 32, 40, 48, 56]);
    assert_eq!(at(&refs, mob), [24, 40]);
    assert_eq!((places(vec3), vec3.body), (vec![8, 12, 16], 12));
    assert!(at(&refs, vec3).is_empty());

    let tag = Ty::enum_named("Tag");
    let variant = |t: u32| all.variant(id(tag), t).unwrap();
    assert_eq!((places(variant(0)), variant(0).body), (vec![], 0));
    assert_eq!(places(variant(1)), [8, 16]);
    assert!(at(&refs, variant(1)).is_empty());
    assert_eq!(at(&refs, variant(2)), [8, 16]);
    assert!(all.variant(id(tag), 3).is_none());

    // Every shape is one type's, and says which.
    for (o, want) in [
        (mob, (Ty::struct_named("Mob"), 0)),
        (variant(0), (tag, 0)),
        (variant(2), (tag, 2)),
    ] {
        assert_eq!(all.type_of(o.shape), Some(want));
    }
    assert_eq!(all.type_of(shapes::TEXT), None);
    assert_eq!(all.type_of(Shapes::array(Kind::Ref)), None);
    assert!(matches!(
        refs[Shapes::array(Kind::Ref) as usize],
        Refs::Elements
    ));
    assert!(matches!(
        refs[Shapes::array(Kind::Bool) as usize],
        Refs::None
    ));
}

#[test]
fn objects_of_a_program_live_while_reached() {
    let (all, refs) = shapes_of(
        "class Node { byte b; Node? next; int[]? data; }
void main() { }",
    );
    let node = all.object(id(Ty::struct_named("Node"))).unwrap();
    let mut h = Heap::new(refs, 1 << 20, true);
    let set = |h: &mut Heap, r: Ref, field: usize, v: Ref| {
        let p = (r.0 as usize + node.slots[field].at as usize) as *mut u64;
        unsafe {
            h.barrier(*p);
            *p = v.0;
        }
    };
    // Two nodes that refer to each other, and the numbers only the second one reaches.
    let a = h.alloc(node.shape, 0, node.body);
    let b = h.alloc(node.shape, 0, node.body);
    let data = h.alloc(Shapes::array(Kind::I32), 4, 16);
    set(&mut h, a, 1, b);
    set(&mut h, b, 1, a);
    set(&mut h, b, 2, data);
    h.collect(&mut |see| see(a), &mut std::iter::empty());
    for r in [a, b, data] {
        assert_eq!(h.object_at(r.0), Some(r));
    }
    h.collect(&mut |_| {}, &mut std::iter::empty());
    for r in [a, b, data] {
        assert_eq!(h.object_at(r.0), None);
    }
}

// A program that makes few objects of a size must not pay for a whole block of them, and one that
// makes many must get whole blocks at a time.
#[test]
fn runs_begin_small_and_double() {
    let mut h = heap(1 << 30, false);
    let mut runs = Vec::new();
    for _ in 0..40_000 {
        pair(&mut h, 0, 0, 0);
        let left = h.sizes.iter().map(|s| s.end - s.cur).max().unwrap();
        if runs.last().is_none_or(|(_, at)| left > *at) {
            runs.push((left, left));
        }
        runs.last_mut().unwrap().1 = left;
    }
    let runs: Vec<usize> = runs
        .iter()
        .map(|r| r.0.next_multiple_of(FIRST_RUN))
        .collect();
    assert_eq!(runs[0], FIRST_RUN);
    assert_eq!(runs[1..4], [2 * FIRST_RUN, 4 * FIRST_RUN, 8 * FIRST_RUN]);
    assert!(runs.last().unwrap() * 2 >= BLOCK, "{runs:?}");
    // One object of each size: a run may be cut short by its block, never longer than `FIRST_RUN`.
    let mut h = heap(1 << 30, false);
    for size in SIZES {
        h.alloc(LEAF, 0, size as usize - HEADER);
    }
    assert!(h.sizes.iter().all(|s| s.end - s.cur <= FIRST_RUN));
}

#[test]
fn small_value_structs_lie_in_what_holds_them() {
    let (all, refs) = placed(
        "struct In { byte b; double d; String s; }
struct Pair { byte t; In a; In b; }
struct Big { Pair p; Pair q; }
class C { int n; In i; short z; Big big; C? next; }
class D extends C { In more; }
enum E { None, One(byte b, In i) }
void main() { Pair[] ps = new Pair[1]; Big[] bs = new Big[1]; }",
        true,
    );
    let object = |n: &str| all.object(id(Ty::struct_named(n))).unwrap();
    let inside =
        |o: &Object| -> Vec<bool> { o.slots.iter().map(|s| s.kind == Kind::Inline).collect() };
    let (pair, big, c, d) = (object("Pair"), object("Big"), object("C"), object("D"));
    // `In` is 24 bytes: 0, 8 and 16.
    assert_eq!((places(pair), pair.body), (vec![8, 16, 40], 56));
    assert_eq!(at(&refs, pair), [32, 56]);
    assert_eq!(inside(pair), [false, true, true]);
    assert_eq!(pair.within(1), Some(id(Ty::struct_named("In"))));
    assert_eq!(pair.within(0), None);
    assert_eq!((places(big), big.body), (vec![8, 64], 112));
    // A class begins with the fields of its parent.
    assert_eq!(places(c), [8, 16, 40, 48, 160]);
    assert_eq!(places(d)[..5], places(c));
    assert_eq!(
        at(&refs, d),
        [32, 64 + 8, 64 + 32, 120 + 8, 120 + 32, 160, 184]
    );
    let e = all.variant(id(Ty::enum_named("E")), 1).unwrap();
    assert_eq!((places(e), at(&refs, e)), (vec![8, 16], vec![32]));
    // An array of them: the offsets are those in an element.
    let (shape, size) = all.flat_array(Ty::struct_named("Pair")).unwrap();
    assert_eq!(size, 56);
    let Refs::Strided { size, at } = &refs[shape as usize] else {
        panic!("{:?}", refs[shape as usize]);
    };
    assert_eq!((*size, &at[..]), (56, &[24, 48][..]));
}

#[test]
fn large_value_structs_stay_objects_of_their_own() {
    let (all, _) = placed(
        "struct A { long a; long b; long c; long d; }
struct B { A a; A b; A c; A d; }
struct C { B a; B b; }
struct D { C a; }
void main() { }",
        true,
    );
    let object = |n: &str| all.object(id(Ty::struct_named(n))).unwrap();
    assert_eq!(object("B").body, 128);
    assert_eq!(object("C").body, 256);
    assert_eq!(
        (object("D").body, object("D").slots[0].kind),
        (8, Kind::Ref)
    );
}
