// What is worked out before code is made: which functions native code can run, and what the
// registers of a function are used for.

use super::*;

// The methods named `method` a call through an interface value may run, by receiver type.
pub(super) fn dyn_candidates(m: &Module, method: &str) -> Vec<(Ty, FuncId)> {
    let mut out: Vec<(Ty, FuncId)> = m
        .methods
        .iter()
        .filter_map(|(t, ms)| ms.get(method).map(|f| (*t, *f)))
        .collect();
    out.sort_by_key(|(_, f)| *f);
    out
}

// Whether native code can make the call `CallDyn { method, args, dst }` of `f`: every candidate
// takes a struct or enum receiver and the same argument and result words as the call site.
fn dyn_call_supported(m: &Module, f: &Func, method: &str, args: &[Reg], dst: Reg) -> bool {
    let same = |a: IrTy, b: IrTy| cl_ty(a) == cl_ty(b) && ref_kind(a) == ref_kind(b);
    let cands = dyn_candidates(m, method);
    !cands.is_empty()
        && ref_kind(f.regs[args[0] as usize]) == Some(BOXED)
        && cands.iter().all(|(_, id)| {
            let c = &m.funcs[*id as usize];
            c.params.len() == args.len()
                && matches!(ref_kind(c.params[0].ty), Some(STRUCT | ENUM))
                && c.params[1..]
                    .iter()
                    .zip(&args[1..])
                    .all(|(p, a)| same(p.ty, f.regs[*a as usize]))
                && (same(c.ret, f.regs[dst as usize])
                    || (c.ret == IrTy::Unit && f.regs[dst as usize] == IrTy::Unit))
        })
}

// The functions `inst` may call: its callee, or every candidate of a call through an interface.
pub(super) fn callees_of(m: &Module, inst: &Inst) -> Vec<FuncId> {
    match inst {
        Inst::Call { func, .. } => vec![*func],
        Inst::CallDyn { method, .. } => dyn_candidates(m, method)
            .into_iter()
            .map(|(_, f)| f)
            .collect(),
        Inst::Modified { call, .. } => callees_of(m, call),
        _ => Vec::new(),
    }
}

// Whether `qx_new` can build the value of `i`: a struct or enum whose operands already have the
// declared types, so nothing converts.
pub(super) fn builds_directly(m: &Module, f: &Func, i: &Inst) -> bool {
    let (args, declared) = match i {
        Inst::NewEnum { ty, tag, args, .. } => (args, m.layouts.payload(*ty, *tag)),
        Inst::NewStruct { ty, args, .. } => (
            args,
            m.layouts
                .fields(*ty)
                .map(|l| l.iter().map(|(_, t)| *t).collect()),
        ),
        _ => return false,
    };
    declared.is_some_and(|d| {
        d.len() == args.len()
            && args
                .iter()
                .zip(d)
                .all(|(r, t)| f.regs[*r as usize] == IrTy::of(t) && cl_ty(IrTy::of(t)).is_some())
    })
}

