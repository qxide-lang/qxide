// State shared by both elaborators (the tree-walking interpreter in interp.rs and the IR
// interpreter in ir/exec.rs): the qubit pool, the output template, the measurement record and
// the resource budgets. Every operation takes values that are already evaluated, so the two
// engines charge budgets, record operations and report runtime errors through the same code.

use std::borrow::Cow;
use std::rc::Rc;

use qxide::{Circuit, Qubit, StandardGate};

use super::ast::{Arith, BinOp, FmtPiece, Num, Ty};
use super::diag::{Code, Diagnostic, Span};
use super::interp::{piece_bytes, BitsFmt, Elaborated, OpCounts, OutPiece, Usage, Value};
use super::record::Layouts;
use super::stdlib::{Host, HostValue, StdError, StdErrorKind};
use super::{msg, stack, Limits};

// On a thread whose stack is known to have room (`stack::max_depth`).
pub const MAX_CALL_DEPTH: usize = 10_000;
// Caps allocations so a huge `qreg(n)` fails with a diagnostic instead of aborting on OOM.
pub const MAX_QUBITS: usize = 1 << 20;
// How often (in budget steps) elaboration asks the host whether the call was cancelled.
const CANCEL_POLL: u64 = 4096;

// `OPENQASM 3.0;`, `include`, `qubit[n] q;` and `bit[n] c;` lines.
const QASM_HEADER_BYTES: u64 = 96;

// The most text the definitions of the gates that are not in `stdgates.inc` can take.
const QASM_DEFINITIONS_BYTES: u64 = 4096;
// The longest angle, as `-2.2250738585072014e-308`, and the `, ` after it.
const QASM_ANGLE_BYTES: u64 = 26;
// More than the modifiers, name and punctuation of a line, as in `ctrl(1048576) @ inv @ rcccx`.
const QASM_GATE_BYTES: u64 = 48;

// Steps per byte of `String` text built, compared, measured or passed to or from the host. Every
// live byte was charged when it was built, so the step budget also bounds string memory:
// `max_steps / 8` bytes (128 MiB for the CLI, 256 MiB per desktop-app call).
pub const STR_BYTE_STEPS: u64 = 8;

// The largest single memory charge (`Machine::charge_work`) of a run without a step budget: the
// `--trusted` step limit, so one array or text can take at most 8 GiB, as with `--trusted`.
pub const NO_BUDGET_WORK: u64 = 1 << 36;

pub type R<T> = Result<T, Diagnostic>;

/// What an operation on text made, before the heap it is for keeps it (`Machine::value_of`,
/// `Objects::object_of`).
pub enum Made<'a> {
    // A number, a `boolean` or nothing.
    Plain(Value),
    Text(Cow<'a, str>),
    // One after the other.
    Both(Cow<'a, str>, Cow<'a, str>),
    // This many, already charged: a `String[]`.
    Texts(usize, Box<dyn Iterator<Item = &'a str> + 'a>),
    List(Vec<String>),
    // An `Option<String>`.
    Maybe(Option<String>),
    // `Ok(v)` or `Err(text)` of this `Result` instance.
    Parsed(Ty, Result<Value, String>),
}

// Java-style widening of an `int` into a `double` slot.
pub fn coerce(v: Value, ty: Ty) -> Value {
    match (v, ty) {
        (Value::Int(n), Ty::Double) => Value::Double(n as f64),
        (Value::Int(n), Ty::F32) => Value::Double(f64::from(n as f32)),
        (Value::Double(v), Ty::F32) => Value::Double(f64::from(v as f32)),
        (Value::Int(n), Ty::I32 | Ty::I16 | Ty::I8) => Value::Int(wrap(n, ty)),
        (v, _) => v,
    }
}

// The low bits of `n` as a value of the integer type `ty`.
fn wrap(n: i64, ty: Ty) -> i64 {
    match ty {
        Ty::I32 => i64::from(n as i32),
        Ty::I16 => i64::from(n as i16),
        Ty::I8 => i64::from(n as i8),
        _ => n,
    }
}

/// The text of a `float` value, the shortest that reads back as the same `float`.
pub fn float_text(v: f64) -> String {
    format!("{:?}", v as f32)
}

pub fn internal(at: Span) -> Diagnostic {
    // Only reachable if the checker and interpreter disagree.
    Diagnostic::new(Code::Internal, at, msg::internal_error())
}

// What a recorded operation is, for the operation budget, the QASM size and the work estimate.
#[derive(Clone, Copy)]
enum Rec {
    // A gate of `rows` tableau passes printed as `name q[i];` with an argument text of `arg` bytes.
    Gate { name: usize, arg: usize, rows: u64 },
    Cx,
    Ccx,
    // Any other gate.
    Std(StandardGate),
    Measure,
    Reset,
    If,
}

// Tableau passes of a gate; those that are not Clifford never run there.
fn tableau_passes(g: StandardGate) -> u64 {
    match g.name() {
        "y" | "dcx" => 2,
        "sx" | "cz" | "swap" => 3,
        "sxdg" | "cy" => 5,
        "iswap" => 6,
        "ecr" => 7,
        _ => 0,
    }
}

/// The qubits taken out of the pool while a controlled call runs (`Machine::open_region`).
pub struct Region {
    controls: Vec<(usize, Qubit)>,
    // `ops` when it began.
    ops: u64,
}

impl Region {
    /// Records `body` inverted, or under the controls of the region.
    pub fn record(&self, c: &mut Circuit, adjoint: bool, body: impl FnOnce(&mut Circuit)) {
        if adjoint {
            c.adjoint(body);
        } else {
            let by: Vec<&Qubit> = self.controls.iter().map(|(_, q)| q).collect();
            c.control(&by, body);
        }
    }
}

fn std_error(e: StdError, span: Span) -> Diagnostic {
    let code = match e.kind {
        StdErrorKind::Unavailable => Code::StdUnavailable,
        StdErrorKind::Io => Code::StdIo,
        StdErrorKind::Path => Code::StdPath,
        StdErrorKind::Argument => Code::StdArgument,
        StdErrorKind::Http => Code::StdHttp,
        StdErrorKind::Url => Code::StdUrl,
        StdErrorKind::Cancelled => Code::Cancelled,
        StdErrorKind::Ffi => Code::Ffi,
    };
    Diagnostic::new(code, span, e.message)
}

fn digits(n: usize) -> u64 {
    n.checked_ilog10().map_or(1, |d| u64::from(d) + 1)
}

