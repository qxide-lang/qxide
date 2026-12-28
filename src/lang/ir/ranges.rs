// Array indices checked once for a whole loop (docs/design/qx-ir.md). In `for i in a..b`, an index
// such as `i * n + k` lies between its values for the first and the last `i` when nothing else in
// it changes. If both are inside the array, and no step on the way there leaves the range of its
// type, no iteration can fail there. So the loop is there twice: `Guard` looks at the two values
// and enters the loop whose checks are not needed, or else the one that is as it was, which fails
// in the iteration and with the steps it always did.
//
// Only the innermost loops: that is where the time goes, and one check is spread over most
// iterations there.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::super::ast::{Arith, BinOp, Num};
use super::regs::{defined, read_regs, rename};
use super::{Block, BlockId, Const, Func, Inst, IrTy, Reg, SlotId, Term};

/// The fewest iterations for which the loop without checks is used.
pub const FEW: i64 = 2;
// A loop is made twice if it has a check to save for this many instructions. Measured: programs
// with one for 4 to 10 became up to 1.5 times as fast. With one for 32 to 115, a second copy of
// the loop cost more than the checks (bench/compare/qx/nbody.qx, perlin.qx).
const WORTH: usize = 15;
// Instructions of a loop that is made twice, and of all of them in one function.
const LOOP: usize = 200;
const TOTAL: usize = 800;
// Operations in one index.
const DEEP: usize = 8;

/// An index as a function of the variable of the loop.
#[derive(Debug, Clone, PartialEq)]
pub enum Index {
    Var,
    Const(i64),
    // What does not change in the loop.
    Slot(SlotId),
    Reg(Reg),
    // `narrow`: the result is a 32-bit `int`.
    Op {
        op: BinOp,
        narrow: bool,
        a: Box<Index>,
        b: Box<Index>,
    },
}

impl Index {
    /// Whether it depends on the variable.
    pub fn moves(&self) -> bool {
        match self {
            Index::Var => true,
            Index::Op { a, b, .. } => a.moves() || b.moves(),
            _ => false,
        }
    }
}

/// `block` ends with a branch to the loop without checks if every index in `items` is inside the
/// array in its slot, for the first and the last of the numbers `from..to`, and to the other loop
/// if not.
#[derive(Debug)]
pub struct Guard {
    pub block: BlockId,
    pub from: SlotId,
    pub to: Reg,
    pub items: Vec<(SlotId, Index)>,
}

/// A function with some loops made twice.
#[derive(Debug, Default)]
pub struct Checked {
    pub guards: Vec<Guard>,
    /// The instructions, by block and place in it, that cannot fail or wrap around: accesses of
    /// elements, and the arithmetic of their indices.
    pub sure: HashSet<(BlockId, usize)>,
    /// The blocks of the loops that check, each with the block it is a copy of.
    pub copies: HashMap<BlockId, BlockId>,
}

/// Makes the loops of `f` twice that are worth it; `None` if there is none.
pub fn split(f: &Func) -> Option<(Func, Checked)> {
    let all = || f.blocks.iter().flat_map(|b| &b.insts);
    if all().any(|i| matches!(i, Inst::IfBit { .. })) {
        return None;
    }
    let defs = Defs::of(f);
    let heads: Vec<BlockId> = (0..f.blocks.len() as BlockId)
        .filter(|h| head(f, *h).is_some())
        .collect();
    let mut out = f.clone();
    let mut checked = Checked::default();
    let mut left = TOTAL;
    for h in &heads {
        let Some(l) = Loop::at(f, *h) else { continue };
        let size: usize = l
            .blocks
            .iter()
            .map(|b| f.blocks[*b as usize].insts.len())
            .sum();
        let inner = heads.iter().any(|x| x != h && l.blocks.contains(x));
        if inner || size > LOOP.min(left) {
            continue;
        }
        let Some((items, sure)) = l.items(f, &defs) else {
            continue;
        };
        if size > WORTH * sure.len() {
            continue;
        }
        if l.twice(f, &mut out, &mut checked, items) {
            checked.sure.extend(sure);
            left -= size;
        }
    }
    (!checked.guards.is_empty()).then_some((out, checked))
}

