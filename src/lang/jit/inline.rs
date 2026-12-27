// Small functions copied into their callers before native code is made for the caller: the code of
// a call without the call. `Inst::Enter` and `Inst::Leave` stand where the call began and ended,
// so the step, the depth limit and the diagnostics stay those of `Machine::enter_call`.

use super::super::ir::{Block, BlockId, Func, FuncId, Inst, Module, Reg, Slot, SlotId, Term};
use super::super::{diag, msg};
use super::{
    borrowed_loads, defined, owned_refs, read_regs, ref_kind, use_counts, MAX_SSA_REFS, MAX_VALUES,
};

// What a function may cost, in instructions that do work (`cost`), to be copied into a caller,
// and what may be copied into one function in total.
const SMALL: usize = 40;
const TOTAL: usize = 600;
// Copies inside copies.
const DEEP: usize = 6;

// The instructions of `f` that do work, or `None` when it is never copied: a loop, a direct
// recursion, a call of the host, or more than `SMALL`.
fn cost(f: &Func, id: FuncId) -> Option<usize> {
    let mut n = 0;
    for (k, b) in f.blocks.iter().enumerate() {
        let back = |t: &BlockId| *t as usize <= k;
        match &b.term {
            Term::Jump(t) if back(t) => return None,
            Term::Br { then, els, .. } if back(then) || back(els) => return None,
            _ => {}
        }
        for i in &b.insts {
            match i {
                Inst::Charge { .. }
                | Inst::Const { .. }
                | Inst::Load { .. }
                | Inst::Store { .. } => continue,
                Inst::Call { func, .. } if *func == id => return None,
                Inst::StdCall { name, .. } if name.starts_with("std.math.") => {}
                Inst::Print { .. } | Inst::HostText { .. } | Inst::StdCall { .. } => return None,
                Inst::IfBit { .. } => return None,
                _ => {}
            }
            n += 1;
        }
        n += 1;
    }
    (n <= SMALL && !f.host).then_some(n)
}

fn refs(f: &Func) -> usize {
    owned_refs(f, &borrowed_loads(f))
}

struct Copy<'m> {
    ir: &'m Module,
    out: Func,
    // The instructions of the block being built.
    cur: Vec<Inst>,
    // Whether references are counted, so that too many of them do not fit in registers.
    counted: bool,
    refs: usize,
    left: usize,
    // The functions being copied, outermost first.
    stack: Vec<FuncId>,
}

/// `f` with the small functions it calls copied into it, or `None` when it calls none.
pub fn expand(ir: &Module, id: FuncId, counted: bool) -> Option<Func> {
    let f = &ir.funcs[id as usize];
    let mut copy = Copy {
        ir,
        out: Func {
            blocks: Vec::new(),
            ..f.clone()
        },
        cur: Vec::new(),
        counted,
        refs: if counted { refs(f) } else { 0 },
        left: TOTAL,
        stack: vec![id],
    };
    let calls = f.blocks.iter().flat_map(|b| &b.insts);
    let any = calls
        .filter_map(|i| match i {
            Inst::Call { func, .. } => Some(*func),
            _ => None,
        })
        .any(|g| copy.fits(g).is_some());
    if !any {
        return None;
    }
    let slots: Vec<SlotId> = (0..f.slots.len() as u32).collect();
    copy.body(f, 0, &slots, 0, None);
    Some(copy.out)
}

