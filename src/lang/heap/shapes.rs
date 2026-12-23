// The shapes of one program (docs/design/heap.md): what every kind of object is made of and where
// its fields are. Fields keep their declaration order, each aligned to its own size, and a class
// begins with the fields of its parent, so a field has one place in a class and all below it.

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
}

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
}

impl Shapes {
    /// The shapes of the types of `layouts`, and what `Heap::new` needs to know of them. `None` if
    /// a type holds what the heap cannot.
    pub fn of(layouts: &Layouts) -> Option<(Shapes, Vec<Refs>)> {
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
        };
        for (id, variants) in layouts.objects() {
            let first = all.objects.len();
            for (tag, fields) in variants.iter().enumerate() {
                let (slots, body) = place(fields)?;
                let at: Vec<u32> = slots
                    .iter()
                    .filter(|s| s.kind == Kind::Ref)
                    .map(|s| s.at)
                    .collect();
                let o = Object {
                    shape: refs.len() as ShapeId,
                    body,
                    slots,
                };
                all.objects.push((id, tag as u32, o));
                refs.push(if at.is_empty() {
                    Refs::None
                } else {
                    Refs::At(at.into())
                });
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
        Some((all, refs))
    }

    /// Adds the shapes of arrays that hold the value structs of `layouts` themselves.
    pub fn flatten(&mut self, layouts: &Layouts, refs: &mut Vec<Refs>) {
        for (ty, _, o) in &self.objects {
            let Ty::Struct(id) = *ty else { continue };
            if !layouts.is_value(id) {
                continue;
            }
            let align = o.slots.iter().map(|s| s.kind.size()).max().unwrap_or(1);
            // Every element has an address of its own.
            let size = o.body.next_multiple_of(align).max(1);
            let at: Vec<u32> = o
                .slots
                .iter()
                .filter(|s| s.kind == Kind::Ref)
                .map(|s| s.at - HEADER as u32)
                .collect();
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

// The place of each field and the bytes they take together.
fn place(fields: &[Ty]) -> Option<(Vec<Slot>, usize)> {
    let mut end = HEADER;
    let mut slots = Vec::with_capacity(fields.len());
    for t in fields {
        let kind = Kind::of(*t)?;
        let at = end.next_multiple_of(kind.size());
        slots.push(Slot {
            at: u32::try_from(at).ok()?,
            kind,
        });
        end = at + kind.size();
    }
    Some((slots, end - HEADER))
}
