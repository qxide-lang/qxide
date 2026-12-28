// `List` in the traced heap: an object of the length and the address of an array of the elements,
// which has room for more. The order of steps and errors is that of src/lang/native.rs.

use super::super::super::native::{option_of, ELEM_BYTES};
use super::*;

/// Where a `LIST` has its length and the address of its elements.
pub const LEN: usize = HEADER;
pub const DATA: usize = HEADER + 8;

/// A `List` or `Map` type of the program. The header of an object says which: `Objects::types`.
pub struct Held {
    pub ty: Ty,
    pub elem: Ty,
    pub cells: Cells,
    // Of a `Map`.
    pub key: Ty,
    pub keys: Cells,
    // What `get`, `pop` and `remove` return.
    pub opt: Ty,
}

/// How the array of a `List` or `Map` holds its elements.
#[derive(Clone, Copy)]
pub struct Cells {
    pub kind: Kind,
    // The bytes of one.
    pub size: usize,
    // Of the array.
    shape: ShapeId,
    // Of `Kind::Inline`: the array holds these structs themselves.
    within: Option<TyId>,
}

impl Cells {
    pub fn of(kind: Kind) -> Cells {
        Cells {
            kind,
            size: kind.size(),
            shape: Shapes::array(kind),
            within: None,
        }
    }

    /// The element `i` of those that begin at `data`. A struct in the array is a place, which
    /// src/lang/ir/places.rs showed not to be used after the list changes.
    ///
    /// SAFETY: a live array has more than `i` such elements there.
    #[inline]
    pub unsafe fn load(&self, data: usize, i: usize) -> Value {
        match self.within {
            Some(ty) => Value::Part(Part {
                owner: Ref((data - HEADER) as u64),
                at: (i * self.size) as u32,
                ty,
            }),
            None => unsafe { load(self.kind, data + i * self.size) },
        }
    }
}

// An array of references is followed `CHUNK` elements at a time (src/lang/heap), so one that moves
// within it may go from what is still to be seen to what was. Whatever is overwritten is shown to
// the barrier, not only what leaves.
//
// SAFETY of the functions below: `r` is a live `LIST`.
impl Objects {
    pub(super) fn held(&mut self, ty: Ty, span: Span) -> R<u32> {
        if let Some(i) = self.type_ids.get(&ty) {
            return Ok(*i);
        }
        let (key, elem) = match native::kind(ty).map(|(_, args)| args).as_deref() {
            Some([elem]) => (Ty::Int, *elem),
            Some([key, elem]) => (*key, *elem),
            _ => return Err(internal(span)),
        };
        let cells = |t| self.cells(t).ok_or_else(|| internal(span));
        let (cells, keys) = (cells(elem)?, Kind::of(key).map(Cells::of));
        let i = self.types.len() as u32;
        self.types.push(Held {
            ty,
            elem,
            cells,
            key,
            keys: keys.ok_or_else(|| internal(span))?,
            opt: option_of(elem),
        });
        self.type_ids.insert(ty, i);
        Ok(i)
    }

    // The elements of a `List` of `t`.
    fn cells(&self, t: Ty) -> Option<Cells> {
        match (t, self.shapes.listed(t)) {
            (Ty::Struct(ty), Some((shape, size))) => Some(Cells {
                kind: Kind::Inline,
                size,
                shape,
                within: Some(ty),
            }),
            _ => Kind::of(t).map(Cells::of),
        }
    }

    // `v`, or an object of its own if it is a place.
    #[inline]
    pub(super) fn apart(&mut self, v: Value, span: Span) -> R<Value> {
        match v {
            Value::Part(p) => enclosed(&mut self.heap, &self.shapes, p, span),
            v => Ok(v),
        }
    }

    // Stores `v` as the element `i` of those at `data`. What was there was shown to `leave`.
    #[inline]
    pub(super) unsafe fn put_cell(
        &mut self,
        cells: Cells,
        data: usize,
        i: usize,
        v: Value,
        span: Span,
    ) -> R<()> {
        let at = data + i * cells.size;
        if let Some(ty) = cells.within {
            return unsafe { copy_struct(&self.shapes, ty, at - HEADER, &v, span) };
        }
        let v = self.apart(v, span)?;
        unsafe { put(cells.kind, at, v, span) }
    }

    pub(super) fn new_list(&mut self, ty: Ty, span: Span) -> R<Ref> {
        let t = self.held(ty, span)?;
        Ok(self.heap.alloc(LIST, t, 16))
    }