// Registers loaded from a slot (`Load`) only to be read by the next heap instruction that uses
// them, as the array of `Index`, `SetIndex` or `Len`, the struct of `GetField` or `SetField` or
// the enum of `EnumTag` or `EnumField`:
// one definition, one use later in the same block, and no `Store` to the slot in between. Such
// a register borrows the slot's count of the value instead of taking one (a `qx_retain` and a
// `qx_release` call less per access), since the slot keeps the value alive until the use and
// `qx_heap` takes its own count of what it reads.
// `a[i].f = v` and `a[i].f op= v` whose `Index` (at the key) comes before the `SetField` (the value)
// with only instructions between that cannot replace or free the element: charges, slot loads,
// number stores, arithmetic, `std.math`, and reads of elements, fields and lengths. The `Index`
// result is read by that `SetField` alone, `f` is a number or `boolean` field and the operation
// one native code does (`Gen::elem_set_end`).
pub(super) fn element_sets(
    m: &Module,
    f: &Func,
    uses: &[u32],
    insts: &[Inst],
) -> std::collections::HashMap<usize, usize> {
    let mut out = std::collections::HashMap::new();
    for (k, i) in insts.iter().enumerate() {
        let Inst::Index { dst: r, base, .. } = i else {
            continue;
        };
        if ref_kind(f.regs[*base as usize]) != Some(ARRAY)
            || ref_kind(f.regs[*r as usize]) != Some(STRUCT)
            || uses.get(*r as usize) != Some(&1)
        {
            continue;
        }
        for (n, later) in insts.iter().enumerate().skip(k + 1) {
            match later {
                Inst::SetField {
                    base: b,
                    index: field,
                    op,
                    value,
                    ..
                } if b == r => {
                    let t = f.regs[*value as usize];
                    let ok = matches!(
                        (t, op),
                        (
                            IrTy::F64,
                            None | Some(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
                        ) | (IrTy::I64, None | Some(BinOp::Add | BinOp::Sub | BinOp::Mul))
                            | (IrTy::Bool, None)
                            | (
                                IrTy::I64,
                                Some(BinOp::In(
                                    Num::I64 | Num::I32,
                                    Arith::Add | Arith::Sub | Arith::Mul
                                ))
                            )
                            | (
                                IrTy::F64,
                                Some(BinOp::In(
                                    Num::F32,
                                    Arith::Add | Arith::Sub | Arith::Mul | Arith::Div
                                ))
                            )
                    ) && field_ty(m, f.regs[*r as usize], *field).is_some();
                    if ok {
                        out.insert(k, n);
                    }
                    break;
                }
                later if inert(f, later) => {}
                _ => break,
            }
        }
    }
    out
}

// How many instructions and terminators read each register of `f`.
pub(super) fn use_counts(f: &Func) -> Vec<u32> {
    let mut uses = vec![0u32; f.regs.len()];
    for b in &f.blocks {
        for i in &b.insts {
            for r in read_regs(i) {
                uses[r as usize] += 1;
            }
        }
        match &b.term {
            Term::Br { cond, .. } => uses[*cond as usize] += 1,
            Term::Ret(Some(r)) => uses[*r as usize] += 1,
            _ => {}
        }
    }
    uses
}

// Registers that give their count away at their only use instead of taking another one: a
// reference defined once and used once, later in the same block, by a store to a slot, as an
// argument, as an operand of a new struct or enum, or as the result. Outside the instructions
// between the two the register holds nothing.
pub(super) fn moved_regs(m: &Module, f: &Func, borrowed: &[bool]) -> Vec<bool> {
    let uses = use_counts(f);
    let mut defs = vec![0u32; f.regs.len()];
    for r in f.blocks.iter().flat_map(|b| &b.insts).filter_map(defined) {
        defs[r as usize] += 1;
    }
    let mut out = vec![false; f.regs.len()];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let Some(d) = defined(i) else { continue };
            let r = d as usize;
            if ref_kind(f.regs[r]).is_none() || borrowed[r] || defs[r] != 1 || uses[r] != 1 {
                continue;
            }
            out[r] = match b.insts[k + 1..].iter().find(|x| read_regs(x).contains(&d)) {
                Some(Inst::Store { .. } | Inst::Call { .. }) => true,
                // The receiver is unboxed into a new word.
                Some(Inst::CallDyn { args, .. }) => args[0] != d,
                Some(i) => builds_directly(m, f, i),
                None => matches!(b.term, Term::Ret(Some(x)) if x == d),
            };
        }
    }
    out
}

