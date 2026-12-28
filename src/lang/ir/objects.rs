// The traced heap under the IR interpreter (docs/design/heap.md). Registers
// and variables hold every reference as `Value::Obj`: structs, enums, arrays and texts are objects
// of the heap, as are `List`s, `Map`s and `Json` values (objects/), and a `Random` is an object
// that owns the value the other engines use. Texts and `Json` values go through the same `Machine`
// functions as those of the other engines, which say what they made (`Made`, `json::Got`), so
// steps, limits and errors are the same. `Objects::export` turns objects into values of the other
// engines, `Objects::import` turns those into objects.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use super::super::array::ArrayData;
use super::super::ast::{BinOp, FmtPiece, Ty, TyId};
use super::super::diag::{Code, Diagnostic, Span};
use super::super::features::HeapMode;
use super::super::heap::shapes::{
    Kind, Object, Shapes, Slot, HOST, JSON_ARRAY, JSON_DOUBLE, JSON_INT, JSON_OBJECT, JSON_TEXT,
    JSON_WORD, LIST, MAP, TEXT,
};
use super::super::heap::{Heap, Host, Part, Ref, ShapeId, Words, GRAIN, HEADER};
use super::super::interp::{OutPiece, Value};
use super::super::json::json_ty;
use super::super::machine::{self, checked_index, internal, Machine, Made, R};
use super::super::msg;
use super::super::native;
use super::super::pure::Arg;
use super::super::record::{EnumVal, Layouts, StructVal};
use super::super::stdlib::HostValue;
use super::exec::{int_of, Frame};
use super::{places, Inst, IrTy, Module, Reg};

mod json;
pub mod list;
pub mod map;

// Bytes allocated before the first collection, and the fewest between two.
const LEAST: usize = 4 << 20;
const EMPTY: usize = 128;
const WORDS: usize = EMPTY + 1;

// The Rust value of a `HOST` object: a `Value::Native`.
struct Owned(Value);

impl Host for Owned {
    // A `Random` holds no objects.
    fn trace(&self, _see: &mut dyn FnMut(Ref)) {}

    fn value(&self) -> Option<&Value> {
        Some(&self.0)
    }
}

/// The heap of one run.
pub struct Objects {
    heap: Heap,
    shapes: Shapes,
    mode: HeapMode,
    // The objects of string literals, by the address of the module's text.
    literals: HashMap<*const u8, Ref>,
    // The texts of one byte or none, 0 until used: `short[c]` for the ASCII character `c`, then "",
    // then `null`, `false` and `true` of `Json`.
    short: Box<[u64; WORDS + 3]>,
    // The `List` and `Map` types met so far.
    types: Vec<list::Held>,
    type_ids: HashMap<Ty, u32>,
    // The types `Json` and `Option<Json>`.
    json: Ty,
    json_opt: Ty,
    // What the hashes of this run begin with.
    seed: [u64; 2],
    // Safe points passed (tests).
    points: u64,
}

impl Objects {
    /// `None` if a type of the program cannot be an object.
    pub fn new(module: &Module, mode: HeapMode, flat: bool) -> Option<Objects> {
        let (mut shapes, refs) = Shapes::of(&module.layouts, flat)?;
        if flat {
            shapes.hold_in_lists(places::in_lists(module));
        }
        let mut heap = Heap::new(refs, LEAST, mode == HeapMode::Always);
        if mode == HeapMode::Busy {
            heap.poison();
        }
        Some(Objects {
            heap,
            shapes,
            mode,
            literals: HashMap::new(),
            short: Box::new([0; WORDS + 3]),
            types: Vec::new(),
            type_ids: HashMap::new(),
            json: json_ty(),
            json_opt: native::option_of(json_ty()),
            seed: [seed(), seed() | 1],
            points: 0,
        })
    }

