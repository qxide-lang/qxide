// Native code on the traced heap (docs/design/heap.md). A reference is the
// address of an object, 0 for `null`, and nothing counts it: a collection finds the references of
// native code by looking at every word of its stack. That happens only where a helper that may
// allocate begins, when the helper itself holds none.

use super::super::ast::TyId;
use super::super::heap::shapes::{Kind, Shapes, Slot};
use super::super::heap::{Heap, Ref, HEADER};
use super::super::ir::exec::Traced;
use super::super::ir::objects::list::{DATA, LEN};
use super::super::ir::objects::map::LIVE;
use super::super::ir::objects::{from_word, to_word};
use super::super::ir::places;
use super::super::native::{self, ELEM_BYTES};
use super::flat::{inline, place_at};
use super::*;

// The registers a called function has to preserve: native code may keep references in them across
// a call, and no function in between needs to have saved them.
#[cfg(target_arch = "x86_64")]
const SAVED: usize = 8;
#[cfg(target_arch = "aarch64")]
const SAVED: usize = 12;

/// Whether this machine's registers can be read (`stack_words`).
pub const SUPPORTED: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SAVED: usize = 1;

fn save_registers(_to: &mut [u64; SAVED]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: writes the eight words of `_to` and changes nothing else.
    unsafe {
        std::arch::asm!(
            "mov [{0}], rbx",
            "mov [{0} + 8], rbp",
            "mov [{0} + 16], rdi",
            "mov [{0} + 24], rsi",
            "mov [{0} + 32], r12",
            "mov [{0} + 40], r13",
            "mov [{0} + 48], r14",
            "mov [{0} + 56], r15",
            in(reg) _to.as_mut_ptr(),
            options(nostack, preserves_flags)
        );
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: writes the twelve words of `_to` and changes nothing else.
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{0}]",
            "stp x21, x22, [{0}, #16]",
            "stp x23, x24, [{0}, #32]",
            "stp x25, x26, [{0}, #48]",
            "stp x27, x28, [{0}, #64]",
            "stp x29, x30, [{0}, #80]",
            in(reg) _to.as_mut_ptr(),
            options(nostack, preserves_flags)
        );
    }
}

// Shows `see` every word from here up to `top`, an address in the frame that called native code:
// the frames of native code and of the helper, and the registers they preserve.
#[inline(never)]
fn stack_words(top: usize, see: &mut dyn FnMut(&mut dyn Iterator<Item = u64>)) {
    let mut saved = [0u64; SAVED];
    save_registers(std::hint::black_box(&mut saved));
    let from = std::hint::black_box(saved.as_ptr()).expose_provenance();
    // SAFETY: aligned words of this thread's own stack, between a live local variable here and one
    // of a caller. Some were never written: `read_volatile` takes whatever is there.
    let mut words = (from..top)
        .step_by(8)
        .map(|p| unsafe { std::ptr::with_exposed_provenance::<u64>(p).read_volatile() });
    see(&mut words);
}

// Where a helper that may allocate begins: collects if it is time.
//
// SAFETY: `rt` belongs to a run on the traced heap.
#[inline]
unsafe fn safe_point(rt: &Rt) {
    if unsafe { (*rt.objects).due() } {
        unsafe { collect(rt) }
    }
}

#[cold]
#[inline(never)]
unsafe fn collect(rt: &Rt) {
    // SAFETY: both live as long as the native call, and native code holds no borrow of them.
    let (o, frames) = unsafe { (&mut *rt.objects, &*rt.frames) };
    stack_words(rt.top, &mut |words| o.safe_point(frames.iter(), words));
}

/// `qx_heap` on the traced heap.
pub extern "C" fn qx_object(ctx: *mut Ctx, site: u32, ops: *const u64) -> u8 {
    // SAFETY: as in `qx_heap`; `objects` is the heap of this run.
    let ctx = unsafe { &mut *ctx };
    let rt = unsafe { &mut *ctx.rt };
    unsafe { safe_point(rt) };
    let m = unsafe { &mut *rt.machine };
    let o = unsafe { &mut *rt.objects };
    let s = unsafe { &(&*rt.heaps)[site as usize] };
    let words = unsafe { std::slice::from_raw_parts(ops, s.regs.len()) };
    let null = |(w, (_, t)): (&u64, &(Reg, IrTy))| is_ref(*t) && *w == 0 && !nullable(*t);
    if words.iter().zip(&s.regs).any(null) {
        rt.err = Some(internal(s.span));
        return 1;
    }
    let regs = || words.iter().zip(&s.regs);
    // What a place is in takes a look at the heap.
    let places: Vec<(Reg, Value)> = match o.has_places() {
        true => regs()
            .filter(|(_, (_, t))| matches!(t, IrTy::Struct(_)))
            .map(|(w, (r, t))| (*r, o.native_value(*w, *t)))
            .collect(),
        false => Vec::new(),
    };
    let get = |r: Reg| {
        if let Some((_, v)) = places.iter().find(|(x, _)| *x == r) {
            return v.clone();
        }
        let k = s.regs.iter().position(|(x, _)| *x == r);
        k.map_or(Value::Unit, |k| from_word(words[k], s.regs[k].1))
    };
    m.set_budget(ctx.steps, ctx.next_poll);
    let r = o.inst(m, &s.formats, &s.inst, &get);
    let r = r.unwrap_or_else(|| Err(internal(s.span)));
    let (steps, next_poll, _) = m.budget();
    ctx.steps = steps;
    ctx.next_poll = next_poll;
    let word = match (r, s.dst) {
        (Ok(Some((_, v))), Some((_, t))) if cl_ty(t).is_some() => to_word(o, &m.layouts(), v, t),
        (Ok(_), _) => return 0,
        (Err(d), _) => {
            rt.err = Some(d);
            return 1;
        }
    };
    match word {
        Some(w) => ctx.ret = w,
        None => rt.err = Some(internal(s.span)),
    }
    u8::from(word.is_none())
}

