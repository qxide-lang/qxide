// `Json` in the traced heap: every value is an object of its own. `null`, `false` and `true` are
// made once. What is charged and which errors there are is up to src/lang/json.rs.

use super::super::super::json::{self, Got, New, Nodes, Shared, View};
use super::super::super::pure::parse_result;
use super::map::{FEW, KEYS, VALS};
use super::*;

// Where a `JSON_ARRAY` has the address of the array of its items; 0 if there are none.
const ITEMS: usize = HEADER;

/// The names of one text by their hash, so that each is made once as long as they are few.
#[derive(Default)]
pub struct Names(Vec<u64>);
const NAMES: usize = 256;

/// The members of an object that is being built.
#[derive(Default)]
pub struct Members {
    names: Vec<Ref>,
    vals: Vec<Ref>,
    // Where each name is, once there are more than `FEW`.
    index: HashMap<&'static str, usize>,
}

fn name_of(r: Ref) -> &'static str {
    // It is used only while the object is built, when nothing is freed.
    as_text(&Value::Obj(r)).unwrap_or("")
}

// SAFETY of the functions below: a node is a live object of one of the `JSON_` shapes, with the
// body that `make` or `text` gave it.
impl Nodes for Objects {
    type Node = Ref;
    type At<'a> = Ref;
    type Name = Ref;
    type Names = Names;
    type Members = Members;

    fn at(n: &Ref) -> Ref {
        *n
    }

    fn id(n: Ref) -> usize {
        n.0 as usize
    }

    fn view(&self, n: Ref) -> View<'_> {
        let at = n.0 as usize + HEADER;
        unsafe {
            let (shape, len) = Heap::header(n);
            match shape {
                JSON_WORD if len > 0 => View::Bool(len == 2),
                JSON_INT => View::Int(*(at as *const i64)),
                JSON_DOUBLE => View::Double(*(at as *const f64)),
                JSON_TEXT => View::Str(bytes_of(n, JSON_TEXT).unwrap_or("")),
                JSON_ARRAY => View::Array(match *(at as *const u64) {
                    0 => 0,
                    items => Heap::header(Ref(items)).1 as usize,
                }),
                JSON_OBJECT => View::Object(self.map(n).map_or(0, |d| d.live)),
                _ => View::Null,
            }
        }
    }

    fn depth(&self, n: Ref) -> usize {
        match unsafe { Heap::header(n) } {
            (JSON_ARRAY | JSON_OBJECT, depth) => depth as usize,
            _ => 0,
        }
    }

    fn child(&self, n: Ref, i: usize) -> Ref {
        let object = unsafe { Heap::header(n) }.0 == JSON_OBJECT;
        let field = if object { VALS } else { ITEMS };
        // SAFETY: the caller stays below the length that `view` gave.
        unsafe {
            let items = *((n.0 as usize + field) as *const u64) as usize;
            Ref(*((items + HEADER + 8 * i) as *const u64))
        }
    }

    fn node(&self, n: Ref, i: usize) -> Ref {
        self.child(n, i)
    }

    fn name_at(&self, n: Ref, i: usize) -> &str {
        name_of(self.key_ref(n, i))
    }

    fn find(&self, n: Ref, k: &str) -> Option<usize> {
        let d = self.map(n)?;
        unsafe { self.find_text(&d, k) }
    }

    fn name(&mut self, names: &mut Names, s: &str, span: Span) -> R<Ref> {
        names.0.resize(NAMES, 0);
        let i = self.hash_text(s) as usize % NAMES;
        let old = Ref(names.0[i]);
        if old.0 != 0 && name_of(old) == s {
            return Ok(old);
        }
        let r = self.text(s, "", span)?;
        names.0[i] = r.0;
        Ok(r)
    }

    fn put(&self, o: &mut Members, k: Ref, v: Ref) -> bool {
        let n = o.names.len();
        let text = name_of(k);
        let old = if n <= FEW {
            let same = |r: &Ref| *r == k || name_of(*r) == text;
            o.names.iter().position(same)
        } else {
            o.index.get(text).copied()
        };
        if let Some(i) = old {
            o.vals[i] = v;
            return false;
        }
        o.names.push(k);
        o.vals.push(v);
        if n == FEW {
            let all = o.names.iter().enumerate();
            o.index = all.map(|(i, r)| (name_of(*r), i)).collect();
        } else if n > FEW {
            o.index.insert(text, n);
        }
        true
    }

    fn text(&mut self, s: &str, span: Span) -> R<Ref> {
        self.bytes(JSON_TEXT, s, "", span)
    }

    fn make(&mut self, v: New<Self>, depth: usize, span: Span) -> R<Ref> {
        let word = |r: Ref, at: usize| (r.0 as usize + at) as *mut u64;
        Ok(match v {
            New::Null => self.json_word(0),
            New::Bool(b) => self.json_word(1 + usize::from(b)),
            New::Int(n) => {
                let r = self.heap.alloc(JSON_INT, 0, 8);
                unsafe { *word(r, HEADER) = n as u64 };
                r
            }
            New::Double(x) => {
                let r = self.heap.alloc(JSON_DOUBLE, 0, 8);
                unsafe { *word(r, HEADER) = x.to_bits() };
                r
            }
            New::Array(items) => {
                let items = self.refs(&items, span)?;
                let r = self.heap.alloc(JSON_ARRAY, depth as u32, 8);
                unsafe { *word(r, ITEMS) = items };
                r
            }
            New::Object(o) => {
                let (names, vals) = (self.refs(&o.names, span)?, self.refs(&o.vals, span)?);
                let r = self.heap.alloc(JSON_OBJECT, depth as u32, map::BODY);
                unsafe {
                    *word(r, KEYS) = names;
                    *word(r, VALS) = vals;
                    self.set_counts(r, o.names.len(), o.names.len());
                    if o.names.len() > FEW {
                        let hash = |(i, r): (usize, &Ref)| (i as u32, self.hash_text(name_of(*r)));
                        let all: Vec<_> = o.names.iter().enumerate().map(hash).collect();
                        self.index(r, &all, span)?;
                    }
                }
                r
            }
        })
    }
}