    /// For native code, which reads, makes and marks objects itself.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn heap(&mut self) -> &mut Heap {
        &mut self.heap
    }

    /// How many collections have begun. What was live at one count stays until the next.
    pub fn cycles(&self) -> u64 {
        self.heap.stats.cycles
    }

    /// Whether `safe_point` has something to do.
    #[inline]
    pub fn due(&self) -> bool {
        self.mode != HeapMode::On || self.heap.due()
    }

    /// A safe point: every reference is in one of `frames` or among the `words` of a native stack.
    pub fn safe_point<'f>(&mut self, frames: impl Iterator<Item = &'f Frame>, words: Words) {
        match self.mode {
            HeapMode::Off | HeapMode::On | HeapMode::Busy => {}
            HeapMode::Always => {
                self.points += 1;
                // Ever less often, or programs with a million objects would take hours.
                if self.points > 2000 && !self.points.is_multiple_of(97 + self.points / 256) {
                    return;
                }
            }
        }
        let mut frames = Some(frames);
        let (literals, short) = (&self.literals, &self.short);
        let mut roots = |see: &mut dyn FnMut(Ref)| {
            for f in frames.take().into_iter().flatten() {
                for v in f.slots.iter().chain(&f.regs) {
                    match v {
                        Value::Obj(r) => see(*r),
                        Value::Part(p) => see(p.owner),
                        _ => {}
                    }
                }
            }
            literals.values().for_each(|r| see(*r));
            short.iter().filter(|r| **r != 0).for_each(|r| see(Ref(*r)));
        };
        if self.mode == HeapMode::Busy {
            self.heap.creep(&mut roots, words);
        } else {
            self.heap.collect(&mut roots, words);
        }
    }

    /// Runs an instruction that reads or makes a reference; `None` if `i` does neither. `formats`
    /// are those of its function.
    #[inline]
    pub fn inst(
        &mut self,
        m: &mut Machine,
        formats: &[Vec<FmtPiece>],
        i: &Inst,
        get: &impl Fn(Reg) -> Value,
    ) -> Option<R<Option<(Reg, Value)>>> {
        // The commonest first, without the long way through `value`: a field of a whole object.
        match i {
            Inst::GetField {
                dst, recv, index, ..
            } => {
                if let Some((kind, at)) = self.plain_slot(&get(*recv), *index as usize) {
                    // SAFETY: the slot lies in a live object.
                    let v = unsafe { load(kind, at) };
                    return Some(Ok(Some((*dst, v))));
                }
            }
            Inst::SetField {
                base,
                index,
                op,
                value,
                span,
            } => {
                if let Some((kind, at)) = self.plain_slot(&get(*base), *index as usize) {
                    // SAFETY: as above.
                    let done = unsafe { self.store(m, kind, at, *op, get(*value), *span) };
                    return Some(done.map(|_| None));
                }
            }
            _ => {}
        }
        let dst = match i {
            Inst::Str { dst, .. }
            | Inst::StrOp { dst, .. }
            | Inst::Index { dst, .. }
            | Inst::NewArray { dst, .. }
            | Inst::ArrayLit { dst, .. }
            | Inst::NewStruct { dst, .. }
            | Inst::NewEnum { dst, .. }
            | Inst::EnumTag { dst, .. }
            | Inst::EnumField { dst, .. }
            | Inst::GetField { dst, .. }
            | Inst::StrMethod { dst, .. }
            | Inst::NewNative { dst, .. }
            | Inst::NativeMethod { dst, .. }
            | Inst::Len { dst, .. }
            | Inst::As { dst, .. }
            | Inst::Same { dst, .. }
            | Inst::Cast { dst, .. }
            | Inst::DynOp { dst, .. }
            | Inst::StdCall { dst, .. } => Some(*dst),
            Inst::SetField { .. }
            | Inst::SetIndex { .. }
            | Inst::Print { .. }
            | Inst::HostText { .. } => None,
            _ => return None,
        };
        let v = self.value(m, formats, i, get);
        Some(v.map(|v| dst.map(|d| (d, v))))
    }

    // The result of `i`, `Unit` for a store.
    #[inline(never)]
    fn value(
        &mut self,
        m: &mut Machine,
        formats: &[Vec<FmtPiece>],
        i: &Inst,
        get: &impl Fn(Reg) -> Value,
    ) -> R<Value> {
        let all = |regs: &[Reg]| -> Vec<Value> { regs.iter().map(|r| get(*r)).collect() };
        match i {
            Inst::Str { text, span, .. } => {
                m.charge_text(text.len(), *span)?;
                let at = text.as_ptr();
                if let Some(r) = self.literals.get(&at) {
                    return Ok(Value::Obj(*r));
                }
                let r = self.text(text, "", *span)?;
                // Every empty text may have the same address.
                if !text.is_empty() {
                    self.literals.insert(at, r);
                }
                Ok(Value::Obj(r))
            }
            Inst::StrOp { op, a, b, span, .. } => self.text_op(m, *op, &get(*a), &get(*b), *span),
            Inst::DynOp { op, a, b, span, .. } => self.dyn_op(m, *op, get(*a), get(*b), *span),
            Inst::Cast { ty, src, span, .. } => {
                let v = get(*src);
                let v = m.cast_from(self.dyn_type(&v), *ty, self.shallow(v), *span)?;
                self.import(v, *span)
            }
            Inst::Index {
                base, index, span, ..
            } => {
                let i = int_of(get(*index), *span)?;
                let base = get(*base);
                if let Some((kind, len, at)) = self.array(&base) {
                    let k = checked_index(i, len, *span)?;
                    // SAFETY: `k` is below the length of a live array of `kind`.
                    return Ok(unsafe { load(kind, at + k * kind.size()) });
                }
                if let Some((_, len, data, held)) = self.list(&base) {
                    let k = checked_index(i, len, *span)?;
                    // SAFETY: as above.
                    return Ok(unsafe { held.cells.load(data, k) });
                }
                if let Some((owner, len, ty, size)) = self.flat(&base) {
                    let at = checked_index(i, len, *span)? * size;
                    let at = u32::try_from(at).map_err(|_| internal(*span))?;
                    return Ok(Value::Part(Part { owner, at, ty }));
                }
                // `r[i]` of a register.
                machine::index(base, i, *span)
            }
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                span,
            } => {
                let i = int_of(get(*index), *span)?;
                let base = get(*base);
                if let (Some((r, len, ty, size)), None) = (self.flat(&base), op) {
                    let to = r.0 as usize + checked_index(i, len, *span)? * size;
                    m.charge(1, *span)?;
                    // SAFETY: an element of a live array of `ty`.
                    return unsafe { self.assign(ty, to, &get(*value), *span) };
                }
                let (kind, len, at) = self.array(&base).ok_or_else(|| internal(*span))?;
                let k = checked_index(i, len, *span)?;
                // SAFETY: as in `Index`.
                unsafe { self.store(m, kind, at + k * kind.size(), *op, get(*value), *span) }
            }
            Inst::GetField {
                recv, index, span, ..
            }
            | Inst::EnumField {
                src: recv,
                index,
                span,
                ..
            } => {
                let v = get(*recv);
                let (base, slot) = self.slot(&v, *index as usize, *span)?;
                if slot.kind == Kind::Inline {
                    return self.part(&v, *index as usize, *span);
                }
                // SAFETY: the slot lies in a live object.
                Ok(unsafe { load(slot.kind, base + slot.at as usize) })
            }
            Inst::SetField {
                base,
                index,
                op,
                value,
                span,
            } => {
                let v = get(*base);
                let (base, slot) = self.slot(&v, *index as usize, *span)?;
                let at = base + slot.at as usize;
                if slot.kind == Kind::Inline {
                    let Value::Part(p) = self.part(&v, *index as usize, *span)? else {
                        return Err(internal(*span));
                    };
                    if op.is_some() {
                        return Err(internal(*span));
                    }
                    m.charge(1, *span)?;
                    // SAFETY: a struct of type `p.ty` lies there.
                    return unsafe { self.assign(p.ty, at - HEADER, &get(*value), *span) };
                }
                // SAFETY: as in `GetField`.
                unsafe { self.store(m, slot.kind, at, *op, get(*value), *span) }
            }
            Inst::NewArray { ty, dims, span, .. } => {
                let dims = all(dims)
                    .into_iter()
                    .map(|v| int_of(v, *span))
                    .collect::<R<Vec<i64>>>()?;
                Machine::check_lens(&dims, *span)?;
                self.build(m, *ty, &dims, *span)
            }
            Inst::ArrayLit {
                ty, elems, span, ..
            } => {
                let elem = ty.elem().ok_or_else(|| internal(*span))?;
                m.charge_elems(elems.len(), elem, *span)?;
                self.array_of(elem, all(elems), *span)
            }
            Inst::NewStruct { ty, args, span, .. } => {
                m.charge_struct(args.len(), *span)?;
                let vals = args.iter().map(|r| get(*r));
                self.object(*ty, 0, vals, *span)
            }
            Inst::NewEnum {
                ty,
                tag,
                args,
                span,
                ..
            } => {
                m.charge_struct(args.len(), *span)?;
                self.object(*ty, *tag, args.iter().map(|r| get(*r)), *span)
            }
            Inst::EnumTag { src, span, .. } => match self.type_of(&get(*src)) {
                Some((Ty::Enum(_), tag)) => Ok(Value::Int(i64::from(tag))),
                _ => Err(internal(*span)),
            },
            Inst::StrMethod {
                name,
                recv,
                args,
                span,
                ..
            } => {
                let recv = get(*recv);
                let s = as_text(&recv).ok_or_else(|| internal(*span))?;
                let arg = |i: usize| args.get(i).map_or(Arg::Other, |r| self.text_arg(&get(*r)));
                let args = [arg(0), arg(1)];
                let made = m.text_method(name, s, &args, *span)?;
                self.object_of(m, made, *span)
            }
            Inst::NewNative { ty, args, span, .. } => {
                match native::kind(*ty) {
                    Some(("List", _)) => {
                        m.charge(1, *span)?;
                        return Ok(Value::Obj(self.new_list(*ty, *span)?));
                    }
                    Some(("Map", _)) => {
                        m.charge(1, *span)?;
                        return Ok(Value::Obj(self.new_map(*ty, *span)?));
                    }
                    Some(("Json", _)) => {
                        m.charge(1, *span)?;
                        return Ok(Value::Obj(self.json_word(0)));
                    }
                    _ => {}
                }
                let v = m.new_native(*ty, all(args), *span)?;
                self.import(v, *span)
            }
            Inst::NativeMethod {
                name,
                recv,
                args,
                span,
                ..
            } => {
                let (recv, mut args) = (get(*recv), all(args));
                let held = match recv {
                    Value::Obj(r) => self.held_of(r).map(|h| h.cells.kind),
                    _ => None,
                };
                // The value, always last, is copied into such an array.
                let last = args.len().saturating_sub(1);
                let within = |i: usize| held == Some(Kind::Inline) && i == last;
                for (i, v) in args.iter_mut().enumerate() {
                    if let (Value::Part(p), false) = (&*v, within(i)) {
                        *v = enclosed(&mut self.heap, &self.shapes, *p, *span)?;
                    }
                }
                self.native_method(m, name, recv, args, *span)
            }
            Inst::Len { src, span, .. } => {
                let v = get(*src);
                let list = || self.list(&v).map(|(_, len, _, _)| len);
                let flat = || self.flat(&v).map(|(_, len, _, _)| len);
                let len = self.array(&v).map(|(_, len, _)| len);
                if let Some(len) = len.or_else(list).or_else(flat) {
                    return Ok(Value::Int(len as i64));
                }
                match as_text(&v) {
                    Some(s) => {
                        let made = m.text_method("length", s, &[], *span)?;
                        self.object_of(m, made, *span)
                    }
                    None => m.len(self.shallow(v), *span),
                }
            }
            Inst::As { src, ty, .. } => {
                let v = get(*src);
                let yes = self
                    .type_of(&v)
                    .is_some_and(|(t, _)| m.layouts().is_type(t, *ty));
                Ok(if yes { v } else { Value::Unit })
            }
            Inst::Same { op, a, b, .. } => {
                let (a, b) = (get(*a), get(*b));
                let (Value::Obj(x), Value::Obj(y)) = (&a, &b) else {
                    return Ok(machine::same(*op, &a, &b));
                };
                if x == y {
                    return Ok(Value::Bool(*op == BinOp::Same));
                }
                if let (Some(s), Some(t)) = (as_text(&a), as_text(&b)) {
                    return Ok(Value::Bool((s == t) == (*op == BinOp::Same)));
                }
                if self.owned(*x).is_some() {
                    return Ok(machine::same(*op, &self.shallow(a), &self.shallow(b)));
                }
                // SAFETY: registers hold live objects.
                let (s, t) = unsafe { (Heap::header(*x).0, Heap::header(*y).0) };
                let empty = |(ty, _, o): (Ty, u32, &Object)| {
                    matches!(ty, Ty::Enum(_)) && o.slots.is_empty()
                };
                let same = s == t && self.shapes.of_shape(s).is_some_and(empty);
                Ok(Value::Bool(same == (*op == BinOp::Same)))
            }
            Inst::Print { fmt, args, span } => {
                let mut args = args.iter().map(|r| get(*r));
                let mut next = || {
                    let v = args.next();
                    match v.as_ref().and_then(as_text) {
                        Some(s) => Ok(OutPiece::Text(s.to_string())),
                        None => machine::out_piece(v.as_ref(), *span),
                    }
                };
                m.print_with(&formats[*fmt as usize], &mut next, *span)
            }
            Inst::HostText { src, span } => {
                if let Some(s) = as_text(&get(*src)) {
                    m.charge_text(s.len(), *span)?;
                }
                Ok(Value::Unit)
            }
            Inst::StdCall {
                name, args, span, ..
            } => {
                let host = name.strip_prefix("std.").and_then(|n| n.split_once('.'));
                let (module, function) = host.ok_or_else(|| internal(*span))?;
                if module != "json" {
                    let vals = args.iter().map(|(a, _)| {
                        let v = get(*a);
                        match as_text(&v) {
                            Some(s) => Ok(HostValue::Str(s.to_string())),
                            None => machine::host_value(v, *span),
                        }
                    });
                    let made = m.std_host(module, function, vals.collect::<R<_>>()?, *span)?;
                    return self.object_of(m, made, *span);
                }
                let vals: Vec<Value> = args.iter().map(|(a, _)| get(*a)).collect();
                self.json_fn(m, function, &vals, *span)
            }
            _ => Err(internal(Span::default())),
        }
    }

    /// The run-time type of a struct or enum value.
    pub fn dyn_type(&self, v: &Value) -> Option<Ty> {
        self.type_of(v).map(|(t, _)| t)
    }

    fn dyn_op(&mut self, m: &mut Machine, op: BinOp, l: Value, r: Value, at: Span) -> R<Value> {
        if as_text(&l).is_some() || as_text(&r).is_some() {
            self.text_op(m, op, &l, &r, at)
        } else {
            machine::binary(op, l, r, at)
        }
    }

    // `op` of two values of which one is a text at least.
    fn text_op(&mut self, m: &mut Machine, op: BinOp, l: &Value, r: &Value, at: Span) -> R<Value> {
        // Joining two texts, the commonest, needs nothing between them and the new object.
        if let (BinOp::Add, Some(a), Some(b)) = (op, as_text(l), as_text(r)) {
            m.charge_text(a.len() + b.len(), at)?;
            return Ok(Value::Obj(self.text(a, b, at)?));
        }
        let text = |v| match as_text(v) {
            Some(s) => Ok(Cow::Borrowed(s)),
            None => machine::concat_text(v, at),
        };
        let made = m.text_binary(op, text(l)?, text(r)?, at)?;
        self.object_of(m, made, at)
    }

    fn text_arg(&self, v: &Value) -> Arg<'static> {
        match v {
            Value::Int(n) => Arg::Int(*n),
            _ => match (as_text(v), self.array(v)) {
                (Some(s), _) => Arg::Text(s),
                (None, Some((Kind::Ref, len, at))) => {
                    // SAFETY: the elements of a live array of references.
                    let part = |i| unsafe { load(Kind::Ref, at + 8 * i) };
                    Arg::Texts((0..len).filter_map(|i| as_text(&part(i))).collect())
                }
                _ => Arg::Other,
            },
        }
    }

    // `made` as an object of the heap, like `Machine::value_of`.
    fn object_of(&mut self, m: &mut Machine, made: Made, span: Span) -> R<Value> {
        let (ty, tag, v) = match made {
            Made::Plain(v) => return Ok(v),
            Made::Text(s) => return Ok(Value::Obj(self.text(&s, "", span)?)),
            Made::Both(a, b) => return Ok(Value::Obj(self.text(&a, &b, span)?)),
            Made::Texts(n, parts) => return self.texts(n, parts, span),
            Made::List(parts) => {
                return self.texts(parts.len(), parts.iter().map(|s| &**s), span);
            }
            Made::Maybe(s) => {
                let (ty, tag) = m.text_option(s.is_some(), span)?;
                (ty, tag, s.map(Err))
            }
            Made::Parsed(ty, v) => (ty, m.parsed_tag(ty, v.is_ok(), span)?, Some(v)),
        };
        let v = match v {
            Some(Ok(v)) => Some(v),
            Some(Err(s)) => Some(Value::Obj(self.text(&s, "", span)?)),
            None => None,
        };
        m.charge_struct(v.iter().len(), span)?;
        self.object(ty, tag, v, span)
    }

    // A `String[]` of `n` parts.
    fn texts<'t>(
        &mut self,
        n: usize,
        parts: impl Iterator<Item = &'t str>,
        span: Span,
    ) -> R<Value> {
        let (r, kind) = self.new_array(Ty::String, n, span)?;
        for (i, p) in parts.enumerate().take(n) {
            let v = Value::Obj(self.text(p, "", span)?);
            // SAFETY: `i` is below the length of the array just made.
            unsafe { put(kind, r.0 as usize + HEADER + i * kind.size(), v, span)? };
        }
        Ok(Value::Obj(r))
    }

    // The text `a` followed by `b`.
    fn text(&mut self, a: &str, b: &str, span: Span) -> R<Ref> {
        let n = a.len() + b.len();
        let short = match n {
            0 => Some(EMPTY),
            // One byte of UTF-8 is an ASCII character.
            1 => a.bytes().chain(b.bytes()).next().map(usize::from),
            _ => None,
        };
        if let Some(r) = short.map(|k| self.short[k]).filter(|r| *r != 0) {
            return Ok(Ref(r));
        }
        let r = self.bytes(TEXT, a, b, span)?;
        if let Some(k) = short {
            self.short[k] = r.0;
        }
        Ok(r)
    }

    // An object of the bytes of `a` and `b`.
    fn bytes(&mut self, shape: ShapeId, a: &str, b: &str, span: Span) -> R<Ref> {
        let n = a.len() + b.len();
        let len = u32::try_from(n).map_err(|_| too_long(span))?;
        let r = self.heap.alloc(shape, len, n);
        // SAFETY: the object just made has room for `n` bytes after its header.
        unsafe {
            let to = (r.0 as usize + HEADER) as *mut u8;
            std::ptr::copy_nonoverlapping(a.as_ptr(), to, a.len());
            std::ptr::copy_nonoverlapping(b.as_ptr(), to.add(a.len()), b.len());
        }
        Ok(r)
    }

    fn native_method(
        &mut self,
        m: &mut Machine,
        name: &str,
        recv: Value,
        args: Vec<Value>,
        span: Span,
    ) -> R<Value> {
        let list = self.list_method(m, name, &recv, &args, span);
        let made = list
            .or_else(|| self.json_method(m, name, &recv, &args, span))
            .or_else(|| self.map_method(m, name, &recv, &args, span));
        if let Some(r) = made {
            return r;
        }
        let recv = self.shallow(recv);
        let args = args.into_iter().map(|v| self.export(v)).collect();
        let v = m.native_method(name, recv, args, span)?;
        self.import(v, span)
    }

    // `at = v` or `at op= v`: one step for the store, one more for the operation.
    //
    // SAFETY: `at` is a slot of `kind` in a live object.
    unsafe fn store(
        &mut self,
        m: &mut Machine,
        kind: Kind,
        at: usize,
        op: Option<BinOp>,
        v: Value,
        span: Span,
    ) -> R<Value> {
        m.charge(1, span)?;
        let v = match op {
            None => v,
            Some(op) => {
                m.charge(1, span)?;
                let old = unsafe { load(kind, at) };
                self.dyn_op(m, op, old, v, span)?
            }
        };
        if kind == Kind::Ref {
            self.heap.barrier(unsafe { *(at as *const u64) });
        }
        let mut v = v;
        if let Value::Part(p) = v {
            v = enclosed(&mut self.heap, &self.shapes, p, span)?;
        }
        unsafe { put(kind, at, v, span)? };
        Ok(Value::Unit)
    }

    // The array of structs `v` is: its object, its length, and the type and the size of one.
    fn flat(&self, v: &Value) -> Option<(Ref, usize, TyId, usize)> {
        let Value::Obj(r) = v else { return None };
        // SAFETY: registers hold live objects.
        let (shape, len) = unsafe { Heap::header(*r) };
        let (ty, size) = self.shapes.flat_elem(shape)?;
        Some((*r, len as usize, ty, size))
    }

    // An array of `n` structs of `size` bytes, all zero.
    fn new_flat(&mut self, shape: ShapeId, size: usize, n: usize, span: Span) -> R<Ref> {
        let bytes = n.checked_mul(size).filter(|b| u32::try_from(*b).is_ok());
        let bytes = bytes.ok_or_else(|| too_long(span))?;
        let len = u32::try_from(n).map_err(|_| internal(span))?;
        Ok(self.heap.alloc(shape, len, bytes))
    }

    // The struct that the field `index` of `v` holds itself.
    #[inline(never)]
    fn part(&self, v: &Value, index: usize, span: Span) -> R<Value> {
        let found = match v {
            Value::Obj(r) => {
                // SAFETY: registers hold live objects.
                let shape = unsafe { Heap::header(*r) }.0;
                let o = self.shapes.of_shape(shape).map(|(_, _, o)| o);
                o.and_then(|o| inner(*r, 0, o, index))
            }
            Value::Part(p) => {
                let o = self.shapes.object(p.ty);
                o.and_then(|o| inner(p.owner, p.at, o, index))
            }
            _ => None,
        };
        found.map(Value::Part).ok_or_else(|| internal(span))
    }

    // Copies the fields of the struct `v` over those of the one at `to`.
    //
    // SAFETY: `to` is the base of a struct of type `ty` in a live object.
    unsafe fn assign(&mut self, ty: TyId, to: usize, v: &Value, span: Span) -> R<Value> {
        let o = self.shapes.object(ty).ok_or_else(|| internal(span))?;
        unsafe {
            if self.heap.marking() {
                for at in &o.refs {
                    self.heap.barrier(*((to + *at as usize) as *const u64));
                }
            }
            copy_struct(&self.shapes, ty, to, v, span)?;
        }
        Ok(Value::Unit)
    }

    // `new T[n]...`, like `Machine::new_array`.
    fn build(&mut self, m: &mut Machine, ty: Ty, dims: &[i64], span: Span) -> R<Value> {
        let elem = ty.elem().ok_or_else(|| internal(span))?;
        let Some((&n, rest)) = dims.split_first() else {
            return self.array_of(elem, Vec::new(), span);
        };
        let n = usize::try_from(n).map_err(|_| internal(span))?;
        m.charge_elems(n, elem, span)?;
        if let Some((shape, size)) = self.shapes.flat_array(elem) {
            let r = self.new_flat(shape, size, n, span)?;
            // Structs of numbers and texts begin as copies of the first one. Other fields refer
            // to objects of their own.
            let plain = self.plain(&m.layouts(), elem);
            for i in 0..n {
                // It charges for one.
                let v = m.default_value(elem, span)?;
                let v = match elem {
                    Ty::Struct(ty) if plain && i > 0 => Value::Part(Part {
                        owner: r,
                        at: 0,
                        ty,
                    }),
                    _ => self.import(v, span)?,
                };
                self.fill(elem, r, i * size, &v, span)?;
            }
            return Ok(Value::Obj(r));
        }
        let (r, kind) = self.new_array(elem, n, span)?;
        // Numbers, `false` and `null` are 0.
        if kind != Kind::Ref || matches!(elem, Ty::Opt(_)) {
            return Ok(Value::Obj(r));
        }
        for i in 0..n {
            let v = match elem {
                Ty::Array(_) if !rest.is_empty() => self.build(m, elem, rest, span)?,
                Ty::String => Value::Obj(self.text("", "", span)?),
                _ => {
                    let v = m.default_value(elem, span)?;
                    self.import(v, span)?
                }
            };
            // SAFETY: `i` is below the length of the array just made.
            unsafe { put(kind, r.0 as usize + HEADER + i * kind.size(), v, span)? };
        }
        Ok(Value::Obj(r))
    }

    // Whether the struct type `t` holds only numbers, texts and such structs, in itself.
    fn plain(&self, layouts: &Layouts, t: Ty) -> bool {
        let (Ty::Struct(id), Some(fields)) = (t, layouts.fields(t)) else {
            return false;
        };
        let Some(o) = self.shapes.object(id) else {
            return false;
        };
        o.slots.iter().zip(fields).all(|(s, (_, t))| match s.kind {
            Kind::Ref => *t == Ty::String,
            Kind::Inline => self.plain(layouts, *t),
            _ => true,
        })
    }

    // An array of `n` zeros.
    fn new_array(&mut self, elem: Ty, n: usize, span: Span) -> R<(Ref, Kind)> {
        let kind = Kind::of(elem).ok_or_else(|| internal(span))?;
        let len = u32::try_from(n).map_err(|_| internal(span))?;
        let r = self.heap.alloc(Shapes::array(kind), len, n * kind.size());
        Ok((r, kind))
    }

    // Stores the struct `v` as the one `at` bytes into `r`, an array of structs of type `elem`.
    fn fill(&mut self, elem: Ty, r: Ref, at: usize, v: &Value, span: Span) -> R<()> {
        let Ty::Struct(ty) = elem else {
            return Err(internal(span));
        };
        // SAFETY: the caller stays within the array it made.
        unsafe { self.assign(ty, r.0 as usize + at, v, span)? };
        Ok(())
    }

    fn array_of(&mut self, elem: Ty, vals: Vec<Value>, span: Span) -> R<Value> {
        if let Some((shape, size)) = self.shapes.flat_array(elem) {
            let r = self.new_flat(shape, size, vals.len(), span)?;
            for (i, v) in vals.iter().enumerate() {
                self.fill(elem, r, i * size, v, span)?;
            }
            return Ok(Value::Obj(r));
        }
        let (r, kind) = self.new_array(elem, vals.len(), span)?;
        for (i, v) in vals.into_iter().enumerate() {
            let mut v = v;
            if let Value::Part(p) = v {
                v = enclosed(&mut self.heap, &self.shapes, p, span)?;
            }
            // SAFETY: `i` is below the length of the array just made.
            unsafe { put(kind, r.0 as usize + HEADER + i * kind.size(), v, span)? };
        }
        Ok(Value::Obj(r))
    }

    // A struct, or a variant of an enum, of `vals`.
    fn object(
        &mut self,
        ty: Ty,
        tag: u32,
        vals: impl IntoIterator<Item = Value, IntoIter: ExactSizeIterator>,
        span: Span,
    ) -> R<Value> {
        let vals = vals.into_iter();
        let o = match ty {
            Ty::Struct(id) => self.shapes.object(id),
            Ty::Enum(id) => self.shapes.variant(id, tag),
            _ => None,
        };
        let o = o
            .filter(|o| o.slots.len() == vals.len())
            .ok_or_else(|| internal(span))?;
        let r = self.heap.alloc(o.shape, 0, o.body);
        for (i, (s, v)) in o.slots.iter().zip(vals).enumerate() {
            let mut v = v;
            if s.kind == Kind::Inline {
                let ty = o.within(i).ok_or_else(|| internal(span))?;
                let to = r.0 as usize + s.at as usize - HEADER;
                // SAFETY: the object just made has a struct of type `ty` there.
                unsafe { copy_struct(&self.shapes, ty, to, &v, span)? };
                continue;
            }
            if let Value::Part(p) = v {
                v = enclosed(&mut self.heap, &self.shapes, p, span)?;
            }
            // SAFETY: a slot of the object just made.
            unsafe { put(s.kind, r.0 as usize + s.at as usize, v, span)? };
        }
        Ok(Value::Obj(r))
    }

    fn own(&mut self, v: Value) -> Ref {
        self.heap.alloc_host(HOST, Box::new(Owned(v)), 96)
    }

    // The Rust value `r` owns, if it owns one.
    fn owned(&self, r: Ref) -> Option<&Value> {
        // SAFETY: registers and slots hold live objects, and `HOST` ones own a value.
        unsafe {
            if Heap::header(r).0 != HOST {
                return None;
            }
            Heap::host(r).value()
        }
    }

    // The element kind, the length and the address of the first element of an array.
    fn array(&self, v: &Value) -> Option<(Kind, usize, usize)> {
        let Value::Obj(r) = v else { return None };
        // SAFETY: registers hold live objects.
        let (shape, len) = unsafe { Heap::header(*r) };
        let kind = Shapes::elem(shape)?;
        Some((kind, len as usize, r.0 as usize + HEADER))
    }

    fn type_of(&self, v: &Value) -> Option<(Ty, u32)> {
        if let Value::Part(p) = v {
            return Some((Ty::Struct(p.ty), 0));
        }
        let Value::Obj(r) = v else { return None };
        // SAFETY: registers hold live objects.
        self.shapes.type_of(unsafe { Heap::header(*r) }.0)
    }

    fn slot(&self, v: &Value, index: usize, span: Span) -> R<(usize, Slot)> {
        let r = match v {
            Value::Obj(r) => r,
            Value::Part(p) => {
                let slot = self.shapes.object(p.ty).and_then(|o| o.slots.get(index));
                let base = p.owner.0 as usize + p.at as usize;
                return Ok((base, *slot.ok_or_else(|| internal(span))?));
            }
            _ => return Err(internal(span)),
        };
        // SAFETY: registers hold live objects.
        let shape = unsafe { Heap::header(*r) }.0;
        let slot = self
            .shapes
            .of_shape(shape)
            .and_then(|(_, _, o)| o.slots.get(index));
        Ok((r.0 as usize, *slot.ok_or_else(|| internal(span))?))
    }

    // The kind and the address of field `index` if `v` is a whole object and the field is not a
    // struct inside it. `slot` finds the others and reports what is wrong.
    #[inline]
    fn plain_slot(&self, v: &Value, index: usize) -> Option<(Kind, usize)> {
        let Value::Obj(r) = v else { return None };
        // SAFETY: registers hold live objects.
        let shape = unsafe { Heap::header(*r) }.0;
        let (_, _, o) = self.shapes.of_shape(shape)?;
        let s = o.slots.get(index).filter(|s| s.kind != Kind::Inline)?;
        Some((s.kind, r.0 as usize + s.at as usize))
    }

    // The type of a `List` or `Map`.
    fn held_of(&self, r: Ref) -> Option<&list::Held> {
        // SAFETY: registers and slots hold live objects.
        let (shape, t) = unsafe { Heap::header(r) };
        (shape == LIST || shape == MAP).then(|| &self.types[t as usize])
    }

    // The value a built-in object owns; anything else as it is.
    fn shallow(&self, v: Value) -> Value {
        match &v {
            Value::Obj(r) => self.owned(*r).cloned().unwrap_or(v),
            _ => v,
        }
    }

    // `r` as a value of the other engines, unless it may hold objects.
    fn closed(&self, r: Ref) -> Option<Value> {
        if let Some(s) = as_text(&Value::Obj(r)) {
            return Some(Value::Str(Rc::from(s)));
        }
        if self.is_json(r) {
            return self.json_export(r);
        }
        self.owned(r).cloned()
    }

    /// `v` made of the values of the other engines: a copy, with the same sharing.
    pub fn export(&self, v: Value) -> Value {
        let id = |v: &Value| match v {
            Value::Obj(r) => Some((r.0, None)),
            // An address inside an object, which no object has. The first field of a struct has
            // that of the struct, but not its type.
            Value::Part(p) => Some((p.owner.0 + u64::from(p.at) + HEADER as u64, Some(p.ty))),
            _ => None,
        };
        let Some(root) = id(&v) else { return v };
        if let Value::Obj(r) = v {
            if let Some(v) = self.closed(r) {
                return v;
            }
        }
        // Everything that can be changed is made first and filled last, so it may be in a cycle.
        // Enum values cannot be in one of their own.
        let mut done: HashMap<(u64, Option<TyId>), (Value, Value)> = HashMap::new();
        let mut order = vec![v];
        let mut enums = Vec::new();
        let mut i = 0;
        while let Some(v) = order.get(i).cloned() {
            i += 1;
            let Some(k) = id(&v).filter(|k| !done.contains_key(k)) else {
                continue;
            };
            let r = match &v {
                Value::Obj(r) => Some(*r),
                _ => None,
            };
            if let Some(made) = r.and_then(|r| self.closed(r)) {
                done.insert(k, (v, made));
                continue;
            }
            let shell = match r.and_then(|r| self.held_of(r)) {
                Some(held) => {
                    native::empty(held.ty).map_or(Value::Unit, |n| Value::Native(Rc::new(n)))
                }
                None => match self.type_of(&v) {
                    Some((Ty::Struct(ty), _)) => Value::Struct(Rc::new(StructVal {
                        ty,
                        fields: Default::default(),
                    })),
                    Some(_) => {
                        enums.push(v.clone());
                        Value::Unit
                    }
                    None => Value::Array(Rc::new(self.numbers(&v).into())),
                },
            };
            self.parts(&v, &mut |v| {
                if id(&v).is_some() {
                    order.push(v);
                }
            });
            done.insert(k, (v, shell));
        }
        while let Some(r) = enums.last().cloned() {
            let Some(k) = id(&r) else { break };
            if !matches!(done.get(&k), Some((_, Value::Unit))) {
                enums.pop();
                continue;
            }
            let mut ready = true;
            let mut fields = Vec::new();
            self.parts(&r, &mut |v| {
                let Some(p) = id(&v) else {
                    fields.push(v);
                    return;
                };
                let made = done.get(&p).map_or(Value::Unit, |(_, made)| made.clone());
                if matches!(made, Value::Unit) {
                    ready = false;
                    enums.push(v);
                }
                fields.push(made);
            });
            if let (true, Some((Ty::Enum(ty), tag))) = (ready, self.type_of(&r)) {
                let made = Value::Enum(Rc::new(EnumVal { ty, tag, fields }));
                done.insert(k, (r, made));
            }
        }
        let made = |v: Value| match id(&v) {
            Some(k) => done.get(&k).map_or(Value::Unit, |(_, made)| made.clone()),
            None => v,
        };
        for (r, v) in done.values() {
            match v {
                Value::Struct(s) => {
                    self.parts(r, &mut |v| s.fields.borrow_mut().push(made(v)));
                }
                Value::Array(a) => {
                    if let ArrayData::Other(items) = &mut *a.borrow_mut() {
                        self.parts(r, &mut |v| items.push(made(v)));
                    }
                }
                Value::Native(n) => {
                    let Value::Obj(o) = r else { continue };
                    for (k, v) in self.pairs(*o).unwrap_or_default() {
                        native::fill(n, Some(self.export(k)), made(v));
                    }
                    if self.list(r).is_some() {
                        self.parts(r, &mut |v| native::fill(n, None, made(v)));
                    }
                }
                _ => {}
            }
        }
        done.remove(&root).map_or(Value::Unit, |(_, made)| made)
    }

    // The fields of a struct or enum value, the elements of an array of references, or the values
    // of a `List` or `Map`.
    fn parts(&self, v: &Value, see: &mut dyn FnMut(Value)) {
        // SAFETY: `v` and what it refers to are live, and slots lie in their object.
        unsafe {
            if let Value::Part(p) = v {
                if let Some(o) = self.shapes.object(p.ty) {
                    fields(p.owner, p.at, o, see);
                }
                return;
            }
            let Value::Obj(r) = *v else { return };
            let (shape, len) = Heap::header(r);
            let base = r.0 as usize;
            if let Some((_, _, o)) = self.shapes.of_shape(shape) {
                fields(r, 0, o, see);
            } else if Shapes::elem(shape) == Some(Kind::Ref) {
                for i in 0..len as usize {
                    see(load(Kind::Ref, base + HEADER + 8 * i));
                }
            } else if let Some((owner, len, ty, size)) = self.flat(v) {
                for i in 0..len {
                    let at = (i * size) as u32;
                    see(Value::Part(Part { owner, at, ty }));
                }
            } else if let Some((_, len, data, held)) = self.list(v) {
                for i in 0..len {
                    see(held.cells.load(data, i));
                }
            } else if let Some(pairs) = self.pairs(r) {
                pairs.into_iter().for_each(|(_, v)| see(v));
            }
        }
    }

    // The elements of an array, none if they are references.
    fn numbers(&self, v: &Value) -> ArrayData {
        let Some((kind, len, at)) = self.array(v) else {
            return ArrayData::Other(Vec::new());
        };
        // SAFETY: a live array of `kind`: `len` initialized elements, aligned to their size. A
        // `Bool` byte is only ever written from a `bool`.
        unsafe fn copy<T: Clone>(at: usize, len: usize) -> Vec<T> {
            unsafe { std::slice::from_raw_parts(at as *const T, len) }.to_vec()
        }
        unsafe {
            match kind {
                Kind::I64 => ArrayData::Int(copy(at, len)),
                Kind::I32 => ArrayData::I32(copy(at, len)),
                Kind::I16 => ArrayData::I16(copy(at, len)),
                Kind::I8 => ArrayData::I8(copy(at, len)),
                Kind::F64 => ArrayData::Double(copy(at, len)),
                Kind::F32 => ArrayData::F32(copy(at, len)),
                Kind::Bool => ArrayData::Bool(copy(at, len)),
                Kind::Ref | Kind::Inline => ArrayData::Other(Vec::new()),
            }
        }
    }

    /// `v`, made by a `Machine` method or the caller of the run, as the program holds it. Values
    /// in it that are objects already stay.
    pub fn import(&mut self, v: Value, span: Span) -> R<Value> {
        Ok(match v {
            Value::Str(s) => Value::Obj(self.text(&s, "", span)?),
            Value::Native(n) => match native::type_of(&n) {
                None if matches!(n.obj, native::Obj::Json(_)) => {
                    Value::Obj(self.json_import(&n, span)?)
                }
                None => Value::Obj(self.own(Value::Native(n))),
                Some(ty) => {
                    let list = native::list_items(&n);
                    let r = match list {
                        Some(_) => self.new_list(ty, span)?,
                        None => self.new_map(ty, span)?,
                    };
                    for v in list.unwrap_or_default() {
                        let v = self.import(v, span)?;
                        self.push(r, v, span)?;
                    }
                    for (k, v) in native::map_entries(&n).unwrap_or_default() {
                        let (k, v) = (self.import(k, span)?, self.import(v, span)?);
                        self.put_entry(r, &k, v, span)?;
                    }
                    Value::Obj(r)
                }
            },
            Value::Struct(s) => {
                let vals = s.fields.borrow().clone();
                let vals = self.import_all(vals, span)?;
                self.object(Ty::Struct(s.ty), 0, vals, span)?
            }
            Value::Enum(e) => {
                let vals = self.import_all(e.fields.clone(), span)?;
                self.object(Ty::Enum(e.ty), e.tag, vals, span)?
            }
            Value::Array(a) => {
                let a = a.borrow();
                let elem = match &*a {
                    ArrayData::Int(_) => Ty::Int,
                    ArrayData::Double(_) => Ty::Double,
                    ArrayData::Bool(_) => Ty::Boolean,
                    ArrayData::I32(_) => Ty::I32,
                    ArrayData::I16(_) => Ty::I16,
                    ArrayData::I8(_) => Ty::I8,
                    ArrayData::F32(_) => Ty::F32,
                    // Any type of reference: they are stored alike.
                    ArrayData::Other(_) => Ty::String,
                };
                let vals = (0..a.len()).map(|i| a.get(i)).collect();
                let vals = self.import_all(vals, span)?;
                self.array_of(elem, vals, span)?
            }
            v => v,
        })
    }

    fn import_all(&mut self, vals: Vec<Value>, span: Span) -> R<Vec<Value>> {
        vals.into_iter().map(|v| self.import(v, span)).collect()
    }
}