// Whether native code runs `i` without replacing or freeing anything a reference is held by.
fn inert(f: &Func, i: &Inst) -> bool {
    match i {
        Inst::Store { slot, .. } => ref_kind(f.slots[*slot as usize].ty).is_none(),
        Inst::Leave { clear, .. } => clear.is_empty(),
        Inst::Charge { .. }
        | Inst::Enter { .. }
        | Inst::Const { .. }
        | Inst::Load { .. }
        | Inst::Widen { .. }
        | Inst::IntOp { .. }
        | Inst::FloatOp { .. }
        | Inst::BoolOp { .. }
        | Inst::Unary { .. }
        | Inst::Cast { .. }
        | Inst::StdCall { .. }
        | Inst::Index { .. }
        | Inst::GetField { .. }
        | Inst::NonNull { .. }
        | Inst::Len { .. } => true,
        _ => false,
    }
}

// Whether `i` only looks at the reference in `r`, or reads or writes a part of what it refers to.
fn looks_at(i: &Inst, r: Reg) -> bool {
    let at = match i {
        Inst::Index { base, .. } | Inst::SetIndex { base, .. } => *base,
        Inst::SetField { base, .. } => *base,
        Inst::GetField { recv, .. } => *recv,
        Inst::Len { src, .. } | Inst::EnumTag { src, .. } | Inst::EnumField { src, .. } => *src,
        Inst::NonNull { src, .. } | Inst::As { src, .. } => *src,
        Inst::Same { a, b, .. } => return *a == r || *b == r,
        _ => return false,
    };
    at == r
}

// Adds to `borrowed` the parts on the way to another one, as in `h.data[i]` or `w.rows[y].cells[x]`:
// an array or struct read from a borrowed one, used once, later in the same block, to reach a part
// of its own, with only `inert` instructions between. The object it was read from keeps it alive.
// The result marks these registers.
pub(super) fn borrowed_parts(f: &Func, borrowed: &mut [bool]) -> Vec<bool> {
    let uses = use_counts(f);
    let mut defs = vec![0u32; f.regs.len()];
    for r in f.blocks.iter().flat_map(|b| &b.insts).filter_map(defined) {
        defs[r as usize] += 1;
    }
    let mut out = vec![false; f.regs.len()];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let (dst, from) = match i {
                Inst::GetField { dst, recv, .. } => (*dst, *recv),
                Inst::Index { dst, base, .. } => (*dst, *base),
                // `n.next!.v`: the same object.
                Inst::NonNull { dst, src, .. } => (*dst, *src),
                _ => continue,
            };
            let r = dst as usize;
            let (kind, holder) = (ref_kind(f.regs[r]), ref_kind(f.regs[from as usize]));
            if !matches!(kind, Some(ARRAY | STRUCT))
                || !matches!(holder, Some(ARRAY | STRUCT))
                || !borrowed[from as usize]
                || defs[r] != 1
                || uses[r] != 1
            {
                continue;
            }
            for later in &b.insts[k + 1..] {
                if read_regs(later).contains(&dst) {
                    out[r] = looks_at(later, dst);
                    break;
                }
                if !inert(f, later) {
                    break;
                }
            }
            borrowed[r] = out[r];
        }
    }
    out
}

// The slots and registers of `f` that own a count in native code.
pub(super) fn owned_refs(f: &Func, borrowed: &[bool]) -> usize {
    let slots = f.slots.iter().filter(|s| ref_kind(s.ty).is_some());
    let regs = f.regs.iter().zip(borrowed);
    slots.count()
        + regs
            .filter(|(t, borrowed)| !**borrowed && ref_kind(**t).is_some())
            .count()
}