// The counter, its register and the end of the `for` loop that begins at block `h`, as
// `lower::for_stmt` makes it.
fn head(f: &Func, h: BlockId) -> Option<(SlotId, Reg, Reg, BlockId)> {
    let b = &f.blocks[h as usize];
    let (
        [Inst::Load { dst, slot }, Inst::IntOp {
            op,
            dst: more,
            a,
            b: end,
            ..
        }],
        Term::Br { cond, then, .. },
    ) = (&b.insts[..], &b.term)
    else {
        return None;
    };
    (*op == BinOp::Lt && a == dst && cond == more).then_some((*slot, *dst, *end, *then))
}

fn next(t: &Term) -> Vec<BlockId> {
    match t {
        Term::Jump(b) => vec![*b],
        Term::Br { then, els, .. } => vec![*then, *els],
        _ => Vec::new(),
    }
}

// Where each register is defined, if that is one place.
struct Defs(Vec<Option<(BlockId, usize)>>);

impl Defs {
    fn of(f: &Func) -> Defs {
        let mut at = vec![None; f.regs.len()];
        let mut again = HashSet::new();
        for (k, b) in f.blocks.iter().enumerate() {
            for (n, i) in b.insts.iter().enumerate() {
                if let Some(d) = defined(i) {
                    if at[d as usize].replace((k as BlockId, n)).is_some() {
                        again.insert(d);
                    }
                }
            }
        }
        for d in again {
            at[d as usize] = None;
        }
        Defs(at)
    }
}

struct Loop {
    head: BlockId,
    // The block that enters it.
    before: BlockId,
    // The first block of its body.
    body: BlockId,
    // In order, so that the same program always gives the same code.
    blocks: BTreeSet<BlockId>,
    counter: SlotId,
    now: Reg,
    end: Reg,
}

impl Loop {
    fn at(f: &Func, h: BlockId) -> Option<Loop> {
        let (counter, now, end, body) = head(f, h)?;
        let mut from: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
        for (k, b) in f.blocks.iter().enumerate() {
            for t in next(&b.term) {
                from.entry(t).or_default().push(k as BlockId);
            }
        }
        // The one block that counts and jumps back.
        let counts = |b: &&BlockId| {
            let insts = &f.blocks[**b as usize].insts;
            matches!(&insts[..], [.., Inst::IntOp { op: BinOp::Add, a, .. }, Inst::Store { slot, .. }]
                if *a == now && *slot == counter)
        };
        let ends = from.get(&h)?;
        let latch = *ends.iter().find(counts)?;
        let [before] = ends.iter().filter(|b| **b != latch).collect::<Vec<_>>()[..] else {
            return None;
        };
        let mut blocks = BTreeSet::from([h, latch]);
        let mut todo = vec![latch];
        while let Some(b) = todo.pop() {
            for p in from.get(&b).into_iter().flatten() {
                if blocks.insert(*p) {
                    todo.push(*p);
                }
            }
        }
        // Entered at the head only.
        let inside = |b: &BlockId| *b == h || from[b].iter().all(|p| blocks.contains(p));
        let whole = blocks.iter().all(inside) && !blocks.contains(before) && blocks.contains(&body);
        let straight = matches!(f.blocks[*before as usize].term, Term::Jump(_));
        (whole && straight).then_some(Loop {
            head: h,
            before: *before,
            body,
            blocks,
            counter,
            now,
            end,
        })
    }