/// `v` in a register of type `t` as a word of native code: an object's address, 0 for `null`.
/// `None` if `t` does not allow the value, so that native code can trust the types it reads by.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub fn to_word(o: &Objects, layouts: &Layouts, v: Value, t: IrTy) -> Option<u64> {
    let want = match t {
        IrTy::Opt(id) => match Ty::Opt(id).opt() {
            Some(Ty::Error) | None => return matches!(v, Value::Unit).then_some(0),
            Some(_) if matches!(v, Value::Unit) => return Some(0),
            Some(t) => IrTy::of(t),
        },
        t => t,
    };
    let v = match want {
        IrTy::F64 => machine::coerce(v, Ty::Double),
        _ => v,
    };
    Some(match (&v, want) {
        (Value::Int(n), IrTy::I64) => *n as u64,
        (Value::Double(x), IrTy::F64) => x.to_bits(),
        (Value::Bool(b), IrTy::Bool) => u64::from(*b),
        // Its fields are where those of an object at that address would be.
        (Value::Part(p), IrTy::Struct(id)) if p.ty == id => p.owner.0 + u64::from(p.at),
        (Value::Obj(r), _) => {
            let is = |want: Ty| o.dyn_type(&v).is_some_and(|t| layouts.is_type(t, want));
            let ok = match want {
                IrTy::Str => as_text(&v).is_some(),
                IrTy::Native(id) => match o.held_of(*r) {
                    Some(held) => held.ty == Ty::Native(id),
                    None if Ty::Native(id) == o.json => o.is_json(*r),
                    None => o.owned(*r).is_some(),
                },
                IrTy::Array(id) => {
                    let elem = Ty::Array(id).elem();
                    let kind = elem.and_then(Kind::of);
                    match o.flat(&v) {
                        Some((_, _, ty, _)) => elem == Some(Ty::Struct(ty)),
                        None => kind.is_some() && o.array(&v).map(|(k, _, _)| k) == kind,
                    }
                }
                IrTy::Struct(id) => is(Ty::Struct(id)),
                IrTy::Enum(id) => is(Ty::Enum(id)),
                IrTy::Iface(_) => o.dyn_type(&v).is_some(),
                _ => false,
            };
            return ok.then_some(r.0);
        }
        _ => return None,
    })
}