impl Copy<'_> {
    // The cost of copying `g` here, if it may be.
    fn fits(&self, g: FuncId) -> Option<usize> {
        let f = &self.ir.funcs[g as usize];
        if self.stack.contains(&g) || self.stack.len() > DEEP {
            return None;
        }
        let n = cost(f, g)?;
        let values = self.out.slots.len() + self.out.regs.len() + f.slots.len() + f.regs.len();
        let refs = if self.counted { refs(f) } else { 0 };
        let room =
            n <= self.left && values < MAX_VALUES && (refs == 0 || self.refs + refs < MAX_SSA_REFS);
        room.then_some(n)
    }

    fn end_block(&mut self, term: Term) {
        let insts = std::mem::take(&mut self.cur);
        self.out.blocks.push(Block { insts, term });
    }

    // Copies the code of `f` to the end of what is there: its register `r` is `regs + r`, its slot
    // `s` is `slots[s]`, its charges start at `charges`. A copied function (`ret` is where its
    // result goes, if it has one) goes on where the call was, any other keeps its own returns.
    fn body(
        &mut self,
        f: &Func,
        regs: Reg,
        slots: &[SlotId],
        charges: u32,
        ret: Option<Option<SlotId>>,
    ) {
        let uses = use_counts(f);
        let single = f.blocks.len() == 1;
        let mut starts: Vec<BlockId> = Vec::with_capacity(f.blocks.len());
        let mut terms = Vec::new();
        let mut returns = Vec::new();
        for b in &f.blocks {
            // The first block goes on in the block of the call: nothing jumps back to it.
            starts.push(self.out.blocks.len() as BlockId);
            let calls: Vec<Option<Args>> = (0..b.insts.len())
                .map(|k| self.shared(f, &b.insts, k, &uses))
                .collect();
            for (k, i) in b.insts.iter().enumerate() {
                let mut i = i.clone();
                remap(&mut i, regs, slots, charges);
                if let (
                    Inst::Call {
                        func,
                        dst,
                        args,
                        span,
                    },
                    Some(shared),
                ) = (&i, &calls[k])
                {
                    if let Some(n) = self.fits(*func) {
                        self.left -= n;
                        // The loads left out define nothing: their registers own no reference.
                        for (load, _) in shared.0.iter().flatten() {
                            if let Some(r) = defined(&b.insts[*load]) {
                                self.out.regs[(regs + r) as usize] = super::IrTy::Unit;
                            }
                        }
                        self.call(*func, *dst, args, *span, &shared.0, slots);
                        continue;
                    }
                    // Not copied after all: the loads left out below are needed.
                    for (load, _) in shared.0.iter().flatten() {
                        let mut l = b.insts[*load].clone();
                        remap(&mut l, regs, slots, charges);
                        self.cur.push(l);
                    }
                } else if calls
                    .iter()
                    .flatten()
                    .any(|c| c.0.iter().flatten().any(|(load, _)| *load == k))
                {
                    continue;
                }
                self.cur.push(i);
            }
            match (&b.term, ret) {
                (Term::Ret(r), Some(slot)) => {
                    if let (Some(slot), Some(r)) = (slot, r) {
                        let src = regs + r;
                        self.cur.push(Inst::Store { slot, src });
                    }
                    if !single {
                        returns.push(self.out.blocks.len());
                        self.end_block(Term::Ret(None));
                    }
                }
                (Term::FallOff { span }, Some(_)) => {
                    let text = msg::no_return(&f.name);
                    let d = diag::Diagnostic::new(diag::Code::NoReturn, *span, text);
                    self.end_block(Term::Trap(Box::new(d)));
                }
                (t, _) => {
                    let mut t = t.clone();
                    match &mut t {
                        Term::Br { cond, .. } => *cond += regs,
                        Term::Ret(Some(r)) => *r += regs,
                        _ => {}
                    }
                    terms.push(self.out.blocks.len());
                    self.end_block(t);
                }
            }
        }
        for at in terms {
            match &mut self.out.blocks[at].term {
                Term::Jump(t) => *t = starts[*t as usize],
                Term::Br { then, els, .. } => {
                    *then = starts[*then as usize];
                    *els = starts[*els as usize];
                }
                _ => {}
            }
        }
        let next = self.out.blocks.len() as BlockId;
        for at in returns {
            self.out.blocks[at].term = Term::Jump(next);
        }
    }

    // For the call at `k`: by argument, the load that made it and the caller's slot, when the copy
    // can use that slot as its parameter. Neither the callee nor anything between the load and
    // the call stores to it, and only the call reads the register.
    fn shared(&self, f: &Func, insts: &[Inst], k: usize, uses: &[u32]) -> Option<Args> {
        let Inst::Call { func, args, .. } = &insts[k] else {
            return None;
        };
        self.fits(*func)?;
        let g = &self.ir.funcs[*func as usize];
        let kept = |p: usize| {
            let mut all = g.blocks.iter().flat_map(|b| &b.insts);
            !all.any(|i| matches!(i, Inst::Store { slot, .. } if *slot as usize == p))
        };
        let of = |(p, r): (usize, &Reg)| {
            let at = insts[..k].iter().rposition(|i| defined(i) == Some(*r))?;
            let Inst::Load { slot, .. } = insts[at] else {
                return None;
            };
            let same = f.slots[slot as usize].ty == g.params[p].ty;
            let stored = insts[at..k]
                .iter()
                .any(|i| matches!(i, Inst::Store { slot: s, .. } if *s == slot));
            let read = insts[at..k].iter().any(|i| read_regs(i).contains(r));
            (same && !stored && !read && uses[*r as usize] == 1 && kept(p)).then_some((at, slot))
        };
        Some(Args(args.iter().enumerate().map(of).collect()))
    }

    // The code of `g` in place of a call of it.
    fn call(
        &mut self,
        g: FuncId,
        dst: Reg,
        args: &[Reg],
        span: diag::Span,
        shared: &[Option<(usize, SlotId)>],
        caller: &[SlotId],
    ) {
        let ir = self.ir;
        let f = &ir.funcs[g as usize];
        self.refs += refs(f);
        let level = self.stack.len() as u32;
        let slot = |out: &mut Func, ty| {
            let name = String::new();
            out.slots.push(Slot { name, ty });
            out.slots.len() as SlotId - 1
        };
        let mut slots = Vec::with_capacity(f.slots.len());
        let mut clear = Vec::new();
        for (k, s) in f.slots.iter().enumerate() {
            if let Some((_, from)) = shared.get(k).copied().flatten() {
                slots.push(caller[from as usize]);
                continue;
            }
            let at = slot(&mut self.out, s.ty);
            if ref_kind(s.ty).is_some() {
                clear.push(at);
            }
            if let Some(src) = args.get(k) {
                self.cur.push(Inst::Store {
                    slot: at,
                    src: *src,
                });
            }
            slots.push(at);
        }
        let ret = (f.ret != super::IrTy::Unit).then(|| slot(&mut self.out, f.ret));
        let regs = self.out.regs.len() as Reg;
        self.out.regs.extend_from_slice(&f.regs);
        let charges = self.out.charges.len() as u32;
        self.out.charges.extend_from_slice(&f.charges);
        self.cur.push(Inst::Enter { level, span });
        self.stack.push(g);
        self.body(f, regs, &slots, charges, Some(ret));
        self.stack.pop();
        self.cur.push(Inst::Leave {
            level: level - 1,
            clear: clear.into(),
            result: ret.map(|s| (dst, s)),
        });
    }
}