pub(super) fn borrowed_loads(f: &Func) -> Vec<bool> {
    let n = f.regs.len();
    let mut defs = vec![0u32; n];
    let mut uses = vec![0u32; n];
    for b in &f.blocks {
        for i in &b.insts {
            if let Some(d) = defined(i) {
                defs[d as usize] += 1;
            }
            for r in read_regs(i) {
                uses[r as usize] += 1;
            }
        }
        match &b.term {
            Term::Br { cond, .. } => uses[*cond as usize] += 1,
            Term::Ret(Some(r)) => uses[*r as usize] += 1,
            _ => {}
        }
    }
    let mut out = vec![false; n];
    for b in &f.blocks {
        for (k, i) in b.insts.iter().enumerate() {
            let Inst::Load { dst, slot } = i else {
                continue;
            };
            let r = *dst as usize;
            if defs[r] != 1 || uses[r] != 1 || ref_kind(f.regs[r]).is_none() {
                continue;
            }
            for later in &b.insts[k + 1..] {
                if matches!(later, Inst::Store { slot: s, .. } if s == slot) {
                    break;
                }
                if read_regs(later).contains(dst) {
                    out[r] = looks_at(later, *dst)
                        && read_regs(later).iter().filter(|x| *x == dst).count() == 1;
                    break;
                }
            }
        }
    }
    out
}

// The register an instruction defines.
pub(super) fn defined(i: &Inst) -> Option<Reg> {
    use Inst::*;
    match i {
        Const { dst, .. }
        | Str { dst, .. }
        | Load { dst, .. }
        | Widen { dst, .. }
        | Null { dst }
        | NonNull { dst, .. }
        | Same { dst, .. }
        | As { dst, .. }
        | Upcast { dst, .. }
        | IntOp { dst, .. }
        | FloatOp { dst, .. }
        | BoolOp { dst, .. }
        | StrOp { dst, .. }
        | DynOp { dst, .. }
        | Unary { dst, .. }
        | Cast { dst, .. }
        | Index { dst, .. }
        | View { dst, .. }
        | NewArray { dst, .. }
        | ArrayLit { dst, .. }
        | NewStruct { dst, .. }
        | NewEnum { dst, .. }
        | EnumTag { dst, .. }
        | EnumField { dst, .. }
        | GetField { dst, .. }
        | StrMethod { dst, .. }
        | NewNative { dst, .. }
        | NativeMethod { dst, .. }
        | QAlloc { dst, .. }
        | QAllocReg { dst, .. }
        | Measure { dst, .. }
        | Len { dst, .. }
        | StdCall { dst, .. }
        | Call { dst, .. }
        | CallDyn { dst, .. } => Some(*dst),
        Leave { result, .. } => result.map(|(dst, _)| dst),
        Charge { .. }
        | Enter { .. }
        | Store { .. }
        | SetField { .. }
        | SetIndex { .. }
        | Gate { .. }
        | Rotate { .. }
        | Cx { .. }
        | Ccx { .. }
        | StdGate { .. }
        | Modified { .. }
        | Discard { .. }
        | Print { .. }
        | HostText { .. }
        | IfBit { .. } => None,
    }
}

// The registers an instruction reads.
pub(super) fn read_regs(i: &Inst) -> Vec<Reg> {
    use Inst::*;
    match i {
        Charge { .. }
        | Const { .. }
        | Str { .. }
        | Load { .. }
        | Null { .. }
        | QAlloc { .. }
        | Enter { .. }
        | Leave { .. } => Vec::new(),
        Same { a, b, .. } => vec![*a, *b],
        Store { src, .. }
        | Widen { src, .. }
        | NonNull { src, .. }
        | As { src, .. }
        | Upcast { src, .. }
        | Unary { src, .. }
        | Cast { src, .. }
        | View { src, .. }
        | EnumTag { src, .. }
        | EnumField { src, .. }
        | Measure { src, .. }
        | Discard { src, .. }
        | Len { src, .. }
        | HostText { src, .. } => vec![*src],
        IntOp { a, b, .. }
        | FloatOp { a, b, .. }
        | BoolOp { a, b, .. }
        | StrOp { a, b, .. }
        | DynOp { a, b, .. }
        | Cx { a, b, .. } => vec![*a, *b],
        Ccx { a, b, t, .. } => vec![*a, *b, *t],
        Index { base, index, .. } => vec![*base, *index],
        NewArray { dims: rs, .. }
        | ArrayLit { elems: rs, .. }
        | NewStruct { args: rs, .. }
        | NewEnum { args: rs, .. }
        | NewNative { args: rs, .. }
        | Print { args: rs, .. }
        | Call { args: rs, .. }
        | CallDyn { args: rs, .. } => rs.to_vec(),
        GetField { recv, .. } => vec![*recv],
        SetField { base, value, .. } => vec![*base, *value],
        SetIndex {
            base, index, value, ..
        } => vec![*base, *index, *value],
        StrMethod { recv, args, .. } | NativeMethod { recv, args, .. } => {
            let mut v = vec![*recv];
            v.extend_from_slice(args);
            v
        }
        QAllocReg { size, .. } => vec![*size],
        Gate { q, .. } => vec![*q],
        Rotate { q, angle, .. } => vec![*q, *angle],
        StdCall { args, .. } => args.iter().map(|(r, _)| *r).collect(),
        StdGate { qubits, angles, .. } => {
            let angles = angles.iter().map(|(r, _)| r);
            qubits.iter().chain(angles).copied().collect()
        }
        Modified { controls, call, .. } => {
            let mut v = controls.to_vec();
            v.extend(read_regs(call));
            v
        }
        IfBit { bit, .. } => vec![*bit],
    }
}

