// Lowering of a checked AST to the typed IR. Everything the tree-walking interpreter does at run
// time happens in the same order here: one step per expression node charged before its operands
// (pre-order), the number of variables a name lookup scans, one step per loop iteration, and
// every runtime error at the same span. Lowering never fails: code the checker would reject
// becomes a `Term::Trap` with the diagnostic the interpreter would report when reaching it.

use std::collections::HashMap;
use std::rc::Rc;

use super::super::ast::{
    Arm, BinOp, Block as AstBlock, Else, Expr, ExprKind, FmtPiece, FnDecl, Ident, IfStmt,
    IfaceDecl, PatKind, Program, Stmt, Ty, UnOp,
};
use super::super::check;
use super::super::diag::{Code, Diagnostic, Span};
use super::super::machine::{internal, Gate1, Rot};
use super::super::msg;
use super::super::native;
use super::super::pure;
use super::*;

mod exprs;
mod stmts;

struct Sig {
    params: Vec<Ty>,
    ret: Ty,
}

// Instructions that cannot fail, charge steps or call out: constants, number and `boolean`
// operations that cannot overflow or divide by zero, loads of a classical slot and stores to a
// number or `boolean` slot. They only touch registers and local slots.
fn steps_blind(f: &Func, i: &Inst) -> bool {
    let plain = |t: IrTy| matches!(t, IrTy::I64 | IrTy::F64 | IrTy::Bool);
    match i {
        Inst::Const { .. } | Inst::Widen { .. } | Inst::FloatOp { .. } | Inst::BoolOp { .. } => {
            true
        }
        Inst::IntOp { op, .. } => matches!(
            op,
            BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
        ),
        Inst::Load { slot, .. } => matches!(
            f.slots[*slot as usize].ty,
            IrTy::I64
                | IrTy::F64
                | IrTy::Bool
                | IrTy::Str
                | IrTy::Array(_)
                | IrTy::Struct(_)
                | IrTy::Enum(_)
                | IrTy::Iface(_)
                | IrTy::Native(_)
        ),
        Inst::Store { slot, .. } => plain(f.slots[*slot as usize].ty),
        _ => false,
    }
}

pub fn lower(p: &Program) -> Module {
    let mut index = HashMap::new();
    let mut sigs = HashMap::new();
    // Like the interpreter's name map, a later duplicate replaces an earlier one.
    for (i, f) in p.fns.iter().enumerate() {
        index.insert(f.name.name.clone(), i as FuncId);
        sigs.insert(
            f.name.name.as_str(),
            Sig {
                params: f.params.iter().map(|p| p.ty).collect(),
                ret: f.ret,
            },
        );
    }
    let layouts = super::super::record::Layouts::of(p);
    let ifaces: HashMap<&str, &IfaceDecl> =
        p.ifaces.iter().map(|d| (d.name.name.as_str(), d)).collect();
    let dispatch = p.dispatch();
    let virtuals = Virtuals {
        fns: &p.fns,
        table: &dispatch,
    };
    let funcs = p
        .fns
        .iter()
        .map(|f| FnLower::new(f, &index, &sigs, &layouts, &ifaces, virtuals).lower(f))
        .collect();
    let mut methods: HashMap<Ty, HashMap<String, FuncId>> = HashMap::new();
    for (&(t, m), &i) in &dispatch {
        methods
            .entry(t)
            .or_default()
            .insert(m.to_string(), i as FuncId);
    }
    Module {
        funcs,
        index,
        layouts,
        methods,
    }
}

// The methods of classes, for calls that the object's own class decides.
#[derive(Clone, Copy)]
struct Virtuals<'p, 'a> {
    fns: &'p [FnDecl],
    table: &'a HashMap<(Ty, &'p str), usize>,
}

