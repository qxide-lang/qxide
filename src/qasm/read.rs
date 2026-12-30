// Reads OpenQASM 3 (and the parts of OpenQASM 2 that version 3 kept) into a `Circuit`. The text is
// executed as it is parsed: loops are unrolled, gate definitions are expanded where they are
// called, and what is left are the operations of `Op`.
//
// A statement that has no counterpart in a circuit is an error, never skipped. Only `barrier`,
// `pragma` and annotations are, because they do not change what a circuit computes.

use crate::circuit::{Circuit, Op};
use crate::gates::{inverse, Base, StandardGate};
use crate::unitary::{same, unitary};
use crate::Gate;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

// Text can ask for far more work than its length: loops, powers and nested definitions multiply.
const MAX_OPS: usize = 4 << 20;
const MAX_STEPS: usize = 20_000_000;
const MAX_QUBITS: usize = 1 << 20;
const MAX_DEPTH: usize = 100;
// Of a condition, and the length of one case.
const MAX_CASES: usize = 1 << 10;
const MAX_DIGITS: usize = 400;

/// Why a text is not an OpenQASM 3 program that [`Circuit::from_qasm`] can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QasmError {
    line: usize,
    column: usize,
    message: String,
}

impl QasmError {
    /// The line of the error, counted from 1.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The column of the error in characters, counted from 1.
    pub fn column(&self) -> usize {
        self.column
    }