// Length of `{v:?}` for an `f64`, as `Gate::qasm` prints rotation angles.
fn debug_len(v: f64) -> usize {
    struct Count(usize);
    impl std::fmt::Write for Count {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 += s.len();
            Ok(())
        }
    }
    let mut n = Count(0);
    let _ = std::fmt::write(&mut n, format_args!("{v:?}"));
    n.0
}

/// A one-qubit gate or `reset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate1 {
    H,
    X,
    Z,
    S,
    Sdg,
    T,
    Tdg,
    Reset,
}

impl Gate1 {
    pub fn from_name(n: &str) -> Option<Gate1> {
        Some(match n {
            "h" => Gate1::H,
            "x" => Gate1::X,
            "z" => Gate1::Z,
            "s" => Gate1::S,
            "sdg" => Gate1::Sdg,
            "t" => Gate1::T,
            "tdg" => Gate1::Tdg,
            "reset" => Gate1::Reset,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Gate1::H => "h",
            Gate1::X => "x",
            Gate1::Z => "z",
            Gate1::S => "s",
            Gate1::Sdg => "sdg",
            Gate1::T => "t",
            Gate1::Tdg => "tdg",
            Gate1::Reset => "reset",
        }
    }
}

/// A rotation gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rot {
    Rx,
    Ry,
    Rz,
}

impl Rot {
    pub fn from_name(n: &str) -> Option<Rot> {
        Some(match n {
            "rx" => Rot::Rx,
            "ry" => Rot::Ry,
            "rz" => Rot::Rz,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Rot::Rx => "rx",
            Rot::Ry => "ry",
            Rot::Rz => "rz",
        }
    }
}

pub struct Machine<'h> {
    pub host: &'h mut dyn Host,
    // Struct field layouts of the program being elaborated.
    layouts: Rc<Layouts>,
    // `steps` at which the host is next asked whether the call was cancelled.
    next_poll: u64,
    pool: Vec<Option<Qubit>>,
    output: Vec<OutPiece>,
    measured: Vec<qxide::Bit>,
    depth: usize,
    // `stack::max_depth` and `stack::floor` of the thread.
    max_depth: usize,
    floor: usize,
    // Mirrors Circuit's slot reuse: `measure` frees a slot, the next `qubit()` takes it.
    slots: usize,
    free_slots: usize,
    limits: Limits,
    // Work done so far, checked against `limits` (B-01, B-02, M-10).
    steps: u64,
    ops: u64,
    out_bytes: u64,
    qasm_bytes: u64,
    counts: OpCounts,
    // `if` blocks on measured bits that enclose the operations being recorded, across calls.
    cond_depth: usize,
    peak_cond_depth: usize,
    // The controls of the open regions, which the gates inside cannot use.
    controlling: Vec<usize>,
    // Whether `qasm_bytes` counts the gate definitions yet.
    defines: bool,
}

impl<'h> Machine<'h> {
    pub fn new(host: &'h mut dyn Host, limits: &Limits, layouts: Rc<Layouts>) -> Self {
        Machine {
            host,
            layouts,
            // Without a budget no charge polls (`Limits::without_budget`).
            next_poll: if limits.step_budget {
                CANCEL_POLL
            } else {
                u64::MAX
            },
            pool: Vec::new(),
            output: Vec::new(),
            measured: Vec::new(),
            depth: 0,
            max_depth: stack::max_depth(),
            floor: stack::floor(),
            slots: 0,
            free_slots: 0,
            limits: *limits,
            steps: 0,
            ops: 0,
            out_bytes: 0,
            qasm_bytes: QASM_HEADER_BYTES,
            counts: OpCounts::default(),
            cond_depth: 0,
            peak_cond_depth: 0,
            controlling: Vec::new(),
            defines: false,
        }
    }