// The operand registers and the defined register of an instruction `qx_heap` runs.
pub(super) fn heap_operands(i: &Inst) -> Option<(Vec<Reg>, Option<Reg>, Span)> {
    let list = |x: &[Reg]| x.to_vec();
    Some(match i {
        Inst::Str { dst, span, .. } => (vec![], Some(*dst), *span),
        Inst::StrOp {
            dst, a, b, span, ..
        } => (vec![*a, *b], Some(*dst), *span),
        Inst::Index {
            dst,
            base,
            index,
            span,
        } => (vec![*base, *index], Some(*dst), *span),
        Inst::NewArray {
            dst, dims, span, ..
        } => (list(dims), Some(*dst), *span),
        Inst::ArrayLit {
            dst, elems, span, ..
        } => (list(elems), Some(*dst), *span),
        Inst::NewStruct {
            dst, args, span, ..
        }
        | Inst::NewEnum {
            dst, args, span, ..
        }
        | Inst::NewNative {
            dst, args, span, ..
        } => (list(args), Some(*dst), *span),
        Inst::EnumTag { dst, src, span }
        | Inst::EnumField { dst, src, span, .. }
        | Inst::Len { dst, src, span } => (vec![*src], Some(*dst), *span),
        // Rarely where the time goes, and often in a branch that never runs: the interpreter's code
        // runs them, so the function around them can still be native.
        Inst::Print { args, span, .. } => (list(args), None, *span),
        Inst::HostText { src, span } => (vec![*src], None, *span),
        Inst::Same { dst, a, b, .. } => (vec![*a, *b], Some(*dst), Span::default()),
        Inst::As { dst, src, .. } => (vec![*src], Some(*dst), Span::default()),
        Inst::StdCall {
            dst, args, span, ..
        } => (args.iter().map(|(r, _)| *r).collect(), Some(*dst), *span),
        Inst::GetField {
            dst, recv, span, ..
        } => (vec![*recv], Some(*dst), *span),
        Inst::SetField {
            base, value, span, ..
        } => (vec![*base, *value], None, *span),
        Inst::SetIndex {
            base,
            index,
            value,
            span,
            ..
        } => (vec![*base, *index, *value], None, *span),
        Inst::StrMethod {
            dst,
            recv,
            args,
            span,
            ..
        }
        | Inst::NativeMethod {
            dst,
            recv,
            args,
            span,
            ..
        } => {
            let mut regs = vec![*recv];
            regs.extend_from_slice(args);
            (regs, Some(*dst), *span)
        }
        _ => return None,
    })
}

