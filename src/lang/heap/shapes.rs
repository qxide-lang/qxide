// The shapes of one program (docs/design/heap.md): what every kind of object is made of and where
// its fields are. Fields keep their declaration order, each aligned to its own size, and a class
// begins with the fields of its parent, so a field has one place in a class and all below it.

use std::collections::{HashMap, HashSet};

use super::super::ast::{Ty, TyId};
use super::super::record::Layouts;
use super::{Refs, ShapeId, HEADER};

/// How a field or an element is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    I64,
    I32,
    I16,
    I8,
    F64,
    F32,
    Bool,
    // The address of an object, or 0 for `null`.
    Ref,
    // The fields of a value struct (`Object::within`), only with flat structs.
    Inline,
}

impl Kind {
    const ALL: [Kind; 8] = [
        Kind::I64,
        Kind::I32,
        Kind::I16,
        Kind::I8,
        Kind::F64,
        Kind::F32,
        Kind::Bool,
        Kind::Ref,
    ];

    /// `None` for what a heap object never holds: qubits, measured bits and `void`.
    pub fn of(t: Ty) -> Option<Kind> {
        Some(match t {
            Ty::Int => Kind::I64,
            Ty::I32 => Kind::I32,
            Ty::I16 => Kind::I16,
            Ty::I8 => Kind::I8,
            Ty::Double => Kind::F64,
            Ty::F32 => Kind::F32,
            Ty::Boolean => Kind::Bool,
            Ty::String
            | Ty::Array(_)
            | Ty::Struct(_)
            | Ty::Enum(_)
            | Ty::Iface(_)
            | Ty::Native(_)
            | Ty::Opt(_) => Kind::Ref,
            _ => return None,
        })
    }

    pub fn size(self) -> usize {
        match self {
            Kind::I64 | Kind::F64 | Kind::Ref => 8,
            Kind::I32 | Kind::F32 => 4,
            Kind::I16 => 2,
            Kind::I8 | Kind::Bool => 1,
            // Its struct says.
            Kind::Inline => 0,
        }
    }
}

/// A field: its byte offset from the start of the object, header included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub at: u32,
    pub kind: Kind,
}

/// A struct, a class or one variant of an enum.
#[derive(Debug)]
pub struct Object {
    pub shape: ShapeId,
    // Bytes after the header.
    pub body: usize,
    pub slots: Vec<Slot>,
    // The offsets of all references, those of the structs inside too.
    pub refs: Vec<u32>,
    // What its address is a multiple of.
    pub align: usize,
    // The `Kind::Inline` fields, by index, and their types.
    inner: Vec<(u32, TyId)>,
}

impl Object {
    /// The type of the struct that the field `i` holds itself.
    pub fn within(&self, i: usize) -> Option<TyId> {
        let found = self.inner.iter().find(|(k, _)| *k as usize == i);
        found.map(|(_, t)| *t)
    }
}

// The most bytes of a struct that is stored in the object around it: structs of structs do not
// grow without bound, and a copy stays cheap.
const INLINE: usize = 128;

/// A `String`: UTF-8, as many bytes as the header says.
pub const TEXT: ShapeId = 1;
/// A `List`: its length, then the address of the array of its elements. The header says of which
/// type (`Objects::held`).
pub const LIST: ShapeId = 2;
/// A Rust value (`Random`).
pub const HOST: ShapeId = 3;
/// A `Map`: the addresses of the arrays of its keys and values and of its index
/// (src/lang/ir/objects/map.rs). The header is that of a `LIST`.
pub const MAP: ShapeId = 4;
/// `Json` values (src/lang/ir/objects/json.rs). The header says which of `null`, `false` and
/// `true`, how many bytes, or how deep an array or object is.
pub const JSON_WORD: ShapeId = 5;
pub const JSON_INT: ShapeId = 6;
pub const JSON_DOUBLE: ShapeId = 7;
pub const JSON_TEXT: ShapeId = 8;
/// The address of the array of its items.
pub const JSON_ARRAY: ShapeId = 9;
/// Like a `MAP`.
pub const JSON_OBJECT: ShapeId = 10;
const ARRAYS: ShapeId = 11;
const OBJECTS: ShapeId = ARRAYS + Kind::ALL.len() as ShapeId;

