// JSON values: the built-in type `Json` and the pure module `std.json` (parse, stringify and
// constructors). A `Json` value is immutable: arrays and objects are built from values that
// already exist, so no value can contain itself and nesting is bounded by `MAX_DEPTH`, which also
// bounds every recursive walk below (printing, dropping). Numbers keep the form they were written
// in: an integer literal that fits in 64 bits is an `int`, anything else a `double`, so
// `parse(stringify(v))` gives back `v`. Every engine runs this code through `Machine`, so results
// and step charges agree everywhere.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use super::ast::Ty;
use super::diag::{Code, Diagnostic, Span};
use super::interp::Value;
use super::machine::{checked_index, internal, Machine, R, STR_BYTE_STEPS};
use super::msg;
use super::native::{self, NativeVal, Obj};
use super::pure::Arg;

/// Deepest nesting of arrays and objects a `Json` value may have.
pub const MAX_DEPTH: usize = 256;

/// The contents of one `Json` value.
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(Rc<str>),
    Array(Vec<Rc<NativeVal>>),
    // Members in insertion order and an index from name to member.
    Object(Vec<(Rc<str>, Rc<NativeVal>)>, HashMap<Rc<str>, usize>),
}

pub struct JsonNode {
    pub v: Json,
    // 0 for scalars, one more than the deepest member for arrays and objects.
    pub depth: usize,
}

impl std::fmt::Debug for JsonNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Shared members can make the text far larger than the value: show small values only.
        let nodes = Shared::READER;
        if text_len(&nodes, Some(self), None, 0, 4096) > 4096 {
            return write!(f, "Json({})", nodes.view(Some(self)).kind());
        }
        let mut out = String::new();
        write_value(&nodes, Some(self), &mut out, None, 0);
        f.write_str(&out)
    }
}

/// What a `Json` value is, in either heap; arrays and objects with their length.
pub enum View<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(&'a str),
    Array(usize),
    Object(usize),
}

impl View<'_> {
    /// `null`, `boolean`, `number`, `string`, `array` or `object`.
    pub fn kind(&self) -> &'static str {
        match self {
            View::Null => "null",
            View::Bool(_) => "boolean",
            View::Int(_) | View::Double(_) => "number",
            View::Str(_) => "string",
            View::Array(_) => "array",
            View::Object(_) => "object",
        }
    }
}

/// A value to make; `Nodes::text` makes strings.
pub enum New<N: Nodes + ?Sized> {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Array(Vec<N::Node>),
    Object(N::Members),
}

/// Where the values are: reference counted (`Shared`) or in the traced heap (`ir::Objects`).
/// Neither charges for anything.
pub trait Nodes {
    type Node: Clone;
    type At<'a>: Copy
    where
        Self: 'a;
    type Name;
    // What helps to make the names of one text.
    type Names: Default;
    // The members of an object that is being built: a repeated name keeps its first position and
    // takes the last value, like `Map.put`.
    type Members: Default;

