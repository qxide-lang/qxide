// Pure library functions shared by every engine: the `std.math` module and the methods of
// `String` values. They run inside the interpreter (never through `Host`), so every host allows
// them and they may appear inside an `if` on a measured bit. Text work is charged per byte before
// any large result is built, so the step budget also bounds the memory they allocate.

use std::borrow::Cow;
use std::rc::Rc;

use super::array::ArrayData;
use super::ast::Ty;
use super::diag::{Code, Diagnostic, Span};
use super::interp::Value;
use super::machine::{internal, Machine, Made, R};
use super::msg;
use super::stdlib::HostValue;

/// Standard modules implemented here (and in src/lang/json.rs) instead of by the host.
pub const MODULES: &[&str] = &["math", "path", "json", "test"];

pub fn is_pure_module(module: &str) -> bool {
    MODULES.contains(&module)
}

/// `std.math.sqrt` and the like: a qualified name of a pure function.
pub fn is_pure_fn(qualified: &str) -> bool {
    qualified
        .strip_prefix("std.")
        .and_then(|r| r.split_once('.'))
        .is_some_and(|(m, _)| is_pure_module(m))
}

/// Pure functions that may run inside an `if` on a measured bit: all but `std.test`, whose
/// failure would not depend on the measured value (build-time code runs once, whatever the bit).
pub fn allowed_in_bit_if(qualified: &str) -> bool {
    is_pure_fn(qualified) && !qualified.starts_with("std.test.")
}

/// Methods of `String` values: name, parameter types, result type.
pub const STRING_METHODS: &[(&str, &[Ty], Ty)] = &[
    ("length", &[], Ty::Int),
    ("substring", &[Ty::Int, Ty::Int], Ty::String),
    ("charAt", &[Ty::Int], Ty::String),
    ("indexOf", &[Ty::String], Ty::Int),
    ("contains", &[Ty::String], Ty::Boolean),
    ("startsWith", &[Ty::String], Ty::Boolean),
    ("endsWith", &[Ty::String], Ty::Boolean),
    ("toUpperCase", &[], Ty::String),
    ("toLowerCase", &[], Ty::String),
    ("trim", &[], Ty::String),
    ("replace", &[Ty::String, Ty::String], Ty::String),
    ("repeat", &[Ty::Int], Ty::String),
    ("parseInt", &[], Ty::Int),
    ("parseLong", &[], Ty::Int),
    ("parseDouble", &[], Ty::Double),
    // Listed with their `Ok` type; they return `Result<int, String>` (`string_method`).
    ("tryParseInt", &[], Ty::Int),
    (TRY_PARSE_I32, &[], Ty::I32),
    ("tryParseLong", &[], Ty::Int),
    ("tryParseDouble", &[], Ty::Double),
];

/// What `tryParseInt` is in the 2026 edition, whose `int` has 32 bits; no program can write it.
pub const TRY_PARSE_I32: &str = "tryParseInt:32";

/// Methods the first edition does not have.
pub fn modern_method(name: &str) -> bool {
    matches!(name, "parseLong" | "tryParseLong" | TRY_PARSE_I32)
}

/// The name of a method as a program writes it.
pub fn shown_method(name: &str) -> &str {
    name.strip_suffix(":32").unwrap_or(name)
}

/// The `Ok` type of `tryParseInt` and the like.
pub fn try_parse_ok(name: &str) -> Option<Ty> {
    match name {
        "tryParseInt" | "tryParseLong" => Some(Ty::Int),
        TRY_PARSE_I32 => Some(Ty::I32),
        "tryParseDouble" => Some(Ty::Double),
        _ => None,
    }
}

/// `Result<ok, String>` of the prelude.
pub fn parse_result(ok: Ty) -> Ty {
    Ty::instance(Ty::enum_named("Result"), &[ok, Ty::String])
}

/// Methods of `String` values that take or return `String[]`.
pub const STRING_ARRAY_METHODS: &[&str] = &["split", "splitWhitespace", "lines", "chars", "join"];