#[derive(Debug)]
pub struct Shapes {
    // By `TyId`, the place in `objects` of a struct or of the first variant of an enum, and how
    // many there are: none for other types.
    places: Vec<(u32, u32)>,
    // The shapes from `OBJECTS` on, each with its type and the tag of a variant.
    objects: Vec<(Ty, u32, Object)>,
    // The shapes after those: arrays that hold structs, by the type and the bytes of an element.
    flat: Vec<(TyId, usize)>,
    // Those of them that the arrays of `List`s and `Map`s hold too.
    listed: HashSet<TyId>,
}

impl Shapes {
    /// Lets the `List`s and `Map`s of `ids` hold the structs themselves, but for large ones: lists
    /// move their elements.
    pub fn hold_in_lists(&mut self, ids: HashSet<TyId>) {
        let small = |id: &TyId| self.object(*id).is_some_and(|o| o.body <= INLINE);
        self.listed = ids.into_iter().filter(small).collect();
    }

    /// `flat_array` for the array of a `List` or `Map` of `t`.
    pub fn listed(&self, t: Ty) -> Option<(ShapeId, usize)> {
        match t {
            Ty::Struct(id) if self.listed.contains(&id) => self.flat_array(t),
            _ => None,
        }
    }

    /// The shapes of the types of `layouts`, and what `Heap::new` needs to know of them. `None` if
    /// a type holds what the heap cannot. With `flat`, value structs lie in the arrays and
    /// objects that hold them.
    pub fn of(layouts: &Layouts, flat: bool) -> Option<(Shapes, Vec<Refs>)> {
        let mut plan = Plan {
            layouts,
            flat,
            inner: HashMap::new(),
            placing: Vec::new(),
        };
        let mut refs = vec![
            Refs::None,
            Refs::None,
            Refs::At([HEADER as u32 + 8].into()),
            Refs::Host,
            Refs::At([HEADER as u32, HEADER as u32 + 8, HEADER as u32 + 16].into()),
            Refs::None,
            Refs::None,
            Refs::None,
            Refs::None,
            Refs::At([HEADER as u32].into()),
            Refs::At([HEADER as u32, HEADER as u32 + 8, HEADER as u32 + 16].into()),
        ];
        refs.extend(Kind::ALL.map(|k| match k {
            Kind::Ref => Refs::Elements,
            _ => Refs::None,
        }));
        let mut all = Shapes {
            places: Vec::new(),
            objects: Vec::new(),
            flat: Vec::new(),
            listed: HashSet::new(),
        };
        for (id, variants) in layouts.objects() {
            let first = all.objects.len();
            for (tag, fields) in variants.iter().enumerate() {
                let mut o = plan.place(fields)?;
                o.shape = refs.len() as ShapeId;
                refs.push(match o.refs.is_empty() {
                    true => Refs::None,
                    false => Refs::At(o.refs.clone().into()),
                });
                all.objects.push((id, tag as u32, o));
            }
            let (Ty::Struct(t) | Ty::Enum(t)) = id else {
                return None;
            };
            let t = t.raw() as usize;
            if all.places.len() <= t {
                all.places.resize(t + 1, (0, 0));
            }
            all.places[t] = (first as u32, (all.objects.len() - first) as u32);
        }
        if flat {
            all.flatten(layouts, &mut refs);
        }
        Some((all, refs))
    }

    // Adds the shapes of arrays that hold the value structs of `layouts` themselves.
    fn flatten(&mut self, layouts: &Layouts, refs: &mut Vec<Refs>) {
        for (ty, _, o) in &self.objects {
            let Ty::Struct(id) = *ty else { continue };
            if !layouts.is_value(id) {
                continue;
            }
            // Every element has an address of its own.
            let size = o.body.next_multiple_of(o.align).max(1);
            let at: Vec<u32> = o.refs.iter().map(|at| at - HEADER as u32).collect();
            self.flat.push((id, size));
            refs.push(match at.is_empty() {
                true => Refs::None,
                false => Refs::Strided {
                    size: size as u32,
                    at: at.into(),
                },
            });
        }
    }

    /// The shape of an array that holds structs of type `t` itself, and the bytes of each.
    pub fn flat_array(&self, t: Ty) -> Option<(ShapeId, usize)> {
        let i = self.flat.iter().position(|(id, _)| Ty::Struct(*id) == t)?;
        let first = OBJECTS as usize + self.objects.len();
        Some(((first + i) as ShapeId, self.flat[i].1))
    }

    /// Whether structs lie inside arrays and objects.
    pub fn any_flat(&self) -> bool {
        !self.flat.is_empty()
    }

