// `Gen`: the native code of one function. Its registers, instructions and arithmetic are here;
// values.rs reads and writes elements and fields, calls.rs calls functions and helpers.

use super::*;

// A stack slot of at least `bytes` bytes. Cranelift puts the registers it spills after the slots
// and gives a `double` 16 bytes there: were the slots not a multiple of 16, such a value could lie
// across two cache lines or pages, and a loop that spills one ran up to four times slower.
pub(super) fn stack_slot(b: &mut FunctionBuilder, bytes: u32) -> cl::StackSlot {
    let size = bytes.next_multiple_of(16);
    let data = cl::StackSlotData::new(cl::StackSlotKind::ExplicitSlot, size, 3);
    b.create_sized_stack_slot(data)
}

// Translation of one IR function.
pub(super) struct Gen<'a, 'b> {
    pub(super) b: FunctionBuilder<'b>,
    pub(super) config: cranelift_codegen::isa::TargetFrontendConfig,
    pub(super) ir: &'a Module,
    pub(super) src: &'a Func,
    pub(super) callees: std::collections::HashMap<FuncId, cl::FuncRef>,
    pub(super) charge: cl::FuncRef,
    pub(super) fail: cl::FuncRef,
    pub(super) fmod: cl::FuncRef,
    pub(super) math: cl::FuncRef,
    pub(super) heap: cl::FuncRef,
    pub(super) retain: cl::FuncRef,
    pub(super) release: cl::FuncRef,
    pub(super) upcast: cl::FuncRef,
    pub(super) unbox: cl::FuncRef,
    pub(super) dynf: cl::FuncRef,
    pub(super) elem: cl::FuncRef,
    pub(super) field: cl::FuncRef,
    pub(super) span: cl::FuncRef,
    pub(super) elem_ref: cl::FuncRef,
    pub(super) fields: cl::FuncRef,
    pub(super) elem_field: cl::FuncRef,
    pub(super) new: cl::FuncRef,
    pub(super) barrier: cl::FuncRef,
    // `qx_map_find`.
    pub(super) map_find: cl::FuncRef,
    pub(super) charges: &'a mut Vec<ChargeSite>,
    pub(super) fails: &'a mut Vec<Diagnostic>,
    pub(super) maths: &'a mut Vec<MathSite>,
    pub(super) heaps: &'a mut Vec<HeapSite>,
    pub(super) dyns: &'a mut Vec<DynSite>,
    pub(super) ctx: cl::Value,
    // `ctx.depth` on entry, and how many copied calls (`inline`) the code being made is inside.
    pub(super) depth: cl::Value,
    pub(super) level: u32,
    // Returns status 1: a helper stored the diagnostic.
    pub(super) err: cl::Block,
    pub(super) slots: Vec<Variable>,
    pub(super) regs: Vec<Option<Variable>>,
    // Slots and registers holding reference words: each owns one count of its value, given up
    // when it is overwritten and when the function returns or fails.
    pub(super) owned: Vec<(Variable, u8, bool)>,
    // The stack slot of the reference variables, and the offset of each by its number, when there
    // are many.
    pub(super) frame: Option<cl::StackSlot>,
    pub(super) in_frame: std::collections::HashMap<u32, i32>,
    // Registers that borrow the count of the slot they are loaded from (`borrowed_loads`).
    pub(super) borrowed: Vec<bool>,
    // The borrowed registers of `borrowed_parts`, whose value is never 0.
    pub(super) parts: Vec<bool>,
    // Registers that give their count to their only use (`moved_regs`).
    pub(super) moved: Vec<bool>,
    pub(super) cache: std::collections::HashMap<u32, SlotCache>,
    // How many instructions and terminators read each register.
    pub(super) uses: Vec<u32>,
    // `elem_set_start` of the current block: by the position of the `SetField` that stores
    // through it, the variable holding the field address (0 for none), the `Index`
    // and whether the address is always there (`element_field`).
    pub(super) pending_sets: std::collections::HashMap<usize, (Variable, Inst, bool)>,
    // The `float` each `double` made by `promote` came from.
    pub(super) floats: std::collections::HashMap<cl::Value, cl::Value>,
    // Struct slots known to hold a value at this point of the current block.
    pub(super) live: std::collections::HashSet<u32>,
    // The slot each borrowing register is loaded from.
    pub(super) reg_slot: Vec<Option<u32>>,
    pub(super) inline_rc: bool,
    pub(super) layout: Option<layout::Layout>,
    pub(super) traced: bool,
    pub(super) traces: Option<&'a Traces>,
    // References known not to be 0 at this point of the current block, on the traced heap.
    pub(super) known: std::collections::HashSet<cl::Value>,
    pub(super) places: flat::Places,
    pub(super) held: flat::Held,
    pub(super) now: flat::Now,
    // The length of the array in a slot of the traced heap, kept while the slot holds it.
    pub(super) lens: std::collections::HashMap<u32, Variable>,
    // The loops that are there twice, and whether the current instruction needs no checks.
    pub(super) loops: Option<&'a ranges::Checked>,
    pub(super) sure: bool,
    pub(super) budget: bool,
    // `ctx.steps` and the first step count that needs `qx_charge` (`Gen::load_budget`), kept in
    // registers: written back before every call that reads or charges the budget (`qx_charge`,
    // `qx_heap`, native callees) and before returning, read again after those calls. A failure
    // ends the run, so the error path writes nothing back.
    pub(super) steps: Variable,
    pub(super) limit: Variable,
}