/// Name, parameter types and result type of the `String` method `name`.
pub fn string_method(name: &str) -> Option<(&'static str, Vec<Ty>, Ty)> {
    let texts = || Ty::array_of(Ty::String);
    if let Some(&n) = STRING_ARRAY_METHODS.iter().find(|n| **n == name) {
        return Some(match n {
            "split" => (n, vec![Ty::String], texts()),
            "join" => (n, vec![texts()], Ty::String),
            _ => (n, vec![], texts()),
        });
    }
    STRING_METHODS
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|&(n, p, r)| match try_parse_ok(n) {
            Some(ok) => (n, p.to_vec(), parse_result(ok)),
            None => (n, p.to_vec(), r),
        })
}

// The number in `s`: a sign, digits with an optional fraction, and an exponent. Rust also reads
// `inf` and `nan`, which are not numbers here.
fn parse_double(s: &str) -> Option<f64> {
    let s = s.trim();
    let digits = |b: u8| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E');
    s.bytes().all(digits).then(|| s.parse().ok()).flatten()
}

fn num(v: &HostValue, span: Span) -> R<f64> {
    match v {
        HostValue::Double(x) => Ok(*x),
        // `int` arguments widen to `double` like at any call.
        HostValue::Int(n) => Ok(*n as f64),
        _ => Err(internal(span)),
    }
}

fn int(v: &HostValue, span: Span) -> R<i64> {
    match v {
        HostValue::Int(n) => Ok(*n),
        _ => Err(internal(span)),
    }
}

fn overflow(span: Span) -> Diagnostic {
    Diagnostic::new(Code::Overflow, span, msg::overflow())
}

/// One `std.math` function. Results are those of Rust's `f64` methods on the running platform;
/// `sqrt`, `floor`, `ceil`, `round`, `trunc`, `abs`, `min` and `max` are exact everywhere.
pub fn math(function: &str, args: &[HostValue], span: Span) -> R<HostValue> {
    let x = |i: usize| num(&args[i], span);
    let n = |i: usize| int(&args[i], span);
    let d = |v: f64| Ok(HostValue::Double(v));
    match (function, args.len()) {
        ("sqrt", 1) => d(x(0)?.sqrt()),
        ("cbrt", 1) => d(x(0)?.cbrt()),
        ("exp", 1) => d(x(0)?.exp()),
        ("log", 1) => d(x(0)?.ln()),
        ("log10", 1) => d(x(0)?.log10()),
        ("log2", 1) => d(x(0)?.log2()),
        ("sin", 1) => d(x(0)?.sin()),
        ("cos", 1) => d(x(0)?.cos()),
        ("tan", 1) => d(x(0)?.tan()),
        ("asin", 1) => d(x(0)?.asin()),
        ("acos", 1) => d(x(0)?.acos()),
        ("atan", 1) => d(x(0)?.atan()),
        ("sinh", 1) => d(x(0)?.sinh()),
        ("cosh", 1) => d(x(0)?.cosh()),
        ("tanh", 1) => d(x(0)?.tanh()),
        ("floor", 1) => d(x(0)?.floor()),
        ("ceil", 1) => d(x(0)?.ceil()),
        // Halfway cases away from zero, like C `round`.
        ("round", 1) => d(x(0)?.round()),
        ("trunc", 1) => d(x(0)?.trunc()),
        ("abs", 1) => d(x(0)?.abs()),
        ("pow", 2) => d(x(0)?.powf(x(1)?)),
        ("atan2", 2) => d(x(0)?.atan2(x(1)?)),
        ("hypot", 2) => d(x(0)?.hypot(x(1)?)),
        // Java `Math.min`/`max`: NaN if either argument is NaN, and -0.0 is below 0.0.
        ("min", 2) => {
            let (a, b) = (x(0)?, x(1)?);
            d(if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == b {
                // Equal values differ at most in the sign of zero.
                f64::from_bits(a.to_bits() | b.to_bits())
            } else {
                a.min(b)
            })
        }
        ("max", 2) => {
            let (a, b) = (x(0)?, x(1)?);
            d(if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == b {
                f64::from_bits(a.to_bits() & b.to_bits())
            } else {
                a.max(b)
            })
        }
        ("isNaN", 1) => Ok(HostValue::Bool(x(0)?.is_nan())),
        ("isFinite", 1) => Ok(HostValue::Bool(x(0)?.is_finite())),
        ("absInt", 1) => n(0)?
            .checked_abs()
            .map(HostValue::Int)
            .ok_or_else(|| overflow(span)),
        ("minInt", 2) => Ok(HostValue::Int(n(0)?.min(n(1)?))),
        ("maxInt", 2) => Ok(HostValue::Int(n(0)?.max(n(1)?))),
        ("powInt", 2) => {
            let (b, e) = (n(0)?, n(1)?);
            if e < 0 {
                return Err(Diagnostic::new(
                    Code::StdArgument,
                    span,
                    msg::negative_exponent(e),
                ));
            }
            // 0, 1 and -1 never overflow, whatever the exponent.
            let power = match b {
                -1 => Some(if e % 2 == 0 { 1 } else { -1 }),
                0 | 1 if e > 0 => Some(b),
                _ => b.checked_pow(u32::try_from(e).unwrap_or(u32::MAX)),
            };
            power.map(HostValue::Int).ok_or_else(|| overflow(span))
        }
        // Two's-complement arithmetic that wraps instead of stopping (hashes, PRNGs).
        ("wrappingAdd", 2) => Ok(HostValue::Int(n(0)?.wrapping_add(n(1)?))),
        ("wrappingSub", 2) => Ok(HostValue::Int(n(0)?.wrapping_sub(n(1)?))),
        ("wrappingMul", 2) => Ok(HostValue::Int(n(0)?.wrapping_mul(n(1)?))),
        // The IEEE 754 bits, as Java's `Double` and `Float` methods give them: one NaN.
        ("doubleToLongBits", 1) => Ok(HostValue::Int(match x(0)? {
            v if v.is_nan() => 0x7ff8_0000_0000_0000,
            v => v.to_bits() as i64,
        })),
        ("longBitsToDouble", 1) => d(f64::from_bits(n(0)? as u64)),
        ("floatToIntBits", 1) => Ok(HostValue::Int(match x(0)? as f32 {
            v if v.is_nan() => 0x7fc0_0000,
            v => i64::from(v.to_bits() as i32),
        })),
        // The low 32 bits.
        ("intBitsToFloat", 1) => d(f64::from(f32::from_bits(n(0)? as u32))),
        _ => Err(internal(span)),
    }
}

