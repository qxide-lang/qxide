// Elements, fields and enum values in native code: their addresses, reads and stores, and what a
// function keeps of the arrays in its variables.

use super::*;

// What native code keeps about the value of a local slot, refreshed whenever the slot is set
// (`Gen::refresh`): the buffer and length of an `int`, `double` or `boolean` array, or the
// addresses of the number and `boolean` fields of a struct (`qx_field`, 0 when unknown). Arrays
// never change length and fields never change type, so these stay valid while the slot holds
// the value, and an access through a register loaded from the slot (`borrowed_loads`) needs no
// call. Only accesses the function makes are kept.
#[derive(Clone)]
pub(super) enum SlotCache {
    Array {
        kind: u32,
        ptr: Variable,
        len: Variable,
    },
    Struct {
        fields: Vec<(u32, u32, Variable)>,
    },
}

// The numbers whose variables, fields and elements keep fewer bits than a register.
pub(super) fn narrow(t: Ty) -> bool {
    matches!(t, Ty::I32 | Ty::I16 | Ty::I8 | Ty::F32)
}

// The declared type of field `f` of the struct type `t`.
pub(super) fn field_ty(m: &Module, t: IrTy, f: u32) -> Option<Ty> {
    let IrTy::Struct(id) = t else {
        return None;
    };
    let fields = m.layouts.fields(Ty::Struct(id))?;
    fields.get(f as usize).map(|(_, t)| *t)
}

// The `qx_elem` kind of the elements of the array type `t`.
fn array_kind(t: IrTy) -> Option<u32> {
    let IrTy::Array(id) = t else {
        return None;
    };
    match Ty::Array(id).elem()? {
        Ty::I32 => Some(I32S),
        Ty::I16 => Some(I16S),
        Ty::I8 => Some(I8S),
        Ty::F32 => Some(F32S),
        e => elem_kind(IrTy::of(e)),
    }
}

// The size of an element of `kind` as a power of two.
fn kind_shift(kind: u32) -> i64 {
    match kind {
        I32S | F32S => 2,
        I16S => 1,
        2 | I8S => 0,
        _ => 3,
    }
}

// The `qx_elem` and `qx_field` kind of a register type.
pub(super) fn elem_kind(t: IrTy) -> Option<u32> {
    match t {
        IrTy::I64 => Some(0),
        IrTy::F64 => Some(1),
        IrTy::Bool => Some(2),
        _ => None,
    }
}