/// The value of the word `w` of a register of type `t`, made by `to_word`.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub fn from_word(w: u64, t: IrTy) -> Value {
    match t {
        IrTy::I64 => Value::Int(w as i64),
        IrTy::F64 => Value::Double(f64::from_bits(w)),
        IrTy::Bool => Value::Bool(w & 0xff != 0),
        IrTy::Unit => Value::Unit,
        _ if w == 0 => Value::Unit,
        _ => Value::Obj(Ref(w)),
    }
}

impl Objects {
    /// Whether a value struct may be a place and not an object.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn has_places(&self) -> bool {
        self.shapes.any_flat()
    }

    /// `from_word` for native code, where the word of a value struct may also be that of a `Part`.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn native_value(&self, w: u64, t: IrTy) -> Value {
        let IrTy::Struct(ty) = t else {
            return from_word(w, t);
        };
        if w == 0 || !self.shapes.is_flat(ty) {
            return from_word(w, t);
        }
        // The bytes from `w` on hold the struct, so `w` is in the object that owns it, or in the
        // frame of a function: only a frame of the interpreter would look for its header.
        let Some(owner) = self.heap.object_at(w) else {
            let owner = Ref(w);
            return Value::Part(Part { owner, at: 0, ty });
        };
        // SAFETY: `object_at` finds live objects.
        let shape = unsafe { Heap::header(owner) }.0;
        if owner.0 == w && self.shapes.type_of(shape) == Some((Ty::Struct(ty), 0)) {
            return Value::Obj(owner);
        }
        let at = (w - owner.0) as u32;
        Value::Part(Part { owner, at, ty })
    }
}

