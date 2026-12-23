// Where native code finds the parts of values built by the runtime. `Value` is `repr(u8)`, so its
// own layout is fixed: the tag byte first, then the payload. The buffer pointer inside a `Vec` is
// std's choice, so it is looked up once on real values; if that fails, native code asks the
// helpers for every address (`Layout::probe` gives `None`).

use std::cell::RefCell;
use std::mem::{offset_of, size_of};

use super::super::array::ArrayData;
use super::super::interp::{value_tag, Value};
use super::super::record::{EnumVal, StructVal};
use super::{ARRAY, ENUM, NATIVE, STRUCT};

/// Bytes from one `Value` of a buffer to the next.
pub const VALUE_BYTES: i64 = size_of::<Value>() as i64;
/// Payload offset of an `int`, a `double` or an `Rc` in a `Value`.
pub const WORD: i32 = 8;
/// Payload offset of a `boolean`.
pub const BOOL: i32 = 1;

#[derive(Clone, Copy)]
pub struct Layout {
    /// The type (`TyId`) and the fields buffer pointer in a `StructVal`.
    pub struct_ty: i32,
    pub struct_fields: i32,
    /// The payload buffer pointer in an `EnumVal`.
    pub enum_fields: i32,
    /// The variant (`u32`) in an `EnumVal`.
    pub enum_tag: i32,
    /// The tag (`u8`), the elements pointer and the length of an array in its `RefCell`.
    pub array_tag: i32,
    pub array_ptr: i32,
    pub array_len: i32,
}

// Byte offsets of the buffer pointer and the length in a `Vec<T>`.
fn vec_words<T: Clone>(x: &T) -> Option<(usize, usize)> {
    const WORDS: usize = 3;
    if size_of::<Vec<T>>() != WORDS * 8 || size_of::<usize>() != 8 {
        return None;
    }
    let find = |v: &Vec<T>| {
        // SAFETY: a `Vec` is a pointer, a capacity and a length: three initialized words with no
        // padding (its size is checked above).
        let words = unsafe { std::ptr::from_ref(v).cast::<[usize; WORDS]>().read() };
        let only = |w: usize| {
            let mut at = (0..WORDS).filter(|k| words[*k] == w);
            at.next().filter(|_| at.next().is_none())
        };
        Some((8 * only(v.as_ptr() as usize)?, 8 * only(v.len())?))
    };
    let mut long = Vec::with_capacity(7);
    long.push(x.clone());
    let words = find(&long)?;
    long.push(x.clone());
    (find(&long) == Some(words)).then_some(words)
}

// The same for the `Vec` of every kind of array, or `None` when they differ.
fn array_words() -> Option<(usize, usize)> {
    let words = vec_words(&Value::Unit)?;
    let same = [
        vec_words(&0i64),
        vec_words(&0f64),
        vec_words(&false),
        vec_words(&0i32),
        vec_words(&0i16),
        vec_words(&0i8),
        vec_words(&0f32),
    ];
    same.iter().all(|w| *w == Some(words)).then_some(words)
}

impl Layout {
    pub fn probe() -> Option<Layout> {
        let (ptr, len) = array_words()?;
        let cell: RefCell<Vec<Value>> = RefCell::default();
        let inner = cell.as_ptr() as usize - std::ptr::from_ref(&cell) as usize;
        let array = RefCell::new(ArrayData::Int(Vec::new()));
        let tag = array.as_ptr() as usize - std::ptr::from_ref(&array) as usize;
        // The `Vec` of a `repr(u8)` enum comes after the tag, at its own alignment.
        let vec = tag + std::mem::align_of::<Vec<i64>>();
        Some(Layout {
            array_tag: tag as i32,
            array_ptr: (vec + ptr) as i32,
            array_len: (vec + len) as i32,
            struct_ty: offset_of!(StructVal, ty) as i32,
            struct_fields: (offset_of!(StructVal, fields) + inner + ptr) as i32,
            enum_fields: (offset_of!(EnumVal, fields) + ptr) as i32,
            enum_tag: offset_of!(EnumVal, tag) as i32,
        })
    }
}

/// The tag byte of a `Value` holding a reference of `kind` (`None` for a boxed one, whose
/// element is not a bare `Rc`).
pub fn tag(kind: u8) -> Option<u8> {
    match kind {
        ARRAY => Some(value_tag::ARRAY),
        STRUCT => Some(value_tag::STRUCT),
        ENUM => Some(value_tag::ENUM),
        NATIVE => Some(value_tag::NATIVE),
        _ => None,
    }
}
