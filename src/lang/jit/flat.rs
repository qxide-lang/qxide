// Value structs in place (`features::FLAT`) in native code. The word of such a struct is the
// address where an object of its type would begin if its fields were those of one: the object
// itself, or a place in the array or object that holds it. So fields are read, written and passed
// on without a look at which of the two it is. A place has no header, and nothing on the heap may
// refer to one: what is stored as a reference or becomes an interface is copied to an object first.

use super::super::ast::TyId;
use super::super::heap::shapes::Kind;
use super::super::heap::HEADER;
use super::*;

// The most bytes that are copied without a loop.
const UNROLLED: usize = 128;

// The most bytes of a struct that native code keeps in its own frame, and of all of them there.
const KEPT: usize = 128;
const FRAME: usize = 4096;

/// What the registers of a function that hold a value struct may be.
#[derive(Default)]
pub struct Places {
    // A place, not an object.
    pub regs: Vec<bool>,
    // A struct in the frame of the function, or a place in one.
    pub local: Vec<bool>,
    // The registers whose `NewStruct` makes the struct in the frame.
    pub kept: Vec<bool>,
}

impl Places {
    pub fn of(ir: &Module, f: &Func, traces: &Traces) -> Places {
        let flat = |t: IrTy| matches!(t, IrTy::Struct(id) if traces.shapes().is_flat(id));
        let insts = || f.blocks.iter().flat_map(|b| &b.insts);
        let kept = kept(f, traces);
        let (mut regs, mut local) = (vec![false; f.regs.len()], vec![false; f.regs.len()]);
        // Whether a slot may hold one of either.
        let mut slots = vec![(false, false); f.slots.len()];
        for s in slots.iter_mut().take(f.params.len()) {
            s.0 = true;
        }
        let mut again = true;
        while again {
            again = false;
            for i in insts() {
                if let Inst::Store { slot, src } = i {
                    let to = &mut slots[*slot as usize];
                    let now = (to.0 | regs[*src as usize], to.1 | local[*src as usize]);
                    again |= now != *to;
                    *to = now;
                }
                let Some(d) = defined(i).filter(|d| flat(f.regs[*d as usize])) else {
                    continue;
                };
                let (place, here) = match i {
                    Inst::NewStruct { .. } => (kept[d as usize], kept[d as usize]),
                    // Lists and maps refer to objects.
                    Inst::NativeMethod { .. } => (false, false),
                    Inst::Index { base, .. } => {
                        (!matches!(f.regs[*base as usize], IrTy::Native(_)), false)
                    }
                    Inst::Load { slot, .. } => slots[*slot as usize],
                    Inst::Leave { result, .. } => {
                        result.map_or((true, true), |(_, s)| slots[s as usize])
                    }
                    Inst::GetField { recv, .. } => (true, local[*recv as usize]),
                    Inst::EnumField { .. } => (true, false),
                    Inst::Call { func, .. } if makes(&ir.funcs[*func as usize]) => (false, false),
                    // It may be one of the arguments.
                    _ => (true, read_regs(i).iter().any(|r| local[*r as usize])),
                };
                again |= place && !regs[d as usize] || here && !local[d as usize];
                regs[d as usize] |= place;
                local[d as usize] |= here;
            }
        }
        Places { regs, local, kept }
    }
}