    fn insts<'f>(&'f self, f: &'f Func) -> impl Iterator<Item = (BlockId, usize, &'f Inst)> {
        let of = |b: BlockId| f.blocks[b as usize].insts.iter().enumerate();
        let blocks = self.blocks.iter();
        blocks.flat_map(move |b| of(*b).map(move |(n, i)| (*b, n, i)))
    }

    // The indices of the accesses that need no checks once these are inside, and those accesses
    // with the arithmetic of their indices.
    #[allow(clippy::type_complexity)]
    fn items(
        &self,
        f: &Func,
        defs: &Defs,
    ) -> Option<(Vec<(SlotId, Index)>, HashSet<(BlockId, usize)>)> {
        let (mut changed, mut cleared) = (HashSet::new(), HashSet::new());
        let mut vars: HashMap<SlotId, Vec<(BlockId, Reg)>> = HashMap::new();
        for (b, _, i) in self.insts(f) {
            match i {
                Inst::Store { slot, src } => {
                    changed.insert(*slot);
                    vars.entry(*slot).or_default().push((b, *src));
                }
                Inst::Leave { clear, .. } => cleared.extend(clear.iter().copied()),
                _ => {}
            }
        }
        let end = defs.0[self.end as usize]?.0;
        if vars.get(&self.counter).is_none_or(|v| v.len() != 1) || self.blocks.contains(&end) {
            return None;
        }
        // The variable of the loop, set at the start of every iteration and nowhere else.
        let vars: HashSet<SlotId> = vars
            .into_iter()
            .filter(|(s, sets)| sets[..] == [(self.body, self.now)] && !cleared.contains(s))
            .map(|(s, _)| s)
            .collect();
        changed.extend(cleared);
        let mut find = Find {
            f,
            defs,
            l: self,
            changed: &changed,
            vars: &vars,
            used: Vec::new(),
        };
        let (mut items, mut sure) = (Vec::new(), HashSet::new());
        for (b, n, i) in self.insts(f) {
            let (Inst::Index { base, index, .. } | Inst::SetIndex { base, index, .. }) = i else {
                continue;
            };
            let Some(slot) = find.array(*base) else {
                continue;
            };
            find.used.clear();
            let Some(x) = find.index(*index, 0) else {
                continue;
            };
            sure.insert((b, n));
            sure.extend(find.used.iter().copied());
            if !items.contains(&(slot, x.clone())) {
                items.push((slot, x));
            }
        }
        (!items.is_empty()).then_some((items, sure))
    }

    // Adds a copy of the loop to `out`, and a block that chooses. `false`, and nothing done, if
    // something else reads the registers of the loop.
    fn twice(
        &self,
        f: &Func,
        out: &mut Func,
        checked: &mut Checked,
        items: Vec<(SlotId, Index)>,
    ) -> bool {
        let mut fresh: HashMap<Reg, Reg> = HashMap::new();
        for (_, _, i) in self.insts(f) {
            if let Some(d) = defined(i) {
                let n = out.regs.len() + fresh.len();
                fresh.entry(d).or_insert(n as Reg);
            }
        }
        let ends = |t: &Term| match t {
            Term::Br { cond, .. } => Some(*cond),
            Term::Ret(r) => *r,
            _ => None,
        };
        let outside = f.blocks.iter().enumerate();
        let mut outside = outside.filter(|(k, _)| !self.blocks.contains(&(*k as BlockId)));
        if outside.any(|(_, b)| {
            let mut read = b.insts.iter().flat_map(read_regs).chain(ends(&b.term));
            read.any(|r| fresh.contains_key(&r))
        }) {
            return false;
        }
        let mut regs: Vec<(Reg, Reg)> = fresh.iter().map(|(a, b)| (*b, *a)).collect();
        regs.sort_unstable();
        for (_, old) in regs {
            out.regs.push(f.regs[old as usize]);
        }
        let to = |r: Reg| fresh.get(&r).copied().unwrap_or(r);
        // Native code is laid out in this order.
        let order: Vec<BlockId> = self.blocks.iter().copied().collect();
        let first = out.blocks.len() as BlockId;
        let place = |b: BlockId| match order.binary_search(&b) {
            Ok(k) => first + k as BlockId,
            Err(_) => b,
        };
        for b in &order {
            let mut insts = f.blocks[*b as usize].insts.clone();
            insts.iter_mut().for_each(|i| rename(i, &to));
            let term = match &f.blocks[*b as usize].term {
                Term::Jump(t) => Term::Jump(place(*t)),
                Term::Br { cond, then, els } => Term::Br {
                    cond: to(*cond),
                    then: place(*then),
                    els: place(*els),
                },
                Term::Ret(r) => Term::Ret(r.map(to)),
                t => t.clone(),
            };
            checked.copies.insert(place(*b), *b);
            out.blocks.push(Block { insts, term });
        }
        let block = out.blocks.len() as BlockId;
        // The condition is that of the guard: no instruction computes it.
        let cond = out.regs.len() as Reg;
        out.regs.push(IrTy::Bool);
        out.blocks.push(Block {
            insts: Vec::new(),
            term: Term::Br {
                cond,
                then: self.head,
                els: place(self.head),
            },
        });
        out.blocks[self.before as usize].term = Term::Jump(block);
        checked.guards.push(Guard {
            block,
            from: self.counter,
            to: self.end,
            items,
        });
        true
    }
}