// The start of a long text, for a diagnostic.
fn shown(s: &str) -> String {
    const MAX: usize = 32;
    match s.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

// `std.path` works on text alone, the same on every platform: `/` and `\` both separate
// components, `C:` before a separator is a drive, and `join` and `normalize` write `/`.
fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

// The root of `p` (separators, or `C:` and one separator; empty for a relative path) and the rest.
fn split_root(p: &str) -> (&str, &str) {
    let b = p.as_bytes();
    let end = if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && is_sep(b[2] as char)
    {
        3
    } else {
        p.len() - p.trim_start_matches(is_sep).len()
    };
    p.split_at(end)
}

// The root written with `/`.
fn root_text(root: &str) -> String {
    match root.as_bytes() {
        [] => String::new(),
        [d, b':', ..] => format!("{}:/", *d as char),
        _ => "/".into(),
    }
}

// The last component: what is left after trailing separators are dropped.
fn file_name(p: &str) -> &str {
    let (_, rest) = split_root(p);
    let rest = rest.trim_end_matches(is_sep);
    rest.rsplit(is_sep).next().unwrap_or("")
}

// `name` split at its last dot; a leading dot belongs to the stem (`.bashrc` has no extension).
fn stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(i) => (&name[..i], &name[i + 1..]),
    }
}

// `s` as a quoted literal (escapes make white space visible), cut after 200 characters.
fn quoted(s: &str) -> String {
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{:?}...", &s[..i]),
        None => format!("{s:?}"),
    }
}