// The registers of the structs that are made in the frame: nothing takes them for an object right
// away. What is stored, returned or becomes an interface later is copied then. As a struct is a
// value, no other variable holds the one its `NewStruct` made the last time.
fn kept(f: &Func, traces: &Traces) -> Vec<bool> {
    let shapes = traces.shapes();
    let mut kept = vec![false; f.regs.len()];
    let insts = || f.blocks.iter().flat_map(|b| &b.insts);
    let mut total = 0;
    for i in insts() {
        if let Inst::NewStruct {
            dst,
            ty: Ty::Struct(id),
            ..
        } = i
        {
            let body = shapes.object(*id).map_or(usize::MAX, |o| o.body);
            if shapes.is_flat(*id) && body <= KEPT && total + body + HEADER <= FRAME {
                total += body + HEADER;
                kept[*dst as usize] = true;
            }
        }
    }
    let inside = |ty: IrTy, k: usize| match ty {
        IrTy::Struct(id) => shapes
            .object(id)
            .is_some_and(|o| o.slots.get(k).is_some_and(|s| inline(s.kind))),
        _ => false,
    };
    let flat_array = |r: Reg| match f.regs[r as usize] {
        IrTy::Array(id) => {
            let elem = Ty::Array(id).elem();
            elem.is_some_and(|t| shapes.flat_array(t).is_some())
        }
        _ => false,
    };
    for i in insts() {
        for (k, r) in read_regs(i).into_iter().enumerate() {
            let fine = match i {
                Inst::Store { .. } | Inst::Call { .. } | Inst::CallDyn { .. } => true,
                Inst::GetField { .. } => true,
                Inst::SetField {
                    base, index, value, ..
                } => r != *value || inside(f.regs[*base as usize], *index as usize),
                Inst::SetIndex { base, .. } => flat_array(*base),
                Inst::NewStruct { dst, .. } => inside(f.regs[*dst as usize], k),
                _ => false,
            };
            kept[r as usize] &= fine;
        }
    }
    for b in &f.blocks {
        if let Term::Ret(Some(r)) = b.term {
            kept[r as usize] = false;
        }
    }
    kept
}

// Whether `f` returns nothing but structs it made, as the functions that copy one do.
fn makes(f: &Func) -> bool {
    f.blocks.iter().all(|b| match b.term {
        Term::Ret(Some(r)) => {
            let mut defs = f.blocks.iter().flat_map(|b| &b.insts);
            defs.all(|i| defined(i) != Some(r) || matches!(i, Inst::NewStruct { .. }))
        }
        _ => true,
    })
}

impl Gen<'_, '_> {
    /// Whether an array of `t` holds the structs themselves: the bytes of each.
    pub fn flat_elem(&self, t: Ty) -> Option<usize> {
        let (_, size) = self.traces?.shapes().flat_array(t)?;
        Some(size)
    }

    /// The type of the struct in register `r` if structs like it may lie inside others.
    pub fn flat_struct(&self, r: Reg) -> Option<TyId> {
        match self.src.regs[r as usize] {
            IrTy::Struct(id) if self.traces?.shapes().is_flat(id) => Some(id),
            _ => None,
        }
    }

    // A struct is never 0: only a bug in lowering could make it so.
    fn there(&mut self, w: cl::Value) {
        if self.known.insert(w) {
            let null = self.b.ins().icmp_imm_s(IntCC::Equal, w, 0);
            self.fail_if(null, internal(self.src.span));
        }
    }

    /// What a reference to the value in register `r` is: its word, or for a place that of a copy.
    /// It may collect.
    pub fn whole(&mut self, r: Reg) -> Result<cl::Value, String> {
        match self.copied(r)? {
            Some(w) => Ok(w),
            None => self.get(r),
        }
    }

    /// The copy `whole` makes, if it makes one.
    pub fn copied(&mut self, r: Reg) -> Result<Option<cl::Value>, String> {
        let Some(id) = self.flat_struct(r).filter(|_| self.places.regs[r as usize]) else {
            return Ok(None);
        };
        let w = self.get(r)?;
        let shapes = self.traces.ok_or("no shapes")?.shapes();
        let o = shapes.object(id).ok_or("struct shape")?;
        let (shape, body) = (o.shape, o.body);
        self.there(w);
        let made = self.allocate(shape, body)?;
        self.copy_fields(w, made, id, true)?;
        self.known.insert(made);
        Ok(Some(made))
    }

    /// What a function returns for register `r`: nothing that is in its frame.
    pub fn returned(&mut self, r: Reg) -> Result<(), String> {
        let v = match self.places.local.get(r as usize) {
            Some(true) => self.whole(r)?,
            _ => self.give(r)?,
        };
        let flags = MemFlagsData::trusted();
        self.b.ins().store(flags, v, self.ctx, RET);
        Ok(())
    }