impl Gen<'_, '_> {
    // The `Index` of an `element_sets` pair: the address of the field its `SetField` (at `pos`)
    // stores to, in a variable. Without one (out of bounds, ...) the `Index` runs as it is,
    // which reports the error or leaves the element for the `SetField` to run as it is.
    pub(super) fn elem_set_start(
        &mut self,
        index: &Inst,
        set: &Inst,
        pos: usize,
    ) -> Result<(), String> {
        let (
            Inst::Index { base, index: i, .. },
            Inst::SetField {
                index: f, value, ..
            },
        ) = (index, set)
        else {
            return Err("element store pair".into());
        };
        let t = self.src.regs[*value as usize];
        if let Some(ptr) = self.element_field(index, *f, t)? {
            let var = self.b.declare_var(types::I64);
            self.write_var(var, ptr);
            self.pending_sets.insert(pos, (var, index.clone(), true));
            return Ok(());
        }
        let kind = elem_kind(t).ok_or("element store kind")?;
        let (a, k) = (self.get(*base)?, self.get(*i)?);
        let spec = self
            .b
            .ins()
            .iconst(types::I64, i64::from(*f) << 2 | i64::from(kind));
        let call = self.b.ins().call(self.elem_field, &[a, k, spec]);
        let ptr = self.b.inst_results(call)[0];
        let var = self.b.declare_var(types::I64);
        self.write_var(var, ptr);
        let (slow, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(ptr, done, &[], slow, &[]);
        self.b.switch_to_block(slow);
        self.inst(index)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.pending_sets.insert(pos, (var, index.clone(), false));
        Ok(())
    }

    // The `SetField` of an `element_sets` pair: through the address `elem_set_start` kept, with
    // the store's steps charged inline as in `elem`. Without an address the `SetField` runs as
    // it is; when a limit or poll is in reach or an `int` overflows, the `Index` runs again
    // (nothing between them changed the element) and then the `SetField` as it is.
    pub(super) fn elem_set_end(
        &mut self,
        var: Variable,
        index: &Inst,
        set: &Inst,
    ) -> Result<(), String> {
        let Inst::SetField {
            base,
            index: f,
            op,
            value,
            ..
        } = set
        else {
            return Err("element store".into());
        };
        let slot_ty = self.declared(*base, Some(*f)).ok_or("element field")?;
        let t = self.src.regs[*value as usize];
        let ct = cl_ty(t).ok_or("element store type")?;
        let ptr = self.read_var(var);
        let (fast, plain, again, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], plain, &[]);
        self.b.switch_to_block(fast);
        let store = self.b.create_block();
        let after = if self.budget {
            let (after, ok) = self.steps_after(1 + u64::from(op.is_some()));
            self.b.ins().brif(ok, store, &[], again, &[]);
            Some(after)
        } else {
            self.b.ins().jump(store, &[]);
            None
        };
        self.b.switch_to_block(store);
        let flags = MemFlagsData::trusted();
        let v = self.get(*value)?;
        let new = match op {
            None => v,
            Some(o) if t == IrTy::F64 => {
                let old = self.b.ins().load(ct, flags, ptr, 0);
                self.float_op(*o, old, v)?
            }
            Some(o) => {
                let old = self.b.ins().load(ct, flags, ptr, 0);
                if let BinOp::In(num, a) = o {
                    self.int_in(*num, *a, old, v, self.src.span)?
                } else {
                    let (n, of) = match o {
                        BinOp::Add => self.b.ins().sadd_overflow(old, v),
                        BinOp::Sub => self.b.ins().ssub_overflow(old, v),
                        _ => self.b.ins().smul_overflow(old, v),
                    };
                    let no = self.b.create_block();
                    self.b.ins().brif(of, again, &[], no, &[]);
                    self.b.switch_to_block(no);
                    n
                }
            }
        };
        self.save_kind(ptr, new, elem_kind(t).ok_or("element store kind")?, slot_ty);
        if let Some(after) = after {
            self.write_var(self.steps, after);
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(plain);
        self.inst(set)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(again);
        self.inst(index)?;
        self.inst(set)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // `a[i].f` as `Index` then `GetField` of its only use, `f` a number or `boolean`: one
    // `qx_elem_field` call gives the field's address and native code loads it, without taking
    // a count of the element. Anything else (no address) runs the two instructions as they are.
    // `false` when the pair is not of that form.
    pub(super) fn elem_field(&mut self, pair: &[Inst]) -> Result<bool, String> {
        let src = self.src;
        let [Inst::Index {
            dst: r,
            base,
            index,
            ..
        }, Inst::GetField {
            dst,
            recv,
            index: f,
            ..
        }] = pair
        else {
            return Ok(false);
        };
        let t = src.regs[*dst as usize];
        let (Some(kind), Some(ct)) = (elem_kind(t), cl_ty(t)) else {
            return Ok(false);
        };
        if self.traced
            || recv != r
            || ref_kind(src.regs[*base as usize]) != Some(ARRAY)
            || ref_kind(src.regs[*r as usize]) != Some(STRUCT)
            || self.uses.get(*r as usize) != Some(&1)
        {
            return Ok(false);
        }
        if let Some(ptr) = self.element_field(&pair[0], *f, t)? {
            let v = self.b.ins().load(ct, MemFlagsData::trusted(), ptr, 0);
            self.set(*dst, v)?;
            return Ok(true);
        }
        let (a, k) = (self.get(*base)?, self.get(*index)?);
        let spec = self
            .b
            .ins()
            .iconst(types::I64, i64::from(*f) << 2 | i64::from(kind));
        let call = self.b.ins().call(self.elem_field, &[a, k, spec]);
        let ptr = self.b.inst_results(call)[0];
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let v = self.b.ins().load(ct, MemFlagsData::trusted(), ptr, 0);
        self.set(*dst, v)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.inst(&pair[0])?;
        self.inst(&pair[1])?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // The reference word held by the `Value` at address `at` (no count taken): what
    // `Rc::into_raw` gives, past the two counts (`rc_counts_inline`).
    fn reference(&mut self, at: cl::Value) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let rc = self.b.ins().load(types::I64, flags, at, layout::WORD);
        self.b.ins().iadd_imm_s(rc, RC_STRONG_BACK as i64)
    }

    // Leaves the function at an access that native code found to be impossible: `qx_heap` runs the
    // instruction `i` and reports its error with the interpreter's steps. Nothing returns to the
    // code after the access, so its registers and loads need not survive this call.
    pub(super) fn leave_unless(&mut self, ok: cl::Value, i: &Inst) -> Result<(), String> {
        let (regs, dst, span) = heap_operands(i).ok_or("access operands")?;
        let (dead, cont) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(dead);
        self.b.ins().brif(ok, cont, &[], dead, &[]);
        self.b.switch_to_block(dead);
        self.heap_call(i, &regs, dst, span)?;
        self.fail_here(internal(span));
        self.b.switch_to_block(cont);
        Ok(())
    }

    // The address of element `index` of the array in the slot `base` was loaded from, checked
    // against the length kept in the `SlotCache`; `None` without one for elements of `kind`.
    fn element_address(
        &mut self,
        i: &Inst,
        base: Reg,
        index: Reg,
        kind: u32,
    ) -> Result<Option<cl::Value>, String> {
        let slot = self.reg_slot.get(base as usize).copied().flatten();
        let cached = match slot.and_then(|s| self.cache.get(&s)) {
            Some(SlotCache::Array { kind: k, ptr, len }) if *k == kind => Some((*ptr, *len)),
            _ => None,
        };
        let (p, n) = match (cached, self.layout) {
            // An unknown buffer has length 0, so every index leaves.
            (Some((ptr, len)), _) => (self.read_var(ptr), self.read_var(len)),
            (None, Some(l)) if self.parts[base as usize] => {
                let w = self.get(base)?;
                let flags = MemFlagsData::trusted();
                let tag = self.b.ins().uload8(types::I32, flags, w, l.array_tag);
                let same = self.b.ins().icmp_imm_u(IntCC::Equal, tag, i64::from(kind));
                self.leave_unless(same, i)?;
                let p = self.b.ins().load(types::I64, flags, w, l.array_ptr);
                (p, self.b.ins().load(types::I64, flags, w, l.array_len))
            }
            _ => return Ok(None),
        };
        let k = self.get(index)?;
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, n);
        self.leave_unless(inside, i)?;
        let off = match kind {
            VALUES => self.b.ins().imul_imm_s(k, layout::VALUE_BYTES),
            _ => self.b.ins().ishl_imm_u(k, kind_shift(kind)),
        };
        Ok(Some(self.b.ins().iadd(p, off)))
    }

    // The word of the array, struct, enum or `List`/`Map`/`Random` element (`kind`) that `Index`
    // `i` reads, without a count of its own; `None` without a `SlotCache` of the array.
    fn element(
        &mut self,
        i: &Inst,
        base: Reg,
        index: Reg,
        kind: u8,
    ) -> Result<Option<cl::Value>, String> {
        let Some(tag) = layout::tag(kind) else {
            return Ok(None);
        };
        let Some(at) = self.element_address(i, base, index, VALUES)? else {
            return Ok(None);
        };
        let flags = MemFlagsData::trusted();
        let t = self.b.ins().uload8(types::I32, flags, at, 0);
        let opt = matches!(self.declared(base, None), Some(Ty::Opt(_)));
        self.tagged(i, at, t, tag, opt).map(Some)
    }

    // The reference word of the `Value` at `at`, whose tag byte `t` must be `tag`, or, when `opt`,
    // that of `null` (the word 0).
    fn tagged(
        &mut self,
        i: &Inst,
        at: cl::Value,
        t: cl::Value,
        tag: u8,
        opt: bool,
    ) -> Result<cl::Value, String> {
        let same = self.b.ins().icmp_imm_u(IntCC::Equal, t, i64::from(tag));
        if !opt {
            self.leave_unless(same, i)?;
            return Ok(self.reference(at));
        }
        let unit = i64::from(super::super::interp::value_tag::UNIT);
        let null = self.b.ins().icmp_imm_u(IntCC::Equal, t, unit);
        let known = self.b.ins().bor(same, null);
        self.leave_unless(known, i)?;
        let w = self.reference(at);
        let zero = self.b.ins().iconst(types::I64, 0);
        Ok(self.b.ins().select(same, w, zero))
    }

    // The declared type of the element or field that an access to the array or struct in `base`
    // reads or writes.
    pub(super) fn declared(&self, base: Reg, field: Option<u32>) -> Option<Ty> {
        let t = self.src.regs[base as usize];
        match (t, field) {
            (IrTy::Array(id), None) => Ty::Array(id).elem(),
            (_, Some(f)) => field_ty(self.ir, t, f),
            _ => None,
        }
    }

    // The address of field `f` of the struct word `w`, whose type is `kind`.
    fn field_address(&mut self, l: layout::Layout, w: cl::Value, f: u32, kind: u32) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let buf = self.b.ins().load(types::I64, flags, w, l.struct_fields);
        let payload = if kind == 2 {
            layout::BOOL
        } else {
            layout::WORD
        };
        let off = i64::from(f) * layout::VALUE_BYTES + i64::from(payload);
        self.b.ins().iadd_imm_s(buf, off)
    }

