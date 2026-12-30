// Which value structs may lie in the arrays of `List`s and `Map`s themselves (docs/design/heap.md).
//
// The engines treat an element that is a struct as a place, which `xs[i].f = v` writes through. An
// array never moves its elements, but a list does: in `xs[0].y = more(xs)` the place is found
// first, `more` may add elements, so that the list gets a larger array, or remove the first one,
// and then `y` of the element that was there is written. That works as long as each element is an
// object of its own. So the elements of a type are put into the array only if no place of one is
// used after something that may have changed such a list. Few programs do that.

use std::collections::HashSet;

use super::super::ast::{Ty, TyId};
use super::super::native;
use super::regs::{defined, read_regs};
use super::{Func, FuncId, Inst, IrTy, Module, Reg, Term};

// What a register or a slot may hold.
const PLACE: u8 = 1;
// A place from before a list was changed.
const STALE: u8 = 2;

// The methods that leave the elements where they are. Any other may move or replace them.
const STILL: [&str; 8] = [
    "size",
    "isEmpty",
    "get",
    "getOrDefault",
    "containsKey",
    "toArray",
    "keys",
    "values",
];

/// The value structs whose `List`s and `Map`s hold them in place.
pub fn in_lists(m: &Module) -> HashSet<TyId> {
    let mut held = HashSet::new();
    let regs = m.funcs.iter().flat_map(|f| &f.regs);
    let slots = m.funcs.iter().flat_map(|f| &f.slots).map(|s| &s.ty);
    for t in regs.chain(slots) {
        held.extend(element(*t).filter(|id| m.layouts.is_value(*id)));
    }
    held.retain(|id| Types { m, id: *id }.fine());
    held
}

// The struct that a `List` or `Map` of type `t` holds.
fn element(t: IrTy) -> Option<TyId> {
    let IrTy::Native(id) = t else { return None };
    match native::kind(Ty::Native(id))? {
        ("List" | "Map", args) => match args.last()? {
            Ty::Struct(id) => Some(*id),
            _ => None,
        },
        _ => None,
    }
}

// The question for the lists and maps of one struct type.
struct Types<'m> {
    m: &'m Module,
    id: TyId,
}