impl Objects {
    /// `null`, `false` or `true`.
    pub(super) fn json_word(&mut self, k: usize) -> Ref {
        if self.short[WORDS + k] == 0 {
            self.short[WORDS + k] = self.heap.alloc(JSON_WORD, k as u32, 0).0;
        }
        Ref(self.short[WORDS + k])
    }

    // An array of `items`, 0 for none.
    fn refs(&mut self, items: &[Ref], span: Span) -> R<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        // Any type of reference: they are stored alike.
        let (r, _) = self.new_array(Ty::String, items.len(), span)?;
        for (i, v) in items.iter().enumerate() {
            // SAFETY: `i` is below the length of the array just made.
            unsafe { *((r.0 as usize + HEADER + 8 * i) as *mut u64) = v.0 };
        }
        Ok(r.0)
    }

    // The name of the member `i`, a `String`.
    fn key_ref(&self, n: Ref, i: usize) -> Ref {
        // SAFETY: an object with more than `i` members.
        unsafe {
            let names = *((n.0 as usize + KEYS) as *const u64) as usize;
            Ref(*((names + HEADER + 8 * i) as *const u64))
        }
    }

    pub(super) fn is_json(&self, r: Ref) -> bool {
        // SAFETY: registers and slots hold live objects.
        (JSON_WORD..=JSON_OBJECT).contains(&unsafe { Heap::header(r) }.0)
    }

    fn json_arg(&self, v: &Value, span: Span) -> R<Ref> {
        match v {
            Value::Obj(r) if self.is_json(*r) => Ok(*r),
            _ => Err(internal(span)),
        }
    }

    /// A `Json` of the other engines as an object.
    pub(super) fn json_import(&mut self, n: &Rc<native::NativeVal>, span: Span) -> R<Ref> {
        json::copy(
            &Shared::new(),
            Shared::at(n),
            self,
            &mut HashMap::new(),
            span,
        )
    }

    /// The `Json` at `r` for the other engines.
    pub(super) fn json_export(&self, r: Ref) -> Option<Value> {
        let mut to = Shared::new();
        let v = json::copy(self, r, &mut to, &mut HashMap::new(), Span::default());
        v.ok().map(Value::Native)
    }

    /// `Machine::json_fn`.
    pub(super) fn json_fn(
        &mut self,
        m: &mut Machine,
        function: &str,
        args: &[Value],
        span: Span,
    ) -> R<Value> {
        let arg = args.first();
        let text = arg.and_then(as_text);
        let r = match (function, arg) {
            ("parse", _) => {
                let s = text.ok_or_else(|| internal(span))?;
                let made = m.json_parse(self, s, span)?;
                let ty = parse_result(json::json_ty());
                let tag = m.parsed_tag(ty, made.is_ok(), span)?;
                let v = match made {
                    Ok(r) => r,
                    Err(e) => Objects::text(self, &e, "", span)?,
                };
                m.charge_struct(1, span)?;
                return self.object(ty, tag, vec![Value::Obj(v)], span);
            }
            ("stringify" | "pretty", Some(v)) => {
                let j = self.json_arg(v, span)?;
                let s = m.json_text(self, j, function == "pretty", span)?;
                return Ok(Value::Obj(Objects::text(self, &s, "", span)?));
            }
            ("ofString", _) => {
                let s = text.ok_or_else(|| internal(span))?;
                m.charge_json(span)?;
                Nodes::text(self, s, span)?
            }
            ("ofArray" | "ofList", Some(v)) => {
                let (len, data) = match (self.array(v), self.list(v)) {
                    (Some((Kind::Ref, len, data)), _) => (len, data),
                    (None, Some((_, len, data, held))) if held.cells.kind == Kind::Ref => {
                        (len, data)
                    }
                    _ => return Err(internal(span)),
                };
                // SAFETY: the elements of a live array or list of references.
                let item = |i| self.json_arg(&unsafe { load(Kind::Ref, data + 8 * i) }, span);
                let items = (0..len).map(item).collect::<R<Vec<_>>>()?;
                m.json_array(self, items, span)?
            }
            ("ofMap", Some(Value::Obj(r))) => {
                let pairs = self.pairs(*r).ok_or_else(|| internal(span))?;
                let pair = |(k, v): (Value, Value)| match k {
                    Value::Obj(k) => Ok((k, self.json_arg(&v, span)?)),
                    _ => Err(internal(span)),
                };
                let pairs = pairs.into_iter().map(pair).collect::<R<Vec<_>>>()?;
                m.json_object(self, pairs, span)?
            }
            _ => m.json_plain(self, function, arg, span)?,
        };
        Ok(Value::Obj(r))
    }

    /// `Machine::json_method`; `None` if `recv` is no `Json`.
    pub(super) fn json_method(
        &mut self,
        m: &mut Machine,
        name: &str,
        recv: &Value,
        args: &[Value],
        span: Span,
    ) -> Option<R<Value>> {
        let Value::Obj(r) = recv else { return None };
        self.is_json(*r)
            .then(|| self.on_json(m, name, *r, args, span))
    }

    fn on_json(
        &mut self,
        m: &mut Machine,
        name: &str,
        j: Ref,
        args: &[Value],
        span: Span,
    ) -> R<Value> {
        m.charge(1, span)?;
        let arg = args.first().map_or(Arg::Other, |v| self.text_arg(v));
        Ok(match m.json_got(self, j, name, arg, span)? {
            Got::Plain(v) => v,
            Got::Kind(k) => Value::Obj(Objects::text(self, k, "", span)?),
            Got::Text => {
                let s = bytes_of(j, JSON_TEXT).ok_or_else(|| internal(span))?;
                Value::Obj(Objects::text(self, s, "", span)?)
            }
            Got::Item(i) => Value::Obj(self.child(j, i)),
            Got::Maybe(i) => {
                let v = i.map(|i| Value::Obj(self.child(j, i)));
                self.option(m, self.json_opt, v, span)?
            }
            Got::Keys(n) => {
                let vals = (0..n).map(|i| Value::Obj(self.key_ref(j, i))).collect();
                m.charge_elems(n, Ty::String, span)?;
                self.array_of(Ty::String, vals, span)?
            }
            Got::Items(n) => {
                let vals = (0..n).map(|i| Value::Obj(self.child(j, i))).collect();
                m.charge_elems(n, self.json, span)?;
                self.array_of(self.json, vals, span)?
            }
        })
    }
}