    /// `(T) v`: a number, or an object that must be a `T` (`Q0424`) or `null`.
    pub fn cast(&self, ty: Ty, v: Value, at: Span) -> R<Value> {
        if !matches!(ty, Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_)) {
            return cast(ty, v, at);
        }
        let found = super::interp::dyn_type(&v);
        self.cast_from(found, ty, v, at)
    }

    /// `cast` of a value whose type, if it is an object, is `found`.
    pub fn cast_from(&self, found: Option<Ty>, ty: Ty, v: Value, at: Span) -> R<Value> {
        if !matches!(ty, Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_)) {
            return cast(ty, v, at);
        }
        if matches!(v, Value::Unit) || found.is_some_and(|t| self.layouts.is_type(t, ty)) {
            return Ok(v);
        }
        let found = found.map_or("null", Ty::name);
        let text = msg::wrong_object(found, ty.name());
        Err(Diagnostic::new(Code::WrongObject, at, text))
    }

    pub fn layouts(&self) -> Rc<Layouts> {
        self.layouts.clone()
    }

    /// Keeps what the program printed before the run-time error `d` for `take_unfinished`.
    pub fn stopped(&mut self, d: Diagnostic) -> Diagnostic {
        super::keep_unfinished(&self.output);
        d
    }

    pub fn finish(self, circuit: Circuit) -> Elaborated {
        Elaborated {
            circuit,
            exit_code: 0,
            output: self.output,
            measured: self.measured,
            slots: self.slots,
            counts: self.counts,
            qasm_bytes: self.qasm_bytes,
            usage: Usage {
                steps: self.steps,
                ops: self.ops,
                out_bytes: self.out_bytes,
                cond_depth: self.peak_cond_depth,
            },
        }
    }

    /// Steps used and the step count of the next cancellation poll, handed to native code.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn budget(&self) -> (u64, u64, u64) {
        (self.steps, self.next_poll, self.limits.max_steps)
    }

    /// Takes back the counters native code advanced (see `budget`).
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn set_budget(&mut self, steps: u64, next_poll: u64) {
        self.steps = steps;
        self.next_poll = next_poll;
    }

    /// The lowest address at which a call may begin, for native code.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn floor(&self) -> usize {
        self.floor
    }

    /// Calls in progress, for native code that checks the limit itself.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn depth(&self) -> usize {
        self.depth
    }

    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn set_depth(&mut self, depth: usize) {
        self.depth = depth;
    }

    pub fn charge(&mut self, steps: u64, at: Span) -> R<()> {
        if !self.limits.step_budget {
            return Ok(());
        }
        self.steps = self.steps.saturating_add(steps);
        if self.steps > self.limits.max_steps {
            return Err(Diagnostic::new(
                Code::StepLimit,
                at,
                msg::step_limit(self.limits.max_steps),
            ));
        }
        if self.steps >= self.next_poll {
            self.next_poll = self.steps.saturating_add(CANCEL_POLL);
            if self.host.cancelled() {
                return Err(Diagnostic::new(Code::Cancelled, at, msg::cancelled()));
            }
        }
        Ok(())
    }

    /// Several consecutive `charge` calls at once, with the same effect as making them one by
    /// one: when no partial sum can reach the limit or the next cancellation poll, they are
    /// added in one step; otherwise they are replayed in order.
    pub fn charge_all(&mut self, total: u64, parts: &[(u64, Span)]) -> R<()> {
        if !self.limits.step_budget {
            return Ok(());
        }
        let after = self.steps.saturating_add(total);
        if after < self.next_poll && after <= self.limits.max_steps {
            self.steps = after;
            return Ok(());
        }
        for &(n, at) in parts {
            self.charge(n, at)?;
        }
        Ok(())
    }

    /// Steps left before the step limit.
    pub fn steps_left(&self) -> u64 {
        self.limits.max_steps.saturating_sub(self.steps)
    }

    // Text work in proportion to its length (`STR_BYTE_STEPS` per byte), charged before it is done.
    pub fn charge_text(&mut self, bytes: usize, at: Span) -> R<()> {
        self.charge_work((bytes as u64).saturating_mul(STR_BYTE_STEPS), at)
    }

    /// Steps for memory a program is about to take (array elements, text, JSON nodes): `charge`.
    /// Without a step budget nothing is counted, but one charge above `NO_BUDGET_WORK` is still
    /// `Q0413`, so a single huge allocation fails like that instead of aborting the process.
    pub fn charge_work(&mut self, steps: u64, at: Span) -> R<()> {
        if self.limits.step_budget {
            return self.charge(steps, at);
        }
        if steps > NO_BUDGET_WORK {
            return Err(Diagnostic::new(
                Code::StepLimit,
                at,
                msg::step_limit(NO_BUDGET_WORK),
            ));
        }
        Ok(())
    }

    // A string literal used as a value; `println` reads its format string from the AST instead.
    // Each evaluation builds a new `String`, so a literal in a loop is charged every time.
    pub fn str_lit(&mut self, pieces: &[FmtPiece], at: Span) -> R<Value> {
        let mut len = 0;
        for p in pieces {
            match p {
                FmtPiece::Lit(t) => len += t.len(),
                FmtPiece::Hole => return Err(internal(at)),
            }
        }
        self.charge_text(len, at)?;
        let mut text = String::with_capacity(len);
        for p in pieces {
            if let FmtPiece::Lit(t) = p {
                text.push_str(t);
            }
        }
        Ok(Value::Str(text.into()))
    }

    // `text_binary` on the values of the reference counted heap.
    pub fn str_binary(&mut self, op: BinOp, l: Value, r: Value, at: Span) -> R<Value> {
        let made = self.text_binary(op, concat_text(&l, at)?, concat_text(&r, at)?, at)?;
        self.value_of(made, at)
    }

    /// `String` `+` (either side a `String`), `==` and `!=`, charged by the text they touch.
    pub fn text_binary<'a>(
        &mut self,
        op: BinOp,
        a: Cow<'a, str>,
        b: Cow<'a, str>,
        at: Span,
    ) -> R<Made<'a>> {
        match op {
            BinOp::Add => {
                self.charge_text(a.len() + b.len(), at)?;
                Ok(Made::Both(a, b))
            }
            BinOp::Eq | BinOp::Ne => {
                self.charge_text(a.len().min(b.len()), at)?;
                Ok(Made::Plain(Value::Bool((a == b) == (op == BinOp::Eq))))
            }
            _ => Err(internal(at)),
        }
    }

    /// `made` as a value of the reference counted heap.
    pub fn value_of(&mut self, made: Made, span: Span) -> R<Value> {
        let text = |s: &str| Value::Str(Rc::from(s));
        Ok(match made {
            Made::Plain(v) => v,
            Made::Text(s) => text(&s),
            Made::Both(a, b) => {
                let mut s = String::with_capacity(a.len() + b.len());
                s.push_str(&a);
                s.push_str(&b);
                text(&s)
            }
            Made::Texts(_, parts) => self.texts(parts),
            Made::List(parts) => self.texts(parts.iter()),
            Made::Maybe(s) => {
                let (ty, tag) = self.text_option(s.is_some(), span)?;
                let s = s.map(|s| text(&s));
                self.new_enum(ty, tag, s.into_iter().collect(), span)?
            }
            Made::Parsed(ty, v) => {
                let tag = self.parsed_tag(ty, v.is_ok(), span)?;
                let v = v.unwrap_or_else(|e| text(&e));
                self.new_enum(ty, tag, vec![v], span)?
            }
        })
    }

    /// `Option<String>` and the tag of its `Some` or `None`.
    pub fn text_option(&self, some: bool, span: Span) -> R<(Ty, u32)> {
        let ty = Ty::instance(Ty::enum_named("Option"), &[Ty::String]);
        let tag = self.layouts.variant(ty, if some { "Some" } else { "None" });
        Ok((ty, tag.ok_or_else(|| internal(span))?.0))
    }

    /// The tag of `Ok` or `Err` of the `Result` instance `ty`.
    pub fn parsed_tag(&self, ty: Ty, ok: bool, span: Span) -> R<u32> {
        let tag = self.layouts.variant(ty, if ok { "Ok" } else { "Err" });
        Ok(tag.ok_or_else(|| internal(span))?.0)
    }

    fn record(&mut self, op: Rec, at: Span) -> R<()> {
        self.ops += 1;
        if self.ops > self.limits.max_ops {
            return Err(Diagnostic::new(
                Code::OpLimit,
                at,
                msg::op_limit(self.limits.max_ops),
            ));
        }
        // Physical indices are below `slots`; the next classical bit is `c[measured.len()]`.
        let q = digits(self.slots);
        let b = digits(self.measured.len());
        let pad = 2 * self.cond_depth as u64;
        let line = match op {
            Rec::Gate { name, arg, rows } => {
                self.counts.sim_ops += 1;
                self.counts.row_passes += rows;
                // `rx(0.5) q[3];` is name + `(arg)` + ` q[` + index + `];` + newline.
                name as u64 + if arg > 0 { arg as u64 + 2 } else { 0 } + 6 + q
            }
            Rec::Cx => {
                self.counts.sim_ops += 1;
                self.counts.row_passes += 1;
                13 + 2 * q
            }
            Rec::Ccx => {
                self.counts.sim_ops += 1;
                19 + 3 * q
            }
            Rec::Std(g) => {
                // A matrix on n qubits does 2^(n-1) times the work of one on a single qubit.
                self.counts.sim_ops += 1 << g.num_qubits().saturating_sub(1);
                self.counts.row_passes += tableau_passes(g);
                if !self.defines {
                    self.defines = true;
                    self.qasm_bytes = self.qasm_bytes.saturating_add(QASM_DEFINITIONS_BYTES);
                }
                // `u2` is written as `u3`, so a gate can have more angles than it was given.
                let angles = if g.num_angles() > 0 { 4 } else { 0 };
                QASM_GATE_BYTES + angles * QASM_ANGLE_BYTES + g.num_qubits() as u64 * (5 + q)
            }
            Rec::Measure => {
                self.counts.sim_ops += 1;
                self.counts.measures += 1;
                19 + b + q
            }
            Rec::Reset => {
                self.counts.sim_ops += 1;
                self.counts.measures += 1;
                self.counts.row_passes += 1;
                11 + q
            }
            // `if (c[i] == false) {` plus the closing `}` line at the same indentation.
            Rec::If => 23 + b + pad,
        };
        self.qasm_bytes = self.qasm_bytes.saturating_add(line + pad);
        Ok(())
    }

    // Counts bytes of `println` output as they are produced (B-02).
    fn out(&mut self, bytes: u64, at: Span) -> R<()> {
        self.out_bytes = self.out_bytes.saturating_add(bytes);
        if self.out_bytes > self.limits.max_output_bytes {
            return Err(Diagnostic::new(
                Code::OutputLimit,
                at,
                msg::output_limit(self.limits.max_output_bytes),
            ));
        }
        Ok(())
    }

    /// Starts a call: one step, then the call-depth limit and the end of the stack (`Q0405`).
    pub fn enter_call(&mut self, at: Span) -> R<()> {
        self.charge(1, at)?;
        if self.depth >= self.max_depth {
            let text = msg::recursion_limit(self.max_depth);
            return Err(Diagnostic::new(Code::RecursionLimit, at, text));
        }
        if stack::here() < self.floor {
            return Err(Diagnostic::new(Code::RecursionLimit, at, msg::stack_full()));
        }
        self.depth += 1;
        Ok(())
    }

    pub fn leave_call(&mut self) {
        self.depth -= 1;
    }

    /// Register elements with run-time indices may alias; the checker catches the rest.
    pub fn check_aliasing(&mut self, vals: &[Value], callee: &str, span: Span) -> R<()> {
        let mut qubits: Vec<usize> = Vec::new();
        for v in vals {
            match v {
                Value::Qubit(i) => qubits.push(*i),
                Value::QReg(r) => {
                    // Collecting and sorting the register is work proportional to its size.
                    self.charge(r.len() as u64, span)?;
                    qubits.extend_from_slice(r);
                }
                _ => {}
            }
        }
        qubits.sort_unstable();
        if qubits.windows(2).any(|w| w[0] == w[1]) {
            return Err(Diagnostic::new(
                Code::DuplicateQubit,
                span,
                msg::duplicate_qubit(callee),
            ));
        }
        Ok(())
    }

    /// Opens the `if_one` block of an `if` on a measured bit.
    pub fn enter_bit_if(&mut self, at: Span) -> R<()> {
        // Bodies of calls made inside count too: the circuit nests them all (M-10).
        if self.cond_depth >= self.limits.max_cond_depth {
            return Err(Diagnostic::new(
                Code::CondDepth,
                at,
                msg::cond_depth_limit(self.limits.max_cond_depth),
            ));
        }
        self.enter_bit_else(at)
    }

    /// Opens the `if_zero` block of the `else` branch (the depth was checked by `enter_bit_if`).
    pub fn enter_bit_else(&mut self, at: Span) -> R<()> {
        self.record(Rec::If, at)?;
        self.cond_depth += 1;
        self.peak_cond_depth = self.peak_cond_depth.max(self.cond_depth);
        Ok(())
    }

    pub fn leave_bit_if(&mut self) {
        self.cond_depth -= 1;
    }

    pub fn qreg(&mut self, c: &mut Circuit, k: i64, size_span: Span, span: Span) -> R<Value> {
        if k < 0 {
            return Err(Diagnostic::new(
                Code::NegativeSize,
                size_span,
                msg::negative_size(k),
            ));
        }
        // `as usize` would wrap sizes of 2^32 and above on 32-bit targets (wasm).
        let n = usize::try_from(k).unwrap_or(usize::MAX);
        Ok(Value::QReg(self.alloc(c, n, span)?.into()))
    }

    pub fn qubit(&mut self, c: &mut Circuit, span: Span) -> R<Value> {
        self.alloc(c, 1, span).map(|q| Value::Qubit(q[0]))
    }

    pub fn cx(&mut self, c: &mut Circuit, a: usize, b: usize, span: Span) -> R<Value> {
        self.record(Rec::Cx, span)?;
        let [a, b] = self.qubits([a, b], span, "cx")?;
        c.cx(a, b);
        Ok(Value::Unit)
    }

    pub fn ccx(&mut self, c: &mut Circuit, idx: [usize; 3], span: Span) -> R<Value> {
        self.record(Rec::Ccx, span)?;
        let [a, b, t] = self.qubits(idx, span, "ccx")?;
        c.ccx(a, b, t);
        Ok(Value::Unit)
    }

    /// `cz(a, b)`, `cp(a, b, t)`: any gate that has no function of its own here.
    pub fn std_gate(
        &mut self,
        c: &mut Circuit,
        g: StandardGate,
        idx: &[usize],
        angles: &[(Value, Span)],
        span: Span,
    ) -> R<Value> {
        let mut thetas = Vec::with_capacity(angles.len());
        for (v, at) in angles {
            let theta = match coerce(v.clone(), Ty::Double) {
                Value::Double(v) => v,
                _ => return Err(internal(*at)),
            };
            if !theta.is_finite() {
                let text = msg::non_finite_angle(g.name(), theta);
                return Err(Diagnostic::new(Code::NonFiniteAngle, *at, text));
            }
            thetas.push(theta);
        }
        self.record(Rec::Std(g), span)?;
        if (1..idx.len()).any(|i| idx[..i].contains(&idx[i])) {
            let text = msg::duplicate_qubit(g.name());
            return Err(Diagnostic::new(Code::DuplicateQubit, span, text));
        }
        // Out of the pool and back: `qubits` borrows a fixed number of them.
        let mut held = Vec::with_capacity(idx.len());
        for &i in idx {
            held.push(self.take(i, span)?);
        }
        c.standard_gate(g, &mut held.iter_mut().collect::<Vec<_>>(), &thetas);
        for (&i, q) in idx.iter().zip(held) {
            self.pool[i] = Some(q);
        }
        Ok(Value::Unit)
    }

    /// Begins the call of `adjoint f(q)` or `control(c) f(q)`, whose arguments are evaluated:
    /// takes the controls (qubits and registers) away from the gates inside.
    pub fn open_region(&mut self, controls: &[Value], span: Span) -> R<Region> {
        let mut taken = Vec::new();
        for v in controls {
            let idx: Rc<[usize]> = match v {
                Value::Qubit(i) => Rc::from([*i]),
                Value::QReg(r) => r.clone(),
                _ => return Err(internal(span)),
            };
            self.charge(idx.len() as u64, span)?;
            for &i in idx.iter() {
                let q = self.take(i, span)?;
                self.controlling.push(i);
                taken.push((i, q));
            }
        }
        Ok(Region {
            controls: taken,
            ops: self.ops,
        })
    }

    /// After the call, before its operations are changed: charges that work, which every level of
    /// nested regions does again, and adds what the operations grow by to the estimates.
    pub fn charge_region(&mut self, r: &Region, span: Span) -> R<()> {
        let (ops, k) = (self.ops - r.ops, r.controls.len() as u64);
        // Each operation gets `k` more qubit indices of 8 bytes.
        let each = 1 + k * 8 * STR_BYTE_STEPS;
        self.charge_work(ops.saturating_mul(each), span)?;
        let line = QASM_GATE_BYTES + k * (5 + digits(self.slots));
        let more = ops.saturating_mul(line);
        self.qasm_bytes = self.qasm_bytes.saturating_add(more);
        // At most `y` as `cy`, or `s` as `sdg`.
        self.counts.row_passes += 3 * ops;
        Ok(())
    }

    pub fn close_region(&mut self, r: Region) {
        self.controlling
            .truncate(self.controlling.len() - r.controls.len());
        for (i, q) in r.controls {
            self.pool[i] = Some(q);
        }
    }

    pub fn measure(&mut self, c: &mut Circuit, v: Value, span: Span) -> R<Value> {
        match v {
            Value::Qubit(i) => {
                self.record(Rec::Measure, span)?;
                self.free_slots += 1;
                let b = c.measure(self.take(i, span)?);
                self.measured.push(b);
                Ok(Value::Bit(b))
            }
            Value::QReg(v) => {
                self.charge(v.len() as u64, span)?;
                let mut bits = Vec::with_capacity(v.len());
                for &i in v.iter() {
                    self.record(Rec::Measure, span)?;
                    self.free_slots += 1;
                    let b = c.measure(self.take(i, span)?);
                    self.measured.push(b);
                    bits.push(b);
                }
                Ok(Value::Bits(bits.into()))
            }
            _ => Err(internal(span)),
        }
    }

    pub fn discard(&mut self, v: Value, span: Span) -> R<Value> {
        let idx = match v {
            Value::Qubit(i) => Rc::from([i]),
            Value::QReg(v) => v,
            _ => return Err(internal(span)),
        };
        self.charge(idx.len() as u64, span)?;
        for &i in idx.iter() {
            self.take(i, span)?;
        }
        Ok(Value::Unit)
    }

    pub fn len(&mut self, v: Value, span: Span) -> R<Value> {
        match v {
            Value::Str(s) => {
                self.charge_text(s.len(), span)?;
                Ok(Value::Int(s.chars().count() as i64))
            }
            Value::QReg(v) => Ok(Value::Int(v.len() as i64)),
            Value::Bits(v) => Ok(Value::Int(v.len() as i64)),
            Value::Array(a) => Ok(Value::Int(a.borrow().len() as i64)),
            Value::Native(n) => Ok(Value::Int(super::native::len(&n, span)? as i64)),
            _ => Err(internal(span)),
        }
    }

    pub fn print(&mut self, pieces: &[FmtPiece], values: Vec<Value>, span: Span) -> R<Value> {
        let mut values = values.iter();
        self.print_with(pieces, &mut || out_piece(values.next(), span), span)
    }

    /// `println`, with `next` giving what fills the next hole.
    pub fn print_with(
        &mut self,
        pieces: &[FmtPiece],
        next: &mut dyn FnMut() -> R<OutPiece>,
        span: Span,
    ) -> R<Value> {
        for p in pieces {
            let piece = match p {
                FmtPiece::Lit(s) => OutPiece::Text(s.clone()),
                FmtPiece::Hole => next()?,
            };
            self.emit(piece, span)?;
        }
        self.emit(OutPiece::Text("\n".into()), span)?;
        Ok(Value::Unit)
    }

    pub fn rotation(
        &mut self,
        c: &mut Circuit,
        rot: Rot,
        q: usize,
        angle: Value,
        angle_span: Span,
        span: Span,
    ) -> R<Value> {
        let theta = match coerce(angle, Ty::Double) {
            Value::Double(v) => v,
            _ => return Err(internal(angle_span)),
        };
        if !theta.is_finite() {
            return Err(Diagnostic::new(
                Code::NonFiniteAngle,
                angle_span,
                msg::non_finite_angle(rot.name(), theta),
            ));
        }
        // Rotations never run on the tableau, so they need no row passes.
        let op = Rec::Gate {
            name: rot.name().len(),
            arg: debug_len(theta),
            rows: 0,
        };
        self.record(op, span)?;
        let [q] = self.qubits([q], span, rot.name())?;
        match rot {
            Rot::Rx => c.rx(q, theta),
            Rot::Ry => c.ry(q, theta),
            Rot::Rz => c.rz(q, theta),
        }
        Ok(Value::Unit)
    }

    pub fn one_qubit(&mut self, c: &mut Circuit, g: Gate1, q: usize, span: Span) -> R<Value> {
        let op = match g {
            Gate1::Reset => Rec::Reset,
            // S† runs as S three times on the tableau.
            Gate1::Sdg => Rec::Gate {
                name: 3,
                arg: 0,
                rows: 3,
            },
            _ => Rec::Gate {
                name: g.name().len(),
                arg: 0,
                rows: 1,
            },
        };
        self.record(op, span)?;
        let [q] = self.qubits([q], span, g.name())?;
        match g {
            Gate1::H => c.h(q),
            Gate1::X => c.x(q),
            Gate1::Z => c.z(q),
            Gate1::S => c.s(q),
            Gate1::Sdg => c.sdg(q),
            Gate1::T => c.t(q),
            Gate1::Tdg => c.tdg(q),
            Gate1::Reset => c.reset(q),
        }
        Ok(Value::Unit)
    }

    /// One evaluated argument of a std call: its text is charged per byte.
    pub fn std_arg(&mut self, v: Value, at: Span) -> R<Value> {
        if let Value::Str(s) = &v {
            self.charge_text(s.len(), at)?;
        }
        Ok(v)
    }

    // `std.fs.readString(p)`: the arguments are evaluated; the host runs the effect.
    pub fn std_call(&mut self, n: &str, vals: Vec<Value>, span: Span) -> R<Value> {
        let rest = n.strip_prefix("std.").ok_or_else(|| internal(span))?;
        let (module, function) = rest.split_once('.').ok_or_else(|| internal(span))?;
        // `std.json` takes and returns `Json` values, which never reach a host.
        if module == "json" {
            return self.json_fn(function, vals, span);
        }
        let vals = vals
            .into_iter()
            .map(|v| host_value(v, span))
            .collect::<R<Vec<HostValue>>>()?;
        let made = self.std_host(module, function, vals, span)?;
        self.value_of(made, span)
    }

    /// A std function that takes no `Json`.
    pub fn std_host(
        &mut self,
        module: &str,
        function: &str,
        vals: Vec<HostValue>,
        span: Span,
    ) -> R<Made<'static>> {
        // Pure modules run here, never through the host.
        let result = if module == "path" {
            super::pure::path(function, &vals, span).map(Ok)?
        } else if module == "test" {
            super::pure::assertion(function, &vals, span)?;
            Ok(HostValue::Unit)
        } else if super::pure::is_pure_module(module) {
            Ok(super::pure::math(function, &vals, span)?)
        } else {
            // Text written to the terminal is charged per byte, like text the program builds.
            if module == "io" {
                if let Some(HostValue::Str(s)) = vals.first() {
                    self.charge_text(s.len(), span)?;
                }
            }
            self.host.call(module, function, vals)
        };
        // `Option<String>` results: the host answers with the text or `Unit` for `None`.
        if super::stdlib::returns_option(module, function) {
            let some = match result {
                Ok(HostValue::Unit) => None,
                Ok(HostValue::Str(s)) => {
                    self.charge_text(s.len(), span)?;
                    Some(s)
                }
                Ok(_) => return Err(internal(span)),
                Err(e) => return Err(std_error(e, span)),
            };
            return Ok(Made::Maybe(some));
        }
        Ok(match result {
            Ok(HostValue::Unit) => Made::Plain(Value::Unit),
            Ok(HostValue::Int(n)) => Made::Plain(Value::Int(n)),
            Ok(HostValue::Double(v)) => Made::Plain(Value::Double(v)),
            Ok(HostValue::Bool(b)) => Made::Plain(Value::Bool(b)),
            // Hosts cap what they read (16 MiB for `std.fs` and `std.http`); the program pays for
            // bringing it in like for text it builds itself.
            Ok(HostValue::Str(s)) => {
                self.charge_text(s.len(), span)?;
                Made::Text(Cow::Owned(s))
            }
            // `std.fs.list`: a new `String[]`, charged like `split`.
            Ok(HostValue::Texts(parts)) => {
                let bytes = parts.iter().map(String::len).sum();
                self.charge_texts(parts.len(), bytes, span)?;
                Made::List(parts)
            }
            Err(e) => return Err(std_error(e, span)),
        })
    }

    /// The `String[] args` of `main`: the arguments the host was given (`qxide run f.qx -- a b`),
    /// none on hosts without any. Their text is charged like text the program builds.
    pub fn main_args(&mut self, span: Span) -> R<Value> {
        let n = match self.host.call("process", "arg_count", Vec::new()) {
            Ok(HostValue::Int(n)) => n,
            _ => 0,
        };
        let mut vals = Vec::new();
        for i in 0..n {
            if let Ok(HostValue::Str(s)) = self.host.call("process", "arg", vec![HostValue::Int(i)])
            {
                self.charge_text(s.len(), span)?;
                vals.push(Value::Str(s.into()));
            }
        }
        self.array_lit(Ty::array_of(Ty::String), vals, span)
    }

    fn emit(&mut self, piece: OutPiece, at: Span) -> R<()> {
        self.out(piece_bytes(&piece), at)?;
        if let OutPiece::Bits(v, _) = &piece {
            // Printing a register formats every bit in each shot.
            self.charge(v.len() as u64, at)?;
        }
        match (piece, self.output.last_mut()) {
            (OutPiece::Text(s), Some(OutPiece::Text(t))) => t.push_str(&s),
            (piece, _) => self.output.push(piece),
        }
        Ok(())
    }

    fn alloc(&mut self, c: &mut Circuit, n: usize, at: Span) -> R<Vec<usize>> {
        if n > MAX_QUBITS - self.pool.len() {
            return Err(Diagnostic::new(
                Code::TooManyQubits,
                at,
                msg::too_many_qubits(MAX_QUBITS),
            ));
        }
        self.charge(n as u64, at)?;
        Ok((0..n)
            .map(|_| {
                if self.free_slots > 0 {
                    self.free_slots -= 1;
                } else {
                    self.slots += 1;
                }
                self.pool.push(Some(c.qubit()));
                self.pool.len() - 1
            })
            .collect())
    }

    fn take(&mut self, i: usize, at: Span) -> R<Qubit> {
        self.pool
            .get_mut(i)
            .and_then(Option::take)
            .ok_or_else(|| missing(&self.controlling, i, at))
    }

    fn qubits<const N: usize>(
        &mut self,
        idx: [usize; N],
        at: Span,
        gate: &str,
    ) -> R<[&mut Qubit; N]> {
        let slots = self
            .pool
            .get_disjoint_mut(idx)
            .map_err(|_| Diagnostic::new(Code::DuplicateQubit, at, msg::duplicate_qubit(gate)))?;
        let mut out = Vec::with_capacity(N);
        for (s, i) in slots.into_iter().zip(idx) {
            out.push(
                s.as_mut()
                    .ok_or_else(|| missing(&self.controlling, i, at))?,
            );
        }
        out.try_into().map_err(|_| internal(at))
    }
}