struct FnLower<'p, 'a> {
    virtuals: Virtuals<'p, 'a>,
    index: &'a HashMap<String, FuncId>,
    sigs: &'a HashMap<&'p str, Sig>,
    func: Func,
    blocks: Vec<(Vec<Inst>, Option<Term>)>,
    cur: usize,
    // Mirrors the interpreter's frame: (name, slot) per scope, innermost last.
    scopes: Vec<Vec<(&'p str, SlotId)>>,
    // Inside an `if` on a measured bit: `return` ends the region like in the interpreter.
    regions: usize,
    // Slots named after each base name so far, for unique dump names (`i`, `i.1`, ...).
    slot_names: HashMap<String, u32>,
    // Enclosing loops: (`continue` target, `break` target, `regions` at the loop).
    loops: Vec<(BlockId, BlockId, usize)>,
    layouts: &'a super::super::record::Layouts,
    // Interface declarations by name, for the signatures of interface calls.
    ifaces: &'a HashMap<&'p str, &'p IfaceDecl>,
}

impl<'p, 'a> FnLower<'p, 'a> {
    fn new(
        f: &'p FnDecl,
        index: &'a HashMap<String, FuncId>,
        sigs: &'a HashMap<&'p str, Sig>,
        layouts: &'a super::super::record::Layouts,
        ifaces: &'a HashMap<&'p str, &'p IfaceDecl>,
        virtuals: Virtuals<'p, 'a>,
    ) -> Self {
        let params = f
            .params
            .iter()
            .map(|p| Param {
                ty: IrTy::of(p.ty),
                mode: match (p.ty.is_quantum(), p.consume.is_some()) {
                    (false, _) => Mode::Copy,
                    (true, false) => Mode::Borrow,
                    (true, true) => Mode::Consume,
                },
            })
            .collect();
        FnLower {
            virtuals,
            index,
            sigs,
            func: Func {
                name: f.name.name.clone(),
                span: f.name.span,
                params,
                ret: IrTy::of(f.ret),
                param_tys: f.params.iter().map(|p| p.ty).collect(),
                slots: Vec::new(),
                regs: Vec::new(),
                blocks: Vec::new(),
                charges: Vec::new(),
                formats: Vec::new(),
                host: f.name.name.starts_with("std."),
            },
            blocks: vec![(Vec::new(), None)],
            cur: 0,
            scopes: Vec::new(),
            regions: 0,
            slot_names: HashMap::new(),
            loops: Vec::new(),
            layouts,
            ifaces,
        }
    }

    // Parameter and return types of method `m` of the interface type `t` (an instance's type
    // arguments substituted).
    fn iface_sig(&self, t: Ty, m: &str) -> Option<(Vec<Ty>, Ty)> {
        let (base, args) = t.generic_args().unwrap_or((t, Vec::new()));
        let d = self.ifaces.get(base.name())?;
        let map: HashMap<Ty, Ty> = d
            .params
            .iter()
            .map(|p| Ty::param_named(&p.name))
            .zip(args)
            .collect();
        let sub = |t: Ty| t.subst(&|p| map.get(&p).copied());
        let s = d.methods.iter().find(|s| s.name.name == m)?;
        Some((s.params.iter().map(|p| sub(p.ty)).collect(), sub(s.ret)))
    }

    fn lower(mut self, f: &'p FnDecl) -> Func {
        let mut first = Vec::new();
        for p in &f.params {
            let s = self.slot(&p.name.name, IrTy::of(p.ty));
            first.push((p.name.name.as_str(), s));
        }
        self.scopes.push(first);
        if self.func.host {
            // Std calls go to the host; the interpreter never runs a stub body.
            self.terminate(Term::Trap(Box::new(internal(f.name.span))));
        } else {
            self.block(&f.body);
            if f.ret == Ty::Void {
                self.terminate(Term::Ret(None));
            } else {
                self.terminate(Term::FallOff { span: f.body.close });
            }
        }
        self.finish()
    }

    // Drops unreachable blocks and renumbers the rest in creation order.
    fn finish(mut self) -> Func {
        let n = self.blocks.len();
        let mut seen = vec![false; n];
        let mut stack = vec![0usize];
        while let Some(b) = stack.pop() {
            if std::mem::replace(&mut seen[b], true) {
                continue;
            }
            let (insts, term) = &self.blocks[b];
            for i in insts {
                if let Inst::IfBit { then, els, .. } = i {
                    stack.push(*then as usize);
                    stack.extend(els.map(|e| e as usize));
                }
            }
            match term {
                Some(Term::Jump(t)) => stack.push(*t as usize),
                Some(Term::Br { then, els, .. }) => {
                    stack.push(*then as usize);
                    stack.push(*els as usize);
                }
                _ => {}
            }
        }
        let mut map = vec![u32::MAX; n];
        let mut next = 0;
        for (b, keep) in seen.iter().enumerate() {
            if *keep {
                map[b] = next;
                next += 1;
            }
        }
        let remap = |b: &mut BlockId| *b = map[*b as usize];
        for (b, (mut insts, term)) in self.blocks.into_iter().enumerate() {
            if !seen[b] {
                continue;
            }
            for i in &mut insts {
                if let Inst::IfBit { then, els, .. } = i {
                    remap(then);
                    if let Some(e) = els {
                        remap(e);
                    }
                }
            }
            let mut term = term.expect("reachable block is terminated");
            match &mut term {
                Term::Jump(t) => remap(t),
                Term::Br { then, els, .. } => {
                    remap(then);
                    remap(els);
                }
                _ => {}
            }
            self.func.blocks.push(Block { insts, term });
        }
        self.func
    }