// Not the same in every run, so that nobody can choose keys with equal hashes.
fn seed() -> u64 {
    std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0u8)
}

// What takes more than the 4 GiB or 2^32 elements an object may have.
fn too_long(span: Span) -> Diagnostic {
    let text = msg::step_limit(machine::NO_BUDGET_WORK);
    Diagnostic::new(Code::StepLimit, span, text)
}

// The text `v` is, if it is one. It stays where it is as long as something refers to it, and what
// an instruction reads stays until the next safe point, whatever the instruction allocates.
fn as_text<'a>(v: &Value) -> Option<&'a str> {
    let Value::Obj(r) = v else { return None };
    bytes_of(*r, TEXT)
}

// The text in `r` if that is of `shape`, one of those `Objects::bytes` makes.
fn bytes_of<'a>(r: Ref, want: ShapeId) -> Option<&'a str> {
    // SAFETY: a live object; `Objects::bytes` wrote as many bytes of UTF-8 as its header says.
    unsafe {
        let (shape, len) = Heap::header(r);
        let at = (r.0 as usize + HEADER) as *const u8;
        let bytes = || std::slice::from_raw_parts(at, len as usize);
        (shape == want).then(|| std::str::from_utf8_unchecked(bytes()))
    }
}

/// Whether `v` is a reference of the other engines, which no register may hold here.
pub fn foreign(v: &Value) -> bool {
    matches!(
        v,
        Value::Str(_) | Value::Array(_) | Value::Struct(_) | Value::Enum(_) | Value::Native(_)
    )
}