// A qubit that is not in the pool: a control of an open region, or a mistake of the checker.
fn missing(controlling: &[usize], i: usize, at: Span) -> Diagnostic {
    if controlling.contains(&i) {
        return Diagnostic::new(Code::DuplicateQubit, at, msg::duplicate_qubit("control"));
    }
    internal(at)
}

/// What `println` prints for `v`.
pub fn out_piece(v: Option<&Value>, span: Span) -> R<OutPiece> {
    Ok(match v {
        Some(Value::Int(n)) => OutPiece::Text(n.to_string()),
        Some(Value::Double(v)) => OutPiece::Text(format!("{v:?}")),
        Some(Value::Bool(b)) => OutPiece::Text(b.to_string()),
        // `emit` charges the copy to the output budget.
        Some(Value::Str(s)) => OutPiece::Text(s.to_string()),
        Some(Value::Bit(b)) => OutPiece::Bit(*b),
        Some(Value::Bits(v)) => OutPiece::Bits(v.clone(), BitsFmt::Array),
        Some(Value::ShotView(fmt, v)) => OutPiece::Bits(v.clone(), *fmt),
        _ => return Err(internal(span)),
    })
}

/// A build-time value as a std function receives it (`std_arg` without the text charge).
pub fn host_value(v: Value, at: Span) -> R<HostValue> {
    Ok(match v {
        Value::Int(n) => HostValue::Int(n),
        Value::Double(v) => HostValue::Double(v),
        Value::Bool(b) => HostValue::Bool(b),
        Value::Str(s) => HostValue::Str(s.to_string()),
        _ => return Err(internal(at)),
    })
}