impl Gen<'_, '_> {
    pub(super) fn function(mut self) -> Result<(), String> {
        let src = self.src;
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        let blocks: Vec<cl::Block> = src.blocks.iter().map(|_| self.b.create_block()).collect();
        self.err = self.b.create_block();
        self.b.switch_to_block(entry);
        self.ctx = self.b.block_params(entry)[0];
        self.steps = self.b.declare_var(types::I64);
        self.limit = self.b.declare_var(types::I64);
        self.load_budget();
        let flags = MemFlagsData::trusted();
        self.depth = self.b.ins().load(types::I64, flags, self.ctx, DEPTH);
        // The traced heap finds references by itself: nothing here owns one.
        let refs = match self.traced {
            true => 0,
            false => owned_refs(src, &self.borrowed),
        };
        if refs > MAX_SSA_REFS {
            self.frame = Some(stack_slot(&mut self.b, 8 * refs as u32));
        }
        for s in &src.slots {
            let t = cl_ty(s.ty).ok_or("slot type")?;
            let v = self.b.declare_var(t);
            if ref_kind(s.ty).is_some() {
                self.place(v);
            }
            let zero = self.zero(t);
            self.write_var(v, zero);
            self.slots.push(v);
            if let Some(kind) = ref_kind(s.ty) {
                self.owned.push((v, kind, false));
            }
        }
        for (k, r) in src.regs.iter().enumerate() {
            let var = cl_ty(*r).map(|t| self.b.declare_var(t));
            if self.borrowed[k] {
                if let Some(v) = var {
                    let zero = self.b.ins().iconst(types::I64, 0);
                    self.write_var(v, zero);
                }
                self.regs.push(var);
                continue;
            }
            if let (Some(v), Some(kind)) = (var, ref_kind(*r)) {
                self.place(v);
                let zero = self.b.ins().iconst(types::I64, 0);
                self.write_var(v, zero);
                self.owned.push((v, kind, self.moved[k]));
            }
            self.regs.push(var);
        }
        if self.traced {
            self.plan_lengths();
            if let Some(t) = self.traces.filter(|t| t.shapes().any_flat()) {
                self.places = flat::Places::of(self.ir, self.src, t);
            }
        } else {
            self.plan_cache();
        }
        for i in 0..src.params.len() {
            let p = self.b.block_params(entry)[i + 1];
            self.write_var(self.slots[i], p);
            self.refresh(i as u32);
        }
        self.look_at_stack();
        self.b.ins().jump(blocks[0], &[]);
        // How many copied calls deep each block begins.
        let mut levels = Vec::with_capacity(blocks.len());
        for (k, blk) in src.blocks.iter().enumerate() {
            if let Some(of) = self.loops.and_then(|l| l.copies.get(&(k as BlockId))) {
                self.level = levels[*of as usize];
            }
            levels.push(self.level);
            self.b.switch_to_block(blocks[k]);
            let sets = match self.traced {
                true => Default::default(),
                false => element_sets(self.ir, src, &self.uses, &blk.insts),
            };
            self.pending_sets.clear();
            self.known.clear();
            self.held.clear();
            self.now.clear();
            self.live.clear();
            let mut at = 0;
            while at < blk.insts.len() {
                if let Some(&m) = sets.get(&at) {
                    self.elem_set_start(&blk.insts[at], &blk.insts[m], m)?;
                    at += 1;
                    continue;
                }
                if let Some((var, index, direct)) = self.pending_sets.remove(&at) {
                    match &blk.insts[at] {
                        Inst::SetField {
                            base,
                            index: f,
                            op,
                            value,
                            span,
                        } if direct => {
                            let ptr = self.read_var(var);
                            let t = self.declared(*base, Some(*f)).ok_or("element field")?;
                            let kind = elem_kind(IrTy::of(t)).ok_or("element field")?;
                            self.store_through(ptr, *op, *value, (kind, t), *span)?;
                        }
                        set => self.elem_set_end(var, &index, set)?,
                    }
                    at += 1;
                    continue;
                }
                if let Some(pair) = blk.insts.get(at..at + 2) {
                    if self.elem_field(pair)? {
                        self.held.clear();
                        self.now.clear();
                        at += 2;
                        continue;
                    }
                }
                let sure = self.loops.map(|l| l.sure.contains(&(k as BlockId, at)));
                self.sure = sure == Some(true);
                self.inst(&blk.insts[at])?;
                self.sure = false;
                self.after(&blk.insts[at]);
                at += 1;
            }
            let mut guards = self.loops.iter().flat_map(|l| &l.guards);
            match (guards.find(|g| g.block == k as BlockId), &blk.term) {
                (Some(g), Term::Br { then, els, .. }) => {
                    let ok = self.guard(g)?;
                    let (then, els) = (blocks[*then as usize], blocks[*els as usize]);
                    self.b.ins().brif(ok, then, &[], els, &[]);
                }
                (_, t) => self.term(t, &blocks)?,
            }
        }
        self.b.switch_to_block(self.err);
        self.release_all(true);
        let one = self.b.ins().iconst(types::I8, 1);
        self.b.ins().return_(&[one]);
        self.b.seal_all_blocks();
        self.b.finalize(self.config);
        Ok(())
    }