struct Find<'a> {
    f: &'a Func,
    defs: &'a Defs,
    l: &'a Loop,
    // The slots that something in the loop may change.
    changed: &'a HashSet<SlotId>,
    vars: &'a HashSet<SlotId>,
    // The arithmetic that `index` went through.
    used: Vec<(BlockId, usize)>,
}

impl Find<'_> {
    fn def(&self, r: Reg) -> Option<(BlockId, usize, &Inst)> {
        let (b, n) = self.defs.0[r as usize]?;
        Some((b, n, &self.f.blocks[b as usize].insts[n]))
    }

    // The slot of the array in `r`, if it is the same one in every iteration.
    fn array(&self, r: Reg) -> Option<SlotId> {
        match self.def(r)? {
            (_, _, Inst::Load { slot, .. }) if !self.changed.contains(slot) => {
                matches!(self.f.slots[*slot as usize].ty, IrTy::Array(_)).then_some(*slot)
            }
            _ => None,
        }
    }

    fn index(&mut self, r: Reg, deep: usize) -> Option<Index> {
        if r == self.l.now {
            return Some(Index::Var);
        }
        let (b, n, i) = self.def(r)?;
        if !self.l.blocks.contains(&b) {
            return Some(Index::Reg(r));
        }
        match i {
            Inst::Const {
                value: Const::I64(c),
                ..
            } => Some(Index::Const(*c)),
            Inst::Load { slot, .. } if self.vars.contains(slot) => Some(Index::Var),
            Inst::Load { slot, .. } if !self.changed.contains(slot) => Some(Index::Slot(*slot)),
            Inst::IntOp { op, a, b: y, .. } if deep < DEEP => {
                let (op, narrow) = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul => (*op, false),
                    BinOp::In(num @ (Num::I32 | Num::I64), a) => {
                        let op = match a {
                            Arith::Add => BinOp::Add,
                            Arith::Sub => BinOp::Sub,
                            Arith::Mul => BinOp::Mul,
                            _ => return None,
                        };
                        (op, *num == Num::I32)
                    }
                    _ => return None,
                };
                let (a, y) = (*a, *y);
                let (a, y) = (self.index(a, deep + 1)?, self.index(y, deep + 1)?);
                // `i * i` does not lie between its ends.
                if op == BinOp::Mul && a.moves() && y.moves() {
                    return None;
                }
                self.used.push((b, n));
                Some(Index::Op {
                    op,
                    narrow,
                    a: Box::new(a),
                    b: Box::new(y),
                })
            }
            _ => None,
        }
    }
}