    fn at(n: &Self::Node) -> Self::At<'_>;
    /// The same for the same node only.
    fn id(n: Self::At<'_>) -> usize;
    fn view<'a>(&'a self, n: Self::At<'a>) -> View<'a>;
    /// 0 for scalars, one more than the deepest member for arrays and objects.
    fn depth(&self, n: Self::At<'_>) -> usize;
    /// An item of an array or the value of a member, below the length `view` gives.
    fn child<'a>(&'a self, n: Self::At<'a>, i: usize) -> Self::At<'a>;
    fn node(&self, n: Self::At<'_>, i: usize) -> Self::Node;
    fn name_at<'a>(&'a self, n: Self::At<'a>, i: usize) -> &'a str;
    /// The member called `k`.
    fn find(&self, n: Self::At<'_>, k: &str) -> Option<usize>;

    fn name(&mut self, names: &mut Self::Names, s: &str, span: Span) -> R<Self::Name>;
    /// Whether the name is new.
    fn put(&self, o: &mut Self::Members, k: Self::Name, v: Self::Node) -> bool;
    fn text(&mut self, s: &str, span: Span) -> R<Self::Node>;
    fn make(&mut self, v: New<Self>, depth: usize, span: Span) -> R<Self::Node>;
}

/// The value `j` of `a` in `b`, with the same sharing.
pub fn copy<'a, A: Nodes, B: Nodes>(
    a: &'a A,
    j: A::At<'a>,
    b: &mut B,
    done: &mut HashMap<usize, B::Node>,
    span: Span,
) -> R<B::Node> {
    if let Some(n) = done.get(&A::id(j)) {
        return Ok(n.clone());
    }
    let v = match a.view(j) {
        View::Null => New::Null,
        View::Bool(x) => New::Bool(x),
        View::Int(x) => New::Int(x),
        View::Double(x) => New::Double(x),
        View::Str(s) => return b.text(s, span),
        View::Array(n) => {
            let items = (0..n).map(|i| copy(a, a.child(j, i), b, done, span));
            New::Array(items.collect::<R<_>>()?)
        }
        View::Object(n) => {
            let mut o = B::Members::default();
            for i in 0..n {
                let k = b.name(&mut B::Names::default(), a.name_at(j, i), span)?;
                let v = copy(a, a.child(j, i), b, done, span)?;
                b.put(&mut o, k, v);
            }
            New::Object(o)
        }
    };
    let n = b.make(v, a.depth(j), span)?;
    done.insert(A::id(j), n.clone());
    Ok(n)
}

/// The values of the reference counted heap.
pub struct Shared {
    // `Option<Json>`.
    opt: Ty,
}

impl Shared {
    // For reading only: finding the type takes longer than most methods.
    const READER: Shared = Shared { opt: Ty::Error };

    pub fn new() -> Shared {
        Shared {
            opt: native::option_of(json_ty()),
        }
    }

    fn val(&self, v: Json, depth: usize) -> Rc<NativeVal> {
        native::json_val(JsonNode { v, depth }, self.opt)
    }
}

#[derive(Default)]
pub struct Members {
    list: Vec<(Rc<str>, Rc<NativeVal>)>,
    index: HashMap<Rc<str>, usize>,
}

impl Nodes for Shared {
    type Node = Rc<NativeVal>;
    // `None` never happens: every node is an `Obj::Json`.
    type At<'a> = Option<&'a JsonNode>;
    type Name = Rc<str>;
    type Names = ();
    type Members = Members;

    fn at(n: &Rc<NativeVal>) -> Option<&JsonNode> {
        match &n.obj {
            Obj::Json(j) => Some(j),
            _ => None,
        }
    }

    fn id(n: Option<&JsonNode>) -> usize {
        n.map_or(0, |j| std::ptr::from_ref(j) as usize)
    }

    fn view<'a>(&'a self, n: Option<&'a JsonNode>) -> View<'a> {
        match n.map(|j| &j.v) {
            None | Some(Json::Null) => View::Null,
            Some(Json::Bool(b)) => View::Bool(*b),
            Some(Json::Int(n)) => View::Int(*n),
            Some(Json::Double(x)) => View::Double(*x),
            Some(Json::Str(s)) => View::Str(s),
            Some(Json::Array(items)) => View::Array(items.len()),
            Some(Json::Object(members, _)) => View::Object(members.len()),
        }
    }

    fn depth(&self, n: Option<&JsonNode>) -> usize {
        n.map_or(0, |j| j.depth)
    }

    fn child<'a>(&'a self, n: Option<&'a JsonNode>, i: usize) -> Option<&'a JsonNode> {
        match &n?.v {
            Json::Array(items) => Shared::at(&items[i]),
            Json::Object(members, _) => Shared::at(&members[i].1),
            _ => None,
        }
    }

    fn node(&self, n: Option<&JsonNode>, i: usize) -> Rc<NativeVal> {
        match n.map(|j| &j.v) {
            Some(Json::Array(items)) => items[i].clone(),
            Some(Json::Object(members, _)) => members[i].1.clone(),
            _ => self.val(Json::Null, 0),
        }
    }

    fn name_at<'a>(&'a self, n: Option<&'a JsonNode>, i: usize) -> &'a str {
        match n.map(|j| &j.v) {
            Some(Json::Object(members, _)) => &members[i].0,
            _ => "",
        }
    }

    fn find(&self, n: Option<&JsonNode>, k: &str) -> Option<usize> {
        match &n?.v {
            Json::Object(_, index) => index.get(k).copied(),
            _ => None,
        }
    }

    fn name(&mut self, _names: &mut (), s: &str, _span: Span) -> R<Rc<str>> {
        Ok(Rc::from(s))
    }

    fn put(&self, o: &mut Members, k: Rc<str>, v: Rc<NativeVal>) -> bool {
        match o.index.get(&k) {
            Some(&i) => {
                o.list[i].1 = v;
                false
            }
            None => {
                o.index.insert(k.clone(), o.list.len());
                o.list.push((k, v));
                true
            }
        }
    }

    fn text(&mut self, s: &str, _span: Span) -> R<Rc<NativeVal>> {
        Ok(self.val(Json::Str(Rc::from(s)), 0))
    }

    fn make(&mut self, v: New<Self>, depth: usize, _span: Span) -> R<Rc<NativeVal>> {
        let v = match v {
            New::Null => Json::Null,
            New::Bool(b) => Json::Bool(b),
            New::Int(n) => Json::Int(n),
            New::Double(x) => Json::Double(x),
            New::Array(items) => Json::Array(items),
            New::Object(o) => Json::Object(o.list, o.index),
        };
        Ok(self.val(v, depth))
    }
}

/// The `Json` type.
pub fn json_ty() -> Ty {
    Ty::native("Json")
}

// Memory charged per value and per object member, like `List` elements.
const NODE_BYTES: u64 =
    (std::mem::size_of::<NativeVal>() + 2 * std::mem::size_of::<usize>()) as u64;
const MEMBER_BYTES: u64 = (std::mem::size_of::<(Rc<str>, Rc<NativeVal>)>()
    + std::mem::size_of::<(Rc<str>, usize)>()) as u64;
const ITEM_BYTES: u64 = std::mem::size_of::<Rc<NativeVal>>() as u64;

fn node_rc(v: Value, span: Span) -> R<Rc<NativeVal>> {
    match v {
        Value::Native(n) if matches!(n.obj, Obj::Json(_)) => Ok(n),
        _ => Err(internal(span)),
    }
}

fn kind_error(j: &View, want: &str, span: Span) -> Diagnostic {
    Diagnostic::new(Code::JsonKind, span, msg::json_kind(j.kind(), want))
}

// A syntax error at a byte offset, or a diagnostic (step limit, cancellation) that ends the run.
enum Fail {
    Syntax(usize, String),
    Stop(Diagnostic),
}

impl From<Diagnostic> for Fail {
    fn from(d: Diagnostic) -> Self {
        Fail::Stop(d)
    }
}

struct Parser<'s, 'n, N: Nodes> {
    s: &'s [u8],
    i: usize,
    span: Span,
    nodes: &'n mut N,
    names: N::Names,
}

impl<'s, N: Nodes> Parser<'s, '_, N> {
    fn fail<T>(&self, what: String) -> Result<T, Fail> {
        Err(Fail::Syntax(self.i, what))
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.i) {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn unexpected<T>(&self) -> Result<T, Fail> {
        match self.text_at(self.i) {
            Some(c) => self.fail(msg::json_unexpected(c)),
            None => self.fail(msg::json_end()),
        }
    }

    // The character starting at byte `i` (the input is UTF-8 text).
    fn text_at(&self, i: usize) -> Option<char> {
        std::str::from_utf8(&self.s[i..]).ok()?.chars().next()
    }

    fn expect(&mut self, b: u8) -> Result<(), Fail> {
        if self.peek() == Some(b) {
            self.i += 1;
            Ok(())
        } else {
            self.unexpected()
        }
    }

    fn make(&mut self, m: &mut Machine<'_>, v: New<N>, depth: usize) -> Result<N::Node, Fail> {
        m.charge_json(self.span)?;
        Ok(self.nodes.make(v, depth, self.span)?)
    }

    fn value(&mut self, m: &mut Machine<'_>, level: usize) -> Result<N::Node, Fail> {
        self.ws();
        match self.peek() {
            Some(b'{') => {
                if level >= MAX_DEPTH {
                    return self.fail(msg::json_too_deep(MAX_DEPTH));
                }
                self.i += 1;
                let mut members = N::Members::default();
                let mut depth = 0;
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                } else {
                    loop {
                        self.ws();
                        if self.peek() != Some(b'"') {
                            return self.unexpected();
                        }
                        let k = self.string()?;
                        let k = self.nodes.name(&mut self.names, &k, self.span)?;
                        self.ws();
                        self.expect(b':')?;
                        let v = self.value(m, level + 1)?;
                        depth = depth.max(self.nodes.depth(N::at(&v)) + 1);
                        if self.nodes.put(&mut members, k, v) {
                            m.charge_node(MEMBER_BYTES, self.span)?;
                        }
                        self.ws();
                        match self.peek() {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.unexpected(),
                        }
                    }
                }
                self.make(m, New::Object(members), depth.max(1))
            }
            Some(b'[') => {
                if level >= MAX_DEPTH {
                    return self.fail(msg::json_too_deep(MAX_DEPTH));
                }
                self.i += 1;
                let mut items = Vec::new();
                let mut depth = 0;
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                } else {
                    loop {
                        let v = self.value(m, level + 1)?;
                        depth = depth.max(self.nodes.depth(N::at(&v)) + 1);
                        m.charge_node(ITEM_BYTES, self.span)?;
                        items.push(v);
                        self.ws();
                        match self.peek() {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.unexpected(),
                        }
                    }
                }
                self.make(m, New::Array(items), depth.max(1))
            }
            Some(b'"') => {
                let s = self.string()?;
                m.charge_json(self.span)?;
                Ok(self.nodes.text(&s, self.span)?)
            }
            Some(b't') => self.word(m, "true", New::Bool(true)),
            Some(b'f') => self.word(m, "false", New::Bool(false)),
            Some(b'n') => self.word(m, "null", New::Null),
            Some(b'-' | b'0'..=b'9') => {
                let v = self.number()?;
                self.make(m, v, 0)
            }
            _ => self.unexpected(),
        }
    }

    fn word(&mut self, m: &mut Machine<'_>, w: &str, v: New<N>) -> Result<N::Node, Fail> {
        if self.s[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            self.make(m, v, 0)
        } else {
            self.unexpected()
        }
    }

    // RFC 8259 numbers: an optional minus, an integer part without leading zeros, then an
    // optional fraction and exponent.
    fn number(&mut self) -> Result<New<N>, Fail> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let from = p.i;
            while let Some(b'0'..=b'9') = p.peek() {
                p.i += 1;
            }
            p.i - from
        };
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let int_start = self.i;
        if digits(self) == 0 || (self.s[int_start] == b'0' && self.i - int_start > 1) {
            self.i = start;
            return self.fail(msg::json_bad_number());
        }
        let mut integer = true;
        if self.peek() == Some(b'.') {
            self.i += 1;
            integer = false;
            if digits(self) == 0 {
                self.i = start;
                return self.fail(msg::json_bad_number());
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.i += 1;
            integer = false;
            if let Some(b'+' | b'-') = self.peek() {
                self.i += 1;
            }
            if digits(self) == 0 {
                self.i = start;
                return self.fail(msg::json_bad_number());
            }
        }
        // Only ASCII bytes were consumed.
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
        if integer {
            if let Ok(n) = text.parse::<i64>() {
                return Ok(New::Int(n));
            }
        }
        match text.parse::<f64>() {
            Ok(x) if x.is_finite() => Ok(New::Double(x)),
            _ => {
                self.i = start;
                self.fail(msg::json_bad_number())
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Fail> {
        let h = self.s.get(self.i..self.i + 4).and_then(|h| {
            std::str::from_utf8(h)
                .ok()
                .filter(|t| t.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|t| u32::from_str_radix(t, 16).ok())
        });
        match h {
            Some(v) => {
                self.i += 4;
                Ok(v)
            }
            None => self.fail(msg::json_bad_escape()),
        }
    }

    // A string literal starting at the opening quote.
    fn string(&mut self) -> Result<Cow<'s, str>, Fail> {
        let s = self.s;
        self.i += 1;
        let mut out = String::new();
        loop {
            let run = self.i;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.i += 1;
            }
            // The run is a slice of UTF-8 text cut at ASCII bytes.
            let text = std::str::from_utf8(&s[run..self.i]).unwrap_or("");
            match self.peek() {
                None => return self.fail(msg::json_end()),
                Some(b'"') => {
                    self.i += 1;
                    if out.is_empty() {
                        return Ok(Cow::Borrowed(text));
                    }
                    out.push_str(text);
                    return Ok(Cow::Owned(out));
                }
                Some(b'\\') => {
                    out.push_str(text);
                    let at = self.i;
                    self.i += 1;
                    let c = match self.peek() {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            self.i += 1;
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                // A high surrogate must be followed by an escaped low one.
                                if !self.s[self.i..].starts_with(b"\\u") {
                                    self.i = at;
                                    return self.fail(msg::json_bad_escape());
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    self.i = at;
                                    return self.fail(msg::json_bad_escape());
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            match char::from_u32(code) {
                                Some(c) => {
                                    out.push(c);
                                    continue;
                                }
                                None => {
                                    self.i = at;
                                    return self.fail(msg::json_bad_escape());
                                }
                            }
                        }
                        _ => {
                            self.i = at;
                            return self.fail(msg::json_bad_escape());
                        }
                    };
                    self.i += 1;
                    out.push(c);
                }
                Some(_) => return self.fail(msg::json_control_char()),
            }
        }
    }
}

// `"line 2, column 5"` of a byte offset, counting characters.
fn line_col(s: &str, at: usize) -> (usize, usize) {
    let before = &s[..at.min(s.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    (line, col)
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// A `double` always shows a fraction or an exponent (`1.0`, `1e300`), so it reads back as a
// `double`; `{:?}` is the shortest text that reads back as the same number.
fn write_double(x: f64, out: &mut String) {
    out.push_str(&format!("{x:?}"));
}

// The text of `j`: compact, or indented by `indent` spaces per level.
fn write_value<'a, N: Nodes>(
    nodes: &'a N,
    j: N::At<'a>,
    out: &mut String,
    indent: Option<usize>,
    level: usize,
) {
    let newline = |out: &mut String, level: usize| {
        if let Some(n) = indent {
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', n * level));
        }
    };
    let (n, object) = match nodes.view(j) {
        View::Null => return out.push_str("null"),
        View::Bool(b) => return out.push_str(if b { "true" } else { "false" }),
        View::Int(n) => return out.push_str(&n.to_string()),
        View::Double(x) => return write_double(x, out),
        View::Str(s) => return write_str(s, out),
        View::Array(n) => (n, false),
        View::Object(n) => (n, true),
    };
    out.push(if object { '{' } else { '[' });
    for i in 0..n {
        if i > 0 {
            out.push(',');
        }
        newline(out, level + 1);
        if object {
            write_str(nodes.name_at(j, i), out);
            out.push(':');
            if indent.is_some() {
                out.push(' ');
            }
        }
        write_value(nodes, nodes.child(j, i), out, indent, level + 1);
    }
    if n > 0 {
        newline(out, level);
    }
    out.push(if object { '}' } else { ']' });
}

// Length of `write_value`'s text, computed without building it, or some length above `cap`.
// Shared members count once per occurrence, so the text can be far larger than the value; the
// walk stops once it passes `cap`, so it visits at most `cap` values.
fn text_len<'a, N: Nodes>(
    nodes: &'a N,
    j: N::At<'a>,
    indent: Option<usize>,
    level: usize,
    cap: u64,
) -> u64 {
    let nl = |level: usize| indent.map_or(0, |n| 1 + (n * level) as u64);
    let quoted = |s: &str| {
        let mut out = String::new();
        write_str(s, &mut out);
        out.len() as u64
    };
    let (count, object) = match nodes.view(j) {
        View::Null => return 4,
        View::Bool(b) => return 4 + u64::from(!b),
        View::Int(n) => return n.to_string().len() as u64,
        View::Double(x) => return format!("{x:?}").len() as u64,
        View::Str(s) => return quoted(s),
        View::Array(n) => (n, false),
        View::Object(n) => (n, true),
    };
    let mut n: u64 = 2;
    for i in 0..count {
        if n > cap {
            return n;
        }
        n = n
            .saturating_add(u64::from(i > 0))
            .saturating_add(nl(level + 1));
        if object {
            let name = quoted(nodes.name_at(j, i));
            n = n.saturating_add(name + 1 + u64::from(indent.is_some()));
        }
        let rest = cap.saturating_sub(n);
        n = n.saturating_add(text_len(nodes, nodes.child(j, i), indent, level + 1, rest));
    }
    if count > 0 {
        n = n.saturating_add(nl(level));
    }
    n
}

/// What a method of a `Json` value gives, charged for except for what holds it.
pub enum Got {
    Plain(Value),
    Kind(&'static str),
    // The text the value is.
    Text,
    // A child.
    Item(usize),
    // `Some` or `None` of a child.
    Maybe(Option<usize>),
    // All names or items, as many as this.
    Keys(usize),
    Items(usize),
}

impl Machine<'_> {
    fn charge_node(&mut self, bytes: u64, span: Span) -> R<()> {
        self.charge_work(bytes.saturating_mul(STR_BYTE_STEPS), span)
    }

    /// Charges for one value.
    pub fn charge_json(&mut self, span: Span) -> R<()> {
        self.charge_node(NODE_BYTES, span)
    }

    fn json_option(&mut self, v: Option<Value>, span: Span) -> R<Value> {
        let ty = native::option_of(json_ty());
        let name = if v.is_some() { "Some" } else { "None" };
        let (tag, _) = self
            .layouts()
            .variant(ty, name)
            .ok_or_else(|| internal(span))?;
        self.new_enum(ty, tag, v.into_iter().collect(), span)
    }

    fn json_new<N: Nodes>(
        &mut self,
        nodes: &mut N,
        v: New<N>,
        depth: usize,
        span: Span,
    ) -> R<N::Node> {
        if depth > MAX_DEPTH {
            return Err(Diagnostic::new(
                Code::StdArgument,
                span,
                msg::json_too_deep(MAX_DEPTH),
            ));
        }
        self.charge_json(span)?;
        nodes.make(v, depth, span)
    }

    /// `json.ofArray` and `json.ofList`.
    pub fn json_array<N: Nodes>(
        &mut self,
        nodes: &mut N,
        items: Vec<N::Node>,
        span: Span,
    ) -> R<N::Node> {
        self.charge_node((items.len() as u64).saturating_mul(ITEM_BYTES), span)?;
        let deepest = items.iter().map(|v| nodes.depth(N::at(v))).max();
        self.json_new(nodes, New::Array(items), 1 + deepest.unwrap_or(0), span)
    }

    /// `json.ofMap`.
    pub fn json_object<N: Nodes>(
        &mut self,
        nodes: &mut N,
        entries: Vec<(N::Name, N::Node)>,
        span: Span,
    ) -> R<N::Node> {
        let steps = (entries.len() as u64).saturating_mul(MEMBER_BYTES * STR_BYTE_STEPS);
        self.charge(steps, span)?;
        let mut members = N::Members::default();
        let mut depth = 1;
        for (k, v) in entries {
            depth = depth.max(nodes.depth(N::at(&v)) + 1);
            nodes.put(&mut members, k, v);
        }
        self.json_new(nodes, New::Object(members), depth, span)
    }

    /// `json.ofNull`, `ofBoolean`, `ofInt` and `ofDouble`.
    pub fn json_plain<N: Nodes>(
        &mut self,
        nodes: &mut N,
        function: &str,
        arg: Option<&Value>,
        span: Span,
    ) -> R<N::Node> {
        let v = match (function, arg) {
            ("ofNull", None) => New::Null,
            ("ofBoolean", Some(Value::Bool(b))) => New::Bool(*b),
            ("ofInt", Some(Value::Int(n))) => New::Int(*n),
            ("ofDouble", Some(Value::Double(x))) => {
                if !x.is_finite() {
                    return Err(Diagnostic::new(
                        Code::StdArgument,
                        span,
                        msg::json_not_finite(*x),
                    ));
                }
                New::Double(*x)
            }
            ("ofDouble", Some(Value::Int(n))) => New::Double(*n as f64),
            _ => return Err(internal(span)),
        };
        self.json_new(nodes, v, 0, span)
    }

    /// `json.stringify` and `json.pretty`.
    pub fn json_text<'a, N: Nodes>(
        &mut self,
        nodes: &'a N,
        j: N::At<'a>,
        pretty: bool,
        span: Span,
    ) -> R<String> {
        let indent = pretty.then_some(2);
        // Size the text before building it, so the budget refuses huge results.
        let cap = self.steps_left() / STR_BYTE_STEPS;
        let n = text_len(nodes, j, indent, 0, cap);
        self.charge_work(n.saturating_mul(STR_BYTE_STEPS), span)?;
        let mut out = String::new();
        write_value(nodes, j, &mut out, indent, 0);
        Ok(out)
    }

    /// A function of `std.json`. Arguments are evaluated (text already charged).
    pub fn json_fn(&mut self, function: &str, args: Vec<Value>, span: Span) -> R<Value> {
        let nodes = &mut Shared::new();
        let arg = args.into_iter().next();
        let made = match (function, arg) {
            ("parse", Some(Value::Str(s))) => {
                let ty = super::pure::parse_result(json_ty());
                let made = self.json_parse(nodes, &s, span)?;
                let tag = self.parsed_tag(ty, made.is_ok(), span)?;
                let v = match made {
                    Ok(v) => Value::Native(v),
                    Err(e) => Value::Str(Rc::from(e)),
                };
                return self.new_enum(ty, tag, vec![v], span);
            }
            ("stringify" | "pretty", Some(v)) => {
                let j = node_rc(v, span)?;
                let s = self.json_text(nodes, Shared::at(&j), function == "pretty", span)?;
                return Ok(Value::Str(Rc::from(s)));
            }
            ("ofString", Some(Value::Str(s))) => {
                self.charge_json(span)?;
                nodes.val(Json::Str(s), 0)
            }
            ("ofArray", Some(Value::Array(a))) => {
                let a = a.borrow();
                let items = (0..a.len()).map(|i| node_rc(a.get(i), span));
                self.json_array(nodes, items.collect::<R<_>>()?, span)?
            }
            ("ofList", Some(Value::Native(l))) => {
                let items = native::list_items(&l).ok_or_else(|| internal(span))?;
                let items = items.into_iter().map(|v| node_rc(v, span));
                self.json_array(nodes, items.collect::<R<_>>()?, span)?
            }
            ("ofMap", Some(Value::Native(m))) => {
                let entries = native::map_entries(&m).ok_or_else(|| internal(span))?;
                let entries = entries.into_iter().map(|(k, v)| match k {
                    Value::Str(k) => Ok((k, node_rc(v, span)?)),
                    _ => Err(internal(span)),
                });
                self.json_object(nodes, entries.collect::<R<_>>()?, span)?
            }
            (_, arg) => self.json_plain(nodes, function, arg.as_ref(), span)?,
        };
        Ok(Value::Native(made))
    }

    /// `json.parse`: the value, or `line L, column C: what`.
    pub fn json_parse<N: Nodes>(
        &mut self,
        nodes: &mut N,
        s: &str,
        span: Span,
    ) -> R<Result<N::Node, String>> {
        self.charge_text(s.len(), span)?;
        let mut p = Parser {
            s: s.as_bytes(),
            i: 0,
            span,
            nodes,
            names: N::Names::default(),
        };
        let parsed = p.value(self, 0).and_then(|v| {
            p.ws();
            if p.i < p.s.len() {
                p.fail(msg::json_trailing())
            } else {
                Ok(v)
            }
        });
        match parsed {
            Ok(v) => Ok(Ok(v)),
            Err(Fail::Stop(d)) => Err(d),
            Err(Fail::Syntax(at, what)) => {
                let (line, col) = line_col(s, at);
                let text = msg::json_syntax(line, col, &what);
                self.charge_text(text.len(), span)?;
                Ok(Err(text))
            }
        }
    }

    /// A method of a `Json` value in either heap; the call is charged already.
    pub fn json_got<'a, N: Nodes>(
        &mut self,
        nodes: &'a N,
        j: N::At<'a>,
        name: &str,
        arg: Arg,
        span: Span,
    ) -> R<Got> {
        let v = nodes.view(j);
        let plain = |v| Ok(Got::Plain(v));
        match (name, &v) {
            ("kind", _) => {
                let k = v.kind();
                self.charge_text(k.len(), span)?;
                Ok(Got::Kind(k))
            }
            ("isNull", _) => plain(Value::Bool(matches!(v, View::Null))),
            ("asBoolean", View::Bool(b)) => plain(Value::Bool(*b)),
            ("asBoolean", _) => Err(kind_error(&v, "boolean", span)),
            ("asInt", View::Int(n)) => plain(Value::Int(*n)),
            ("asInt", _) => Err(kind_error(&v, "int", span)),
            ("asDouble", View::Int(n)) => plain(Value::Double(*n as f64)),
            ("asDouble", View::Double(x)) => plain(Value::Double(*x)),
            ("asDouble", _) => Err(kind_error(&v, "number", span)),
            ("asString", View::Str(_)) => Ok(Got::Text),
            ("asString", _) => Err(kind_error(&v, "string", span)),
            ("size", View::Array(n) | View::Object(n)) => plain(Value::Int(*n as i64)),
            ("size", _) => Err(kind_error(&v, "array or object", span)),
            ("at", View::Array(n)) => {
                let Arg::Int(i) = arg else {
                    return Err(internal(span));
                };
                Ok(Got::Item(checked_index(i, *n, span)?))
            }
            ("items", View::Array(n)) => Ok(Got::Items(*n)),
            ("at" | "items", _) => Err(kind_error(&v, "array", span)),
            ("get" | "has", View::Object(_)) => {
                let Arg::Text(k) = arg else {
                    return Err(internal(span));
                };
                self.charge_text(k.len(), span)?;
                let found = nodes.find(j, k);
                if name == "has" {
                    return plain(Value::Bool(found.is_some()));
                }
                Ok(Got::Maybe(found))
            }
            ("keys", View::Object(n)) => {
                let bytes = (0..*n).map(|i| nodes.name_at(j, i).len()).sum();
                self.charge_text(bytes, span)?;
                Ok(Got::Keys(*n))
            }
            ("get" | "has" | "keys", _) => Err(kind_error(&v, "object", span)),
            _ => Err(internal(span)),
        }
    }

