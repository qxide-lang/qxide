// `Map` in the traced heap: arrays of the keys and of the values in the order they were put, and
// an index from hashes to places in them. A removed entry leaves a hole until there are more
// holes than entries. The order of steps and errors is that of src/lang/native.rs.

use super::super::super::native::{ENTRY_BYTES, KEY_BYTES};
use super::list::Cells;
use super::*;

pub const KEYS: usize = HEADER;
pub const VALS: usize = HEADER + 8;
// An `I64` array of 2^k slots, or 0 while the keys are few enough to look at each: the place of
// an entry plus one, and the hash of its key above. 0 is a free slot.
const INDEX: usize = HEADER + 16;
// Two `u32`: how many places are used, holes included, and how many entries there are.
const USED: usize = HEADER + 24;
/// How many entries there are, 32 bits.
pub const LIVE: usize = HEADER + 28;
pub const BODY: usize = 32;

// Keys looked at one by one.
pub const FEW: usize = 8;
// The low half of an index slot whose entry was removed.
const GONE: u64 = 0xFFFF_FFFF;

// What a key is compared by.
#[derive(Clone, Copy)]
enum Probe<'a> {
    Word(i64),
    Text(&'a str),
    // A struct, by its fields.
    Struct(Place),
    // The variant of an enum that holds no values.
    Tag(u32),
}

// Where a struct is: an object, or a part of one.
#[derive(Clone, Copy)]
enum Place {
    Whole(Ref),
    Inside(Part),
}