// A copy of `p` as an object of its own: objects hold no address inside another.
#[cold]
#[inline(never)]
fn enclosed(heap: &mut Heap, shapes: &Shapes, p: Part, span: Span) -> R<Value> {
    let o = shapes.object(p.ty).ok_or_else(|| internal(span))?;
    let r = heap.alloc(o.shape, 0, o.body);
    let from = p.owner.0 as usize + p.at as usize + HEADER;
    // SAFETY: both have the fields of `o`, and the new object is another one.
    unsafe {
        let to = (r.0 as usize + HEADER) as *mut u8;
        std::ptr::copy_nonoverlapping(from as *const u8, to, o.body);
    }
    Ok(Value::Obj(r))
}

// The struct that the field `i` of the `o` at `at` bytes in `owner` holds itself.
fn inner(owner: Ref, at: u32, o: &Object, i: usize) -> Option<Part> {
    Some(Part {
        owner,
        at: at + (o.slots.get(i)?.at - HEADER as u32),
        ty: o.within(i)?,
    })
}

// SAFETY: `owner` is live and an `o` lies `at` bytes after it.
unsafe fn fields(owner: Ref, at: u32, o: &Object, see: &mut dyn FnMut(Value)) {
    for (i, s) in o.slots.iter().enumerate() {
        see(match s.kind {
            Kind::Inline => inner(owner, at, o, i).map_or(Value::Unit, Value::Part),
            kind => unsafe { load(kind, (owner.0 + u64::from(at) + u64::from(s.at)) as usize) },
        });
    }
}