pub fn checked_index(i: i64, len: usize, at: Span) -> R<usize> {
    usize::try_from(i).ok().filter(|&k| k < len).ok_or_else(|| {
        Diagnostic::new(Code::IndexOutOfBounds, at, msg::index_out_of_bounds(i, len))
    })
}

/// `r[i]` on a register value.
pub fn index(b: Value, i: i64, span: Span) -> R<Value> {
    match b {
        Value::QReg(v) => Ok(Value::Qubit(v[checked_index(i, v.len(), span)?])),
        Value::Bits(v) => Ok(Value::Bit(v[checked_index(i, v.len(), span)?])),
        Value::Array(a) => super::array::get(&a, i, span),
        Value::Native(n) => super::native::index(&n, i, span),
        _ => Err(internal(span)),
    }
}

/// `r.asInt()` and `r.toBinary()` on a measured register.
pub fn method(v: Value, name: &str, span: Span) -> R<Value> {
    let Value::Bits(v) = v else {
        return Err(internal(span));
    };
    match name {
        // Printed as an unsigned integer with r[0] as the least significant bit.
        "asInt" if v.len() > 64 => Err(Diagnostic::new(
            Code::AsIntTooWide,
            span,
            msg::as_int_too_wide(v.len()),
        )),
        "asInt" => Ok(Value::ShotView(BitsFmt::Int, v)),
        "toBinary" => Ok(Value::ShotView(BitsFmt::Binary, v)),
        _ => Err(internal(span)),
    }
}