/// One `std.test` assertion: nothing when it holds, else the run-time error `Q0422`.
pub fn assertion(function: &str, args: &[HostValue], span: Span) -> R<HostValue> {
    let text = |i: usize| match args.get(i) {
        Some(HostValue::Str(s)) => Ok(s.as_str()),
        _ => Err(internal(span)),
    };
    let flag = |i: usize| match args.get(i) {
        Some(HostValue::Bool(b)) => Ok(*b),
        _ => Err(internal(span)),
    };
    let failed = |m: String| Err(Diagnostic::new(Code::AssertFailed, span, m));
    match function {
        "assertTrue" if !flag(0)? => failed(msg::assert_failed(text(1)?)),
        "assertFalse" if flag(0)? => failed(msg::assert_failed(text(1)?)),
        "assertEquals" if text(0)? != text(1)? => {
            failed(msg::assert_not_equal(&quoted(text(0)?), &quoted(text(1)?)))
        }
        "fail" => failed(msg::assert_failed(text(0)?)),
        "assertTrue" | "assertFalse" | "assertEquals" => Ok(HostValue::Unit),
        _ => Err(internal(span)),
    }
}

/// One `std.path` function on paths given as text.
pub fn path(function: &str, args: &[HostValue], span: Span) -> R<HostValue> {
    let text = |i: usize| match args.get(i) {
        Some(HostValue::Str(s)) => Ok(s.as_str()),
        _ => Err(internal(span)),
    };
    let s = |v: String| Ok(HostValue::Str(v));
    match function {
        // `child` alone when it is absolute, like Java's `Path.resolve`.
        "join" => {
            let (base, child) = (text(0)?, text(1)?);
            if base.is_empty() || !split_root(child).0.is_empty() {
                return s(child.to_string());
            }
            if child.is_empty() {
                return s(base.to_string());
            }
            let trimmed = base.trim_end_matches(is_sep);
            if trimmed.is_empty() || trimmed.len() < split_root(base).0.len() {
                // `base` is a root such as `/` or `C:/`.
                return s(format!("{base}{child}"));
            }
            s(format!("{trimmed}/{child}"))
        }
        "fileName" => s(file_name(text(0)?).to_string()),
        // Everything before the last component, without trailing separators; the root stays.
        "parent" => {
            let p = text(0)?;
            let (root, rest) = split_root(p);
            let rest = rest.trim_end_matches(is_sep);
            let parent = match rest.rfind(is_sep) {
                Some(i) => format!("{root}{}", rest[..i].trim_end_matches(is_sep)),
                None if rest.is_empty() => String::new(),
                None => root.to_string(),
            };
            s(parent)
        }
        "extension" => s(stem_ext(file_name(text(0)?)).1.to_string()),
        "stem" => s(stem_ext(file_name(text(0)?)).0.to_string()),
        "isAbsolute" => Ok(HostValue::Bool(!split_root(text(0)?).0.is_empty())),
        // `/` separators, no empty or `.` components, and `x/..` removed; `..` that would climb
        // above a root is dropped, above a relative start it is kept. An empty result is `.`.
        "normalize" => {
            let (root, rest) = split_root(text(0)?);
            let mut parts: Vec<&str> = Vec::new();
            for c in rest.split(is_sep) {
                match c {
                    "" | "." => {}
                    ".." if parts.last().is_some_and(|l| *l != "..") => {
                        parts.pop();
                    }
                    ".." if !root.is_empty() => {}
                    c => parts.push(c),
                }
            }
            let out = format!("{}{}", root_text(root), parts.join("/"));
            s(if out.is_empty() { ".".into() } else { out })
        }
        _ => Err(internal(span)),
    }
}

// Byte offset of the char at `index` (chars, like `len`), or the end for `index == chars`.
fn char_offset(s: &str, index: usize) -> Option<usize> {
    if index == 0 {
        return Some(0);
    }
    s.char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
        .nth(index)
}