    /// A method of a `Json` value (`native_method` charged the call).
    pub fn json_method(
        &mut self,
        j: &JsonNode,
        name: &str,
        args: Vec<Value>,
        span: Span,
    ) -> R<Value> {
        let nodes = Shared::READER;
        let arg = match args.first() {
            Some(Value::Int(n)) => Arg::Int(*n),
            Some(Value::Str(s)) => Arg::Text(s),
            _ => Arg::Other,
        };
        let at = Some(j);
        match self.json_got(&nodes, at, name, arg, span)? {
            Got::Plain(v) => Ok(v),
            Got::Kind(k) => Ok(Value::Str(Rc::from(k))),
            Got::Text => match &j.v {
                Json::Str(s) => Ok(Value::Str(s.clone())),
                _ => Err(internal(span)),
            },
            Got::Item(i) => Ok(Value::Native(nodes.node(at, i))),
            Got::Maybe(i) => {
                let v = i.map(|i| Value::Native(nodes.node(at, i)));
                self.json_option(v, span)
            }
            Got::Keys(_) => {
                let Json::Object(members, _) = &j.v else {
                    return Err(internal(span));
                };
                let vals = members.iter().map(|(k, _)| Value::Str(k.clone())).collect();
                self.array_lit(Ty::array_of(Ty::String), vals, span)
            }
            Got::Items(n) => {
                let vals = (0..n).map(|i| Value::Native(nodes.node(at, i))).collect();
                self.array_lit(Ty::array_of(json_ty()), vals, span)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::line_col;

    #[test]
    fn positions_count_characters() {
        assert_eq!(line_col("ab", 1), (1, 2));
        assert_eq!(line_col("a\nbé c", 6), (2, 4));
    }
}