    /// Room for the struct that `NewStruct` makes in `dst`, if it is one of `Places::kept`.
    pub fn room(&mut self, dst: Reg, body: usize) -> Option<cl::Value> {
        if !self.places.kept.get(dst as usize).is_some_and(|k| *k) {
            return None;
        }
        // Aligned, so that a collection sees the references in it.
        let bytes = (HEADER + body).next_multiple_of(8) as u32;
        let slot = cl::StackSlotData::new(cl::StackSlotKind::ExplicitSlot, bytes, 3);
        let slot = self.b.create_sized_stack_slot(slot);
        let ptr = self.config.pointer_type();
        Some(self.b.ins().stack_addr(ptr, slot, 0))
    }

    /// Copies the struct in register `r` over the one at `to`; `new` if that is part of an object
    /// just made. It does not collect.
    pub fn copy_to(&mut self, r: Reg, to: cl::Value, new: bool) -> Result<(), String> {
        let id = self.flat_struct(r).ok_or("struct operand")?;
        let from = self.get(r)?;
        self.there(from);
        self.copy_fields(from, to, id, new)
    }

    // The two may be the same, but never overlap otherwise.
    fn copy_fields(
        &mut self,
        from: cl::Value,
        to: cl::Value,
        id: TyId,
        new: bool,
    ) -> Result<(), String> {
        let shapes = self.traces.ok_or("no shapes")?.shapes();
        let o = shapes.object(id).ok_or("struct shape")?;
        let (body, align, refs) = (o.body, o.align, o.refs.clone());
        let flags = MemFlagsData::trusted();
        if !new && !refs.is_empty() {
            let (show, store) = (self.b.create_block(), self.b.create_block());
            self.b.set_cold_block(show);
            let marking = self.marking();
            self.b.ins().brif(marking, show, &[], store, &[]);
            self.b.switch_to_block(show);
            for at in refs {
                let old = self.b.ins().load(types::I64, flags, to, at as i32);
                self.b.ins().call(self.barrier, &[self.ctx, old]);
            }
            self.b.ins().jump(store, &[]);
            self.b.switch_to_block(store);
        }
        let step = align.min(8);
        let mut at = 0;
        if body > UNROLLED {
            at = body - body % step;
            self.copy_loop(from, to, step, at);
        }
        while at < body {
            let mut n = step;
            while at + n > body {
                n /= 2;
            }
            let t = int_of_bytes(n);
            let off = (HEADER + at) as i32;
            let v = self.b.ins().load(t, flags, from, off);
            self.b.ins().store(flags, v, to, off);
            at += n;
        }
        Ok(())
    }

    // Copies `bytes`, a multiple of `step` and not 0, that follow the headers.
    fn copy_loop(&mut self, from: cl::Value, to: cl::Value, step: usize, bytes: usize) {
        let flags = MemFlagsData::trusted();
        let (each, done) = (self.b.create_block(), self.b.create_block());
        self.b.append_block_param(each, types::I64);
        let first = self.b.ins().iconst(types::I64, HEADER as i64);
        self.b.ins().jump(each, &[cl::BlockArg::Value(first)]);
        self.b.switch_to_block(each);
        let at = self.b.block_params(each)[0];
        let (a, b) = (self.b.ins().iadd(from, at), self.b.ins().iadd(to, at));
        let v = self.b.ins().load(int_of_bytes(step), flags, a, 0);
        self.b.ins().store(flags, v, b, 0);
        let next = self.b.ins().iadd_imm_s(at, step as i64);
        let end = (HEADER + bytes) as i64;
        let more = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, next, end);
        self.b
            .ins()
            .brif(more, each, &[cl::BlockArg::Value(next)], done, &[]);
        self.b.switch_to_block(done);
    }

    /// `dst` = the struct whose fields begin a header after `w + at`: a place.
    pub fn set_place(&mut self, dst: Reg, w: cl::Value, at: i64) -> Result<(), String> {
        let w = match at {
            0 => w,
            _ => self.b.ins().iadd_imm_s(w, at),
        };
        self.known.insert(w);
        self.set(dst, w)
    }
}

/// How far before a slot at `at` the place of the struct in it is.
pub fn place_at(at: u32) -> i64 {
    i64::from(at) - HEADER as i64
}

/// Whether the slot holds the struct itself.
pub fn inline(k: Kind) -> bool {
    k == Kind::Inline
}

fn int_of_bytes(n: usize) -> cl::Type {
    match n {
        8 => types::I64,
        4 => types::I32,
        2 => types::I16,
        _ => types::I8,
    }
}