/// `(int) x` and `(double) n`.
pub fn cast(ty: Ty, v: Value, span: Span) -> R<Value> {
    match (ty, v) {
        (Ty::Int, Value::Int(n)) => Ok(Value::Int(n)),
        // Java's `(long)` rule, which `as` matches: toward zero, NaN -> 0, saturating.
        (Ty::Int, Value::Double(v)) => Ok(Value::Int(v as i64)),
        (Ty::Double, Value::Int(n)) => Ok(Value::Double(n as f64)),
        (Ty::Double, Value::Double(v)) => Ok(Value::Double(v)),
        (Ty::I32 | Ty::I16 | Ty::I8, Value::Int(n)) => Ok(Value::Int(wrap(n, ty))),
        // Java's rule: to an `int` first, saturating, then its low bits.
        (Ty::I32 | Ty::I16 | Ty::I8, Value::Double(v)) => {
            Ok(Value::Int(wrap(i64::from(v as i32), ty)))
        }
        (Ty::F32, v @ (Value::Int(_) | Value::Double(_))) => Ok(coerce(v, ty)),
        (Ty::String, Value::Double(v)) => Ok(Value::Str(Rc::from(float_text(v)))),
        _ => Err(internal(span)),
    }
}

/// `-x` and `!b`.
pub fn unary(op: super::ast::UnOp, v: Value, span: Span) -> R<Value> {
    use super::ast::UnOp;
    match (op, v) {
        (UnOp::Neg, Value::Int(n)) => n
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| Diagnostic::new(Code::Overflow, span, msg::overflow())),
        (UnOp::Neg, Value::Double(v)) => Ok(Value::Double(-v)),
        (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
        (UnOp::BitNot, Value::Int(n)) => Ok(Value::Int(!n)),
        _ => Err(internal(span)),
    }
}