/// Native code found no free cell for an object of `shape` with `body` bytes after its header.
pub extern "C" fn qx_object_new(ctx: *mut Ctx, shape: u32, body: *const u64) -> u64 {
    // SAFETY: as in `qx_object`.
    unsafe {
        let rt = &*(*ctx).rt;
        safe_point(rt);
        (*rt.objects).heap().alloc(shape, 0, body as usize).0
    }
}

/// Native code overwrites the reference `old` in an object while the heap is marking.
pub extern "C" fn qx_barrier(ctx: *mut Ctx, old: u64) {
    // SAFETY: as in `qx_object`; `old` is 0 or a live object.
    unsafe { (*(*(*ctx).rt).objects).heap().barrier(old) }
}

/// Where the value of `key` is in the map `map`, or 0 (`Objects::value_at`). It never collects.
pub extern "C" fn qx_map_find(ctx: *mut Ctx, map: u64, key: u64) -> u64 {
    // SAFETY: as in `qx_object`; `map` is a live map and `key` one of its keys' type.
    unsafe { (*(*(*ctx).rt).objects).value_at(Ref(map), key) as u64 }
}

impl Jit<'_> {
    /// `Native::call` on the traced heap.
    pub fn call_traced(
        &mut self,
        id: FuncId,
        args: Vec<Value>,
        m: &mut Machine,
        heap: Traced,
    ) -> R<Value> {
        let f = &self.ir.funcs[id as usize];
        let entry = self.entries[id as usize].ok_or_else(|| internal(f.span))?;
        if args.len() != f.params.len() {
            return Err(internal(f.span));
        }
        // The entry loads these into registers before anything can collect.
        let mut raw: Vec<u64> = Vec::with_capacity(args.len());
        for ((v, ty), p) in args.into_iter().zip(&f.param_tys).zip(&f.params) {
            let w = to_word(heap.objects, &m.layouts(), coerce(v, *ty), p.ty);
            raw.push(w.ok_or_else(|| internal(f.span))?);
        }
        let (mut rt, mut ctx) = self.context(m);
        let view = heap.objects.heap().view();
        (ctx.marking, ctx.sizes) = (view.marking, view.sizes);
        rt.objects = heap.objects;
        rt.frames = heap.frames;
        let status = enter(entry, &mut ctx, &mut rt, &raw);
        m.set_budget(ctx.steps, ctx.next_poll);
        m.set_depth(ctx.depth as usize);
        if status != 0 {
            return Err(rt.err.take().unwrap_or_else(|| internal(f.span)));
        }
        match f.ret {
            IrTy::Unit => Ok(Value::Unit),
            t if is_ref(t) && ctx.ret == 0 && !nullable(t) => Err(internal(f.span)),
            // SAFETY: the heap of this run.
            t => Ok(unsafe { &*rt.objects }.native_value(ctx.ret, t)),
        }
    }
}

// Runs `entry`; its frames, and those of everything it calls, are below this one.
#[inline(never)]
fn enter(entry: Entry, ctx: &mut Ctx, rt: &mut Rt, raw: &[u64]) -> u8 {
    let mut top = 0u64;
    rt.top = std::hint::black_box(std::ptr::from_mut(&mut top)).expose_provenance();
    ctx.rt = rt;
    // SAFETY: as in `Jit::call`.
    unsafe { entry(ctx, raw.as_ptr()) }
}

/// What the objects of a program look like.
pub struct Traces {
    shapes: Shapes,
    // Whether native code takes free cells itself. In the test modes every allocation passes a
    // safe point instead.
    inline: bool,
}

impl Traces {
    pub fn of(m: &Module, mode: HeapMode) -> Option<Traces> {
        let (mut shapes, _) = Shapes::of(&m.layouts, features::flat())?;
        if features::flat() {
            shapes.hold_in_lists(places::in_lists(m));
        }
        Some(Traces {
            shapes,
            inline: mode == HeapMode::On,
        })
    }

    pub fn shapes(&self) -> &Shapes {
        &self.shapes
    }
}

// The `load_kind` kind of a number or `boolean`; `None` for a reference.
pub fn number(k: Kind) -> Option<u32> {
    Some(match k {
        Kind::I64 => 0,
        Kind::F64 => 1,
        Kind::Bool => 2,
        Kind::I32 => I32S,
        Kind::I16 => I16S,
        Kind::I8 => I8S,
        Kind::F32 => F32S,
        Kind::Ref | Kind::Inline => return None,
    })
}

impl Gen<'_, '_> {
    fn shapes(&self) -> Result<&Shapes, String> {
        Ok(&self.traces.ok_or("no shapes")?.shapes)
    }