    // The reference variables of a function with more than `MAX_SSA_REFS` of them are in memory
    // (`frame`), every other variable in registers.
    pub(super) fn read_var(&mut self, var: Variable) -> cl::Value {
        match (self.frame, self.in_frame.get(&var.as_u32())) {
            (Some(slot), Some(&at)) => self.b.ins().stack_load(types::I64, types::I64, slot, at),
            _ => self.b.use_var(var),
        }
    }

    pub(super) fn write_var(&mut self, var: Variable, v: cl::Value) {
        match (self.frame, self.in_frame.get(&var.as_u32())) {
            (Some(slot), Some(&at)) => {
                self.b.ins().stack_store(types::I64, v, slot, at);
            }
            _ => self.b.def_var(var, v),
        }
    }

    // Gives the reference variable `var` a place in the frame, if this function has one.
    fn place(&mut self, var: Variable) {
        if self.frame.is_some() {
            let at = 8 * self.in_frame.len() as i32;
            self.in_frame.insert(var.as_u32(), at);
        }
    }

    fn zero(&mut self, t: cl::Type) -> cl::Value {
        if t == types::F64 {
            self.b.ins().f64const(0.0)
        } else {
            self.b.ins().iconst(t, 0)
        }
    }

    pub(super) fn get(&mut self, r: u32) -> Result<cl::Value, String> {
        if let Some(v) = self.now.regs.get(&r) {
            return Ok(*v);
        }
        let v = self.regs[r as usize].ok_or("unit register used")?;
        Ok(self.read_var(v))
    }

    // Defines register `r`; a reference `v` must be owned (it is given to the register), unless
    // the register only borrows (`borrowed_loads`).
    pub(super) fn set(&mut self, r: u32, v: cl::Value) -> Result<(), String> {
        let var = self.regs[r as usize].ok_or("unit register defined")?;
        self.now.regs.remove(&r);
        if self.borrowed[r as usize] {
            self.write_var(var, v);
            return Ok(());
        }
        match ref_kind(self.src.regs[r as usize]) {
            // A moved register was emptied by its use.
            Some(kind) if !self.moved[r as usize] && !self.traced => {
                let old = self.read_var(var);
                self.write_var(var, v);
                self.count(old, kind, false);
            }
            _ => self.write_var(var, v),
        }
        Ok(())
    }

    // The value of `r` with a count for whoever receives it: the register's own if this is its
    // last use, else a new one.
    pub(super) fn give(&mut self, r: u32) -> Result<cl::Value, String> {
        let v = self.get(r)?;
        if self.moved[r as usize] {
            self.forget(r)?;
        } else if let Some(kind) = ref_kind(self.src.regs[r as usize]) {
            self.count(v, kind, true);
        }
        Ok(v)
    }

    // The value of `slot`, with its count if it is a reference: the slot is empty afterwards.
    pub(super) fn take(&mut self, slot: u32) -> cl::Value {
        let var = self.slots[slot as usize];
        let v = self.read_var(var);
        self.now.slots.remove(&slot);
        if ref_kind(self.src.slots[slot as usize].ty).is_some() {
            let zero = self.b.ins().iconst(types::I64, 0);
            self.write_var(var, zero);
            self.live.remove(&slot);
        }
        v
    }

    // Empties a moved register, whose count now belongs to another value.
    pub(super) fn forget(&mut self, r: u32) -> Result<(), String> {
        let var = self.regs[r as usize].ok_or("unit register moved")?;
        self.now.regs.remove(&r);
        let zero = self.b.ins().iconst(types::I64, 0);
        self.write_var(var, zero);
        Ok(())
    }