/// `==` and `!=` of references: the same object, or both `null`. Strings compare by their text.
pub fn same(op: BinOp, l: &Value, r: &Value) -> Value {
    let same = match (l, r) {
        (Value::Unit, Value::Unit) => true,
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Struct(a), Value::Struct(b)) => Rc::ptr_eq(a, b),
        (Value::Array(a), Value::Array(b)) => Rc::ptr_eq(a, b),
        (Value::Native(a), Value::Native(b)) => Rc::ptr_eq(a, b),
        // A variant without a payload is one value, however often it is made.
        (Value::Enum(a), Value::Enum(b)) => {
            Rc::ptr_eq(a, b) || (a.ty == b.ty && a.tag == b.tag && a.fields.is_empty())
        }
        _ => false,
    };
    Value::Bool(same == (op == BinOp::Same))
}

/// `x!`: `null` stops the program.
pub fn non_null(v: Value, at: Span) -> R<Value> {
    match v {
        Value::Unit => Err(Diagnostic::new(Code::NullValue, at, msg::null_value())),
        v => Ok(v),
    }
}

pub fn binary(op: BinOp, l: Value, r: Value, at: Span) -> R<Value> {
    use BinOp::*;
    Ok(match (l, r) {
        (Value::Int(a), Value::Int(b)) => int_op(op, a, b, at)?,
        (Value::Double(a), Value::Int(b)) => double_op(op, a, b as f64, at)?,
        (Value::Int(a), Value::Double(b)) => double_op(op, a as f64, b, at)?,
        (Value::Double(a), Value::Double(b)) => double_op(op, a, b, at)?,
        (Value::Bool(a), Value::Bool(b)) => match op {
            And => Value::Bool(a && b),
            Or => Value::Bool(a || b),
            Eq => Value::Bool(a == b),
            Ne | BitXor => Value::Bool(a != b),
            BitAnd => Value::Bool(a & b),
            BitOr => Value::Bool(a | b),
            _ => return Err(internal(at)),
        },
        _ => return Err(internal(at)),
    })
}

