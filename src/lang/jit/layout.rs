// Where native code finds the parts of values built by the runtime. `Value` is `repr(u8)`, so its
// own layout is fixed: the tag byte first, then the payload. The buffer pointer inside a `Vec` is
// std's choice, so it is looked up once on real values; if that fails, native code asks the
// helpers for every address (`Layout::probe` gives `None`).

use std::cell::RefCell;
use std::mem::{offset_of, size_of};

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
    /// The fields buffer pointer in a `StructVal`.
    pub struct_fields: i32,
    /// The payload buffer pointer in an `EnumVal`.
    pub enum_fields: i32,
    /// The variant (`u32`) in an `EnumVal`.
    pub enum_tag: i32,
}

// Byte offset of the buffer pointer in a `Vec<Value>`.
fn vec_pointer() -> Option<usize> {
    const WORDS: usize = 3;
    if size_of::<Vec<Value>>() != WORDS * 8 || size_of::<usize>() != 8 {
        return None;
    }
    let find = |v: &Vec<Value>| {
        // SAFETY: a `Vec` is a pointer, a capacity and a length: three initialized words with no
        // padding (its size is checked above).
        let words = unsafe { std::ptr::from_ref(v).cast::<[usize; WORDS]>().read() };
        let mut at = words.iter().enumerate();
        let (k, _) = at.find(|(_, w)| **w == v.as_ptr() as usize)?;
        at.all(|(_, w)| *w != v.as_ptr() as usize).then_some(8 * k)
    };
    let mut long = Vec::with_capacity(7);
    long.push(Value::Int(1));
    let k = find(&long)?;
    (find(&vec![Value::Unit, Value::Unit]) == Some(k)).then_some(k)
}

impl Layout {
    pub fn probe() -> Option<Layout> {
        let ptr = vec_pointer()?;
        let cell: RefCell<Vec<Value>> = RefCell::default();
        let inner = cell.as_ptr() as usize - std::ptr::from_ref(&cell) as usize;
        Some(Layout {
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