    // `qx_retain` (`up`) or `qx_release` of a reference word.
    pub(super) fn count(&mut self, v: cl::Value, kind: u8, up: bool) {
        if self.traced {
            return;
        }
        let k = self.b.ins().iconst(types::I32, i64::from(kind));
        if !self.inline_rc {
            let f = if up { self.retain } else { self.release };
            self.b.ins().call(f, &[v, k]);
            return;
        }
        // The count is updated here; only dropping the last count calls `qx_release`. A null
        // word has no count.
        let (live, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(v, live, &[], done, &[]);
        self.b.switch_to_block(live);
        let flags = MemFlagsData::trusted();
        let back = -(RC_STRONG_BACK as i32);
        let n = self.b.ins().load(types::I64, flags, v, back);
        if up {
            let n = self.b.ins().iadd_imm_s(n, 1);
            self.b.ins().store(flags, n, v, back);
            self.b.ins().jump(done, &[]);
        } else {
            let only = self.b.ins().icmp_imm_s(IntCC::Equal, n, 1);
            let (last, keep) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(only, last, &[], keep, &[]);
            self.b.switch_to_block(keep);
            let n = self.b.ins().iadd_imm_s(n, -1);
            self.b.ins().store(flags, n, v, back);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(last);
            self.b.ins().call(self.release, &[v, k]);
            self.b.ins().jump(done, &[]);
        }
        self.b.switch_to_block(done);
    }

    // Gives up the counts of every reference variable when the function returns or, with `failed`,
    // fails: only then can a moved register still hold a count.
    fn release_all(&mut self, failed: bool) {
        // On the traced heap there are none, and to read the variables here would keep all of them
        // in registers up to every place that can fail.
        if self.traced {
            return;
        }
        for k in 0..self.owned.len() {
            let (var, kind, moved) = self.owned[k];
            if moved && !failed {
                continue;
            }
            let v = self.read_var(var);
            self.count(v, kind, false);
        }
    }

    pub(super) fn inst(&mut self, i: &Inst) -> Result<(), String> {
        let src = self.src;
        match i {
            Inst::Charge { total, first, len } => {
                let parts = src.charges[*first as usize..(*first + *len) as usize].to_vec();
                self.charge(*total, parts);
            }
            Inst::Const { dst, value } => {
                let v = match value {
                    Const::I64(n) => self.b.ins().iconst(types::I64, *n),
                    Const::F64(x) => self.b.ins().f64const(*x),
                    Const::Bool(b) => self.b.ins().iconst(types::I8, i64::from(*b)),
                };
                self.set(*dst, v)?;
            }
            Inst::Load { dst, slot } => {
                let v = match self.now.slots.get(slot) {
                    Some(v) => *v,
                    None => self.read_var(self.slots[*slot as usize]),
                };
                if let Some(kind) = ref_kind(src.slots[*slot as usize].ty) {
                    if !self.borrowed[*dst as usize] {
                        self.count(v, kind, true);
                    }
                }
                self.set(*dst, v)?;
            }
            Inst::Store { slot, src: r } => {
                let v = self.give(*r)?;
                let var = self.slots[*slot as usize];
                if let Some(kind) = ref_kind(src.slots[*slot as usize].ty) {
                    if self.traced {
                        self.write_var(var, v);
                    } else {
                        let old = self.read_var(var);
                        self.write_var(var, v);
                        self.count(old, kind, false);
                    }
                    self.refresh(*slot);
                } else {
                    self.write_var(var, v);
                }
            }
            Inst::Widen { dst, src: r } => {
                let x = self.get(*r)?;
                let v = self.b.ins().fcvt_from_sint(types::F64, x);
                self.set(*dst, v)?;
            }
            Inst::IntOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = self.int_op(*op, x, y, *span)?;
                self.set(*dst, v)?;
            }
            Inst::FloatOp { op, dst, a, b, .. } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = self.float_op(*op, x, y)?;
                self.set(*dst, v)?;
            }
            Inst::BoolOp {
                op,
                dst,
                a,
                b,
                span,
            } => {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = match op {
                    BinOp::Eq => self.b.ins().icmp(IntCC::Equal, x, y),
                    BinOp::Ne => self.b.ins().icmp(IntCC::NotEqual, x, y),
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                        self.int_op(*op, x, y, *span)?
                    }
                    _ => return Err("boolean op".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Unary {
                op,
                dst,
                src: r,
                span,
            } => {
                let x = self.get(*r)?;
                let v = match (op, src.regs[*r as usize]) {
                    (UnOp::Neg, IrTy::I64) => {
                        let min = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                        self.fail_if(min, overflow(*span));
                        self.b.ins().ineg(x)
                    }
                    (UnOp::Neg, IrTy::F64) => self.b.ins().fneg(x),
                    (UnOp::Not, IrTy::Bool) => self.b.ins().bxor_imm_s(x, 1),
                    (UnOp::BitNot, IrTy::I64) => self.b.ins().bnot(x),
                    _ => return Err("unary operand".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Cast {
                ty, dst, src: r, ..
            } => {
                let x = self.get(*r)?;
                let v = match (ty, src.regs[*r as usize]) {
                    (Ty::Int, IrTy::I64) | (Ty::Double, IrTy::F64) => x,
                    // Java's `(long)` rule, like Rust's `as`: toward zero, NaN -> 0, saturating.
                    (Ty::Int, IrTy::F64) => self.b.ins().fcvt_to_sint_sat(types::I64, x),
                    (Ty::Double, IrTy::I64) => self.b.ins().fcvt_from_sint(types::F64, x),
                    (Ty::F32, IrTy::I64) => {
                        let f = self.b.ins().fcvt_from_sint(types::F32, x);
                        self.promote(f)
                    }
                    (Ty::F32, IrTy::F64) => self.fit(x, Ty::F32),
                    (Ty::I32 | Ty::I16 | Ty::I8, IrTy::I64) => self.wrap(x, *ty),
                    // To an `int` first, saturating, as Java does.
                    (Ty::I32 | Ty::I16 | Ty::I8, IrTy::F64) => {
                        let n = self.b.ins().fcvt_to_sint_sat(types::I32, x);
                        let n = self.b.ins().sextend(types::I64, n);
                        self.wrap(n, *ty)
                    }
                    _ => return Err("cast operand".into()),
                };
                self.set(*dst, v)?;
            }
            Inst::Call {
                func,
                dst,
                args,
                span,
            } => self.call(*func, *dst, args, *span)?,
            Inst::Enter { level, span } => {
                self.go_deeper(*span);
                self.level = *level;
            }
            Inst::Leave {
                level,
                clear,
                result,
            } => {
                self.level = *level;
                if let Some((dst, slot)) = result {
                    let v = self.take(*slot);
                    self.set(*dst, v)?;
                }
                for slot in clear.iter() {
                    let kind = ref_kind(src.slots[*slot as usize].ty).ok_or("cleared slot")?;
                    let v = self.take(*slot);
                    self.count(v, kind, false);
                }
            }
            Inst::Upcast { dst, src: r } => {
                if self.flat_struct(*r).is_some() {
                    let x = self.whole(*r)?;
                    return self.set(*dst, x);
                }
                let x = self.get(*r)?;
                // An object as one of a class above it is the same word.
                let kind = ref_kind(src.regs[*r as usize]).ok_or("upcast operand")?;
                if only_null(src.regs[*r as usize]) {
                    return self.set(*dst, x);
                }
                if self.traced || ref_kind(src.regs[*dst as usize]) == Some(kind) {
                    self.count(x, kind, true);
                    return self.set(*dst, x);
                }
                let k = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(self.upcast, &[x, k]);
                let v = self.b.inst_results(call)[0];
                self.set(*dst, v)?;
            }
            Inst::Null { dst } => {
                let v = self.b.ins().iconst(types::I64, 0);
                self.set(*dst, v)?;
            }
            Inst::NonNull { dst, src: r, span } => {
                let x = self.get(*r)?;
                let null = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                let d = Diagnostic::new(Code::NullValue, *span, msg::null_value());
                self.fail_if(null, d);
                if !self.borrowed[*dst as usize] {
                    let kind = ref_kind(src.regs[*r as usize]).ok_or("nullable operand")?;
                    self.count(x, kind, true);
                }
                self.set(*dst, x)?;
            }
            Inst::CallDyn {
                method,
                dst,
                args,
                span,
            } => self.dyn_call(method, *dst, args, *span)?,
            Inst::StdCall {
                name,
                dst,
                args,
                span,
            } if math_call(src, name, args, *dst) => self.math(name, *dst, args, *span)?,
            i if self.traced && self.object(i)? => {}
            i if self.field_ref(i)?
                || self.part_len(i)?
                || self.same(i)?
                || self.class_test(i)? => {}
            i if self.elem(i)? || self.enum_read(i)? => {}
            i if !self.traced && builds_directly(self.ir, src, i) => self.new_value(i)?,
            i => match heap_operands(i) {
                Some((regs, dst, span)) => self.heap(i, regs, dst, span)?,
                None => return Err(format!("unsupported instruction {i:?}")),
            },
        }
        Ok(())
    }

    // Whether the loop of `g` can run without checks.
    fn guard(&mut self, g: &ranges::Guard) -> Result<cl::Value, String> {
        let first = self.read_var(self.slots[g.from as usize]);
        let end = self.get(g.to)?;
        // Right as an unsigned number if `first < end`, however far apart they are.
        let some = self.b.ins().icmp(IntCC::SignedLessThan, first, end);
        let n = self.b.ins().isub(end, first);
        let cc = IntCC::UnsignedGreaterThanOrEqual;
        let many = self.b.ins().icmp_imm_u(cc, n, ranges::FEW);
        let mut ok = self.b.ins().band(some, many);
        let last = self.b.ins().iadd_imm_s(end, -1);
        for (slot, x) in &g.items {
            let Some(&len) = self.lens.get(slot) else {
                return Ok(self.b.ins().iconst(types::I8, 0));
            };
            let len = self.b.use_var(len);
            // One look is enough at an index that does not change.
            let ends = [first, last];
            for i in ends.into_iter().take(1 + usize::from(x.moves())) {
                let at = self.index_at(x, i, &mut ok)?;
                let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, at, len);
                ok = self.b.ins().band(ok, inside);
            }
        }
        Ok(ok)
    }

    // The index `x` where the variable of the loop is `i`. `ok` becomes 0 if a step on the way
    // leaves the range of its type.
    fn index_at(
        &mut self,
        x: &ranges::Index,
        i: cl::Value,
        ok: &mut cl::Value,
    ) -> Result<cl::Value, String> {
        use ranges::Index;
        Ok(match x {
            Index::Var => i,
            Index::Const(c) => self.b.ins().iconst(types::I64, *c),
            Index::Slot(s) => self.read_var(self.slots[*s as usize]),
            Index::Reg(r) => self.get(*r)?,
            Index::Op { op, narrow, a, b } => {
                let a = self.index_at(a, i, ok)?;
                let b = self.index_at(b, i, ok)?;
                let (v, of) = match op {
                    BinOp::Add => self.b.ins().sadd_overflow(a, b),
                    BinOp::Sub => self.b.ins().ssub_overflow(a, b),
                    _ => self.b.ins().smul_overflow(a, b),
                };
                *ok = self.b.ins().band_not(*ok, of);
                if *narrow {
                    let cut = self.b.ins().ireduce(types::I32, v);
                    let back = self.b.ins().sextend(types::I64, cut);
                    let same = self.b.ins().icmp(IntCC::Equal, back, v);
                    *ok = self.b.ins().band(*ok, same);
                }
                v
            }
        })
    }

    pub(super) fn int_op(
        &mut self,
        op: BinOp,
        x: cl::Value,
        y: cl::Value,
        span: Span,
    ) -> Result<cl::Value, String> {
        // What the guard of the loop showed to stay in the range of its type.
        if self.sure {
            match op {
                BinOp::Add | BinOp::In(_, Arith::Add) => return Ok(self.b.ins().iadd(x, y)),
                BinOp::Sub | BinOp::In(_, Arith::Sub) => return Ok(self.b.ins().isub(x, y)),
                BinOp::Mul | BinOp::In(_, Arith::Mul) => return Ok(self.b.ins().imul(x, y)),
                _ => {}
            }
        }
        Ok(match op {
            BinOp::In(num, a) => return self.int_in(num, a, x, y, span),
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                let (v, of) = match op {
                    BinOp::Add => self.b.ins().sadd_overflow(x, y),
                    BinOp::Sub => self.b.ins().ssub_overflow(x, y),
                    _ => self.b.ins().smul_overflow(x, y),
                };
                self.fail_if(of, overflow(span));
                v
            }
            BinOp::Div | BinOp::Rem => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                self.fail_if(
                    zero,
                    Diagnostic::new(Code::DivByZero, span, msg::div_by_zero()),
                );
                let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                if op == BinOp::Div {
                    let min = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                    let of = self.b.ins().band(min, minus_one);
                    self.fail_if(of, overflow(span));
                    self.b.ins().sdiv(x, y)
                } else {
                    // `int.MIN % -1` is 0 (Java, `wrapping_rem`); avoid the hardware trap.
                    let one = self.b.ins().iconst(types::I64, 1);
                    let d = self.b.ins().select(minus_one, one, y);
                    let r = self.b.ins().srem(x, d);
                    let zero = self.b.ins().iconst(types::I64, 0);
                    self.b.ins().select(minus_one, zero, r)
                }
            }
            BinOp::BitAnd => self.b.ins().band(x, y),
            BinOp::BitOr => self.b.ins().bor(x, y),
            BinOp::BitXor => self.b.ins().bxor(x, y),
            BinOp::Shl | BinOp::Shr | BinOp::UShr => {
                // The interpreters' rule: an amount outside 0..=63 is `Q0420`.
                let bad = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, y, 63);
                self.fail_if(
                    bad,
                    Diagnostic::new(Code::ShiftRange, span, msg::shift_range()),
                );
                match op {
                    BinOp::Shl => self.b.ins().ishl(x, y),
                    BinOp::Shr => self.b.ins().sshr(x, y),
                    _ => self.b.ins().ushr(x, y),
                }
            }
            _ => {
                let cc = match op {
                    BinOp::Eq => IntCC::Equal,
                    BinOp::Ne => IntCC::NotEqual,
                    BinOp::Lt => IntCC::SignedLessThan,
                    BinOp::Le => IntCC::SignedLessThanOrEqual,
                    BinOp::Gt => IntCC::SignedGreaterThan,
                    BinOp::Ge => IntCC::SignedGreaterThanOrEqual,
                    _ => return Err("logical op on int".into()),
                };
                self.b.ins().icmp(cc, x, y)
            }
        })
    }