impl Place {
    fn value(self) -> Value {
        match self {
            Place::Whole(r) => Value::Obj(r),
            Place::Inside(p) => Value::Part(p),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Map {
    r: Ref,
    keys: usize,
    vals: usize,
    index: u64,
    used: usize,
    pub live: usize,
    key: Cells,
    val: Cells,
}

fn mix(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    p as u64 ^ (p >> 64) as u64
}

// The slots of the index at `index` and the mask that keeps a hash inside.
unsafe fn slots(index: u64) -> (*mut u64, usize) {
    let n = unsafe { Heap::header(Ref(index)) }.1 as usize;
    ((index as usize + HEADER) as *mut u64, n - 1)
}

// SAFETY of the functions below: a `Map` describes a live `MAP`, and places are below `used`.
impl Objects {
    pub(super) fn new_map(&mut self, ty: Ty, span: Span) -> R<Ref> {
        let t = self.held(ty, span)?;
        Ok(self.heap.alloc(MAP, t, BODY))
    }

    /// The parts of a `Map` or of a `Json` object.
    pub(super) fn map(&self, r: Ref) -> Option<Map> {
        // SAFETY: the caller has a live object.
        unsafe {
            let (shape, t) = Heap::header(r);
            let (key, val) = match shape {
                MAP => {
                    let held = &self.types[t as usize];
                    (held.keys, held.cells)
                }
                JSON_OBJECT => (Cells::of(Kind::Ref), Cells::of(Kind::Ref)),
                _ => return None,
            };
            let word = |at| *((r.0 as usize + at) as *const u64);
            let half = |at| *((r.0 as usize + at) as *const u32) as usize;
            Some(Map {
                r,
                keys: word(KEYS) as usize + HEADER,
                vals: word(VALS) as usize + HEADER,
                index: word(INDEX),
                used: half(USED),
                live: half(LIVE),
                key,
                val,
            })
        }
    }

    pub(super) unsafe fn set_counts(&mut self, r: Ref, used: usize, live: usize) {
        unsafe {
            *((r.0 as usize + USED) as *mut u32) = used as u32;
            *((r.0 as usize + LIVE) as *mut u32) = live as u32;
        }
    }

    fn probe<'a>(&self, k: &Value, span: Span) -> R<Probe<'a>> {
        Ok(match k {
            Value::Int(n) => Probe::Word(*n),
            Value::Bool(b) => Probe::Word(i64::from(*b)),
            Value::Obj(r) => match as_text(k) {
                Some(s) => Probe::Text(s),
                None => match self.type_of(k) {
                    Some((Ty::Struct(_), _)) => Probe::Struct(Place::Whole(*r)),
                    Some((Ty::Enum(_), tag)) => Probe::Tag(tag),
                    _ => return Err(internal(span)),
                },
            },
            Value::Part(p) => Probe::Struct(Place::Inside(*p)),
            _ => return Err(internal(span)),
        })
    }

    // `probe` of an argument: a struct is charged for as if it were copied.
    fn key_arg<'a>(&self, m: &mut Machine, k: &Value, span: Span) -> R<Probe<'a>> {
        let p = self.probe(k, span)?;
        if let Probe::Struct(_) = p {
            let fields = self.fields(k);
            m.charge_bytes(KEY_BYTES.saturating_mul(fields.len() as u64), span)?;
            for f in &fields {
                self.key_arg(m, f, span)?;
            }
        }
        Ok(p)
    }

    fn fields(&self, v: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        self.parts(v, &mut |f| out.push(f));
        out
    }

    // The fields of a struct key and of the structs in it; 0 for other keys.
    fn field_count(&self, k: &Value) -> u64 {
        let fields = self.fields(k);
        fields.iter().map(|f| 1 + self.field_count(f)).sum()
    }

    #[inline]
    fn hash_word(&self, n: i64) -> u32 {
        let [a, b] = self.seed;
        (mix(n as u64 ^ a, b) >> 32) as u32
    }

    fn hash(&self, p: Probe) -> u32 {
        let [a, b] = self.seed;
        let h = match p {
            Probe::Word(n) => return self.hash_word(n),
            Probe::Tag(n) => mix(u64::from(n) ^ a, b),
            Probe::Text(s) => {
                let mut h = a ^ s.len() as u64;
                for c in s.as_bytes().chunks(8) {
                    let mut w = [0u8; 8];
                    w[..c.len()].copy_from_slice(c);
                    h = mix(h ^ u64::from_le_bytes(w), b);
                }
                mix(h ^ b, a | 1)
            }
            Probe::Struct(r) => {
                let mut h = a;
                for f in self.fields(&r.value()) {
                    let f = self.probe(&f, Span::default()).map_or(0, |p| self.hash(p));
                    h = mix(h ^ u64::from(f), b);
                }
                h
            }
        };
        (h >> 32) as u32
    }

    pub(super) fn hash_text(&self, s: &str) -> u32 {
        self.hash(Probe::Text(s))
    }

    /// The place of the entry with the key `k`.
    pub(super) unsafe fn find_text(&self, d: &Map, k: &str) -> Option<usize> {
        unsafe { self.find(d, Probe::Text(k)) }.map(|(i, _)| i)
    }

    fn equal(&self, v: &Value, p: Probe) -> bool {
        match (v, p) {
            (Value::Int(x), Probe::Word(n)) => *x == n,
            (Value::Bool(x), Probe::Word(n)) => i64::from(*x) == n,
            (_, Probe::Text(s)) => as_text(v) == Some(s),
            (_, Probe::Tag(n)) => self.type_of(v).is_some_and(|(_, tag)| tag == n),
            (Value::Obj(_) | Value::Part(_), Probe::Struct(r)) => {
                let r = r.value();
                let (a, b) = (self.fields(v), self.fields(&r));
                let same = self.type_of(v).is_some() && self.type_of(v) == self.type_of(&r);
                let part = |(x, y): (&Value, &Value)| {
                    self.probe(y, Span::default())
                        .is_ok_and(|p| self.equal(x, p))
                };
                same && a.iter().zip(&b).all(part)
            }
            _ => false,
        }
    }

    // The place of an entry and its slot in the index.
    unsafe fn find(&self, d: &Map, p: Probe) -> Option<(usize, usize)> {
        // SAFETY: as the keys of `d` are of this type.
        unsafe fn word<T: Copy + Into<i64>>(keys: usize, n: i64) -> impl Fn(usize) -> bool {
            move |i| unsafe { *(keys as *const T).add(i) }.into() == n
        }
        unsafe {
            match (p, d.key.kind) {
                (Probe::Word(n), Kind::I64) => self.search(d, p, word::<i64>(d.keys, n)),
                (Probe::Word(n), Kind::I32) => self.search(d, p, word::<i32>(d.keys, n)),
                (Probe::Text(s), _) => {
                    let text = |i| as_text(&load(Kind::Ref, d.keys + 8 * i));
                    self.search(d, p, |i| text(i) == Some(s))
                }
                _ => self.search(d, p, |i| self.equal(&d.key.load(d.keys, i), p)),
            }
        }
    }

    // `find`, where `is` says whether the key of an entry is `p`.
    #[inline(always)]
    unsafe fn search(
        &self,
        d: &Map,
        p: Probe,
        is: impl Fn(usize) -> bool,
    ) -> Option<(usize, usize)> {
        if d.index == 0 {
            return (0..d.used).find(|i| is(*i)).map(|i| (i, 0));
        }
        let h = match p {
            Probe::Word(n) => self.hash_word(n),
            p => self.hash(p),
        };
        unsafe {
            let (at, mask) = slots(d.index);
            let mut s = h as usize & mask;
            loop {
                let w = *at.add(s);
                if w == 0 {
                    return None;
                }
                let i = w & GONE;
                if (w >> 32) as u32 == h && i != GONE && is(i as usize - 1) {
                    return Some((i as usize - 1, s));
                }
                s = (s + 1) & mask;
            }
        }
    }

    // A new index of `entries`, each a place and a hash.
    pub(super) unsafe fn index(&mut self, r: Ref, entries: &[(u32, u32)], span: Span) -> R<()> {
        let n = (2 * entries.len()).next_power_of_two();
        let (new, _) = self.new_array(Ty::Int, n, span)?;
        unsafe {
            let (at, mask) = slots(new.0);
            for (i, h) in entries {
                let mut s = *h as usize & mask;
                while *at.add(s) != 0 {
                    s = (s + 1) & mask;
                }
                *at.add(s) = u64::from(*h) << 32 | u64::from(i + 1);
            }
            self.swap_array(r.0 as usize + INDEX, new.0);
        }
        Ok(())
    }

    // The places and hashes of all entries, in order.
    unsafe fn entries(&self, d: &Map) -> Vec<(u32, u32)> {
        if d.index == 0 {
            let hash = |i: usize| {
                let k = unsafe { d.key.load(d.keys, i) };
                self.probe(&k, Span::default()).map_or(0, |p| self.hash(p))
            };
            return (0..d.used).map(|i| (i as u32, hash(i))).collect();
        }
        let mut out = Vec::with_capacity(d.live);
        unsafe {
            let (at, mask) = slots(d.index);
            for s in 0..=mask {
                let w = *at.add(s);
                if w != 0 && w & GONE != GONE {
                    out.push(((w & GONE) as u32 - 1, (w >> 32) as u32));
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Where the value is that the map `r` has for the key `w`, as native code holds it, or 0: a
    /// number, a `boolean` or the address of a text. A struct in the array has a place there.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn value_at(&self, r: Ref, w: u64) -> usize {
        let Some(d) = self.map(r) else { return 0 };
        let text = Value::Obj(Ref(w));
        let p = match d.key.kind {
            Kind::Ref => match as_text(&text) {
                Some(s) => Probe::Text(s),
                None => return 0,
            },
            _ => Probe::Word(w as i64),
        };
        // SAFETY: a live map.
        let found = unsafe { self.find(&d, p) };
        let first = match d.val.kind {
            Kind::Inline => d.vals - HEADER,
            _ => d.vals,
        };
        found.map_or(0, |(i, _)| first + i * d.val.size)
    }

    /// Puts an entry, without charging for it. A struct key is copied, so that changing it later
    /// does not move the entry.
    pub(super) fn put_entry(&mut self, r: Ref, k: &Value, v: Value, span: Span) -> R<()> {
        let d = self.map(r).ok_or_else(|| internal(span))?;
        let p = self.probe(k, span)?;
        // SAFETY: as above; the places after the last used one are 0.
        unsafe {
            if let Some((i, _)) = self.find(&d, p) {
                self.leave(d.val, d.vals + i * d.val.size, 1);
                return self.put_cell(d.val, d.vals, i, v, span);
            }
            let i = d.used;
            let k = self.key_copy(k, span)?;
            let keys = self.room(r.0 as usize + KEYS, d.key, i, span)?;
            self.put_cell(d.key, keys, i, k, span)?;
            let vals = self.room(r.0 as usize + VALS, d.val, i, span)?;
            self.put_cell(d.val, vals, i, v, span)?;
            self.set_counts(r, i + 1, d.live + 1);
            if d.index == 0 {
                if i + 1 > FEW {
                    let d = self.map(r).ok_or_else(|| internal(span))?;
                    let all = self.entries(&d);
                    self.index(r, &all, span)?;
                }
                return Ok(());
            }
            let h = self.hash(p);
            let (at, mask) = slots(d.index);
            // A quarter stays free, so that looking for a key ends soon.
            if 4 * (i + 1) > 3 * (mask + 1) {
                let mut all = self.entries(&d);
                all.push((i as u32, h));
                return self.index(r, &all, span);
            }
            let mut s = h as usize & mask;
            while *at.add(s) != 0 {
                s = (s + 1) & mask;
            }
            *at.add(s) = u64::from(h) << 32 | (i as u64 + 1);
        }
        Ok(())
    }

    // `k`, or a copy if it is a struct.
    fn key_copy(&mut self, k: &Value, span: Span) -> R<Value> {
        let (Value::Obj(_), Some((ty @ Ty::Struct(_), _))) = (k, self.type_of(k)) else {
            return Ok(k.clone());
        };
        let mut fields = self.fields(k);
        for f in &mut fields {
            *f = self.key_copy(f, span)?;
        }
        self.object(ty, 0, fields, span)
    }

    unsafe fn remove_entry(&mut self, d: &Map, i: usize, slot: usize, span: Span) -> R<()> {
        let arrays = [(d.keys, d.key), (d.vals, d.val)];
        unsafe {
            if d.index == 0 {
                for (at, cells) in arrays {
                    let (size, n) = (cells.size, d.used - i);
                    let at = at + i * size;
                    self.leave(cells, at, n);
                    std::ptr::copy((at + size) as *const u8, at as *mut u8, (n - 1) * size);
                    std::ptr::write_bytes((at + (n - 1) * size) as *mut u8, 0, size);
                }
                self.set_counts(d.r, d.used - 1, d.live - 1);
                return Ok(());
            }
            *slots(d.index).0.add(slot) = GONE;
            for (at, cells) in arrays {
                self.leave(cells, at + i * cells.size, 1);
                std::ptr::write_bytes((at + i * cells.size) as *mut u8, 0, cells.size);
            }
            let live = d.live - 1;
            self.set_counts(d.r, d.used, live);
            if d.used <= 16 || d.used <= 2 * live {
                return Ok(());
            }
            let mut all = self.entries(d);
            for (at, cells) in arrays {
                let size = cells.size;
                self.leave(cells, at, d.used);
                for (to, (from, _)) in all.iter().enumerate() {
                    let (from, to) = (at + *from as usize * size, at + to * size);
                    std::ptr::copy(from as *const u8, to as *mut u8, size);
                }
                std::ptr::write_bytes((at + live * size) as *mut u8, 0, (d.used - live) * size);
            }
            for (to, (i, _)) in all.iter_mut().enumerate() {
                *i = to as u32;
            }
            self.set_counts(d.r, live, live);
            if all.is_empty() {
                self.swap_array(d.r.0 as usize + INDEX, 0);
                return Ok(());
            }
            self.index(d.r, &all, span)
        }
    }

    /// The keys and values of the map `r`, in order; `None` if it is none.
    pub(super) fn pairs(&self, r: Ref) -> Option<Vec<(Value, Value)>> {
        let d = self.map(r)?;
        // SAFETY: as above.
        unsafe {
            let pair = |i: usize| (d.key.load(d.keys, i), d.val.load(d.vals, i));
            Some(if d.used == d.live {
                (0..d.used).map(pair).collect()
            } else {
                let all = self.entries(&d);
                all.iter().map(|(i, _)| pair(*i as usize)).collect()
            })
        }
    }

    /// `Machine::native_method` of a `Map`; `None` if `recv` is none.
    pub(super) fn map_method(
        &mut self,
        m: &mut Machine,
        name: &str,
        recv: &Value,
        args: &[Value],
        span: Span,
    ) -> Option<R<Value>> {
        let Value::Obj(r) = recv else { return None };
        let d = self.map(*r)?;
        Some(self.on_map(m, name, &d, args, span))
    }

    fn on_map(
        &mut self,
        m: &mut Machine,
        name: &str,
        d: &Map,
        args: &[Value],
        span: Span,
    ) -> R<Value> {
        // SAFETY: a live map.
        let t = unsafe { Heap::header(d.r) }.1 as usize;
        let (key, elem, opt) = (self.types[t].key, self.types[t].elem, self.types[t].opt);
        m.charge(1, span)?;
        let arg = |i: usize| args.get(i).ok_or_else(|| internal(span));
        // SAFETY: as above.
        unsafe {
            let value = |i: usize| d.val.load(d.vals, i);
            Ok(match name {
                "put" => {
                    let p = self.key_arg(m, arg(0)?, span)?;
                    if self.find(d, p).is_none() {
                        m.charge_bytes(ENTRY_BYTES, span)?;
                    }
                    self.put_entry(d.r, arg(0)?, arg(1)?.clone(), span)?;
                    Value::Unit
                }
                "get" | "getOrDefault" | "containsKey" => {
                    let p = self.key_arg(m, arg(0)?, span)?;
                    let found = self.find(d, p).map(|(i, _)| value(i));
                    match name {
                        "get" => self.option(m, opt, found, span)?,
                        "getOrDefault" => {
                            let fallback = machine::coerce(arg(1)?.clone(), elem);
                            found.unwrap_or(fallback)
                        }
                        _ => Value::Bool(found.is_some()),
                    }
                }
                "remove" => {
                    let p = self.key_arg(m, arg(0)?, span)?;
                    let found = self.find(d, p);
                    let v = found.map(|(i, _)| self.apart(value(i), span)).transpose()?;
                    if let Some((i, slot)) = found {
                        self.remove_entry(d, i, slot, span)?;
                    }
                    self.option(m, opt, v, span)?
                }
                "clear" => {
                    for at in [KEYS, VALS, INDEX] {
                        self.swap_array(d.r.0 as usize + at, 0);
                    }
                    self.set_counts(d.r, 0, 0);
                    Value::Unit
                }
                "size" => Value::Int(d.live as i64),
                "isEmpty" => Value::Bool(d.live == 0),
                "values" if d.used == d.live => {
                    self.copied(m, elem, d.val, d.vals, d.used, span)?
                }
                "keys" if d.used == d.live && !matches!(key, Ty::Struct(_)) => {
                    self.copied(m, key, d.key, d.keys, d.used, span)?
                }
                "keys" | "values" => {
                    let pairs = self.pairs(d.r).unwrap_or_default();
                    if name == "values" {
                        m.charge_elems(pairs.len(), elem, span)?;
                        let vals = pairs.into_iter().map(|(_, v)| v).collect();
                        return self.array_of(elem, vals, span);
                    }
                    let copied: u64 = pairs.iter().map(|(k, _)| self.field_count(k)).sum();
                    m.charge_bytes(copied.saturating_mul(KEY_BYTES), span)?;
                    m.charge_elems(pairs.len(), key, span)?;
                    let keys = pairs.iter().map(|(k, _)| self.key_copy(k, span));
                    let keys = keys.collect::<R<Vec<_>>>()?;
                    self.array_of(key, keys, span)?
                }
                _ => return Err(internal(span)),
            })
        }
    }
}