    // The address of the number or `boolean` field `f` of the struct element that `Index` `i`
    // reads, without a count of the element; `None` when native code cannot compute it.
    fn element_field(&mut self, i: &Inst, f: u32, t: IrTy) -> Result<Option<cl::Value>, String> {
        let Inst::Index {
            dst, base, index, ..
        } = i
        else {
            return Ok(None);
        };
        let (Some(l), Some(kind)) = (self.layout, elem_kind(t)) else {
            return Ok(None);
        };
        if self.declared(*dst, Some(f)).map(IrTy::of) != Some(t) {
            return Ok(None);
        }
        let w = self.element(i, *base, *index, STRUCT)?;
        Ok(w.map(|w| self.field_address(l, w, f, kind)))
    }

    // `*ptr = value` or `*ptr op= value` for an element or field of type `t`, charged like
    // `set_index` and `set_field`: a step for the store and one for the operation.
    pub(super) fn store_through(
        &mut self,
        ptr: cl::Value,
        op: Option<BinOp>,
        value: Reg,
        (kind, t): (u32, Ty),
        span: Span,
    ) -> Result<(), String> {
        if !self.budget {
            return self.store_value(ptr, op, value, (kind, t), span);
        }
        // The rare path, with a limit or poll in reach, makes the store itself: joining the common
        // path before it would keep every value of the store alive across the call to `qx_charge`.
        let steps = 1 + usize::from(op.is_some());
        let (after, fast) = self.steps_after(steps as u64);
        let (common, rare, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(rare);
        self.b.ins().brif(fast, common, &[], rare, &[]);
        self.b.switch_to_block(rare);
        self.charge(steps as u64, vec![(1, span); steps]);
        self.store_value(ptr, op, value, (kind, t), span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(common);
        self.write_var(self.steps, after);
        self.store_value(ptr, op, value, (kind, t), span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // The store of `store_through`, once charged.
    fn store_value(
        &mut self,
        ptr: cl::Value,
        op: Option<BinOp>,
        value: Reg,
        (kind, t): (u32, Ty),
        span: Span,
    ) -> Result<(), String> {
        let mut v = self.get(value)?;
        let reg = IrTy::of(t);
        if reg == IrTy::F64 && self.src.regs[value as usize] == IrTy::I64 {
            v = self.b.ins().fcvt_from_sint(types::F64, v);
        }
        let Some(op) = op else {
            // Not always of type `t`: `compound::lower` stores the result of `p.s += f()` this way.
            self.save_kind(ptr, v, kind, t);
            return Ok(());
        };
        let ct = cl_ty(reg).ok_or("stored type")?;
        let old = self.load_kind(ptr, kind, ct);
        v = match reg {
            IrTy::F64 => self.float_op(op, old, v)?,
            _ => self.int_op(op, old, v, span)?,
        };
        self.save_kind(ptr, v, kind, t);
        Ok(())
    }

    // `elem` through the `SlotCache` of the array or struct: the only checks are the bounds and,
    // once per block, that the slot holds a struct, and a failed one leaves the function.
    fn elem_direct(&mut self, i: &Inst) -> Result<bool, String> {
        let (base, at, value, store) = match i {
            Inst::Index {
                dst, base, index, ..
            } => (*base, Ok(*index), *dst, None),
            Inst::GetField {
                dst, recv, index, ..
            } => (*recv, Err(*index), *dst, None),
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                span,
            } => (*base, Ok(*index), *value, Some((*op, *span))),
            Inst::SetField {
                base,
                index,
                op,
                value,
                span,
            } => (*base, Err(*index), *value, Some((*op, *span))),
            _ => return Ok(false),
        };
        let Some(slot_ty) = self.declared(base, at.err()) else {
            return Ok(false);
        };
        let t = IrTy::of(slot_ty);
        let have = self.src.regs[value as usize];
        let widens = store.is_some() && slot_ty == Ty::Double && have == IrTy::I64;
        let kind = match at {
            Ok(_) => array_kind(self.src.regs[base as usize]),
            Err(_) => elem_kind(t),
        };
        let (Some(kind), Some(ct)) = (kind, cl_ty(t)) else {
            return Ok(false);
        };
        if have != t && !widens || self.layout.is_none() {
            return Ok(false);
        }
        if t == IrTy::Bool && matches!(store, Some((Some(_), _))) {
            return Ok(false);
        }
        let ptr = match at {
            Ok(index) => match self.element_address(i, base, index, kind)? {
                Some(p) => p,
                None => return Ok(false),
            },
            Err(f) if self.parts[base as usize] => {
                let Some(l) = self.layout else {
                    return Ok(false);
                };
                let w = self.get(base)?;
                self.field_address(l, w, f, kind)
            }
            Err(f) => {
                let Some(slot) = self.reg_slot.get(base as usize).copied().flatten() else {
                    return Ok(false);
                };
                let var = match self.cache.get(&slot) {
                    Some(SlotCache::Struct { fields }) => fields
                        .iter()
                        .find(|(g, k, _)| *g == f && *k == kind)
                        .map(|(_, _, var)| *var),
                    _ => None,
                };
                let Some(var) = var else {
                    return Ok(false);
                };
                if self.live.insert(slot) {
                    let w = self.read_var(self.slots[slot as usize]);
                    self.leave_unless(w, i)?;
                }
                self.read_var(var)
            }
        };
        match store {
            Some((op, span)) => self.store_through(ptr, op, value, (kind, slot_ty), span)?,
            None => {
                let v = self.load_kind(ptr, kind, ct);
                self.set(value, v)?;
            }
        }
        Ok(true)
    }

    // `p.f` of an array, struct, enum or `List`/`Map`/`Random` field, read from the struct itself.
    // `false` when native code cannot.
    pub(super) fn field_ref(&mut self, i: &Inst) -> Result<bool, String> {
        let Inst::GetField {
            dst, recv, index, ..
        } = i
        else {
            return Ok(false);
        };
        let kind = ref_kind(self.src.regs[*dst as usize]);
        let (Some(l), Some(kind)) = (self.layout, kind) else {
            return Ok(false);
        };
        let Some(tag) = layout::tag(kind) else {
            return Ok(false);
        };
        if ref_kind(self.src.regs[*recv as usize]) != Some(STRUCT) {
            return Ok(false);
        }
        let w = self.get(*recv)?;
        if !self.parts[*recv as usize] {
            self.leave_unless(w, i)?;
        }
        let flags = MemFlagsData::trusted();
        let buf = self.b.ins().load(types::I64, flags, w, l.struct_fields);
        let off = i64::from(*index) * layout::VALUE_BYTES;
        let at = self.b.ins().iadd_imm_s(buf, off);
        let t = self.b.ins().uload8(types::I32, flags, at, 0);
        let opt = nullable(self.src.regs[*dst as usize]);
        let v = self.tagged(i, at, t, tag, opt)?;
        if !self.borrowed[*dst as usize] {
            self.count(v, kind, true);
        }
        self.set(*dst, v)?;
        Ok(true)
    }

    // The length of an array on the way (`borrowed_parts`), read from the array itself.
    pub(super) fn part_len(&mut self, i: &Inst) -> Result<bool, String> {
        let (Inst::Len { dst, src, .. }, Some(l)) = (i, self.layout) else {
            return Ok(false);
        };
        if !self.parts[*src as usize] || ref_kind(self.src.regs[*src as usize]) != Some(ARRAY) {
            return Ok(false);
        }
        let w = self.get(*src)?;
        let flags = MemFlagsData::trusted();
        let n = self.b.ins().load(types::I64, flags, w, l.array_len);
        self.set(*dst, n)?;
        Ok(true)
    }

    // `a[i]` of an array, struct, enum or `List`/`Map`/`Random` element through `qx_elem_ref`,
    // else `qx_heap`.
    fn elem_ref(&mut self, i: &Inst, kind: u8) -> Result<(), String> {
        let Inst::Index {
            dst, base, index, ..
        } = i
        else {
            return Err("element of reference type".into());
        };
        let (regs, d, span) = heap_operands(i).ok_or("element operands")?;
        if let Some(w) = self.element(i, *base, *index, kind)? {
            if !self.borrowed[*dst as usize] {
                self.count(w, kind, true);
            }
            return self.set(*dst, w);
        }
        if self.borrowed[*dst as usize] {
            return Err("borrowed element".into());
        }
        let (a, k) = (self.get(*base)?, self.get(*index)?);
        let kind = self.b.ins().iconst(types::I32, i64::from(kind));
        let call = self.b.ins().call(self.elem_ref, &[a, k, kind]);
        let w = self.b.inst_results(call)[0];
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(w, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        self.set(*dst, w)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, d, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    // The slots whose array buffer or struct field addresses this function keeps (`SlotCache`):
    // those whose borrowing registers are the base of an element or field access of a number or
    // `boolean`.
    pub(super) fn plan_cache(&mut self) {
        let src = self.src;
        self.reg_slot = vec![None; src.regs.len()];
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            if let Inst::Load { dst, slot } = i {
                if self.borrowed[*dst as usize] {
                    self.reg_slot[*dst as usize] = Some(*slot);
                }
            }
        }
        let mut arrays: std::collections::HashMap<u32, Option<u32>> = Default::default();
        let mut structs: std::collections::HashMap<u32, Vec<(u32, u32)>> = Default::default();
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            let (base, field, value) = match i {
                Inst::Index { dst, base, .. } => (*base, None, *dst),
                Inst::SetIndex { base, value, .. } => (*base, None, *value),
                Inst::GetField {
                    dst, recv, index, ..
                } => (*recv, Some(*index), *dst),
                Inst::SetField {
                    base, index, value, ..
                } => (*base, Some(*index), *value),
                _ => continue,
            };
            // An `int` stored into a `double` is converted first (`store_through`).
            let t = self
                .declared(base, field)
                .map(IrTy::of)
                .filter(|_| self.layout.is_some())
                .unwrap_or(src.regs[value as usize]);
            let in_array = self.layout.is_some() && field.is_none();
            let wide = src.regs[base as usize];
            let elem = match field {
                None if elem_kind(t).is_some() && wide.elem() == Some(t) => array_kind(wide),
                _ => elem_kind(t),
            };
            let kind = elem.or_else(|| {
                (in_array && ref_kind(t).and_then(layout::tag).is_some()).then_some(VALUES)
            });
            let (Some(slot), Some(kind)) = (self.reg_slot[base as usize], kind) else {
                continue;
            };
            match (src.slots[slot as usize].ty, field) {
                (IrTy::Array(_), None) => {
                    let e = arrays.entry(slot).or_insert(Some(kind));
                    if *e != Some(kind) {
                        *e = None;
                    }
                }
                // Only fields declared with the accessed type: `d = 1` on a `double` field
                // converts, which `qx_heap` does.
                (IrTy::Struct(id), Some(f)) => {
                    let declared = self.ir.layouts.fields(Ty::Struct(id));
                    if declared
                        .and_then(|d| d.get(f as usize))
                        .map(|d| IrTy::of(d.1))
                        != Some(t)
                    {
                        continue;
                    }
                    let fs = structs.entry(slot).or_default();
                    if !fs.contains(&(f, kind)) {
                        fs.push((f, kind));
                    }
                }
                _ => {}
            }
        }
        let var = |b: &mut FunctionBuilder<'_>| {
            let v = b.declare_var(types::I64);
            let zero = b.ins().iconst(types::I64, 0);
            b.def_var(v, zero);
            v
        };
        for (slot, kind) in arrays {
            if let Some(kind) = kind {
                let (ptr, len) = (var(&mut self.b), var(&mut self.b));
                self.cache.insert(slot, SlotCache::Array { kind, ptr, len });
            }
        }
        for (slot, fs) in structs {
            let fields = fs
                .into_iter()
                .map(|(f, k)| (f, k, var(&mut self.b)))
                .collect();
            self.cache.insert(slot, SlotCache::Struct { fields });
        }
    }

    // Recomputes the `SlotCache` of `slot` from its value.
    pub(super) fn refresh(&mut self, slot: u32) {
        if self.traced {
            return self.keep_length(slot);
        }
        let Some(c) = self.cache.get(&slot).cloned() else {
            return;
        };
        let w = self.read_var(self.slots[slot as usize]);
        match c {
            SlotCache::Array { kind, ptr, len } => {
                let k = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(self.span, &[self.ctx, w, k]);
                let p = self.b.inst_results(call)[0];
                let n = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), self.ctx, RET);
                self.write_var(ptr, p);
                self.write_var(len, n);
            }
            SlotCache::Struct { fields } if self.layout.is_some() => {
                // A field keeps its declared type for life, and a struct its fields buffer.
                let at = self.layout.map_or(0, |l| l.struct_fields);
                let null = self.b.ins().icmp_imm_s(IntCC::Equal, w, 0);
                self.fail_if(null, internal(self.src.span));
                let flags = MemFlagsData::trusted();
                let buf = self.b.ins().load(types::I64, flags, w, at);
                for (f, kind, var) in &fields {
                    let payload = if *kind == 2 {
                        layout::BOOL
                    } else {
                        layout::WORD
                    };
                    let off = i64::from(*f) * layout::VALUE_BYTES + i64::from(payload);
                    let p = self.b.ins().iadd_imm_s(buf, off);
                    self.write_var(*var, p);
                }
                self.live.insert(slot);
            }
            SlotCache::Struct { fields } => {
                let slot = stack_slot(&mut self.b, 8 * fields.len() as u32);
                for (k, (f, kind, _)) in fields.iter().enumerate() {
                    let spec = self
                        .b
                        .ins()
                        .iconst(types::I64, i64::from(*f) << 2 | i64::from(*kind));
                    {
                        let ptr = self.config.pointer_type();
                        self.b.ins().stack_store(ptr, spec, slot, 8 * k as i32);
                    }
                }
                let ptr = self.config.pointer_type();
                let io = self.b.ins().stack_addr(ptr, slot, 0);
                let n = self.b.ins().iconst(types::I32, fields.len() as i64);
                self.b.ins().call(self.fields, &[w, io, n]);
                for (k, (_, _, var)) in fields.iter().enumerate() {
                    let p = {
                        let ptr = self.config.pointer_type();
                        self.b.ins().stack_load(ptr, types::I64, slot, 8 * k as i32)
                    };
                    self.write_var(*var, p);
                }
            }
        }
    }