    // The low bits of the integer `v` as a value of type `t`.
    fn wrap(&mut self, v: cl::Value, t: Ty) -> cl::Value {
        let ct = match t {
            Ty::I32 => types::I32,
            Ty::I16 => types::I16,
            Ty::I8 => types::I8,
            _ => return v,
        };
        let low = self.b.ins().ireduce(ct, v);
        self.b.ins().sextend(types::I64, low)
    }

    // The `double` `v` rounded to a `float`: the value it was widened from if it is one.
    fn demote(&mut self, v: cl::Value) -> cl::Value {
        match self.floats.get(&v) {
            Some(f) => *f,
            None => self.b.ins().fdemote(types::F32, v),
        }
    }

    // A `float` as a register holds it.
    fn promote(&mut self, f: cl::Value) -> cl::Value {
        let v = self.b.ins().fpromote(types::F64, f);
        self.floats.insert(v, f);
        v
    }

    // `v` as a variable, field or element of type `t` keeps it (`machine::coerce`).
    pub(super) fn fit(&mut self, v: cl::Value, t: Ty) -> cl::Value {
        if t == Ty::F32 {
            let f = self.demote(v);
            return self.promote(f);
        }
        self.wrap(v, t)
    }

    // The number at `ptr`, an element of `kind` or a field, as a register of type `ct` holds it.
    pub(super) fn load_kind(&mut self, ptr: cl::Value, kind: u32, ct: cl::Type) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let at = match kind {
            I32S => types::I32,
            I16S => types::I16,
            I8S => types::I8,
            F32S => types::F32,
            _ => return self.b.ins().load(ct, flags, ptr, 0),
        };
        let v = self.b.ins().load(at, flags, ptr, 0);
        if kind == F32S {
            self.promote(v)
        } else {
            self.b.ins().sextend(types::I64, v)
        }
    }

    // Stores `v` at `ptr`, an element of `kind` or a field, whose declared type is `t`.
    pub(super) fn save_kind(&mut self, ptr: cl::Value, v: cl::Value, kind: u32, t: Ty) {
        let v = match kind {
            I32S => self.b.ins().ireduce(types::I32, v),
            I16S => self.b.ins().ireduce(types::I16, v),
            I8S => self.b.ins().ireduce(types::I8, v),
            F32S => self.demote(v),
            _ => self.fit(v, t),
        };
        self.b.ins().store(MemFlagsData::trusted(), v, ptr, 0);
    }

    // `BinOp::In` on integers (`machine::int_in`).
    pub(super) fn int_in(
        &mut self,
        num: Num,
        op: Arith,
        x: cl::Value,
        y: cl::Value,
        span: Span,
    ) -> Result<cl::Value, String> {
        let (t, checked) = match num {
            Num::I64 => (Ty::Int, false),
            Num::I32 => (Ty::I32, false),
            Num::C32 => (Ty::I32, true),
            Num::C16 => (Ty::I16, true),
            Num::C8 => (Ty::I8, true),
            Num::F32 => return Err("float op on int".into()),
        };
        let v = match op {
            // Operands of `checked` operations may be wider than the result's type.
            Arith::Add | Arith::Sub | Arith::Mul if checked => {
                let plain = match op {
                    Arith::Add => BinOp::Add,
                    Arith::Sub => BinOp::Sub,
                    _ => BinOp::Mul,
                };
                self.int_op(plain, x, y, span)?
            }
            Arith::Add => self.b.ins().iadd(x, y),
            Arith::Sub => self.b.ins().isub(x, y),
            Arith::Mul => self.b.ins().imul(x, y),
            Arith::Div | Arith::Rem => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                self.fail_if(
                    zero,
                    Diagnostic::new(Code::DivByZero, span, msg::div_by_zero()),
                );
                if op == Arith::Rem {
                    self.int_op(BinOp::Rem, x, y, span)?
                } else if checked {
                    self.int_op(BinOp::Div, x, y, span)?
                } else if t == Ty::I32 {
                    // Sign-extended `int`s: `MIN / -1` is in range of a `long`.
                    self.b.ins().sdiv(x, y)
                } else {
                    let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                    let one = self.b.ins().iconst(types::I64, 1);
                    let d = self.b.ins().select(minus_one, one, y);
                    let q = self.b.ins().sdiv(x, d);
                    let n = self.b.ins().ineg(x);
                    self.b.ins().select(minus_one, n, q)
                }
            }
            Arith::Shl | Arith::Shr | Arith::UShr => {
                let mask = if t == Ty::Int { 63 } else { 31 };
                let k = self.b.ins().band_imm_s(y, mask);
                match op {
                    Arith::Shl => self.b.ins().ishl(x, k),
                    Arith::Shr => self.b.ins().sshr(x, k),
                    _ if t == Ty::Int => self.b.ins().ushr(x, k),
                    _ => {
                        let low = self.b.ins().ireduce(types::I32, x);
                        let u = self.b.ins().ushr(low, k);
                        self.b.ins().uextend(types::I64, u)
                    }
                }
            }
            Arith::And => self.b.ins().band(x, y),
            Arith::Or => self.b.ins().bor(x, y),
            Arith::Xor => self.b.ins().bxor(x, y),
        };
        let w = self.wrap(v, t);
        if checked {
            let of = self.b.ins().icmp(IntCC::NotEqual, v, w);
            self.fail_if(of, overflow(span));
        }
        Ok(w)
    }

    pub(super) fn float_op(
        &mut self,
        op: BinOp,
        x: cl::Value,
        y: cl::Value,
    ) -> Result<cl::Value, String> {
        if let BinOp::In(Num::F32, a) = op {
            let (f, g) = (self.demote(x), self.demote(y));
            let v = match a {
                Arith::Add => self.b.ins().fadd(f, g),
                Arith::Sub => self.b.ins().fsub(f, g),
                Arith::Mul => self.b.ins().fmul(f, g),
                Arith::Div => self.b.ins().fdiv(f, g),
                Arith::Rem => {
                    let r = self.float_op(BinOp::Rem, x, y)?;
                    self.b.ins().fdemote(types::F32, r)
                }
                _ => return Err("shift on float".into()),
            };
            return Ok(self.promote(v));
        }
        Ok(match op {
            BinOp::Add => self.b.ins().fadd(x, y),
            BinOp::Sub => self.b.ins().fsub(x, y),
            BinOp::Mul => self.b.ins().fmul(x, y),
            BinOp::Div => self.b.ins().fdiv(x, y),
            BinOp::Rem => {
                let call = self.b.ins().call(self.fmod, &[x, y]);
                self.b.inst_results(call)[0]
            }
            _ => {
                // Rust's float comparisons: `!=` is true for NaN, the others false.
                let cc = match op {
                    BinOp::Eq => FloatCC::Equal,
                    BinOp::Ne => FloatCC::NotEqual,
                    BinOp::Lt => FloatCC::LessThan,
                    BinOp::Le => FloatCC::LessThanOrEqual,
                    BinOp::Gt => FloatCC::GreaterThan,
                    BinOp::Ge => FloatCC::GreaterThanOrEqual,
                    _ => return Err("logical op on double".into()),
                };
                self.b.ins().fcmp(cc, x, y)
            }
        })
    }

    // `==` and `!=` of references that are the same object exactly when their words are equal, and
    // of anything with `null`. `false` for the rest (`String`, enums, interface values).
    fn same(&mut self, i: &Inst) -> Result<bool, String> {
        let Inst::Same { op, dst, a, b } = i else {
            return Ok(false);
        };
        let (ta, tb) = (self.src.regs[*a as usize], self.src.regs[*b as usize]);
        // Two objects of the traced heap may own the same built-in value.
        let words = ref_kind(ta) == ref_kind(tb)
            && match ref_kind(ta) {
                Some(STRUCT | ARRAY) => true,
                Some(NATIVE) => !self.traced,
                _ => false,
            };
        if !words && !only_null(ta) && !only_null(tb) {
            return Ok(false);
        }
        let (x, y) = (self.get(*a)?, self.get(*b)?);
        let cc = match op {
            BinOp::Same => IntCC::Equal,
            _ => IntCC::NotEqual,
        };
        let v = self.b.ins().icmp(cc, x, y);
        self.set(*dst, v)?;
        Ok(true)
    }

    // `x instanceof C` and `(C) x` of an object: its type is `C` or one of the few below it.
    fn class_test(&mut self, i: &Inst) -> Result<bool, String> {
        const MAX_BELOW: usize = 8;
        let Inst::As { dst, src, ty } = i else {
            return Ok(false);
        };
        let kind = |r: Reg| ref_kind(self.src.regs[r as usize]);
        let below = self.ir.layouts.below(*ty);
        let (Some(l), Some(STRUCT), Some(STRUCT)) = (self.layout, kind(*src), kind(*dst)) else {
            return Ok(false);
        };
        if below.is_empty() || below.len() > MAX_BELOW {
            return Ok(false);
        }
        let w = self.get(*src)?;
        let (look, yes, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        let zero = self.b.ins().iconst(types::I64, 0);
        let out = self.b.declare_var(types::I64);
        self.b.def_var(out, zero);
        self.b.ins().brif(w, look, &[], done, &[]);
        self.b.switch_to_block(look);
        let flags = MemFlagsData::trusted();
        let t = self.b.ins().load(types::I32, flags, w, l.struct_ty);
        let mut any = self.b.ins().iconst(types::I8, 0);
        for id in below {
            let is = self
                .b
                .ins()
                .icmp_imm_u(IntCC::Equal, t, i64::from(id.raw()));
            any = self.b.ins().bor(any, is);
        }
        self.b.ins().brif(any, yes, &[], done, &[]);
        self.b.switch_to_block(yes);
        self.count(w, STRUCT, true);
        self.b.def_var(out, w);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        let v = self.b.use_var(out);
        self.set(*dst, v)?;
        Ok(true)
    }

    pub(super) fn term(&mut self, t: &Term, blocks: &[cl::Block]) -> Result<(), String> {
        match t {
            Term::Jump(b) => {
                self.b.ins().jump(blocks[*b as usize], &[]);
            }
            Term::Br { cond, then, els } => {
                let c = self.get(*cond)?;
                self.b
                    .ins()
                    .brif(c, blocks[*then as usize], &[], blocks[*els as usize], &[]);
            }
            Term::Ret(r) => {
                if let Some(r) = r {
                    // The caller gets its own count of a returned reference.
                    self.returned(*r)?;
                }
                self.release_all(false);
                self.store_budget();
                let zero = self.b.ins().iconst(types::I8, 0);
                self.b.ins().return_(&[zero]);
            }
            Term::FallOff { span } => self.fail_here(Diagnostic::new(
                Code::NoReturn,
                *span,
                msg::no_return(&self.src.name),
            )),
            Term::Trap(d) => self.fail_here((**d).clone()),
            Term::RegionEnd => return Err("region in a compiled function".into()),
        }
        Ok(())
    }
}

fn overflow(at: Span) -> Diagnostic {
    Diagnostic::new(Code::Overflow, at, msg::overflow())
}