// Copies the fields of the struct `v` to where one of type `ty` lies or will lie, at `to`.
//
// SAFETY: there is room for its fields in a live object, and `Heap::barrier` knows of the
// references there.
unsafe fn copy_struct(shapes: &Shapes, ty: TyId, to: usize, v: &Value, span: Span) -> R<()> {
    let from = match v {
        // SAFETY: registers hold live objects.
        Value::Obj(r)
            if shapes.type_of(unsafe { Heap::header(*r) }.0) == Some((Ty::Struct(ty), 0)) =>
        {
            r.0 as usize
        }
        Value::Part(p) if p.ty == ty => p.owner.0 as usize + p.at as usize,
        _ => return Err(internal(span)),
    };
    let o = shapes.object(ty).ok_or_else(|| internal(span))?;
    // The same struct may be stored where it is.
    let (from, to) = (from + HEADER, to + HEADER);
    unsafe { std::ptr::copy(from as *const u8, to as *mut u8, o.body) };
    Ok(())
}

// SAFETY: `at` is a slot of `kind` in a live object, aligned to its size.
unsafe fn load(kind: Kind, at: usize) -> Value {
    unsafe {
        match kind {
            Kind::I64 => Value::Int(*(at as *const i64)),
            Kind::I32 => Value::Int(i64::from(*(at as *const i32))),
            Kind::I16 => Value::Int(i64::from(*(at as *const i16))),
            Kind::I8 => Value::Int(i64::from(*(at as *const i8))),
            Kind::F64 => Value::Double(*(at as *const f64)),
            Kind::F32 => Value::Double(f64::from(*(at as *const f32))),
            Kind::Bool => Value::Bool(*(at as *const u8) != 0),
            Kind::Ref => match *(at as *const u64) {
                0 => Value::Unit,
                r => Value::Obj(Ref(r)),
            },
            // `Objects::part` answers for it.
            Kind::Inline => Value::Unit,
        }
    }
}