    /// What is wrong, without the position.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for QasmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for QasmError {}

type Result<T> = std::result::Result<T, QasmError>;

impl Circuit {
    /// Reads an OpenQASM 3 program.
    ///
    /// Supported: `qubit` and `bit` registers (also `qreg` and `creg`) and physical qubits (`$0`),
    /// gate calls with the modifiers `ctrl`, `negctrl`, `inv` and `pow`, gate definitions,
    /// `gphase`, `measure`, `reset`, `if`/`else` on measured bits, `for` loops over constants,
    /// `const` declarations and `let` aliases. The gates of `stdgates.inc` need its `include`, as
    /// the specification says; OpenQASM 2 programs with `qelib1.inc` are read too. Definitions
    /// are expanded, except those of the other [`StandardGate`]s, and `barrier` is dropped.
    ///
    /// Everything else, such as `def`, `while`, `input` and timing, is reported as an error.
    ///
    /// ```
    /// let bell = "OPENQASM 3.0; include \"stdgates.inc\";
    ///     qubit[2] q; bit[2] c; h q[0]; cx q[0], q[1]; c = measure q;";
    /// let circuit = qxide::Circuit::from_qasm(bell)?;
    /// let bits = circuit.bits();
    /// let shot = circuit.simulate(7);
    /// assert_eq!(shot.get(bits[0]), shot.get(bits[1]));
    /// # Ok::<(), qxide::QasmError>(())
    /// ```
    pub fn from_qasm(src: &str) -> std::result::Result<Circuit, QasmError> {
        let tokens = lex(src)?;
        let mut reader = Reader {
            src,
            tokens,
            at: 0,
            version2: false,
            circuit: Circuit::new(),
            out: Vec::new(),
            scopes: vec![Scope::default()],
            included: &[],
            defs: Vec::new(),
            by_name: HashMap::new(),
            limit: usize::MAX,
            branch: 0,
            depth: 0,
            steps: 0,
            ops: 0,
            physical: None,
        };
        reader.program()?;
        let mut circuit = reader.circuit;
        for op in &reader.out {
            circuit.join_groups(op);
        }
        circuit.ops = reader.out;
        Ok(circuit)
    }
}

// Names of `stdgates.inc` and `qelib1.inc`. `CX` and `U` need no include.
const STDGATES: &[&str] = &[
    "p", "x", "y", "z", "h", "s", "sdg", "t", "tdg", "sx", "rx", "ry", "rz", "cx", "cy", "cz",
    "cp", "crx", "cry", "crz", "ch", "swap", "ccx", "cswap", "cu", "phase", "cphase", "id", "u1",
    "u2", "u3",
];
const QELIB1: &[&str] = &[
    "u3", "u2", "u1", "cx", "id", "u0", "u", "p", "x", "y", "z", "h", "s", "sdg", "t", "tdg", "rx",
    "ry", "rz", "sx", "sxdg", "cz", "cy", "swap", "ch", "ccx", "cswap", "crx", "cry", "crz", "cu1",
    "cp", "cu3", "csx", "cu", "rxx", "rzz", "rccx", "rc3x", "c3x", "c3sqrtx", "c4x",
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok<'a> {
    Ident(&'a str),
    Int(i64),
    // A whole number beyond `i64`, which only a register can be compared with.
    Big(&'a str),
    Float(f64),
    Str(&'a str),
    Physical(usize),
    Sym(&'static str),
    End,
}

const SYMBOLS: &[&str] = &[
    "->", "==", "!=", "<=", ">=", "&&", "||", "++", "**", "{", "}", "(", ")", "[", "]", ";", ",",
    ":", "=", "@", "!", "+", "-", "*", "/", "%", "<", ">", "&", "|", "^", "~", ".",
];

fn error_at(src: &str, at: usize, message: String) -> QasmError {
    let before = &src[..at];
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    QasmError {
        line: before.matches('\n').count() + 1,
        column: before[start..].chars().count() + 1,
        message,
    }
}

fn lex(src: &str) -> Result<Vec<(Tok<'_>, usize)>> {
    let mut out = Vec::new();
    let mut at = 0;
    let word = |c: char| c == '_' || c.is_alphanumeric();
    while let Some(c) = src[at..].chars().next() {
        let rest = &src[at..];
        // Only looked for where it is needed: a text can be one long line.
        let line_len = || rest.find('\n').unwrap_or(rest.len());
        if c.is_whitespace() || c == '\u{feff}' {
            at += c.len_utf8();
        } else if rest.starts_with("//") || c == '#' || rest.starts_with("pragma ") {
            at += line_len();
        } else if c == '@'
            && src[..at]
                .trim_end_matches([' ', '\t'])
                .ends_with(['\n', '\r'])
        {
            // An annotation takes the whole line; a modifier's `@` never begins one.
            let after = rest[1..].chars().next();
            if after.is_some_and(word) {
                at += line_len();
            } else {
                out.push((Tok::Sym("@"), at));
                at += 1;
            }
        } else if let Some(comment) = rest.strip_prefix("/*") {
            let end = comment.find("*/");
            let end =
                end.ok_or_else(|| error_at(src, at, "this comment is never closed".into()))?;
            at += end + 4;
        } else if c.is_ascii_digit()
            || (c == '.' && rest[1..].starts_with(|d: char| d.is_ascii_digit()))
        {
            let (tok, len) = number(rest).map_err(|m| error_at(src, at, m))?;
            out.push((tok, at));
            at += len;
        } else if word(c) {
            let len = rest.find(|c| !word(c)).unwrap_or(rest.len());
            out.push((Tok::Ident(&rest[..len]), at));
            at += len;
        } else if c == '"' {
            let end = rest[1..line_len()].find('"');
            let end = end.ok_or_else(|| error_at(src, at, "this string is never closed".into()))?;
            out.push((Tok::Str(&rest[1..end + 1]), at));
            at += end + 2;
        } else if c == '$' {
            let digits = rest[1..].find(|c: char| !c.is_ascii_digit());
            let digits = &rest[1..digits.map_or(rest.len(), |i| i + 1)];
            let n = digits.parse().ok().filter(|&n: &usize| n < MAX_QUBITS);
            let n = n.ok_or_else(|| error_at(src, at, "bad physical qubit".into()))?;
            out.push((Tok::Physical(n), at));
            at += 1 + digits.len();
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            out.push((Tok::Sym(s), at));
            at += s.len();
        } else {
            return Err(error_at(src, at, format!("unexpected character `{c}`")));
        }
    }
    out.push((Tok::End, src.len()));
    Ok(out)
}

// A number at the start of `text`, and its length.
fn number(text: &str) -> std::result::Result<(Tok<'_>, usize), String> {
    let end = |t: &str, ok: fn(char) -> bool| t.find(|c| !ok(c)).unwrap_or(t.len());
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0b", 2), ("0B", 2), ("0o", 8)] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let len = end(rest, |c| c == '_' || c.is_ascii_alphanumeric());
            let value = i64::from_str_radix(&rest[..len].replace('_', ""), radix);
            let value = value.map_err(|_| format!("bad number `{}`", &text[..len + 2]))?;
            return Ok((Tok::Int(value), len + 2));
        }
    }
    let digits = |t: &str| end(t, |c| c == '_' || c.is_ascii_digit());
    let mut len = digits(text);
    let mut float = false;
    // `0:3` and `q[0]..` never have a digit's dot, so one always belongs to the number.
    if text[len..].starts_with('.') {
        float = true;
        len += 1 + digits(&text[len + 1..]);
    }
    if let Some(rest) = text[len..].strip_prefix(['e', 'E']) {
        let sign = usize::from(rest.starts_with(['+', '-']));
        let n = digits(&rest[sign..]);
        if n > 0 {
            float = true;
            len += 1 + sign + n;
        }
    }
    let clean = text[..len].replace('_', "");
    let tok = if float {
        clean
            .parse()
            .ok()
            .filter(|v: &f64| v.is_finite())
            .map(Tok::Float)
    } else {
        let big = (1..=MAX_DIGITS)
            .contains(&len)
            .then_some(Tok::Big(&text[..len]));
        clean.parse().ok().map(Tok::Int).or(big)
    };
    tok.map(|t| (t, len))
        .ok_or_else(|| format!("bad number `{clean}`"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn real(self) -> f64 {
        match self {
            Num::Int(n) => n as f64,
            Num::Float(x) => x,
        }
    }
}

// Qubits or bits by their index in the circuit; `whole` for registers, which gates apply to
// element by element.
#[derive(Debug, Clone)]
struct Slots {
    list: Rc<[usize]>,
    whole: bool,
}

#[derive(Debug, Clone)]
enum Name {
    Num(Num),
    Qubits(Slots),
    Bits(Slots),
}

#[derive(Default)]
struct Scope<'a> {
    names: HashMap<&'a str, Name>,
    // The body of a gate: from outside it sees only constants.
    gate: bool,
}

#[derive(Clone)]
struct Def<'a> {
    params: Vec<&'a str>,
    qubits: Vec<&'a str>,
    // Index of the token after `{`.
    body: usize,
    // The standard gate that this definition spells out.
    standard: Option<StandardGate>,
}

#[derive(Debug, Clone, Copy)]
enum Modifier {
    Inv,
    Pow(Num),
    // How many controls, and the value they wait for.
    Ctrl(usize, bool),
}

// A condition on measured bits: runs when all bits of one of the cases have the given values. The
// cases exclude each other, so a body that is written once per case runs at most once.
type Cases = Vec<Vec<(usize, bool)>>;

struct Reader<'a> {
    src: &'a str,
    tokens: Vec<(Tok<'a>, usize)>,
    at: usize,
    version2: bool,
    circuit: Circuit,
    out: Vec<Op>,
    scopes: Vec<Scope<'a>>,
    included: &'static [&'static str],
    defs: Vec<Def<'a>>,
    by_name: HashMap<&'a str, Vec<usize>>,
    // Only definitions before this one can be called: those that came before the body being read.
    limit: usize,
    // Nesting of `if` bodies.
    branch: usize,
    depth: usize,
    steps: usize,
    ops: usize,
    // Whether qubits are named `$n`, once the first one is seen.
    physical: Option<bool>,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Tok<'a> {
        self.tokens[self.at].0
    }

    fn next(&mut self) -> Tok<'a> {
        let tok = self.peek();
        if tok != Tok::End {
            self.at += 1;
        }
        tok
    }

    fn fail<T>(&self, at: usize, message: impl Into<String>) -> Result<T> {
        Err(error_at(self.src, self.tokens[at].1, message.into()))
    }

    fn unexpected<T>(&self, wanted: &str) -> Result<T> {
        let found = match self.peek() {
            Tok::End => "the end of the text".to_string(),
            Tok::Ident(s) => format!("`{s}`"),
            Tok::Sym(s) => format!("`{s}`"),
            Tok::Str(s) => format!("{s:?}"),
            Tok::Int(n) => format!("`{n}`"),
            Tok::Big(n) => format!("`{n}`"),
            Tok::Float(x) => format!("`{x}`"),
            Tok::Physical(n) => format!("`${n}`"),
        };
        self.fail(self.at, format!("expected {wanted}, found {found}"))
    }