// `std.math.sqrt` and the like, with build-time numeric arguments and result.
pub(super) fn math_call(f: &Func, name: &str, args: &[(u32, Span)], dst: u32) -> bool {
    let num = |t: IrTy| matches!(t, IrTy::I64 | IrTy::F64 | IrTy::Bool);
    name.strip_prefix("std.math.").is_some()
        && args.len() <= MATH_ARGS
        && args.iter().all(|(r, _)| num(f.regs[*r as usize]))
        && num(f.regs[dst as usize])
}

pub(super) fn cl_ty(t: IrTy) -> Option<cl::Type> {
    match t {
        IrTy::I64 => Some(types::I64),
        IrTy::F64 => Some(types::F64),
        IrTy::Bool => Some(types::I8),
        t if is_ref(t) => Some(types::I64),
        _ => None,
    }
}

// Larger functions stay interpreted: with at most this many slots and registers a native frame
// stays a few tens of KiB, so 200 nested calls fit easily in the interpreter's thread stack.
pub(super) const MAX_VALUES: usize = 4096;

// Every instruction that can fail jumps to one block that releases all reference variables. As
// SSA values they would all be live, and merged there, from every such instruction: time that
// grows with the product of the two (200 array literals took nine seconds).
pub(super) const MAX_SSA_REFS: usize = 48;

// Whether a function's own code can be compiled (its callees are checked by `jitable`).
pub(super) fn supported(m: &Module, f: &Func) -> bool {
    let reg = |r: u32| f.regs[r as usize];
    !f.host
        && f.slots.len() + f.regs.len() <= MAX_VALUES
        && f.params.iter().all(|p| cl_ty(p.ty).is_some())
        && (f.ret == IrTy::Unit || cl_ty(f.ret).is_some())
        && f.slots.iter().all(|s| cl_ty(s.ty).is_some())
        && f.regs
            .iter()
            .all(|t| *t == IrTy::Unit || cl_ty(*t).is_some())
        && f.blocks.iter().all(|b| {
            !matches!(b.term, Term::RegionEnd)
                && b.insts.iter().all(|i| match i {
                    Inst::Charge { .. }
                    | Inst::Const { .. }
                    | Inst::Load { .. }
                    | Inst::Store { .. }
                    | Inst::Widen { .. }
                    | Inst::IntOp { .. }
                    | Inst::FloatOp { .. }
                    | Inst::BoolOp { .. }
                    | Inst::Call { .. } => true,
                    Inst::Null { .. } | Inst::NonNull { .. } => true,
                    Inst::Upcast { dst, src } => {
                        let from = ref_kind(reg(*src));
                        matches!(from, Some(STRUCT | ENUM)) || from == ref_kind(reg(*dst))
                    }
                    Inst::CallDyn {
                        method, args, dst, ..
                    } => dyn_call_supported(m, f, method, args, *dst),
                    i if heap_operands(i).is_some() => true,
                    Inst::Unary { op, src, .. } => matches!(
                        (op, reg(*src)),
                        (UnOp::Neg | UnOp::BitNot, IrTy::I64)
                            | (UnOp::Neg, IrTy::F64)
                            | (UnOp::Not, IrTy::Bool)
                    ),
                    Inst::Cast { ty, src, .. } => {
                        ty.is_numeric() && matches!(reg(*src), IrTy::I64 | IrTy::F64)
                    }
                    _ => false,
                })
        })
}

/// Functions native code can run: supported code that only calls such functions (fixpoint).
pub fn jitable(m: &Module) -> Vec<bool> {
    let mut ok: Vec<bool> = m.funcs.iter().map(|f| supported(m, f)).collect();
    loop {
        let mut changed = false;
        for (i, f) in m.funcs.iter().enumerate() {
            let calls_other = ok[i]
                && f.blocks
                    .iter()
                    .flat_map(|b| &b.insts)
                    .any(|inst| callees_of(m, inst).iter().any(|c| !ok[*c as usize]));
            if calls_other {
                ok[i] = false;
                changed = true;
            }
        }
        if !changed {
            return ok;
        }
    }
}