/// Checked `int` arithmetic and comparisons (`Q0401`, `Q0402`).
pub fn int_op(op: BinOp, a: i64, b: i64, at: Span) -> R<Value> {
    use BinOp::*;
    let overflow = || Diagnostic::new(Code::Overflow, at, msg::overflow());
    Ok(match op {
        Add => Value::Int(a.checked_add(b).ok_or_else(overflow)?),
        Sub => Value::Int(a.checked_sub(b).ok_or_else(overflow)?),
        Mul => Value::Int(a.checked_mul(b).ok_or_else(overflow)?),
        Div | Rem if b == 0 => {
            return Err(Diagnostic::new(Code::DivByZero, at, msg::div_by_zero()))
        }
        Div => Value::Int(a.checked_div(b).ok_or_else(overflow)?),
        // `int.MIN % -1` is 0, as in Java; `checked_rem` would call it an overflow.
        Rem => Value::Int(a.wrapping_rem(b)),
        Eq => Value::Bool(a == b),
        Ne => Value::Bool(a != b),
        Lt => Value::Bool(a < b),
        Le => Value::Bool(a <= b),
        Gt => Value::Bool(a > b),
        Ge => Value::Bool(a >= b),
        BitAnd => Value::Int(a & b),
        BitOr => Value::Int(a | b),
        BitXor => Value::Int(a ^ b),
        // Bits shifted out are dropped; a shift amount outside 0..=63 is an error (`Q0420`).
        Shl | Shr | UShr => {
            let Some(k) = u32::try_from(b).ok().filter(|k| *k < 64) else {
                return Err(Diagnostic::new(Code::ShiftRange, at, msg::shift_range()));
            };
            Value::Int(match op {
                Shl => a << k,
                Shr => a >> k,
                _ => ((a as u64) >> k) as i64,
            })
        }
        In(num, o) => Value::Int(int_in(num, o, (a, b), at)?),
        And | Or | Same | NotSame => return Err(internal(at)),
    })
}

// An operation of the 2026 edition on sign-extended operands.
fn int_in(num: Num, op: Arith, (a, b): (i64, i64), at: Span) -> R<i64> {
    let overflow = || Diagnostic::new(Code::Overflow, at, msg::overflow());
    let (ty, checked) = match num {
        Num::I64 => (Ty::Int, false),
        Num::I32 => (Ty::I32, false),
        Num::C32 => (Ty::I32, true),
        Num::C16 => (Ty::I16, true),
        Num::C8 => (Ty::I8, true),
        Num::F32 => return Err(internal(at)),
    };
    if matches!(op, Arith::Div | Arith::Rem) && b == 0 {
        return Err(Diagnostic::new(Code::DivByZero, at, msg::div_by_zero()));
    }
    if checked {
        let v = match op {
            Arith::Add => a.checked_add(b),
            Arith::Sub => a.checked_sub(b),
            Arith::Mul => a.checked_mul(b),
            Arith::Div => a.checked_div(b),
            Arith::Rem => Some(a.wrapping_rem(b)),
            Arith::And => Some(a & b),
            Arith::Or => Some(a | b),
            Arith::Xor => Some(a ^ b),
            // `compound::lower` splits these from the check.
            Arith::Shl | Arith::Shr | Arith::UShr => return Err(internal(at)),
        };
        return v.filter(|v| wrap(*v, ty) == *v).ok_or_else(overflow);
    }
    // A shift amount counts modulo the width, as in Java.
    let k = b as u32 & if ty == Ty::Int { 63 } else { 31 };
    let v = match op {
        Arith::Add => a.wrapping_add(b),
        Arith::Sub => a.wrapping_sub(b),
        Arith::Mul => a.wrapping_mul(b),
        Arith::Div => a.wrapping_div(b),
        Arith::Rem => a.wrapping_rem(b),
        Arith::Shl => a << k,
        Arith::Shr => a >> k,
        Arith::UShr if ty == Ty::Int => ((a as u64) >> k) as i64,
        Arith::UShr => i64::from(a as u32 >> k),
        Arith::And => a & b,
        Arith::Or => a | b,
        Arith::Xor => a ^ b,
    };
    Ok(wrap(v, ty))
}

// The text of a build-time value in `String` concatenation, spelled like `println` prints it.
pub fn concat_text(v: &Value, at: Span) -> R<Cow<'_, str>> {
    Ok(match v {
        Value::Int(n) => Cow::Owned(n.to_string()),
        Value::Double(v) => Cow::Owned(format!("{v:?}")),
        Value::Bool(b) => Cow::Owned(b.to_string()),
        Value::Str(s) => Cow::Borrowed(s),
        _ => return Err(internal(at)),
    })
}

// IEEE 754 like Java: division by zero gives an infinity or NaN, not an error.
pub fn double_op(op: BinOp, a: f64, b: f64, at: Span) -> R<Value> {
    use BinOp::*;
    Ok(match op {
        Add => Value::Double(a + b),
        Sub => Value::Double(a - b),
        Mul => Value::Double(a * b),
        Div => Value::Double(a / b),
        Rem => Value::Double(a % b),
        Eq => Value::Bool(a == b),
        Ne => Value::Bool(a != b),
        Lt => Value::Bool(a < b),
        Le => Value::Bool(a <= b),
        Gt => Value::Bool(a > b),
        Ge => Value::Bool(a >= b),
        // Rounding the `double` result of these operations on two `float`s once more gives the
        // `float` result exactly.
        In(Num::F32, o) => {
            let v = match o {
                Arith::Add => a + b,
                Arith::Sub => a - b,
                Arith::Mul => a * b,
                Arith::Div => a / b,
                Arith::Rem => a % b,
                _ => return Err(internal(at)),
            };
            Value::Double(f64::from(v as f32))
        }
        _ => return Err(internal(at)),
    })
}