    // The address of the accessed number from the `SlotCache` of the slot `base` was loaded from
    // (0 when out of bounds or unknown), or `None` without one.
    fn cached(&mut self, base: Reg, at: Result<Reg, u32>, kind: u32) -> Option<cl::Value> {
        let slot = self.reg_slot.get(base as usize).copied().flatten()?;
        match (self.cache.get(&slot)?.clone(), at) {
            (SlotCache::Array { kind: k, ptr, len }, Ok(index)) if k == kind => {
                let i = self.get(index).ok()?;
                let (p, n) = (self.read_var(ptr), self.read_var(len));
                let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, n);
                let off = match kind {
                    VALUES => self.b.ins().imul_imm_s(i, layout::VALUE_BYTES),
                    _ => self.b.ins().ishl_imm_u(i, kind_shift(kind)),
                };
                let addr = self.b.ins().iadd(p, off);
                let zero = self.b.ins().iconst(types::I64, 0);
                Some(self.b.ins().select(inside, addr, zero))
            }
            (SlotCache::Struct { fields }, Err(f)) => {
                let (_, _, var) = fields.iter().find(|(g, k, _)| *g == f && *k == kind)?;
                Some(self.read_var(*var))
            }
            _ => None,
        }
    }

    // `a[i]`, `a[i] = v`, `a[i] op= v` on an `int`, `double` or `boolean` array and `p.f`,
    // `p.f = v`, `p.f op= v` on a field of those types in native code: `qx_elem` or `qx_field`
    // gives the element's address, and a store charges its steps inline like `charge`. Whenever
    // that is not possible (no address, a step limit or poll in reach, an `int` overflow) the
    // instruction goes to `qx_heap` from the start, which nothing here has changed yet. `false`
    // for any other instruction.
    pub(super) fn elem(&mut self, i: &Inst) -> Result<bool, String> {
        let src = self.src;
        if self.traced {
            return Ok(false);
        }
        if self.elem_direct(i)? {
            return Ok(true);
        }
        let is = |r: Reg, k: u8| ref_kind(src.regs[r as usize]) == Some(k);
        // The base register, the index register or field number, the value register, the store.
        let (base, at, value, op) = match i {
            Inst::Index {
                dst, base, index, ..
            } if is(*base, ARRAY) => (*base, Ok(*index), *dst, None),
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                ..
            } if is(*base, ARRAY) => (*base, Ok(*index), *value, Some(*op)),
            Inst::GetField {
                dst, recv, index, ..
            } if is(*recv, STRUCT) => (*recv, Err(*index), *dst, None),
            Inst::SetField {
                base,
                index,
                op,
                value,
                ..
            } if is(*base, STRUCT) => (*base, Err(*index), *value, Some(*op)),
            _ => return Ok(false),
        };
        let t = src.regs[value as usize];
        if let (Inst::Index { .. }, Some(rk @ (ARRAY | STRUCT | ENUM | NATIVE))) = (i, ref_kind(t))
        {
            return self.elem_ref(i, rk).map(|()| true);
        }
        let slot_ty = self.declared(base, at.err());
        let array = src.regs[base as usize];
        let kind = match at {
            Ok(_) if array.elem() == Some(t) => array_kind(array),
            _ => elem_kind(t),
        };
        let (Some(kind), Some(ct), Some(slot_ty)) = (kind, cl_ty(t), slot_ty) else {
            return Ok(false);
        };
        let int_ops = [
            BinOp::Add,
            BinOp::Sub,
            BinOp::Mul,
            BinOp::BitAnd,
            BinOp::BitOr,
            BinOp::BitXor,
        ];
        let float_ops = [BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Rem];
        match op {
            // These wrap around: nothing in them can fail.
            Some(Some(BinOp::In(Num::I64 | Num::I32, a)))
                if !matches!(a, Arith::Div | Arith::Rem) => {}
            Some(Some(BinOp::In(Num::F32, _))) => {}
            Some(Some(o)) if t == IrTy::I64 && !int_ops.contains(&o) => return Ok(false),
            Some(Some(o)) if t == IrTy::F64 && !float_ops.contains(&o) => return Ok(false),
            Some(Some(o)) if t == IrTy::Bool && !o.on_booleans() => return Ok(false),
            _ => {}
        }
        let Some((regs, dst, span)) = heap_operands(i) else {
            return Ok(false);
        };
        let ptr = match self.cached(base, at, kind) {
            Some(p) => p,
            None => {
                let a = self.get(base)?;
                let (helper, k) = match at {
                    Ok(index) => (self.elem, self.get(index)?),
                    Err(field) => (
                        self.field,
                        self.b.ins().iconst(types::I64, i64::from(field)),
                    ),
                };
                let kind = self.b.ins().iconst(types::I32, i64::from(kind));
                let call = self.b.ins().call(helper, &[a, k, kind]);
                self.b.inst_results(call)[0]
            }
        };
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(ptr, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        match op {
            None => {
                let v = self.load_kind(ptr, kind, ct);
                self.set(value, v)?;
            }
            Some(op) => {
                // `set_index` (src/lang/array.rs) and `set_field` (src/lang/record.rs): one step
                // for the store, one for the operation.
                let store = self.b.create_block();
                let after = if self.budget {
                    let (after, ok) = self.steps_after(1 + u64::from(op.is_some()));
                    self.b.ins().brif(ok, store, &[], slow, &[]);
                    Some(after)
                } else {
                    self.b.ins().jump(store, &[]);
                    None
                };
                self.b.switch_to_block(store);
                let v = self.get(value)?;
                let new = match op {
                    None => v,
                    Some(o) if t == IrTy::F64 => {
                        let old = self.load_kind(ptr, kind, ct);
                        self.float_op(o, old, v)?
                    }
                    Some(o) => {
                        let old = self.load_kind(ptr, kind, ct);
                        match o {
                            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                                let (n, of) = match o {
                                    BinOp::Add => self.b.ins().sadd_overflow(old, v),
                                    BinOp::Sub => self.b.ins().ssub_overflow(old, v),
                                    _ => self.b.ins().smul_overflow(old, v),
                                };
                                let no = self.b.create_block();
                                self.b.ins().brif(of, slow, &[], no, &[]);
                                self.b.switch_to_block(no);
                                n
                            }
                            BinOp::In(num, a) => self.int_in(num, a, old, v, span)?,
                            BinOp::BitAnd => self.b.ins().band(old, v),
                            BinOp::BitOr => self.b.ins().bor(old, v),
                            _ => self.b.ins().bxor(old, v),
                        }
                    }
                };
                self.save_kind(ptr, new, kind, slot_ty);
                if let Some(after) = after {
                    self.write_var(self.steps, after);
                }
            }
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, dst, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // The variant of an enum value and its payload fields, read in place. A null word or a payload
    // of another type goes to `qx_heap`; `false` for any other instruction.
    pub(super) fn enum_read(&mut self, i: &Inst) -> Result<bool, String> {
        let Some(l) = self.layout else {
            return Ok(false);
        };
        // The register read and defined, the payload index, its tag byte and offset.
        let (from, dst, field) = match i {
            Inst::EnumTag { dst, src, .. } => (*src, *dst, None),
            Inst::EnumField {
                dst, src, index, ..
            } => {
                use super::super::interp::value_tag as tags;
                let t = self.src.regs[*dst as usize];
                let (tag, at) = match (t, ref_kind(t).and_then(layout::tag)) {
                    (IrTy::I64, _) => (tags::INT, layout::WORD),
                    (IrTy::F64, _) => (tags::DOUBLE, layout::WORD),
                    (IrTy::Bool, _) => (tags::BOOL, layout::BOOL),
                    (_, Some(tag)) => (tag, layout::WORD),
                    _ => return Ok(false),
                };
                (*src, *dst, Some((*index, tag, at)))
            }
            _ => return Ok(false),
        };
        let (regs, d, span) = heap_operands(i).ok_or("enum operands")?;
        let flags = MemFlagsData::trusted();
        let w = self.get(from)?;
        let (live, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(w, live, &[], slow, &[]);
        self.b.switch_to_block(live);
        let v = match field {
            None => self.b.ins().uload32(flags, w, l.enum_tag),
            Some((index, tag, at)) => {
                let buf = self.b.ins().load(types::I64, flags, w, l.enum_fields);
                let off = i64::from(index) * layout::VALUE_BYTES;
                let p = self.b.ins().iadd_imm_s(buf, off);
                let t = self.b.ins().uload8(types::I32, flags, p, 0);
                let same = self.b.ins().icmp_imm_u(IntCC::Equal, t, i64::from(tag));
                let fast = self.b.create_block();
                self.b.ins().brif(same, fast, &[], slow, &[]);
                self.b.switch_to_block(fast);
                let t = self.src.regs[dst as usize];
                match ref_kind(t) {
                    Some(kind) => {
                        let v = self.reference(p);
                        self.count(v, kind, true);
                        v
                    }
                    None => {
                        let ct = cl_ty(t).ok_or("payload type")?;
                        self.b.ins().load(ct, flags, p, at)
                    }
                }
            }
        };
        self.set(dst, v)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.heap(i, regs, d, span)?;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }
}