struct Args(Vec<Option<(usize, SlotId)>>);

// Moves the registers, slots and charges of `i` to those of the copy.
fn remap(i: &mut Inst, by: Reg, slots: &[SlotId], charges: u32) {
    use Inst::*;
    let list = |rs: &mut [Reg]| rs.iter_mut().for_each(|r| *r += by);
    match i {
        Charge { first, .. } => *first += charges,
        Const { dst, .. } | Str { dst, .. } | Null { dst } | QAlloc { dst, .. } => *dst += by,
        Load { dst, slot } => {
            *dst += by;
            *slot = slots[*slot as usize];
        }
        Store { slot, src } => {
            *src += by;
            *slot = slots[*slot as usize];
        }
        Widen { dst, src }
        | NonNull { dst, src, .. }
        | As { dst, src, .. }
        | Upcast { dst, src }
        | Unary { dst, src, .. }
        | Cast { dst, src, .. }
        | View { dst, src, .. }
        | EnumTag { dst, src, .. }
        | EnumField { dst, src, .. }
        | Measure { dst, src, .. }
        | Len { dst, src, .. } => {
            *dst += by;
            *src += by;
        }
        Same { dst, a, b, .. }
        | IntOp { dst, a, b, .. }
        | FloatOp { dst, a, b, .. }
        | BoolOp { dst, a, b, .. }
        | StrOp { dst, a, b, .. }
        | DynOp { dst, a, b, .. } => list_of([dst, a, b], by),
        Index {
            dst, base, index, ..
        } => list_of([dst, base, index], by),
        GetField { dst, recv, .. } => list_of([dst, recv], by),
        SetField { base, value, .. } => list_of([base, value], by),
        SetIndex {
            base, index, value, ..
        } => list_of([base, index, value], by),
        NewArray { dst, dims: rs, .. }
        | ArrayLit { dst, elems: rs, .. }
        | NewStruct { dst, args: rs, .. }
        | NewEnum { dst, args: rs, .. }
        | NewNative { dst, args: rs, .. }
        | Call { dst, args: rs, .. }
        | CallDyn { dst, args: rs, .. } => {
            *dst += by;
            list(rs);
        }
        StrMethod {
            dst, recv, args, ..
        }
        | NativeMethod {
            dst, recv, args, ..
        } => {
            *dst += by;
            *recv += by;
            list(args);
        }
        StdCall { dst, args, .. } => {
            *dst += by;
            args.iter_mut().for_each(|(r, _)| *r += by);
        }
        Print { args, .. } => list(args),
        HostText { src, .. } | Discard { src, .. } => *src += by,
        // Functions with qubits have no native code, and copies are not copied again.
        QAllocReg { .. }
        | Gate { .. }
        | Rotate { .. }
        | Cx { .. }
        | Ccx { .. }
        | StdGate { .. }
        | Modified { .. }
        | IfBit { .. }
        | Enter { .. }
        | Leave { .. } => {}
    }
}

fn list_of<const N: usize>(rs: [&mut Reg; N], by: Reg) {
    for r in rs {
        *r += by;
    }
}