    /// Whether structs of type `t` may lie inside other objects.
    pub fn is_flat(&self, t: TyId) -> bool {
        self.flat.iter().any(|(id, _)| *id == t)
    }

    /// The type and the size of the structs in an array of shape `s`.
    pub fn flat_elem(&self, s: ShapeId) -> Option<(TyId, usize)> {
        let i = (s as usize).checked_sub(OBJECTS as usize + self.objects.len())?;
        self.flat.get(i).copied()
    }

    pub fn array(elem: Kind) -> ShapeId {
        ARRAYS + elem as ShapeId
    }

    pub fn object(&self, ty: TyId) -> Option<&Object> {
        self.variant(ty, 0)
    }

    pub fn variant(&self, ty: TyId, tag: u32) -> Option<&Object> {
        let (first, n) = *self.places.get(ty.raw() as usize)?;
        (tag < n).then(|| &self.objects[(first + tag) as usize].2)
    }

    /// The elements of an array of shape `s`.
    pub fn elem(s: ShapeId) -> Option<Kind> {
        Kind::ALL.get(s.checked_sub(ARRAYS)? as usize).copied()
    }

    /// The struct or variant of shape `s`: its type, its tag and where its fields are. `None` for
    /// text, arrays and built-in types.
    pub fn of_shape(&self, s: ShapeId) -> Option<(Ty, u32, &Object)> {
        let i = s.checked_sub(OBJECTS)?;
        self.objects
            .get(i as usize)
            .map(|(t, tag, o)| (*t, *tag, o))
    }

    /// The type and the tag of `of_shape`.
    pub fn type_of(&self, s: ShapeId) -> Option<(Ty, u32)> {
        self.of_shape(s).map(|(t, tag, _)| (t, tag))
    }
}

// Where the fields of each type go.
struct Plan<'a> {
    layouts: &'a Layouts,
    flat: bool,
    // What the value structs met so far look like, `None` for those kept as objects.
    inner: HashMap<TyId, Option<Struct>>,
    // Those being placed.
    placing: Vec<TyId>,
}

// A struct inside another object: its size, its alignment and its references, from its start.
#[derive(Clone)]
struct Struct {
    body: usize,
    align: usize,
    refs: Vec<u32>,
}

impl Plan<'_> {
    // `None` in the outer `Option` if the type contains itself, which the checker rejects.
    fn inner(&mut self, t: Ty) -> Option<Option<(TyId, Struct)>> {
        let Ty::Struct(id) = t else { return Some(None) };
        if !self.flat || !self.layouts.is_value(id) {
            return Some(None);
        }
        if let Some(known) = self.inner.get(&id) {
            return Some(known.clone().map(|s| (id, s)));
        }
        let fields: Vec<Ty> = self.layouts.fields(t)?.iter().map(|(_, t)| *t).collect();
        if self.placing.contains(&id) {
            return None;
        }
        self.placing.push(id);
        let o = self.place(&fields)?;
        self.placing.pop();
        let made = (o.body <= INLINE).then(|| Struct {
            body: o.body,
            align: o.align,
            refs: o.refs.iter().map(|at| at - HEADER as u32).collect(),
        });
        self.inner.insert(id, made.clone());
        Some(made.map(|s| (id, s)))
    }

    // The place of each field. The shape is left for the caller.
    fn place(&mut self, fields: &[Ty]) -> Option<Object> {
        let mut end = HEADER;
        let mut o = Object {
            shape: 0,
            body: 0,
            slots: Vec::with_capacity(fields.len()),
            refs: Vec::new(),
            align: 1,
            inner: Vec::new(),
        };
        for (i, t) in fields.iter().enumerate() {
            let inner = self.inner(*t)?;
            let kind = match &inner {
                Some(_) => Kind::Inline,
                None => Kind::of(*t)?,
            };
            let (size, align) = match &inner {
                Some((_, s)) => (s.body, s.align),
                None => (kind.size(), kind.size()),
            };
            let at = end.next_multiple_of(align);
            end = at + size;
            let at = u32::try_from(at).ok()?;
            match inner {
                Some((id, s)) => {
                    o.refs.extend(s.refs.iter().map(|r| r + at));
                    o.inner.push((i as u32, id));
                }
                None if kind == Kind::Ref => o.refs.push(at),
                None => {}
            }
            o.slots.push(Slot { at, kind });
            o.align = o.align.max(align);
        }
        o.body = end - HEADER;
        u32::try_from(end).ok()?;
        Some(o)
    }
}