    fn eat(&mut self, s: &str) -> bool {
        let found = matches!(self.peek(), Tok::Sym(t) if t == s);
        if found {
            self.at += 1;
        }
        found
    }

    fn eat_word(&mut self, s: &str) -> bool {
        let found = self.peek() == Tok::Ident(s);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            return Ok(());
        }
        self.unexpected(&format!("`{s}`"))
    }

    fn ident(&mut self, what: &str) -> Result<&'a str> {
        match self.peek() {
            Tok::Ident(s) => {
                self.at += 1;
                Ok(s)
            }
            _ => self.unexpected(what),
        }
    }

    // Runs `f` one level deeper, so nesting in the text cannot exhaust the stack.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return self.fail(self.at, "this is nested too deeply");
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }

    fn find(&self, name: &str) -> Option<&Name> {
        let mut outside = false;
        for scope in self.scopes.iter().rev() {
            if let Some(n) = scope.names.get(name) {
                if !outside || matches!(n, Name::Num(_)) {
                    return Some(n);
                }
            }
            outside |= scope.gate;
        }
        None
    }

    fn declare(&mut self, at: usize, name: &'a str, value: Name) -> Result<()> {
        let scope = self.scopes.last_mut().expect("the global scope");
        if scope.names.insert(name, value).is_some() {
            return self.fail(at, format!("`{name}` is declared twice"));
        }
        Ok(())
    }

    fn program(&mut self) -> Result<()> {
        if self.eat_word("OPENQASM") {
            match self.next() {
                Tok::Int(3) => {}
                Tok::Float(v) if (3.0..4.0).contains(&v) => {}
                Tok::Int(2) => self.version2 = true,
                Tok::Float(2.0) => self.version2 = true,
                _ => return self.fail(self.at - 1, "only OpenQASM 2.0 and 3 can be read"),
            }
            self.expect(";")?;
        }
        while self.peek() != Tok::End {
            self.statement()?;
        }
        Ok(())
    }

    fn step(&mut self, at: usize) -> Result<()> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return self.fail(at, "the program takes too many steps to read");
        }
        Ok(())
    }

    fn statement(&mut self) -> Result<()> {
        let at = self.at;
        self.step(at)?;
        let word = match self.peek() {
            Tok::Ident(w) => w,
            _ => return self.unexpected("a statement"),
        };
        let in_gate = self.scopes.iter().any(|s| s.gate);
        let only_outside = |r: &Self| -> Result<()> {
            if in_gate {
                return r.fail(
                    at,
                    format!("`{word}` cannot be used in the definition of a gate"),
                );
            }
            Ok(())
        };
        match word {
            "include" => {
                only_outside(self)?;
                self.at += 1;
                self.included = match self.next() {
                    Tok::Str("stdgates.inc") => STDGATES,
                    Tok::Str("qelib1.inc") => QELIB1,
                    _ => {
                        return self.fail(
                            at + 1,
                            "only \"stdgates.inc\" and \"qelib1.inc\" can be included",
                        )
                    }
                };
                self.expect(";")
            }
            "qubit" | "bit" | "qreg" | "creg" => {
                only_outside(self)?;
                self.register(word)
            }
            "const" => {
                self.at += 1;
                self.constant()
            }
            "let" => {
                self.at += 1;
                let name = self.ident("a name")?;
                self.expect("=")?;
                let mut slots = self.qubits()?;
                while self.eat("++") {
                    let more = self.qubits()?;
                    slots.list = [&slots.list[..], &more.list[..]].concat().into();
                    slots.whole = true;
                }
                self.declare(at + 1, name, Name::Qubits(slots))?;
                self.expect(";")
            }
            "gate" => {
                only_outside(self)?;
                if self.scopes.len() > 1 || self.branch > 0 {
                    return self.fail(at, "a gate can only be defined at the top level");
                }
                self.at += 1;
                self.definition()
            }
            "barrier" => {
                self.at += 1;
                if self.eat(";") {
                    return Ok(());
                }
                loop {
                    self.qubits()?;
                    if !self.eat(",") {
                        return self.expect(";");
                    }
                }
            }
            "reset" => {
                only_outside(self)?;
                self.at += 1;
                let slots = self.qubits()?;
                for &q in slots.list.iter() {
                    self.push(at, Op::Reset(q))?;
                }
                self.expect(";")
            }
            "measure" => {
                only_outside(self)?;
                self.at += 1;
                let qubits = self.qubits()?;
                let bits = if self.eat("->") {
                    self.bits()?
                } else {
                    self.new_bits(at, qubits.list.len(), qubits.whole)?
                };
                self.measure(at, &qubits, &bits)?;
                self.expect(";")
            }
            "if" => {
                only_outside(self)?;
                self.at += 1;
                self.nested(Self::branches)
            }
            "for" => {
                self.at += 1;
                self.nested(Self::repeat)
            }
            "input" | "output" | "int" | "uint" | "float" | "angle" | "bool" | "complex"
            | "array" => self.fail(
                at,
                format!("`{word}` declarations cannot be read; only `const` values can"),
            ),
            "def" | "extern" | "while" | "switch" | "box" | "delay" | "stretch" | "duration"
            | "cal" | "defcal" | "defcalgrammar" | "end" | "return" | "break" | "continue"
            | "opaque" | "nop" => self.fail(at, format!("`{word}` cannot be read into a circuit")),
            _ if matches!(self.find(word), Some(Name::Bits(_))) => {
                only_outside(self)?;
                let bits = self.bits()?;
                self.expect("=")?;
                if !self.eat_word("measure") {
                    return self.unexpected("`measure`; other values cannot be stored in a bit,");
                }
                let qubits = self.qubits()?;
                self.measure(at, &qubits, &bits)?;
                self.expect(";")
            }
            _ => self.call(),
        }
    }

    // `{ ... }` or one statement, in a scope of its own.
    fn block(&mut self) -> Result<()> {
        self.scopes.push(Scope::default());
        let result = if self.eat("{") {
            self.statements()
        } else {
            self.statement()
        };
        self.scopes.pop();
        result
    }

    fn statements(&mut self) -> Result<()> {
        while !self.eat("}") {
            self.statement()?;
        }
        Ok(())
    }

    fn push(&mut self, at: usize, op: Op) -> Result<()> {
        self.step(at)?;
        self.ops += 1;
        if self.ops > MAX_OPS {
            return self.fail(at, "the circuit has too many operations");
        }
        self.out.push(op);
        Ok(())
    }

    // --- declarations

    fn register(&mut self, word: &str) -> Result<()> {
        let at = self.at;
        self.at += 1;
        let old = word == "qreg" || word == "creg";
        let mut size = None;
        if !old && self.eat("[") {
            size = Some(self.size()?);
            self.expect("]")?;
        }
        let name_at = self.at;
        let name = self.ident("a name")?;
        if old && self.eat("[") {
            size = Some(self.size()?);
            self.expect("]")?;
        }
        let (n, whole) = (size.unwrap_or(1), size.is_some());
        if word == "qubit" || word == "qreg" {
            self.name_qubits(at, false)?;
            let start = self.circuit.n_qubits;
            self.grow(at, start + n)?;
            let list = (start..start + n).collect();
            self.declare(name_at, name, Name::Qubits(Slots { list, whole }))?;
        } else {
            let bits = self.new_bits(at, n, whole)?;
            self.declare(name_at, name, Name::Bits(bits.clone()))?;
            if self.eat("=") {
                let value_at = self.at;
                if self.eat_word("measure") {
                    let qubits = self.qubits()?;
                    self.measure(value_at, &qubits, &bits)?;
                } else {
                    // Every bit starts as 0.
                    let zero = match self.next() {
                        Tok::Str(s) => s.chars().all(|c| c == '0' || c == '_'),
                        Tok::Int(0) | Tok::Ident("false") => true,
                        _ => false,
                    };
                    if !zero {
                        return self.fail(value_at, "a bit can only begin as 0 or with `measure`");
                    }
                }
            }
        }
        self.expect(";")
    }

    fn size(&mut self) -> Result<usize> {
        let at = self.at;
        let n = self.integer()?;
        match usize::try_from(n) {
            Ok(n) if (1..=MAX_QUBITS).contains(&n) => Ok(n),
            _ => self.fail(at, format!("a register cannot have {n} elements")),
        }
    }

    fn new_bits(&mut self, at: usize, n: usize, whole: bool) -> Result<Slots> {
        let start = self.circuit.n_bits;
        if start + n > MAX_QUBITS {
            return self.fail(at, "too many bits");
        }
        self.circuit.n_bits += n;
        let list = (start..start + n).collect();
        Ok(Slots { list, whole })
    }

    fn grow(&mut self, at: usize, qubits: usize) -> Result<()> {
        if qubits > MAX_QUBITS {
            return self.fail(at, "too many qubits");
        }
        self.circuit.grow(qubits);
        Ok(())
    }

    // Named and physical qubits would share numbers, so a program uses one kind.
    fn name_qubits(&mut self, at: usize, physical: bool) -> Result<()> {
        if *self.physical.get_or_insert(physical) != physical {
            return self.fail(at, "a program cannot use both declared and physical qubits");
        }
        Ok(())
    }

    fn constant(&mut self) -> Result<()> {
        let at = self.at;
        let ty = self.ident("a type")?;
        if !["int", "uint", "float", "angle", "bool"].contains(&ty) {
            return self.fail(at, format!("constants of type `{ty}` cannot be read"));
        }
        if self.eat("[") {
            self.size()?;
            self.expect("]")?;
        }
        let name_at = self.at;
        let name = self.ident("a name")?;
        self.expect("=")?;
        let value_at = self.at;
        let value = self.number()?;
        let value = match ty {
            "float" | "angle" => Num::Float(value.real()),
            _ => match value {
                Num::Int(n) if ty != "uint" || n >= 0 => value,
                _ => return self.fail(value_at, format!("this is not a value of type `{ty}`")),
            },
        };
        self.declare(name_at, name, Name::Num(value))?;
        self.expect(";")
    }

    fn definition(&mut self) -> Result<()> {
        let name = self.ident("the name of a gate")?;
        let names = |r: &mut Self, close: &str| -> Result<Vec<&'a str>> {
            let mut list = Vec::new();
            while !r.eat(close) {
                let at = r.at;
                let name = r.ident("a name")?;
                if list.contains(&name) {
                    return r.fail(at, format!("`{name}` is declared twice"));
                }
                list.push(name);
                if !r.eat(",") {
                    r.expect(close)?;
                    break;
                }
            }
            Ok(list)
        };
        let params = if self.eat("(") {
            names(self, ")")?
        } else {
            Vec::new()
        };
        let qubits = names(self, "{")?;
        let mut def = Def {
            params,
            qubits,
            body: self.at,
            standard: None,
        };
        // Reading the body once finds its mistakes even if the gate is never called, and shows
        // whether it is one of the standard gates.
        let width = def.qubits.len();
        let slots: Vec<usize> = (0..width).collect();
        let standard = StandardGate::from_name(name)
            .filter(|g| g.num_qubits() == width && g.num_angles() == def.params.len());
        let mut equal = standard.is_some();
        for try_ in [0.0, 1.0] {
            let angles: Vec<f64> = (0..def.params.len())
                .map(|i| 0.37 + 0.61 * i as f64 - 1.03 * try_)
                .collect();
            self.at = def.body;
            let ops = self.expand(&def, &angles, &slots)?;
            equal &= ops.len() < 1000;
            if let Some(g) = standard.filter(|_| equal) {
                let want = [g.op(&angles, &slots)];
                equal = same(&unitary(&ops, width), &unitary(&want, width));
            }
        }
        def.standard = standard.filter(|_| equal);
        self.by_name.entry(name).or_default().push(self.defs.len());
        self.defs.push(def);
        Ok(())
    }

    // The operations of a gate's body; leaves `at` after its `}`.
    fn expand(&mut self, def: &Def<'a>, angles: &[f64], qubits: &[usize]) -> Result<Vec<Op>> {
        let mut scope = Scope {
            gate: true,
            ..Scope::default()
        };
        for (&p, &a) in def.params.iter().zip(angles) {
            scope.names.insert(p, Name::Num(Num::Float(a)));
        }
        for (&q, &slot) in def.qubits.iter().zip(qubits) {
            let slots = Slots {
                list: [slot].into(),
                whole: false,
            };
            scope.names.insert(q, Name::Qubits(slots));
        }
        self.at = def.body;
        self.scopes.push(scope);
        let outer = std::mem::take(&mut self.out);
        // The caller adds the operations again, so they are not counted twice.
        let count = self.ops;
        let result = self.nested(Self::statements);
        self.ops = count;
        let ops = std::mem::replace(&mut self.out, outer);
        self.scopes.pop();
        result.map(|()| ops)
    }

    // --- operands

    fn qubits(&mut self) -> Result<Slots> {
        let at = self.at;
        if let Tok::Physical(n) = self.peek() {
            self.at += 1;
            self.name_qubits(at, true)?;
            if self.scopes.iter().any(|s| s.gate) {
                return self.fail(at, "a gate's definition cannot name physical qubits");
            }
            self.grow(at, self.circuit.n_qubits.max(n + 1))?;
            return Ok(Slots {
                list: [n].into(),
                whole: false,
            });
        }
        let name = self.ident("a qubit")?;
        match self.find(name) {
            Some(Name::Qubits(slots)) => {
                let slots = slots.clone();
                self.index(slots)
            }
            Some(_) => self.fail(at, format!("`{name}` is not a qubit")),
            None => self.fail(at, format!("there is no qubit called `{name}`")),
        }
    }

    fn bits(&mut self) -> Result<Slots> {
        let at = self.at;
        let name = self.ident("a bit")?;
        match self.find(name) {
            Some(Name::Bits(slots)) => {
                let slots = slots.clone();
                self.index(slots)
            }
            _ => self.fail(at, format!("there is no bit called `{name}`")),
        }
    }

    // `[i]`, `[a:b]`, `[a:step:b]` or `[{i, j}]` after a register, or nothing.
    fn index(&mut self, slots: Slots) -> Result<Slots> {
        let at = self.at;
        if !self.eat("[") {
            return Ok(slots);
        }
        if !slots.whole {
            return self.fail(at, "a single qubit or bit has no elements");
        }
        let len = slots.list.len() as i64;
        let (picked, whole) = if matches!(self.peek(), Tok::Sym("{")) {
            (self.set()?, true)
        } else {
            let first = if matches!(self.peek(), Tok::Sym(":")) {
                0
            } else {
                self.integer()?
            };
            if self.eat(":") {
                let (step, last) = self.range_end(Some(len - 1))?;
                // The ends of a range count from the back when negative, like an index.
                let from_back = |i: i64| if i < 0 { i + len } else { i };
                (
                    self.range(at, from_back(first), step, from_back(last))?,
                    true,
                )
            } else {
                (vec![first], false)
            }
        };
        let mut list = Vec::with_capacity(picked.len());
        for i in picked {
            let real = if i < 0 { i + len } else { i };
            match usize::try_from(real).ok().and_then(|i| slots.list.get(i)) {
                Some(&slot) => list.push(slot),
                None => {
                    return self.fail(at + 1, format!("index {i} is outside a register of {len}"))
                }
            }
        }
        self.expect("]")?;
        Ok(Slots {
            list: list.into(),
            whole,
        })
    }

    fn set(&mut self) -> Result<Vec<i64>> {
        self.expect("{")?;
        let mut list = Vec::new();
        while !self.eat("}") {
            list.push(self.integer()?);
            if !self.eat(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(list)
    }

    // The step and the last value of a range whose first `:` has been read.
    fn range_end(&mut self, default: Option<i64>) -> Result<(i64, i64)> {
        let open = |r: &Self| matches!(r.peek(), Tok::Sym("]"));
        let end = |r: &mut Self| match default {
            Some(n) if open(r) => Ok(n),
            _ => r.integer(),
        };
        let second = end(self)?;
        if self.eat(":") {
            return Ok((second, end(self)?));
        }
        Ok((1, second))
    }

    // Both ends belong to a range.
    fn range(&self, at: usize, first: i64, step: i64, last: i64) -> Result<Vec<i64>> {
        if step == 0 {
            return self.fail(at, "the step of a range cannot be 0");
        }
        let count = (i128::from(last) - i128::from(first)) / i128::from(step) + 1;
        let empty = (step > 0 && first > last) || (step < 0 && first < last);
        if empty {
            return Ok(Vec::new());
        }
        if count > MAX_OPS as i128 {
            return self.fail(at, "this range is too long");
        }
        Ok((0..count as i64).map(|i| first + i * step).collect())
    }

    fn measure(&mut self, at: usize, qubits: &Slots, bits: &Slots) -> Result<()> {
        if self.branch > 0 {
            return self.fail(
                at,
                "a measurement inside `if` cannot be read; measure before it",
            );
        }
        if qubits.list.len() != bits.list.len() {
            let (q, b) = (qubits.list.len(), bits.list.len());
            return self.fail(
                at,
                format!("{q} qubit(s) cannot be measured into {b} bit(s)"),
            );
        }
        for (&qubit, &bit) in qubits.list.iter().zip(bits.list.iter()) {
            self.push(at, Op::Measure { qubit, bit })?;
        }
        Ok(())
    }

    // --- gate calls

    fn call(&mut self) -> Result<()> {
        let start = self.at;
        let mut modifiers = Vec::new();
        loop {
            let at = self.at;
            let m = match self.peek() {
                Tok::Ident("inv") => Modifier::Inv,
                Tok::Ident("pow") => Modifier::Pow(Num::Int(1)),
                Tok::Ident("ctrl") => Modifier::Ctrl(1, true),
                Tok::Ident("negctrl") => Modifier::Ctrl(1, false),
                _ => break,
            };
            self.at += 1;
            let m = match m {
                Modifier::Pow(_) => {
                    self.expect("(")?;
                    let k = self.number()?;
                    self.expect(")")?;
                    Modifier::Pow(k)
                }
                Modifier::Ctrl(_, on) if self.eat("(") => {
                    let n = self.integer()?;
                    self.expect(")")?;
                    match usize::try_from(n) {
                        Ok(n) if n <= MAX_QUBITS => Modifier::Ctrl(n, on),
                        _ => return self.fail(at, format!("a gate cannot have {n} controls")),
                    }
                }
                m => m,
            };
            self.expect("@")?;
            modifiers.push(m);
        }
        let name_at = self.at;
        let name = self.ident("a gate")?;
        let mut angles = Vec::new();
        if self.eat("(") {
            while !self.eat(")") {
                angles.push(self.number()?.real());
                if !self.eat(",") {
                    self.expect(")")?;
                    break;
                }
            }
        }
        let mut operands = Vec::new();
        while !matches!(self.peek(), Tok::Sym(";")) {
            operands.push(self.qubits()?);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        let after = self.at;
        if operands.is_empty() && name != "gphase" {
            return self.fail(name_at, format!("`{name}` needs a qubit"));
        }

        // Registers of one length are taken element by element, next to single qubits.
        let mut sizes = operands.iter().filter(|s| s.whole).map(|s| s.list.len());
        let count = sizes.next().unwrap_or(1);
        if sizes.any(|n| n != count) {
            return self.fail(
                start,
                "the registers of a gate call must have the same size",
            );
        }
        let controls: usize = modifiers
            .iter()
            .map(|m| match m {
                Modifier::Ctrl(n, _) => *n,
                _ => 0,
            })
            .fold(0, usize::saturating_add);
        let mut qubits = Vec::with_capacity(operands.len());
        for i in 0..count {
            qubits.clear();
            for s in &operands {
                qubits.push(s.list[if s.whole { i } else { 0 }]);
            }
            for (k, q) in qubits.iter().enumerate() {
                if qubits[..k].contains(q) {
                    return self.fail(start, "a gate cannot use the same qubit twice");
                }
            }
            if controls > qubits.len() {
                return self.fail(start, format!("{controls} control(s) need as many qubits"));
            }
            let (by, targets) = qubits.split_at(controls);
            let mut ops = self.gate(name_at, name, &angles, targets)?;
            // The last modifier is the innermost, and the first one has the first controls.
            let mut end = controls;
            for &m in modifiers.iter().rev() {
                ops = match m {
                    Modifier::Inv => inverse(ops),
                    Modifier::Pow(k) => self.power(start, ops, k, targets.len())?,
                    Modifier::Ctrl(n, on) => {
                        let by = &by[end - n..end];
                        end -= n;
                        let flips = by.iter().filter(|_| !on).map(|&q| Op::Gate(Gate::X, q));
                        let body = ops.into_iter().map(|op| op.controlled(by));
                        flips.clone().chain(body).chain(flips).collect()
                    }
                };
            }
            for op in ops {
                self.push(start, op)?;
            }
        }
        self.at = after;
        Ok(())
    }

    // The operations of the gate `name` without modifiers.
    fn gate(&mut self, at: usize, name: &str, angles: &[f64], qubits: &[usize]) -> Result<Vec<Op>> {
        if let Some(a) = angles.iter().find(|a| !a.is_finite()) {
            return self.fail(at, format!("the angle {a} of `{name}` is not finite"));
        }
        let check = |r: &Self, want_angles: usize, want_qubits: usize| -> Result<()> {
            let (a, q) = (angles.len(), qubits.len());
            if a != want_angles {
                return r.fail(
                    at,
                    format!("`{name}` takes {want_angles} angle(s), not {a}"),
                );
            }
            if q != want_qubits {
                return r.fail(
                    at,
                    format!("`{name}` acts on {want_qubits} qubit(s), not {q}"),
                );
            }
            Ok(())
        };
        let ids = self.by_name.get(name);
        let def = ids.and_then(|ids| ids.iter().rev().find(|&&i| i < self.limit).copied());
        if let Some(id) = def {
            let def = self.defs[id].clone();
            check(self, def.params.len(), def.qubits.len())?;
            if let Some(g) = def.standard {
                return Ok(vec![g.op(angles, qubits)]);
            }
            let limit = std::mem::replace(&mut self.limit, id);
            let branch = std::mem::take(&mut self.branch);
            let ops = self.expand(&def, angles, qubits);
            self.limit = limit;
            self.branch = branch;
            return ops;
        }
        let q = qubits.to_vec();
        // `U`, `u2` and `u3` differ from Qiskit's gates by a phase, which counts under a control.
        let u = |t: f64, phi: f64, lam: f64, phase: f64| {
            vec![Op::matrix(
                Base::U(t, phi, lam, phase),
                Vec::new(),
                q.clone(),
            )]
        };
        if name == "U" {
            check(self, 3, 1)?;
            return Ok(u(angles[0], angles[1], angles[2], angles[0] / 2.0));
        }
        let known = name == "gphase" || name == "CX" || self.included.contains(&name);
        if !known {
            let help = if STDGATES.contains(&name) && self.included.is_empty() {
                "; `include \"stdgates.inc\";` defines it"
            } else {
                ""
            };
            return self.fail(at, format!("there is no gate called `{name}`{help}"));
        }
        if self.included == STDGATES && (name == "u2" || name == "u3") {
            let first = usize::from(name == "u3");
            check(self, 2 + first, 1)?;
            let t = if first == 1 { angles[0] } else { FRAC_PI_2 };
            let (phi, lam) = (angles[first], angles[first + 1]);
            return Ok(u(t, phi, lam, -(phi + lam) / 2.0));
        }
        // `u0` is a wait of some length.
        let (name, angles) = match name {
            "CX" => ("cx", angles),
            "phase" => ("p", angles),
            "cphase" => ("cp", angles),
            "rc3x" => ("rcccx", angles),
            "c3sqrtx" => ("c3sx", angles),
            "u0" if angles.len() == 1 => ("id", &angles[1..]),
            _ => (name, angles),
        };
        let g = StandardGate::from_name(name).expect("a standard gate");
        check(self, g.num_angles(), g.num_qubits())?;
        Ok(vec![g.op(angles, qubits)])
    }

    fn power(&mut self, at: usize, ops: Vec<Op>, k: Num, width: usize) -> Result<Vec<Op>> {
        let whole = match k {
            Num::Int(n) => Some(n),
            Num::Float(x) if x.fract() == 0.0 && x.abs() < 1e15 => Some(x as i64),
            Num::Float(_) => None,
        };
        let Some(n) = whole else {
            // A single gate with an angle has every power; `width` rules out nothing else.
            if let ([op], true) = (&ops[..], width <= 2) {
                if let Some(op) = op.power(k.real()) {
                    return Ok(vec![op]);
                }
            }
            return self.fail(
                at,
                "only a rotation, a phase or `x` can have a fractional power",
            );
        };
        let once = if n < 0 { inverse(ops) } else { ops };
        let times = usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX);
        let total = once.len().saturating_mul(times);
        if total > MAX_OPS - self.ops.min(MAX_OPS) {
            return self.fail(at, "the circuit has too many operations");
        }
        Ok(once.iter().cloned().cycle().take(total).collect())
    }

    // --- `if` and `for`

    fn branches(&mut self) -> Result<()> {
        self.expect("(")?;
        let yes = self.any()?;
        self.expect(")")?;
        self.branch(&yes)?;
        if self.eat_word("else") {
            let no = self.not(&yes)?;
            self.branch(&no)?;
        }
        Ok(())
    }

    fn branch(&mut self, cases: &Cases) -> Result<()> {
        let at = self.at;
        let outer = std::mem::take(&mut self.out);
        // A case of many bits is as many branches, one inside the other.
        let levels = cases.iter().map(Vec::len).max().unwrap_or(0).max(1);
        self.branch += levels;
        if self.branch > MAX_CASES {
            return self.fail(at, "this condition tests too many bits");
        }
        let result = self.block();
        self.branch -= levels;
        let body = std::mem::replace(&mut self.out, outer);
        result?;
        if body.is_empty() {
            return Ok(());
        }
        self.ops = self
            .ops
            .saturating_add(body.len().saturating_mul(cases.len()));
        if self.ops > MAX_OPS {
            return self.fail(at, "the circuit has too many operations");
        }
        for case in cases {
            let mut body = body.clone();
            for &(bit, value) in case.iter().rev() {
                body = vec![Op::If { bit, value, body }];
            }
            self.out.extend(body);
        }
        Ok(())
    }

    fn any(&mut self) -> Result<Cases> {
        let mut cases = self.all()?;
        while self.eat("||") {
            let more = self.all()?;
            let rest = self.not(&cases)?;
            cases.extend(self.and(&rest, &more)?);
        }
        Ok(cases)
    }

    fn all(&mut self) -> Result<Cases> {
        let mut cases = self.test()?;
        while self.eat("&&") {
            let more = self.test()?;
            cases = self.and(&cases, &more)?;
        }
        Ok(cases)
    }

    fn test(&mut self) -> Result<Cases> {
        if self.eat("!") {
            let cases = self.nested(Self::test)?;
            return self.not(&cases);
        }
        if self.eat("(") {
            let cases = self.nested(Self::any)?;
            self.expect(")")?;
            return Ok(cases);
        }
        let at = self.at;
        let bits = self.bits()?;
        let equal = if self.eat("==") {
            true
        } else if self.eat("!=") {
            false
        } else if bits.whole {
            return self.unexpected("`==` or `!=`");
        } else {
            return Ok(vec![vec![(bits.list[0], true)]]);
        };
        // One value per bit, the first for bit 0, and whether the number fits.
        let len = bits.list.len();
        let (values, fits): (Vec<bool>, bool) = match self.peek() {
            Tok::Str(s) => {
                self.at += 1;
                let digits: Vec<char> = s.chars().filter(|&c| c != '_').collect();
                if digits.len() != len || digits.iter().any(|c| !"01".contains(*c)) {
                    return self.fail(self.at - 1, format!("this is not a value of {len} bit(s)"));
                }
                (digits.iter().rev().map(|&c| c == '1').collect(), true)
            }
            Tok::Ident(w @ ("true" | "false")) if len == 1 => {
                self.at += 1;
                (vec![w == "true"], true)
            }
            Tok::Big(digits) => {
                self.at += 1;
                let mut values = binary(digits);
                let fits = values.iter().skip(len).all(|&b| !b);
                values.resize(len, false);
                (values, fits)
            }
            _ => {
                let n = self.integer()?;
                let bit = |i: usize| i < 63 && (n >> i) & 1 == 1;
                let fits = n >= 0 && (len >= 63 || n >> len == 0);
                ((0..len).map(bit).collect(), fits)
            }
        };
        let case = bits.list.iter().copied().zip(values).collect();
        let cases = if fits { vec![case] } else { Vec::new() };
        match equal {
            true => self.and(&vec![Vec::new()], &cases),
            false => self.not(&cases),
        }
        .or_else(|e| self.fail(at, e.message))
    }

    fn and(&self, a: &Cases, b: &Cases) -> Result<Cases> {
        let mut out = Vec::new();
        for x in a {
            for y in b {
                let mut case = x.clone();
                let agree = y.iter().all(|&(bit, value)| {
                    let known = case.iter().find(|c| c.0 == bit).map(|c| c.1);
                    if known.is_none() {
                        case.push((bit, value));
                    }
                    known.is_none_or(|k| k == value)
                });
                if agree {
                    out.push(case);
                }
            }
            if out.len() > MAX_CASES {
                return self.fail(self.at, "this condition has too many cases");
            }
        }
        Ok(out)
    }

    fn not(&self, cases: &Cases) -> Result<Cases> {
        let mut out = vec![Vec::new()];
        for case in cases {
            if case.len() > MAX_CASES {
                return self.fail(self.at, "this condition has too many cases");
            }
            // The first bit that differs from the case, with the bits before it equal.
            let others: Cases = (0..case.len())
                .map(|i| {
                    let mut c = case[..=i].to_vec();
                    c[i].1 = !c[i].1;
                    c
                })
                .collect();
            out = self.and(&out, &others)?;
        }
        Ok(out)
    }

    fn repeat(&mut self) -> Result<()> {
        // `for int i in ...`; the type is optional in older texts.
        let mut name = self.ident("a type")?;
        let mut name_at = self.at - 1;
        if self.eat("[") {
            self.size()?;
            self.expect("]")?;
        }
        if self.peek() != Tok::Ident("in") {
            name_at = self.at;
            name = self.ident("a name")?;
        }
        if !self.eat_word("in") {
            return self.unexpected("`in`");
        }
        let at = self.at;
        let values = if self.eat("[") {
            let first = self.integer()?;
            self.expect(":")?;
            let (step, last) = self.range_end(None)?;
            self.expect("]")?;
            self.range(at, first, step, last)?
        } else {
            self.set()?
        };
        let body = self.at;
        for &value in &values {
            self.at = body;
            self.scopes.push(Scope::default());
            self.declare(name_at, name, Name::Num(Num::Int(value)))?;
            let result = self.block();
            self.scopes.pop();
            result?;
        }
        if values.is_empty() {
            self.skip()?;
        }
        Ok(())
    }

    // Passes over a block or statement without running it.
    fn skip(&mut self) -> Result<()> {
        let mut open = 0usize;
        loop {
            match self.next() {
                Tok::End => return self.unexpected("`}`"),
                Tok::Sym("{") => open += 1,
                Tok::Sym("}") => open = open.saturating_sub(1),
                Tok::Sym(";") => {}
                _ => continue,
            }
            if open == 0 {
                return Ok(());
            }
        }
    }

    // --- numbers

    fn integer(&mut self) -> Result<i64> {
        let at = self.at;
        match self.number()? {
            Num::Int(n) => Ok(n),
            Num::Float(_) => self.fail(at, "expected a whole number"),
        }
    }

    fn number(&mut self) -> Result<Num> {
        self.nested(Self::sum)
    }

    fn sum(&mut self) -> Result<Num> {
        let mut a = self.product()?;
        loop {
            let at = self.at;
            let op = match self.peek() {
                Tok::Sym(s @ ("+" | "-")) => s,
                _ => return Ok(a),
            };
            self.at += 1;
            let b = self.product()?;
            a = self.arithmetic(at, op, a, b)?;
        }
    }

    fn product(&mut self) -> Result<Num> {
        let mut a = self.unary()?;
        loop {
            let at = self.at;
            let op = match self.peek() {
                Tok::Sym(s @ ("*" | "/" | "%")) => s,
                _ => return Ok(a),
            };
            self.at += 1;
            let b = self.unary()?;
            a = self.arithmetic(at, op, a, b)?;
        }
    }

    fn unary(&mut self) -> Result<Num> {
        let at = self.at;
        if self.eat("-") {
            let v = self.nested(Self::unary)?;
            return self
                .arithmetic(at, "-", Num::Int(0), v)
                .map(|n| match (n, v) {
                    // `0 - 0.0` would lose the sign.
                    (Num::Float(_), Num::Float(x)) => Num::Float(-x),
                    (n, _) => n,
                });
        }
        if self.eat("+") {
            return self.nested(Self::unary);
        }
        let base = self.atom()?;
        // `**` binds tighter than a sign before it and takes a signed power: `-2 ** -1`.
        let at = self.at;
        if self.eat("**") || (self.version2 && self.eat("^")) {
            let power = self.nested(Self::unary)?;
            return self.arithmetic(at, "**", base, power);
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<Num> {
        let at = self.at;
        if self.eat("(") {
            let v = self.number()?;
            self.expect(")")?;
            return Ok(v);
        }
        let name = match self.peek() {
            Tok::Int(n) => {
                self.at += 1;
                return Ok(Num::Int(n));
            }
            Tok::Float(x) => {
                self.at += 1;
                return Ok(Num::Float(x));
            }
            Tok::Ident(name) => name,
            Tok::Big(n) => return self.fail(at, format!("the number `{n}` is too large")),
            _ => return self.unexpected("a number"),
        };
        self.at += 1;
        match self.find(name) {
            Some(Name::Num(n)) => return Ok(*n),
            Some(_) => return self.fail(at, format!("`{name}` is not a number")),
            None => {}
        }
        let constant = match name {
            "pi" | "π" => PI,
            "tau" | "τ" => TAU,
            "euler" | "ℇ" => std::f64::consts::E,
            "true" => return Ok(Num::Int(1)),
            "false" => return Ok(Num::Int(0)),
            _ => {
                let f: fn(f64) -> f64 = match name {
                    "sin" => f64::sin,
                    "cos" => f64::cos,
                    "tan" => f64::tan,
                    "arcsin" | "asin" => f64::asin,
                    "arccos" | "acos" => f64::acos,
                    "arctan" | "atan" => f64::atan,
                    "sqrt" => f64::sqrt,
                    "exp" => f64::exp,
                    "log" | "ln" => f64::ln,
                    "floor" => f64::floor,
                    "ceiling" => f64::ceil,
                    // A cast, `float(n)` or `angle(x)`.
                    "float" | "angle" => |x| x,
                    _ => return self.fail(at, format!("there is no constant called `{name}`")),
                };
                self.expect("(")?;
                let x = self.number()?.real();
                self.expect(")")?;
                return Ok(Num::Float(f(x)));
            }
        };
        Ok(Num::Float(constant))
    }

    fn arithmetic(&self, at: usize, op: &str, a: Num, b: Num) -> Result<Num> {
        if let (Num::Int(a), Num::Int(b)) = (a, b) {
            let exact = match op {
                "+" => a.checked_add(b),
                "-" => a.checked_sub(b),
                "*" => a.checked_mul(b),
                // Version 3 divides integers as C does; version 2 has only real numbers.
                "/" if !self.version2 => a.checked_div(b),
                "/" if b != 0 && a.checked_rem(b) == Some(0) => a.checked_div(b),
                "%" => a.checked_rem(b),
                "**" if b >= 0 => u32::try_from(b).ok().and_then(|b| a.checked_pow(b)),
                _ => return Ok(real(op, a as f64, b as f64)),
            };
            return match exact {
                Some(n) => Ok(Num::Int(n)),
                None if b == 0 => self.fail(at, "division by zero"),
                None => self.fail(at, "this number is too large"),
            };
        }
        Ok(real(op, a.real(), b.real()))
    }
}

// The bits of a decimal number, lowest first.
fn binary(digits: &str) -> Vec<bool> {
    let mut decimal: Vec<u32> = digits.chars().filter_map(|c| c.to_digit(10)).collect();
    let mut bits = Vec::new();
    while decimal.iter().any(|&d| d != 0) {
        let rest = decimal.iter_mut().fold(0, |carry, d| {
            let value = carry * 10 + *d;
            *d = value / 2;
            value % 2
        });
        bits.push(rest == 1);
    }
    bits
}

fn real(op: &str, a: f64, b: f64) -> Num {
    Num::Float(match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a / b,
        "%" => a % b,
        _ => a.powf(b),
    })
}

#[cfg(test)]
#[path = "read_tests.rs"]
pub(crate) mod tests;