// Stores `v`, widened or cut to `kind` like `machine::coerce`. A caller that overwrites a
// reference has called `Heap::barrier`.
//
// SAFETY: as for `load`.
unsafe fn put(kind: Kind, at: usize, v: Value, span: Span) -> R<()> {
    unsafe {
        match (kind, v) {
            (Kind::I64, Value::Int(n)) => *(at as *mut i64) = n,
            (Kind::I32, Value::Int(n)) => *(at as *mut i32) = n as i32,
            (Kind::I16, Value::Int(n)) => *(at as *mut i16) = n as i16,
            (Kind::I8, Value::Int(n)) => *(at as *mut i8) = n as i8,
            (Kind::F64, Value::Double(x)) => *(at as *mut f64) = x,
            (Kind::F64, Value::Int(n)) => *(at as *mut f64) = n as f64,
            (Kind::F32, Value::Double(x)) => *(at as *mut f32) = x as f32,
            (Kind::F32, Value::Int(n)) => *(at as *mut f32) = n as f32,
            (Kind::Bool, Value::Bool(b)) => *(at as *mut u8) = u8::from(b),
            (Kind::Ref, Value::Obj(r)) => *(at as *mut u64) = r.0,
            (Kind::Ref, Value::Unit) => *(at as *mut u64) = 0,
            _ => return Err(internal(span)),
        }
    }
    Ok(())
}

// What the last heap of this thread did.
#[cfg(test)]
thread_local! {
    pub static STATS: std::cell::Cell<super::super::heap::Stats> = Default::default();
}

#[cfg(test)]
impl Drop for Objects {
    fn drop(&mut self) {
        STATS.with(|s| s.set(self.heap.stats));
    }
}