    // --- builder -------------------------------------------------------------------------

    // Source names have no `.`, so `name.k` never collides with another base name.
    fn slot(&mut self, name: &str, ty: IrTy) -> SlotId {
        let k = self.slot_names.entry(name.to_string()).or_insert(0);
        let unique = match *k {
            0 => name.to_string(),
            k => format!("{name}.{k}"),
        };
        *k += 1;
        self.func.slots.push(Slot { name: unique, ty });
        (self.func.slots.len() - 1) as SlotId
    }

    fn reg(&mut self, ty: IrTy) -> Reg {
        self.func.regs.push(ty);
        (self.func.regs.len() - 1) as Reg
    }

    fn ty(&self, r: Reg) -> IrTy {
        self.func.regs[r as usize]
    }

    fn new_block(&mut self) -> usize {
        self.blocks.push((Vec::new(), None));
        self.blocks.len() - 1
    }

    fn emit(&mut self, i: Inst) {
        self.blocks[self.cur].0.push(i);
    }

    // Ends the current block; anything lowered after it lands in a fresh unreachable block.
    fn terminate(&mut self, t: Term) {
        if self.blocks[self.cur].1.is_none() {
            self.blocks[self.cur].1 = Some(t);
        }
        self.cur = self.new_block();
    }

    fn switch(&mut self, b: usize) {
        self.cur = b;
    }

    fn trap(&mut self, d: Diagnostic) {
        self.terminate(Term::Trap(Box::new(d)));
    }

    // One `Machine::charge(n, at)` of the interpreter, merged with the block's last charge when
    // only `steps_blind` instructions come after it. Charging earlier than the interpreter, before
    // such instructions, changes nothing any engine reports: the charges keep their order (and
    // so where a limit or a cancellation poll falls), and a step-limit error ends the run before
    // anything those instructions did could be seen.
    fn charge(&mut self, n: u64, at: Span) {
        let end = self.func.charges.len() as u32;
        let insts = &self.blocks[self.cur].0;
        let last = insts
            .iter()
            .rposition(|i| !steps_blind(&self.func, i))
            .filter(|&k| matches!(insts[k], Inst::Charge { .. }));
        if let Some(k) = last {
            if let Inst::Charge { total, first, len } = &mut self.blocks[self.cur].0[k] {
                if *first + *len == end {
                    *total = total.saturating_add(n);
                    *len += 1;
                    self.func.charges.push((n, at));
                    return;
                }
            }
        }
        self.func.charges.push((n, at));
        self.emit(Inst::Charge {
            total: n,
            first: end,
            len: 1,
        });
    }

    // Index and type of field `name` of the struct in register `r`.
    fn field_of(&self, r: Reg, name: &str) -> Option<(u32, Ty)> {
        let IrTy::Struct(id) = self.ty(r) else {
            return None;
        };
        self.layouts
            .field(Ty::Struct(id), name)
            .map(|(i, t)| (i as u32, t))
    }

    fn konst(&mut self, value: Const) -> Reg {
        let ty = match value {
            Const::I64(_) => IrTy::I64,
            Const::F64(_) => IrTy::F64,
            Const::Bool(_) => IrTy::Bool,
        };
        let dst = self.reg(ty);
        self.emit(Inst::Const { dst, value });
        dst
    }

    // Java widening of an `int` stored into a `double` slot, parameter or return value.
    fn widen_to(&mut self, r: Reg, want: IrTy) -> Reg {
        let have = self.ty(r);
        if want == IrTy::F64 && have == IrTy::I64 {
            let dst = self.reg(IrTy::F64);
            self.emit(Inst::Widen { dst, src: r });
            dst
        } else if (matches!(want, IrTy::Iface(_))
            && matches!(have, IrTy::Struct(_) | IrTy::Enum(_)))
            // An interface value as one of an interface above it.
            || (matches!((want, have), (IrTy::Iface(_), IrTy::Iface(_))) && have != want)
            || (matches!(want, IrTy::Opt(_)) && have != want)
            || (matches!((want, have), (IrTy::Struct(_), IrTy::Struct(_))) && have != want)
        {
            let dst = self.reg(want);
            self.emit(Inst::Upcast { dst, src: r });
            dst
        } else {
            r
        }
    }

    // `Frame::get`/`Frame::set`: innermost scope first, latest declaration first; the count of
    // variables compared is what the interpreter charges.
    fn lookup(&self, name: &str) -> (Option<SlotId>, u64) {
        let mut scanned = 0;
        for scope in self.scopes.iter().rev() {
            for (n, s) in scope.iter().rev() {
                scanned += 1;
                if *n == name {
                    return (Some(*s), scanned);
                }
            }
        }
        (None, scanned)
    }
}
