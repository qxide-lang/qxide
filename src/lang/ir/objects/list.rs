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
    pub kind: Kind,
    // Of a `Map`.
    pub key: Ty,
    pub key_kind: Kind,
    // What `get`, `pop` and `remove` return.
    pub opt: Ty,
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
        let kind = |t| Kind::of(t).ok_or_else(|| internal(span));
        let i = self.types.len() as u32;
        self.types.push(Held {
            ty,
            elem,
            kind: kind(elem)?,
            key,
            key_kind: kind(key)?,
            opt: option_of(elem),
        });
        self.type_ids.insert(ty, i);
        Ok(i)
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

    // Shows the barrier `n` references from `at` on that are about to be overwritten.
    pub(super) unsafe fn leave(&mut self, kind: Kind, at: usize, n: usize) {
        if kind == Kind::Ref && self.heap.marking() {
            for i in 0..n {
                self.heap.barrier(unsafe { *((at + 8 * i) as *const u64) });
            }
        }
    }

    // An array like the one at `old` (0 for none) with room for more, holding its first `n`
    // elements. The old one is given up.
    pub(super) unsafe fn grown(&mut self, kind: Kind, old: u64, n: usize, span: Span) -> R<Ref> {
        let size = kind.size();
        let held = if old == 0 {
            GRAIN
        } else {
            HEADER + unsafe { Heap::header(Ref(old)) }.1 as usize * size
        };
        // Twice the bytes, header included: a cell is used to its end.
        let room = (2 * held.next_multiple_of(GRAIN) - HEADER) / size;
        let len = u32::try_from(room).map_err(|_| too_long(span))?;
        let new = self.heap.alloc(Shapes::array(kind), len, room * size);
        if old != 0 {
            // SAFETY: `n` is at most the length of the old array, and the new one is longer.
            unsafe {
                let (from, to) = (old as usize + HEADER, new.0 as usize + HEADER);
                std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, n * size);
            }
        }
        Ok(new)
    }

    // Puts `new` where the address of an array is that nothing else refers to.
    pub(super) unsafe fn swap_array(&mut self, at: usize, new: u64) {
        unsafe {
            let old = *(at as *const u64);
            self.heap.barrier(old);
            *(at as *mut u64) = new;
            if old != 0 {
                self.heap.give_up(Ref(old));
            }
        }
    }

    // Room for one more than `len` elements in the array whose address is at `at`: the address of
    // the first.
    pub(super) unsafe fn room(
        &mut self,
        at: usize,
        kind: Kind,
        len: usize,
        span: Span,
    ) -> R<usize> {
        unsafe {
            let data = *(at as *const u64);
            if data == 0 || Heap::header(Ref(data)).1 as usize == len {
                let new = self.grown(kind, data, len, span)?;
                self.swap_array(at, new.0);
            }
            Ok(*(at as *const usize) + HEADER)
        }
    }

    /// Adds `v`, without charging for it.
    pub(super) fn push(&mut self, r: Ref, v: Value, span: Span) -> R<()> {
        let list = self.list(&Value::Obj(r)).ok_or_else(|| internal(span))?;
        let (len, kind) = (list.1, list.3.kind);
        // SAFETY: `r` is a list; the slot after its last element is 0.
        unsafe {
            let data = self.room(r.0 as usize + DATA, kind, len, span)?;
            put(kind, data + len * kind.size(), v, span)?;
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
        data: usize,
        n: usize,
        span: Span,
    ) -> R<Value> {
        m.charge_elems(n, elem, span)?;
        if self.shapes.flat_array(elem).is_some() {
            // SAFETY: the caller has the addresses of `n` structs there.
            let v = |i| unsafe { load(Kind::Ref, data + 8 * i) };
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
        let (elem, kind, opt) = (held.elem, held.kind, held.opt);
        Some(self.on_list(m, name, (r, len, data), (elem, kind, opt), args, span))
    }

    fn on_list(
        &mut self,
        m: &mut Machine,
        name: &str,
        (r, len, data): (Ref, usize, usize),
        (elem, kind, opt): (Ty, Kind, Ty),
        args: &[Value],
        span: Span,
    ) -> R<Value> {
        m.charge(1, span)?;
        let arg = |i: usize| args.get(i).cloned().ok_or_else(|| internal(span));
        let int = |i: usize| int_of(arg(i)?, span);
        let size = kind.size();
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
                    Ok(load(kind, data + i * size))
                }
                "set" => {
                    let i = checked_index(int(0)?, len, span)?;
                    self.leave(kind, data + i * size, 1);
                    put(kind, data + i * size, arg(1)?, span)?;
                    Ok(Value::Unit)
                }
                "insert" => {
                    let i = int(0)?;
                    let Some(i) = usize::try_from(i).ok().filter(|&i| i <= len) else {
                        let text = msg::index_out_of_bounds(i, len);
                        return Err(Diagnostic::new(Code::IndexOutOfBounds, span, text));
                    };
                    let v = arg(1)?;
                    m.charge_bytes(ELEM_BYTES, span)?;
                    m.charge((len - i) as u64, span)?;
                    let data = self.room(r.0 as usize + DATA, kind, len, span)?;
                    let at = data + i * size;
                    self.leave(kind, at, len - i);
                    std::ptr::copy(at as *const u8, (at + size) as *mut u8, (len - i) * size);
                    put(kind, at, v, span)?;
                    *((r.0 as usize + LEN) as *mut usize) = len + 1;
                    Ok(Value::Unit)
                }
                "removeAt" => {
                    let i = checked_index(int(0)?, len, span)?;
                    m.charge((len - i - 1) as u64, span)?;
                    let old = load(kind, data + i * size);
                    self.leave(kind, data + i * size, len - i);
                    shift(i + 1, i, len - i - 1);
                    shorter(len - 1);
                    Ok(old)
                }
                "pop" => {
                    let v = (len > 0).then(|| load(kind, data + (len - 1) * size));
                    if len > 0 {
                        self.leave(kind, data + (len - 1) * size, 1);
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
                "toArray" => self.copied(m, elem, data, len, span),
                _ => Err(internal(span)),
            }
        }
    }
}