    /// The list `v` is: its object, its length, the address of its elements and its type.
    pub(super) fn list(&self, v: &Value) -> Option<(Ref, usize, usize, &Held)> {
        let Value::Obj(r) = v else { return None };
        // SAFETY: registers hold live objects.
        unsafe {
            let (shape, t) = Heap::header(*r);
            (shape == LIST).then(|| {
                let word = |at| *((r.0 as usize + at) as *const usize);
                (*r, word(LEN), word(DATA) + HEADER, &self.types[t as usize])
            })
        }
    }

    // Shows the barrier the references in `n` elements from `at` on that are about to be
    // overwritten.
    pub(super) unsafe fn leave(&mut self, cells: Cells, at: usize, n: usize) {
        if !self.heap.marking() {
            return;
        }
        let first = [HEADER as u32];
        let refs = match cells.within {
            Some(ty) => self.shapes.object(ty).map_or(&[][..], |o| &o.refs),
            None if cells.kind == Kind::Ref => &first[..],
            None => return,
        };
        for i in 0..n {
            for r in refs {
                let at = at - HEADER + i * cells.size + *r as usize;
                self.heap.barrier(unsafe { *(at as *const u64) });
            }
        }
    }

    // An array like the one at `old` (0 for none) with room for more, holding its first `n`
    // elements.
    pub(super) unsafe fn grown(&mut self, cells: Cells, old: u64, n: usize, span: Span) -> R<Ref> {
        let size = cells.size;
        let held = if old == 0 {
            GRAIN
        } else {
            HEADER + unsafe { Heap::header(Ref(old)) }.1 as usize * size
        };
        // Twice the bytes, header included: a cell is used to its end.
        let room = (2 * held.next_multiple_of(GRAIN) - HEADER) / size;
        // Structs may be larger than the first array.
        let room = room.max(n + 1);
        let len = u32::try_from(room).map_err(|_| too_long(span))?;
        if cells.within.is_some() && u32::try_from(room * size).is_err() {
            return Err(too_long(span));
        }
        let new = self.heap.alloc(cells.shape, len, room * size);
        if old != 0 {
            // SAFETY: `n` is at most the length of the old array, and the new one is longer.
            unsafe {
                let (from, to) = (old as usize + HEADER, new.0 as usize + HEADER);
                std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, n * size);
            }
        }
        Ok(new)
    }

    // Puts `new` where the address of an array is that nothing else refers to but, if it holds
    // structs itself, registers that are not read any more. Those would still be marked from.
    pub(super) unsafe fn swap_array(&mut self, at: usize, new: u64) {
        unsafe {
            let old = *(at as *const u64);
            self.heap.barrier(old);
            *(at as *mut u64) = new;
            if old != 0 && self.shapes.flat_elem(Heap::header(Ref(old)).0).is_none() {
                self.heap.give_up(Ref(old));
            }
        }
    }

    // Room for one more than `len` elements in the array whose address is at `at`: the address of
    // the first.
    pub(super) unsafe fn room(
        &mut self,
        at: usize,
        cells: Cells,
        len: usize,
        span: Span,
    ) -> R<usize> {
        unsafe {
            let data = *(at as *const u64);
            if data == 0 || Heap::header(Ref(data)).1 as usize == len {
                let new = self.grown(cells, data, len, span)?;
                self.swap_array(at, new.0);
            }
            Ok(*(at as *const usize) + HEADER)
        }
    }

    /// Adds `v`, without charging for it.
    pub(super) fn push(&mut self, r: Ref, v: Value, span: Span) -> R<()> {
        let list = self.list(&Value::Obj(r)).ok_or_else(|| internal(span))?;
        let (len, cells) = (list.1, list.3.cells);
        // SAFETY: `r` is a list; the slot after its last element is 0.
        unsafe {
            let data = self.room(r.0 as usize + DATA, cells, len, span)?;
            self.put_cell(cells, data, len, v, span)?;
            *((r.0 as usize + LEN) as *mut usize) = len + 1;
        }
        Ok(())
    }

    // `Some(v)` or `None`.
    pub(super) fn option(
        &mut self,
        m: &mut Machine,
        opt: Ty,
        v: Option<Value>,
        span: Span,
    ) -> R<Value> {
        let name = if v.is_some() { "Some" } else { "None" };
        let tag = m.layouts().variant(opt, name).map(|(tag, _)| tag);
        m.charge_struct(v.iter().len(), span)?;
        self.object(opt, tag.ok_or_else(|| internal(span))?, v, span)
    }

    // The first `n` elements at `data` as a new array, charged like an array literal.
    pub(super) fn copied(
        &mut self,
        m: &mut Machine,
        elem: Ty,
        cells: Cells,
        data: usize,
        n: usize,
        span: Span,
    ) -> R<Value> {
        m.charge_elems(n, elem, span)?;
        if self.shapes.flat_array(elem).is_some() {
            // SAFETY: the caller has `n` structs or their addresses there.
            let v = |i| unsafe { cells.load(data, i) };
            return self.array_of(elem, (0..n).map(v).collect(), span);
        }
        let (r, kind) = self.new_array(elem, n, span)?;
        if n > 0 {
            // SAFETY: the caller has `n` elements of `elem` there, as the new array does.
            unsafe {
                let to = r.0 as usize + HEADER;
                std::ptr::copy_nonoverlapping(data as *const u8, to as *mut u8, n * kind.size());
            }
        }
        Ok(Value::Obj(r))
    }

    /// `Machine::native_method` of a `List`; `None` if `recv` is none.
    pub(super) fn list_method(
        &mut self,
        m: &mut Machine,
        name: &str,
        recv: &Value,
        args: &[Value],
        span: Span,
    ) -> Option<R<Value>> {
        let (r, len, data, held) = self.list(recv)?;
        let (elem, cells, opt) = (held.elem, held.cells, held.opt);
        Some(self.on_list(m, name, (r, len, data), (elem, cells, opt), args, span))
    }

    fn on_list(
        &mut self,
        m: &mut Machine,
        name: &str,
        (r, len, data): (Ref, usize, usize),
        (elem, cells, opt): (Ty, Cells, Ty),
        args: &[Value],
        span: Span,
    ) -> R<Value> {
        m.charge(1, span)?;
        let arg = |i: usize| args.get(i).cloned().ok_or_else(|| internal(span));
        let int = |i: usize| int_of(arg(i)?, span);
        let size = cells.size;
        let shift = |from: usize, to: usize, n: usize| {
            let (from, to) = (data + from * size, data + to * size);
            // SAFETY: the caller stays within the array at `data`.
            unsafe { std::ptr::copy(from as *const u8, to as *mut u8, n * size) };
        };
        // SAFETY: indices are checked against the length, and `room` made place for one more.
        unsafe {
            let shorter = |n: usize| {
                std::ptr::write_bytes((data + n * size) as *mut u8, 0, size);
                *((r.0 as usize + LEN) as *mut usize) = n;
            };
            match name {
                "add" => {
                    let v = arg(0)?;
                    m.charge_bytes(ELEM_BYTES, span)?;
                    self.push(r, v, span)?;
                    Ok(Value::Unit)
                }
                "get" => {
                    let i = checked_index(int(0)?, len, span)?;
                    Ok(cells.load(data, i))
                }
                "set" => {
                    let i = checked_index(int(0)?, len, span)?;
                    self.leave(cells, data + i * size, 1);
                    self.put_cell(cells, data, i, arg(1)?, span)?;
                    Ok(Value::Unit)
                }
                "insert" => {
                    let i = int(0)?;
                    let Some(i) = usize::try_from(i).ok().filter(|&i| i <= len) else {
                        let text = msg::index_out_of_bounds(i, len);
                        return Err(Diagnostic::new(Code::IndexOutOfBounds, span, text));
                    };
                    m.charge_bytes(ELEM_BYTES, span)?;
                    m.charge((len - i) as u64, span)?;
                    // It may be one of those that move.
                    let v = self.apart(arg(1)?, span)?;
                    let data = self.room(r.0 as usize + DATA, cells, len, span)?;
                    let at = data + i * size;
                    self.leave(cells, at, len - i);
                    std::ptr::copy(at as *const u8, (at + size) as *mut u8, (len - i) * size);
                    self.put_cell(cells, data, i, v, span)?;
                    *((r.0 as usize + LEN) as *mut usize) = len + 1;
                    Ok(Value::Unit)
                }
                "removeAt" => {
                    let i = checked_index(int(0)?, len, span)?;
                    m.charge((len - i - 1) as u64, span)?;
                    let old = self.apart(cells.load(data, i), span)?;
                    self.leave(cells, data + i * size, len - i);
                    shift(i + 1, i, len - i - 1);
                    shorter(len - 1);
                    Ok(old)
                }
                "pop" => {
                    let mut v = None;
                    if len > 0 {
                        v = Some(self.apart(cells.load(data, len - 1), span)?);
                        self.leave(cells, data + (len - 1) * size, 1);
                        shorter(len - 1);
                    }
                    self.option(m, opt, v, span)
                }
                "clear" => {
                    // Whoever marks the array as it is sees all that was in it.
                    self.swap_array(r.0 as usize + DATA, 0);
                    *((r.0 as usize + LEN) as *mut usize) = 0;
                    Ok(Value::Unit)
                }
                "size" => Ok(Value::Int(len as i64)),
                "isEmpty" => Ok(Value::Bool(len == 0)),
                "toArray" => self.copied(m, elem, cells, data, len, span),
                _ => Err(internal(span)),
            }
        }
    }
}