    // The object in register `r`, checked not to be 0: only a bug in lowering could make it so,
    // and `qx_object` reports that.
    fn object_in(&mut self, r: Reg, i: &Inst) -> Result<cl::Value, String> {
        let w = self.get(r)?;
        if self.known.insert(w) {
            self.leave_unless(w, i)?;
        }
        Ok(w)
    }

    // Half of the header of the object `w`: its shape at 0, its length at 4. They never change, so
    // a load may be left out after another one. It must not move: `w` may be 0 before its check.
    fn header(&mut self, w: cl::Value, at: i32) -> cl::Value {
        let flags = MemFlagsData::trusted().with_readonly(true);
        self.b.ins().load(types::I32, flags, w, at)
    }

    fn length(&mut self, w: cl::Value) -> cl::Value {
        let n = self.header(w, 4);
        self.b.ins().uextend(types::I64, n)
    }

    /// The array slots whose length this function keeps: those it reads elements or the length
    /// through. A length does not change, so it is read once, when the slot is set.
    pub fn plan_lengths(&mut self) {
        let src = self.src;
        self.reg_slot = vec![None; src.regs.len()];
        // These registers are read before their slot is set again.
        let near = borrowed_loads(src);
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            if let Inst::Load { dst, slot } = i {
                if near[*dst as usize] && matches!(src.slots[*slot as usize].ty, IrTy::Array(_)) {
                    self.reg_slot[*dst as usize] = Some(*slot);
                }
            }
        }
        for i in src.blocks.iter().flat_map(|b| &b.insts) {
            let (Inst::Index { base, .. }
            | Inst::SetIndex { base, .. }
            | Inst::Len { src: base, .. }) = i
            else {
                continue;
            };
            let Some(slot) = self.reg_slot[*base as usize] else {
                continue;
            };
            if !self.lens.contains_key(&slot) {
                let var = self.b.declare_var(types::I64);
                // Nothing is inside an array that is not there yet.
                let zero = self.b.ins().iconst(types::I64, 0);
                self.b.def_var(var, zero);
                self.lens.insert(slot, var);
            }
        }
    }

    /// Reads the length of the array `slot` was just set to, if it is one of `plan_lengths`.
    pub fn keep_length(&mut self, slot: u32) {
        let Some(&var) = self.lens.get(&slot) else {
            return;
        };
        let w = self.read_var(self.slots[slot as usize]);
        let null = self.b.ins().icmp_imm_s(IntCC::Equal, w, 0);
        self.fail_if(null, internal(self.src.span));
        let n = self.length(w);
        self.b.def_var(var, n);
    }

    // The array in register `r` and its length.
    fn array_in(&mut self, r: Reg, i: &Inst) -> Result<(cl::Value, cl::Value), String> {
        let slot = self.reg_slot[r as usize];
        if let Some(&var) = slot.and_then(|s| self.lens.get(&s)) {
            return Ok((self.get(r)?, self.b.use_var(var)));
        }
        let w = self.object_in(r, i)?;
        Ok((w, self.length(w)))
    }

    /// Runs `i` in native code if it reads, writes or makes an object in a way native code knows.
    pub fn object(&mut self, i: &Inst) -> Result<bool, String> {
        let kind_of = |r: Reg| ref_kind(self.src.regs[r as usize]);
        match i {
            Inst::Index {
                dst, base, index, ..
            } if kind_of(*base) == Some(ARRAY) => {
                let Some(t) = self.declared(*base, None).filter(|t| self.fits(*dst, *t)) else {
                    return Ok(false);
                };
                let at = self.element_at(i, *base, *index, t)?;
                if self.flat_elem(t).is_some() {
                    self.set_place(*dst, at, 0)?;
                    return Ok(true);
                }
                self.read(*dst, at, t)?;
            }
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                span,
            } if kind_of(*base) == Some(ARRAY) => {
                let Some(t) = self
                    .declared(*base, None)
                    .filter(|t| self.storable(*value, *t, *op))
                else {
                    return Ok(false);
                };
                let at = self.element_at(i, *base, *index, t)?;
                if self.flat_elem(t).is_some() {
                    self.charge(1, vec![(1, *span)]);
                    self.copy_to(*value, at, false)?;
                    return Ok(true);
                }
                self.write(at, *op, *value, t, *span)?;
            }
            Inst::GetField {
                dst, recv, index, ..
            } => {
                let Some((t, slot)) = self.field(*recv, *index)? else {
                    return Ok(false);
                };
                if !self.fits(*dst, t) {
                    return Ok(false);
                }
                let w = self.object_in(*recv, i)?;
                if inline(slot.kind) {
                    self.set_place(*dst, w, place_at(slot.at))?;
                    return Ok(true);
                }
                if let Some(v) = self.held.field(*recv, slot.at) {
                    self.set(*dst, v)?;
                    return Ok(true);
                }
                let at = self.b.ins().iadd_imm_s(w, i64::from(slot.at));
                self.read(*dst, at, t)?;
            }
            Inst::SetField {
                base,
                index,
                op,
                value,
                span,
            } => {
                let Some((t, slot)) = self.field(*base, *index)? else {
                    return Ok(false);
                };
                if !self.storable(*value, t, *op) {
                    return Ok(false);
                }
                let w = self.object_in(*base, i)?;
                if inline(slot.kind) {
                    self.charge(1, vec![(1, *span)]);
                    let to = self.b.ins().iadd_imm_s(w, place_at(slot.at));
                    self.copy_to(*value, to, false)?;
                    return Ok(true);
                }
                let at = self.b.ins().iadd_imm_s(w, i64::from(slot.at));
                self.write(at, *op, *value, t, *span)?;
            }
            Inst::EnumField {
                dst,
                src,
                tag,
                index,
                ..
            } => {
                let IrTy::Enum(id) = self.src.regs[*src as usize] else {
                    return Ok(false);
                };
                let declared = self.ir.layouts.payload(Ty::Enum(id), *tag);
                let t = declared.and_then(|d| d.get(*index as usize).copied());
                let Some(t) = t.filter(|t| self.fits(*dst, *t)) else {
                    return Ok(false);
                };
                let o = self.shapes()?.variant(id, *tag).ok_or("variant shape")?;
                let (shape, slot) = (o.shape, o.slots[*index as usize]);
                let w = self.object_in(*src, i)?;
                let found = self.header(w, 0);
                let same = self
                    .b
                    .ins()
                    .icmp_imm_u(IntCC::Equal, found, i64::from(shape));
                self.leave_unless(same, i)?;
                if inline(slot.kind) {
                    self.set_place(*dst, w, place_at(slot.at))?;
                    return Ok(true);
                }
                let at = self.b.ins().iadd_imm_s(w, i64::from(slot.at));
                self.read(*dst, at, t)?;
            }
            Inst::EnumTag { dst, src, .. } => {
                let IrTy::Enum(id) = self.src.regs[*src as usize] else {
                    return Ok(false);
                };
                let first = self.shapes()?.variant(id, 0).ok_or("enum shape")?.shape;
                let w = self.object_in(*src, i)?;
                let shape = self.header(w, 0);
                let shape = self.b.ins().uextend(types::I64, shape);
                let tag = self.b.ins().iadd_imm_s(shape, -i64::from(first));
                self.set(*dst, tag)?;
            }
            Inst::Index {
                dst, base, index, ..
            } if self.list_elem(*base).is_some() => {
                let at = self.list_at(i, *base, *index)?;
                return self.list_read(*dst, *base, at);
            }
            Inst::NativeMethod {
                name,
                dst,
                recv,
                args,
                span,
            } if self.list_elem(*recv).is_some() => {
                return self.list_method(i, name, *dst, *recv, args, *span);
            }
            Inst::NativeMethod {
                name,
                dst,
                recv,
                args,
                span,
            } if self.map_types(*recv).is_some() => {
                return self.map_method(i, name, *dst, *recv, args, *span);
            }
            Inst::Len { dst, src, .. } if self.list_elem(*src).is_some() => {
                let w = self.object_in(*src, i)?;
                let n = self.word(w, LEN);
                self.set(*dst, n)?;
            }
            Inst::Len { dst, src, .. } if kind_of(*src) == Some(ARRAY) => {
                let (_, n) = self.array_in(*src, i)?;
                self.set(*dst, n)?;
            }
            Inst::As { dst, src, ty } => return self.instance(*dst, *src, *ty),
            Inst::NewStruct {
                dst,
                ty: Ty::Struct(id),
                args,
                span,
            } if builds_directly(self.ir, self.src, i) => {
                let o = self.shapes()?.object(*id).ok_or("struct shape")?;
                let (shape, body, slots) = (o.shape, o.body, o.slots.clone());
                let l = self.ir.layouts.fields(Ty::Struct(*id));
                let tys = l.map(|l| l.iter().map(|(_, t)| *t).collect::<Vec<_>>());
                self.make(
                    *dst,
                    (shape, body),
                    &slots,
                    &tys.unwrap_or_default(),
                    args,
                    *span,
                )?;
            }
            Inst::NewEnum {
                dst,
                ty: ty @ Ty::Enum(id),
                tag,
                args,
                span,
            } if builds_directly(self.ir, self.src, i) => {
                let o = self.shapes()?.variant(*id, *tag).ok_or("variant shape")?;
                let (shape, body, slots) = (o.shape, o.body, o.slots.clone());
                let tys = self.ir.layouts.payload(*ty, *tag).unwrap_or_default();
                self.make(*dst, (shape, body), &slots, &tys, args, *span)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    // Whether register `r` holds what a slot declared `t` does.
    fn fits(&self, r: Reg, t: Ty) -> bool {
        let (have, t) = (self.src.regs[r as usize], IrTy::of(t));
        have == t || is_ref(have) && is_ref(t)
    }

    // Whether native code can store `value` in a slot declared `t`, or `op` them.
    fn storable(&self, value: Reg, t: Ty, op: Option<BinOp>) -> bool {
        if op.is_some() && (is_ref(IrTy::of(t)) || t == Ty::Boolean) {
            return false;
        }
        self.fits(value, t) || t == Ty::Double && self.src.regs[value as usize] == IrTy::I64
    }

    // The declared type and the place of field `f` of the struct in `base`.
    pub fn field(&self, base: Reg, f: u32) -> Result<Option<(Ty, Slot)>, String> {
        let IrTy::Struct(id) = self.src.regs[base as usize] else {
            return Ok(None);
        };
        let slot = self
            .shapes()?
            .object(id)
            .and_then(|o| o.slots.get(f as usize));
        Ok(self.declared(base, Some(f)).zip(slot.copied()))
    }

    // The address of an element, declared `t`, of the array in `base`: its place if the array holds
    // the structs themselves.
    fn element_at(&mut self, i: &Inst, base: Reg, index: Reg, t: Ty) -> Result<cl::Value, String> {
        let flat = self.flat_elem(t);
        let size = Kind::of(t).ok_or("element kind")?.size();
        let (w, n) = self.array_in(base, i)?;
        let k = self.get(index)?;
        // The length of an array never changes, so one check is enough.
        if let Some(at) = self.now.elems.get(&(w, k)) {
            return Ok(*at);
        }
        if !self.sure {
            let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, n);
            self.leave_unless(inside, i)?;
        }
        if let Some(size) = flat {
            let off = self.b.ins().imul_imm_s(k, size as i64);
            let at = self.b.ins().iadd(w, off);
            self.now.elems.insert((w, k), at);
            return Ok(at);
        }
        let shift = i64::from(size.trailing_zeros());
        let off = self.b.ins().ishl_imm_u(k, shift);
        let at = self.b.ins().iadd(w, off);
        let at = self.b.ins().iadd_imm_s(at, HEADER as i64);
        self.now.elems.insert((w, k), at);
        Ok(at)
    }

    // The types of the keys and values if `r` is a `Map` whose keys native code can look for.
    fn map_types(&self, r: Reg) -> Option<(Ty, Ty)> {
        let IrTy::Native(id) = self.src.regs[r as usize] else {
            return None;
        };
        let ("Map", args) = native::kind(Ty::Native(id))? else {
            return None;
        };
        let (key, val) = (*args.first()?, *args.get(1)?);
        Kind::of(val)?;
        matches!(IrTy::of(key), IrTy::I64 | IrTy::Bool | IrTy::Str).then_some((key, val))
    }

    // The common methods of a `Map`, which charge what `Objects::on_map` does. The others, and a
    // `put` of a new key, are run by `qx_object`.
    fn map_method(
        &mut self,
        i: &Inst,
        name: &str,
        dst: Reg,
        recv: Reg,
        args: &[Reg],
        span: Span,
    ) -> Result<bool, String> {
        let (key, val) = self.map_types(recv).ok_or("map type")?;
        let kind = Kind::of(val).ok_or("value kind")?;
        let flat = self.listed_elem(val).is_some();
        if let ("size" | "isEmpty", []) = (name, args) {
            let w = self.object_in(recv, i)?;
            self.charge(1, vec![(1, span)]);
            let flags = MemFlagsData::trusted();
            let n = self.b.ins().load(types::I32, flags, w, LIVE as i32);
            let n = match name {
                "size" => self.b.ins().uextend(types::I64, n),
                _ => self.b.ins().icmp_imm_s(IntCC::Equal, n, 0),
            };
            self.set(dst, n)?;
            return Ok(true);
        }
        let Some(k) = args.first().copied() else {
            return Ok(false);
        };
        // A place would have to be copied first, unless it is copied into the array.
        let whole = |g: &Self, r: Reg| flat || g.flat_struct(r).is_none();
        let native = match (name, args) {
            ("containsKey", [_]) => true,
            ("getOrDefault", [_, v]) => {
                // An `int` for a `double` is left to `qx_object`.
                self.fits(dst, val) && self.fits(*v, val) && whole(self, *v)
            }
            ("put", [_, v]) => self.storable(*v, val, None) && whole(self, *v),
            _ => false,
        };
        if !native || self.src.regs[k as usize] != IrTy::of(key) {
            return Ok(false);
        }
        let w = self.object_in(recv, i)?;
        let mut key = self.get(k)?;
        match self.src.regs[k as usize] {
            IrTy::Bool => key = self.b.ins().uextend(types::I64, key),
            // `qx_object` reports a text that is not there: only a bug in lowering makes one.
            IrTy::Str => key = self.object_in(k, i)?,
            _ => {}
        }
        if name != "put" {
            self.charge(1, vec![(1, span)]);
        }
        let call = self.b.ins().call(self.map_find, &[self.ctx, w, key]);
        let at = self.b.inst_results(call)[0];
        if name == "containsKey" {
            let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, at, 0);
            self.set(dst, there)?;
            return Ok(true);
        }
        let v = self.get(args[1])?;
        let (found, not, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(at, found, &[], not, &[]);
        self.b.switch_to_block(found);
        if name == "put" && flat {
            self.charge(1, vec![(1, span)]);
            self.copy_to(args[1], at, false)?;
        } else if name == "put" {
            // It charges the 1 of the call.
            self.write(at, None, args[1], val, span)?;
        } else if flat {
            self.set_place(dst, at, 0)?;
        } else {
            self.read(dst, at, val)?;
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(not);
        if name == "put" {
            let (regs, d, at) = heap_operands(i).ok_or("map operands")?;
            self.heap(i, regs, d, at)?;
        } else {
            let v = match number(kind) {
                Some(_) => self.fit(v, val),
                None => v,
            };
            self.set(dst, v)?;
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(true)
    }

    // The type of the elements if `r` is a `List`.
    fn list_elem(&self, r: Reg) -> Option<Ty> {
        let IrTy::Native(id) = self.src.regs[r as usize] else {
            return None;
        };
        let ("List", args) = native::kind(Ty::Native(id))? else {
            return None;
        };
        args.first().copied().filter(|t| Kind::of(*t).is_some())
    }

    // The word at `at` of the object `w`, which may change.
    fn word(&mut self, w: cl::Value, at: usize) -> cl::Value {
        let flags = MemFlagsData::trusted();
        self.b.ins().load(types::I64, flags, w, at as i32)
    }

    // The address of an element of the list in `base`.
    fn list_at(&mut self, i: &Inst, base: Reg, index: Reg) -> Result<cl::Value, String> {
        let t = self.list_elem(base).ok_or("list type")?;
        let w = self.object_in(base, i)?;
        let n = self.word(w, LEN);
        let k = self.get(index)?;
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, n);
        self.leave_unless(inside, i)?;
        self.slot_at(w, k, t)
    }

    // The address of slot `k` of the array of the list `w`, or the place of the struct there.
    fn slot_at(&mut self, w: cl::Value, k: cl::Value, t: Ty) -> Result<cl::Value, String> {
        let size = Kind::of(t).ok_or("element kind")?.size();
        let data = self.word(w, DATA);
        if let Some(size) = self.listed_elem(t) {
            let off = self.b.ins().imul_imm_s(k, size as i64);
            return Ok(self.b.ins().iadd(data, off));
        }
        let off = self.b.ins().ishl_imm_u(k, i64::from(size.trailing_zeros()));
        let at = self.b.ins().iadd(data, off);
        Ok(self.b.ins().iadd_imm_s(at, HEADER as i64))
    }

    fn list_read(&mut self, dst: Reg, base: Reg, at: cl::Value) -> Result<bool, String> {
        let t = self.list_elem(base).ok_or("list type")?;
        match self.listed_elem(t) {
            Some(_) => self.set_place(dst, at, 0)?,
            None => self.read(dst, at, t)?,
        }
        Ok(true)
    }

    // The methods of a `List` that are a few instructions. An index is checked first: `qx_object`
    // charges for the call and reports the error.
    fn list_method(
        &mut self,
        i: &Inst,
        name: &str,
        dst: Reg,
        recv: Reg,
        args: &[Reg],
        span: Span,
    ) -> Result<bool, String> {
        let t = self.list_elem(recv).ok_or("list type")?;
        match (name, args) {
            ("size" | "isEmpty", []) => {
                let w = self.object_in(recv, i)?;
                self.charge(1, vec![(1, span)]);
                let n = self.word(w, LEN);
                let n = if name == "size" {
                    n
                } else {
                    self.b.ins().icmp_imm_s(IntCC::Equal, n, 0)
                };
                self.set(dst, n)?;
            }
            ("get", [index]) if self.fits(dst, t) => {
                // The address after the charge: it may call a helper.
                let w = self.object_in(recv, i)?;
                let n = self.word(w, LEN);
                let k = self.get(*index)?;
                let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, n);
                self.leave_unless(inside, i)?;
                self.charge(1, vec![(1, span)]);
                let at = self.slot_at(w, k, t)?;
                return self.list_read(dst, recv, at);
            }
            // A store charges as much as the call.
            ("set", [index, value]) if self.storable(*value, t, None) => {
                let at = self.list_at(i, recv, *index)?;
                if self.listed_elem(t).is_some() {
                    self.charge(1, vec![(1, span)]);
                    self.copy_to(*value, at, false)?;
                } else {
                    self.write(at, None, *value, t, span)?;
                }
            }
            ("add", [value]) if self.storable(*value, t, None) => {
                let w = self.object_in(recv, i)?;
                let n = self.word(w, LEN);
                let data = self.word(w, DATA);
                let (look, fast, slow, done) = (
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                );
                self.b.set_cold_block(slow);
                self.b.ins().brif(data, look, &[], slow, &[]);
                self.b.switch_to_block(look);
                let room = self.length(data);
                let full = self.b.ins().icmp(IntCC::Equal, n, room);
                self.b.ins().brif(full, slow, &[], fast, &[]);
                self.b.switch_to_block(slow);
                let (regs, d, at) = heap_operands(i).ok_or("list operands")?;
                self.heap(i, regs, d, at)?;
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(fast);
                let bytes = ELEM_BYTES * STR_BYTE_STEPS;
                self.charge(1 + bytes, vec![(1, span), (bytes, span)]);
                // The slot is empty: no reference is lost.
                if self.listed_elem(t).is_some() {
                    let at = self.slot_at(w, n, t)?;
                    self.copy_to(*value, at, true)?;
                } else {
                    let v = self.copied(*value)?;
                    let at = self.slot_at(w, n, t)?;
                    let v = match v {
                        Some(v) => v,
                        None => self.get(*value)?,
                    };
                    match number(Kind::of(t).ok_or("element kind")?) {
                        Some(kind) => self.save_kind(at, v, kind, t),
                        None => {
                            self.b.ins().store(MemFlagsData::trusted(), v, at, 0);
                        }
                    }
                }
                let n = self.b.ins().iadd_imm_s(n, 1);
                self.b
                    .ins()
                    .store(MemFlagsData::trusted(), n, w, LEN as i32);
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(done);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    // `dst = *at`, of a slot declared `t`.
    fn read(&mut self, dst: Reg, at: cl::Value, t: Ty) -> Result<(), String> {
        let ct = cl_ty(IrTy::of(t)).ok_or("slot type")?;
        let v = match number(Kind::of(t).ok_or("slot kind")?) {
            Some(kind) => self.load_kind(at, kind, ct),
            None => self.b.ins().load(ct, MemFlagsData::trusted(), at, 0),
        };
        self.set(dst, v)
    }

    // `*at = value` or `*at op= value`, of a slot declared `t`.
    fn write(
        &mut self,
        at: cl::Value,
        op: Option<BinOp>,
        value: Reg,
        t: Ty,
        span: Span,
    ) -> Result<(), String> {
        if let Some(kind) = number(Kind::of(t).ok_or("slot kind")?) {
            return self.store_through(at, op, value, (kind, t), span);
        }
        self.charge(1, vec![(1, span)]);
        let v = self.whole(value)?;
        // The deletion barrier: while the heap is marking, it is shown what goes away.
        let flags = MemFlagsData::trusted();
        let (show, store) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(show);
        let marking = self.marking();
        self.b.ins().brif(marking, show, &[], store, &[]);
        self.b.switch_to_block(show);
        let old = self.b.ins().load(types::I64, flags, at, 0);
        self.b.ins().call(self.barrier, &[self.ctx, old]);
        self.b.ins().jump(store, &[]);
        self.b.switch_to_block(store);
        self.b.ins().store(flags, v, at, 0);
        Ok(())
    }

    // Whether the heap is marking.
    pub fn marking(&mut self) -> cl::Value {
        let flags = MemFlagsData::trusted();
        let marking = self.b.ins().load(types::I64, flags, self.ctx, MARKING);
        self.b.ins().load(types::I8, flags, marking, 0)
    }

    // `x instanceof C` and `(C) x`: the object has the shape of `C` or of one of the few below it.
    fn instance(&mut self, dst: Reg, src: Reg, ty: Ty) -> Result<bool, String> {
        const MAX_BELOW: usize = 8;
        let below = self.ir.layouts.below(ty);
        if !matches!(ty, Ty::Struct(_)) || below.is_empty() || below.len() > MAX_BELOW {
            return Ok(false);
        }
        let shape = |id: &TyId| self.shapes().ok()?.object(*id).map(|o| o.shape);
        let shapes: Option<Vec<u32>> = below.iter().map(shape).collect();
        let shapes = shapes.ok_or("struct shape")?;
        let w = self.get(src)?;
        let (look, done) = (self.b.create_block(), self.b.create_block());
        self.b.append_block_param(done, types::I64);
        self.b
            .ins()
            .brif(w, look, &[], done, &[cl::BlockArg::Value(w)]);
        self.b.switch_to_block(look);
        let found = self.header(w, 0);
        let mut any = self.b.ins().iconst(types::I8, 0);
        for s in shapes {
            let is = self.b.ins().icmp_imm_u(IntCC::Equal, found, i64::from(s));
            any = self.b.ins().bor(any, is);
        }
        let zero = self.b.ins().iconst(types::I64, 0);
        let v = self.b.ins().select(any, w, zero);
        self.b.ins().jump(done, &[cl::BlockArg::Value(v)]);
        self.b.switch_to_block(done);
        let v = self.b.block_params(done)[0];
        self.set(dst, v)?;
        Ok(true)
    }

    // `new P(...)` or `E.V(...)`, charged first like `Machine::charge_struct`.
    fn make(
        &mut self,
        dst: Reg,
        (shape, body): (u32, usize),
        slots: &[Slot],
        tys: &[Ty],
        args: &[Reg],
        span: Span,
    ) -> Result<(), String> {
        let steps = args.len() as u64 * layout::VALUE_BYTES as u64 * STR_BYTE_STEPS;
        if steps > 0 {
            self.charge(steps, vec![(steps, span)]);
        }
        // Nothing can collect between here and the last field, so copies are made before.
        let mut vals = Vec::with_capacity(args.len());
        for (r, slot) in args.iter().zip(slots) {
            vals.push(match slot.kind {
                Kind::Ref => self.copied(*r)?,
                _ => None,
            });
        }
        let room = self.room(dst, body);
        let kept = room.is_some();
        let w = match room {
            Some(w) => w,
            None => self.allocate(shape, body)?,
        };
        let flags = MemFlagsData::trusted();
        for (((r, v), slot), t) in args.iter().zip(vals).zip(slots).zip(tys) {
            if inline(slot.kind) {
                let to = self.b.ins().iadd_imm_s(w, place_at(slot.at));
                self.copy_to(*r, to, true)?;
                if kept {
                    self.hold_copy(dst, slot.at - HEADER as u32, *r)?;
                }
                continue;
            }
            let v = match v {
                Some(v) => v,
                None => self.get(*r)?,
            };
            let at = self.b.ins().iadd_imm_s(w, i64::from(slot.at));
            match number(slot.kind) {
                Some(kind) => {
                    self.save_kind(at, v, kind, *t);
                    if kept {
                        let v = self.fit(v, *t);
                        self.held.hold(dst, slot.at, v);
                    }
                }
                None => {
                    self.b.ins().store(flags, v, at, 0);
                    if kept {
                        self.held.hold(dst, slot.at, v);
                    }
                }
            }
        }
        self.known.insert(w);
        self.set(dst, w)
    }

    // A new object: the next free cell of its size, or `qx_object_new` when the run is used up.
    pub fn allocate(&mut self, shape: u32, body: usize) -> Result<cl::Value, String> {
        let flags = MemFlagsData::trusted();
        let inline = self.traces.is_some_and(|t| t.inline);
        let ptr = self.config.pointer_type();
        let (slow, done) = (self.b.create_block(), self.b.create_block());
        self.b.append_block_param(done, types::I64);
        match Heap::cell(body).filter(|_| inline) {
            Some((at, step)) => {
                self.b.set_cold_block(slow);
                let sizes = self.b.ins().load(types::I64, flags, self.ctx, SIZES);
                let cur = self.b.ins().load(types::I64, flags, sizes, at as i32);
                let end = self.b.ins().load(types::I64, flags, sizes, at as i32 + 8);
                let fast = self.b.create_block();
                let used = self.b.ins().icmp(IntCC::Equal, cur, end);
                self.b.ins().brif(used, slow, &[], fast, &[]);
                self.b.switch_to_block(fast);
                let next = self.b.ins().iadd_imm_s(cur, step as i64);
                self.b.ins().store(flags, next, sizes, at as i32);
                let header = self.b.ins().iconst(types::I64, i64::from(shape));
                self.b.ins().store(flags, header, cur, 0);
                self.b.ins().jump(done, &[cl::BlockArg::Value(cur)]);
            }
            None => {
                self.b.ins().jump(slow, &[]);
            }
        }
        self.b.switch_to_block(slow);
        let shape = self.b.ins().iconst(types::I32, i64::from(shape));
        let body = self.b.ins().iconst(ptr, body as i64);
        let call = self.b.ins().call(self.new, &[self.ctx, shape, body]);
        let w = self.b.inst_results(call)[0];
        self.b.ins().jump(done, &[cl::BlockArg::Value(w)]);
        self.b.switch_to_block(done);
        Ok(self.b.block_params(done)[0])
    }

    /// `dyn_call`: the shape of the receiver picks the method.
    pub fn object_call(
        &mut self,
        cands: &[(Ty, FuncId)],
        dst: u32,
        args: &[u32],
        span: Span,
    ) -> Result<(), String> {
        let recv = self.get(args[0])?;
        let null = self.b.ins().icmp_imm_s(IntCC::Equal, recv, 0);
        self.fail_if(null, internal(span));
        let shape = self.header(recv, 0);
        let vals = self.enter_call(args, span)?;
        self.store_budget();
        let (merge, missing) = (self.b.create_block(), self.b.create_block());
        self.b.append_block_param(merge, types::I8);
        self.b.set_cold_block(missing);
        let mut switch = cranelift_frontend::Switch::new();
        let mut branches = Vec::with_capacity(cands.len());
        for (ty, func) in cands {
            let blk = self.b.create_block();
            branches.push((blk, *func));
            let mut tag = 0;
            while let Some(o) = match ty {
                Ty::Struct(id) if tag == 0 => self.shapes()?.object(*id),
                Ty::Enum(id) => self.shapes()?.variant(*id, tag),
                _ => None,
            } {
                switch.set_entry(u128::from(o.shape), blk);
                tag += 1;
            }
        }
        switch.emit(&mut self.b, shape, missing);
        for (blk, func) in branches {
            self.b.switch_to_block(blk);
            let callee = *self.callees.get(&func).ok_or("callee not declared")?;
            let c = self.b.ins().call(callee, &vals);
            let st = self.b.inst_results(c)[0];
            self.b.ins().jump(merge, &[cl::BlockArg::Value(st)]);
        }
        self.b.switch_to_block(missing);
        self.fail_here(internal(span));
        self.b.switch_to_block(merge);
        let st = self.b.block_params(merge)[0];
        self.leave_call(st, dst)
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static FOUND: Cell<u32> = const { Cell::new(0) };
    }

    const MARK: u64 = 0x5EED_0000_1234_0000;

    extern "C" fn look() {
        let here = 0u64;
        // A little above this frame: what is there is not looked for.
        let top = std::ptr::from_ref(&here).addr() + 64;
        stack_words(top & !7, &mut |words| {
            let mut found = 0;
            for w in words {
                if w & !0xf == MARK {
                    found |= 1u32 << (w & 0xf);
                }
            }
            FOUND.set(found);
        });
    }

    // References that native code keeps only in registers its helpers preserve are seen.
    #[test]
    fn preserved_registers_are_looked_at() {
        // SAFETY: calls `look` with an aligned stack; every register it changes is listed, and
        // `rbx`, which cannot be, is put back.
        unsafe {
            std::arch::asm!(
                "push rbx",
                "mov rbx, rsp",
                "and rsp, -16",
                "sub rsp, 32",
                "mov r12, {mark}",
                "lea r13, [r12 + 1]",
                "lea r14, [r12 + 2]",
                "lea r15, [r12 + 3]",
                "call {look}",
                "mov rsp, rbx",
                "pop rbx",
                mark = const MARK,
                look = sym look,
                out("r12") _,
                out("r13") _,
                out("r14") _,
                out("r15") _,
                clobber_abi("C"),
            );
        }
        assert_eq!(FOUND.get(), 0b1111);
    }
}