/// An argument of a `String` method.
pub enum Arg<'a> {
    Int(i64),
    Text(&'a str),
    Texts(Vec<&'a str>),
    Other,
}

fn as_text(v: &Value) -> Option<&Rc<str>> {
    match v {
        Value::Str(t) => Some(t),
        _ => None,
    }
}

// The characters of `s`.
fn char_texts(s: &str) -> impl Iterator<Item = &str> {
    s.char_indices().map(|(i, c)| &s[i..i + c.len_utf8()])
}

impl Machine<'_> {
    /// `text_method` on the values of the reference counted heap.
    pub fn str_method(
        &mut self,
        name: &str,
        recv: Value,
        args: Vec<Value>,
        span: Span,
    ) -> R<Value> {
        let Value::Str(s) = recv else {
            return Err(internal(span));
        };
        // Only `join` takes an array.
        let parts: Vec<Rc<str>> = match args.first() {
            Some(Value::Array(a)) => match &*a.borrow() {
                ArrayData::Other(parts) => parts.iter().filter_map(as_text).cloned().collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let arg = |i: usize| match args.get(i) {
            Some(Value::Int(n)) => Arg::Int(*n),
            Some(Value::Str(t)) => Arg::Text(t),
            Some(Value::Array(_)) => Arg::Texts(parts.iter().map(|p| &**p).collect()),
            _ => Arg::Other,
        };
        let args = [arg(0), arg(1)];
        let made = self.text_method(name, &s, &args, span)?;
        self.value_of(made, span)
    }

    /// A method of a `String`: every method charges the bytes it reads and builds
    /// (`STR_BYTE_STEPS` each).
    pub fn text_method<'a>(
        &mut self,
        name: &str,
        s: &'a str,
        args: &'a [Arg<'a>],
        span: Span,
    ) -> R<Made<'a>> {
        let text = |i: usize| match args.get(i) {
            Some(Arg::Text(t)) => Ok(*t),
            _ => Err(internal(span)),
        };
        let int = |i: usize| match args.get(i) {
            Some(Arg::Int(n)) => Ok(*n),
            _ => Err(internal(span)),
        };
        self.charge_text(s.len(), span)?;
        let built = |m: &mut Self, out: Cow<'a, str>| -> R<Made<'a>> {
            m.charge_text(out.len(), span)?;
            Ok(Made::Text(out))
        };
        let is = |b: bool| Ok(Made::Plain(Value::Bool(b)));
        let count = |n: usize| Ok(Made::Plain(Value::Int(n as i64)));
        match name {
            "length" => count(s.chars().count()),
            "substring" => {
                let (a, b) = (int(0)?, int(1)?);
                let n = s.chars().count();
                let range = usize::try_from(a)
                    .ok()
                    .zip(usize::try_from(b).ok())
                    .filter(|&(a, b)| a <= b && b <= n);
                let Some((a, b)) = range else {
                    return Err(Diagnostic::new(
                        Code::IndexOutOfBounds,
                        span,
                        msg::substring_range(a, b, n),
                    ));
                };
                // One byte a character: they are where they are counted.
                if n == s.len() {
                    return built(self, Cow::Borrowed(&s[a..b]));
                }
                let (i, j) = (char_offset(s, a), char_offset(s, b));
                let (Some(i), Some(j)) = (i, j) else {
                    return Err(internal(span));
                };
                built(self, Cow::Borrowed(&s[i..j]))
            }
            "charAt" => {
                let k = int(0)?;
                let at = usize::try_from(k).ok();
                match at.and_then(|k| char_texts(s).nth(k)) {
                    Some(c) => built(self, Cow::Borrowed(c)),
                    None => Err(Diagnostic::new(
                        Code::IndexOutOfBounds,
                        span,
                        msg::index_out_of_bounds(k, s.chars().count()),
                    )),
                }
            }
            "indexOf" => {
                let t = text(0)?;
                self.charge_text(t.len(), span)?;
                match s.find(t) {
                    Some(at) => count(s[..at].chars().count()),
                    None => Ok(Made::Plain(Value::Int(-1))),
                }
            }
            "contains" | "startsWith" | "endsWith" => {
                let t = text(0)?;
                self.charge_text(t.len(), span)?;
                is(match name {
                    "contains" => s.contains(t),
                    "startsWith" => s.starts_with(t),
                    _ => s.ends_with(t),
                })
            }
            // Case mapping can grow the text (`ß` -> `SS`), at most 3x per char.
            "toUpperCase" | "toLowerCase" => {
                self.charge_text(s.len().saturating_mul(3), span)?;
                let out = if name == "toUpperCase" {
                    s.to_uppercase()
                } else {
                    s.to_lowercase()
                };
                built(self, Cow::Owned(out))
            }
            "trim" => built(self, Cow::Borrowed(s.trim())),
            "replace" => {
                let (from, to) = (text(0)?, text(1)?);
                self.charge_text(from.len().saturating_add(to.len()), span)?;
                // Size the result before building it, so the budget refuses huge results.
                let hits = if from.is_empty() {
                    s.chars().count() + 1
                } else {
                    s.matches(from).count()
                };
                let size = (s.len() - hits.saturating_mul(from.len()).min(s.len()))
                    .saturating_add(hits.saturating_mul(to.len()));
                self.charge_text(size, span)?;
                Ok(Made::Text(Cow::Owned(s.replace(from, to))))
            }
            "repeat" => {
                let k = int(0)?;
                let Ok(k) = usize::try_from(k) else {
                    return Err(Diagnostic::new(
                        Code::StdArgument,
                        span,
                        msg::negative_repeat(k),
                    ));
                };
                self.charge_text(s.len().saturating_mul(k), span)?;
                Ok(Made::Text(Cow::Owned(s.repeat(k))))
            }
            "parseInt" | "parseLong" => match s.trim().parse::<i64>() {
                Ok(n) => Ok(Made::Plain(Value::Int(n))),
                Err(_) => {
                    let ty = if name == "parseInt" { "int" } else { "long" };
                    let text = msg::parse_number(&shown(s), ty);
                    Err(Diagnostic::new(Code::ParseNumber, span, text))
                }
            },
            "parseDouble" => match parse_double(s) {
                Some(v) => Ok(Made::Plain(Value::Double(v))),
                None => Err(Diagnostic::new(
                    Code::ParseNumber,
                    span,
                    msg::parse_number(&shown(s), "double"),
                )),
            },
            // `Ok(value)`, or `Err(message)` with the text `parseInt` would stop with.
            "tryParseInt" | TRY_PARSE_I32 | "tryParseLong" | "tryParseDouble" => {
                let whole = s.trim().parse::<i64>().ok();
                let small = whole.filter(|n| i32::try_from(*n).is_ok());
                let (ok, parsed, ty) = match name {
                    "tryParseInt" => (Ty::Int, whole.map(Value::Int), "int"),
                    "tryParseLong" => (Ty::Int, whole.map(Value::Int), "long"),
                    TRY_PARSE_I32 => (Ty::I32, small.map(Value::Int), "int"),
                    _ => (Ty::Double, parse_double(s).map(Value::Double), "double"),
                };
                let made = match parsed {
                    Some(v) => Ok(v),
                    None => {
                        let text = msg::parse_number(&shown(s), ty);
                        self.charge_text(text.len(), span)?;
                        Err(text)
                    }
                };
                Ok(Made::Parsed(parse_result(ok), made))
            }
            // Pieces between separators, empty ones included (`"a,,b"` gives three), like Rust's
            // `split`; an empty separator is an error.
            "split" => {
                let sep = text(0)?;
                self.charge_text(sep.len(), span)?;
                if sep.is_empty() {
                    return Err(Diagnostic::new(
                        Code::StdArgument,
                        span,
                        msg::empty_separator(),
                    ));
                }
                let n = s.matches(sep).count() + 1;
                self.charge_texts(n, s.len() - (n - 1) * sep.len(), span)?;
                Ok(Made::Texts(n, Box::new(s.split(sep))))
            }
            // Runs of Unicode white space separate the pieces; none are empty.
            "splitWhitespace" => {
                let n = s.split_whitespace().count();
                self.charge_texts(n, s.len(), span)?;
                Ok(Made::Texts(n, Box::new(s.split_whitespace())))
            }
            // Lines end at a line feed (a carriage return before it is dropped); a final line feed
            // adds no empty line.
            "lines" => {
                let n = s.lines().count();
                self.charge_texts(n, s.len(), span)?;
                Ok(Made::Texts(n, Box::new(s.lines())))
            }
            // One one-character `String` per Unicode scalar value.
            "chars" => {
                let n = s.chars().count();
                self.charge_texts(n, s.len(), span)?;
                Ok(Made::Texts(n, Box::new(char_texts(s))))
            }
            // `", ".join(parts)`: the parts with the receiver between them.
            "join" => {
                let Some(Arg::Texts(parts)) = args.first() else {
                    return Err(internal(span));
                };
                let mut size = s.len().saturating_mul(parts.len().saturating_sub(1));
                for p in parts {
                    size = size.saturating_add(p.len());
                }
                self.charge_text(size, span)?;
                Ok(Made::Text(Cow::Owned(parts.join(s))))
            }
            _ => Err(internal(span)),
        }
    }
}