impl Types<'_> {
    fn fine(&self) -> bool {
        let change = self.changers();
        let funcs = self.m.funcs.iter().filter(|f| !f.host);
        funcs.into_iter().all(|f| self.keeps(f, &change))
    }

    fn holds(&self, f: &Func, r: Reg) -> bool {
        element(f.regs[r as usize]) == Some(self.id)
    }

    // Whether `i` itself, or a function it calls, may change a list of the type.
    fn changes(&self, f: &Func, i: &Inst, change: &[bool]) -> bool {
        match i {
            Inst::NativeMethod { name, recv, .. } => {
                self.holds(f, *recv) && !STILL.contains(&&**name)
            }
            Inst::Call { func, .. } => change[*func as usize],
            Inst::CallDyn { method, .. } => {
                let mut of = self.m.methods_named(method);
                of.any(|g| change[g as usize])
            }
            Inst::Modified { call, .. } => self.changes(f, call, change),
            _ => false,
        }
    }

    // By function, whether a call of it may change a list of the type.
    fn changers(&self) -> Vec<bool> {
        let mut change = vec![false; self.m.funcs.len()];
        let mut again = true;
        while again {
            again = false;
            for (id, f) in self.m.funcs.iter().enumerate() {
                let mut insts = f.blocks.iter().flat_map(|b| &b.insts);
                if !change[id] && insts.any(|i| self.changes(f, i, &change)) {
                    change[id] = true;
                    again = true;
                }
            }
        }
        change
    }

    // Whether no place is used in `f` after a list was changed. The places `f` is given are left to
    // its callers: they may not give one to a function that changes lists.
    fn keeps(&self, f: &Func, change: &[bool]) -> bool {
        let all = || f.blocks.iter().flat_map(|b| &b.insts);
        if !all().any(|i| self.finds(f, i)) {
            return true;
        }
        // The blocks of an `if` on a measured bit run within an instruction: not followed.
        if all().any(|i| matches!(i, Inst::IfBit { .. })) {
            return !all().any(|i| self.changes(f, i, change));
        }
        let n = f.regs.len();
        // What may be in the registers, then in the slots, where each block begins.
        let mut before: Vec<Option<Vec<u8>>> = vec![None; f.blocks.len()];
        before[0] = Some(vec![0; n + f.slots.len()]);
        let mut todo = vec![0u32];
        while let Some(b) = todo.pop() {
            let Some(mut now) = before[b as usize].clone() else {
                continue;
            };
            let block = &f.blocks[b as usize];
            for i in &block.insts {
                if !self.step(f, i, change, &mut now) {
                    return false;
                }
            }
            let next = match &block.term {
                Term::Jump(t) => vec![*t],
                Term::Br { then, els, .. } => vec![*then, *els],
                // A place of the function's own must not get out.
                Term::Ret(Some(r)) if now[*r as usize] != 0 => return false,
                _ => Vec::new(),
            };
            for t in next {
                let at = &mut before[t as usize];
                let Some(old) = at else {
                    *at = Some(now.clone());
                    todo.push(t);
                    continue;
                };
                let mut more = false;
                for (o, x) in old.iter_mut().zip(&now) {
                    more |= *x & !*o != 0;
                    *o |= x;
                }
                if more {
                    todo.push(t);
                }
            }
        }
        true
    }

    // Whether `i` finds a place in a list of the type.
    fn finds(&self, f: &Func, i: &Inst) -> bool {
        match i {
            Inst::Index { base, .. } => self.holds(f, *base),
            Inst::NativeMethod { name, recv, .. } => {
                self.holds(f, *recv) && matches!(&**name, "get" | "getOrDefault")
            }
            _ => false,
        }
    }

    // What `i` does to `now`; `false` if it uses a place that may be gone.
    fn step(&self, f: &Func, i: &Inst, change: &[bool], now: &mut [u8]) -> bool {
        let n = f.regs.len();
        let reads = read_regs(i);
        let from = reads.iter().fold(0, |all, r| all | now[*r as usize]);
        if from & STALE != 0 && !matches!(i, Inst::Store { .. }) {
            return false;
        }
        if self.changes(f, i, change) {
            // A method of the list copies what it is given first. A function would go on using it.
            if from != 0 && !matches!(i, Inst::NativeMethod { .. }) {
                return false;
            }
            for x in now.iter_mut().filter(|x| **x & PLACE != 0) {
                *x = STALE;
            }
        }
        match i {
            Inst::Store { slot, src } => now[n + *slot as usize] = now[*src as usize],
            Inst::Load { dst, slot } => now[*dst as usize] = now[n + *slot as usize],
            _ => {
                if let Some(d) = defined(i) {
                    now[d as usize] = match self.finds(f, i) {
                        true => PLACE,
                        false if self.passes(f, i, d) => from,
                        false => 0,
                    };
                }
            }
        }
        true
    }

    // Whether the result of `i`, in `d`, may be a place it was given or one inside that.
    fn passes(&self, f: &Func, i: &Inst, d: Reg) -> bool {
        match i {
            Inst::GetField { .. } => matches!(f.regs[d as usize], IrTy::Struct(_)),
            Inst::Upcast { .. } | Inst::As { .. } | Inst::NonNull { .. } => true,
            Inst::Call { func, .. } => !self.makes(*func),
            Inst::CallDyn { .. } => true,
            _ => false,
        }
    }

    // Whether the function returns no struct but those it made, as those that copy one do.
    fn makes(&self, id: FuncId) -> bool {
        let f = &self.m.funcs[id as usize];
        if !matches!(f.ret, IrTy::Struct(_) | IrTy::Iface(_) | IrTy::Opt(_)) {
            return true;
        }
        f.blocks.iter().all(|b| match b.term {
            Term::Ret(Some(r)) => {
                let mut defs = f.blocks.iter().flat_map(|b| &b.insts);
                defs.all(|i| defined(i) != Some(r) || matches!(i, Inst::NewStruct { .. }))
            }
            _ => true,
        })
    }
}
