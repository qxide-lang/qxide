// Typed IR of checked `.qx` programs (docs/design/qx-ir.md): functions of basic blocks over typed
// virtual registers and stack slots, lowered from the AST by `lower` and run by `exec`. It
// reproduces the tree-walking interpreter exactly, including the order of budget charges.

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use super::ast::{BinOp, FmtPiece, Ty, TyId, UnOp};
use super::diag::{Diagnostic, Span};
use super::machine::{Gate1, Rot};

pub mod exec;
#[cfg(test)]
mod heap_tests;
#[cfg(test)]
mod loop_tests;
pub mod lower;
pub mod objects;
pub mod places;
#[cfg(test)]
mod random_tests;
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub mod ranges;
pub mod regs;
pub mod verify;

#[cfg(test)]
mod tests;

pub type Reg = u32;
pub type SlotId = u32;
pub type BlockId = u32;
pub type FuncId = u32;

/// Types of IR values. Build-time values (`i64`, `f64`, `bool`, `str`), shot-time values (`bit`,
/// `bits` and the printable views of a measured register) and quantum handles (`qubit`, `qreg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrTy {
    I64,
    F64,
    Bool,
    Str,
    Bit,
    Bits,
    // `r.asInt()` and `r.toBinary()`: printable only.
    ShotInt,
    ShotBinary,
    Qubit,
    QReg,
    Unit,
    // A shared array of the given element type (`IrTy::of(elem)` for loads).
    Array(TyId),
    // A shared struct value; fields are resolved to indices when lowering.
    Struct(TyId),
    // An immutable enum value; variants are resolved to tags when lowering.
    Enum(TyId),
    // A struct or enum value seen through an interface; calls dispatch on its run-time type.
    Iface(TyId),
    // A `List`, `Map` or `Random` (src/lang/native.rs).
    Native(TyId),
    // A reference or `null` (`Value::Unit`). Native code leaves functions that hold one to the
    // interpreter.
    Opt(TyId),
}

impl IrTy {
    pub fn of(t: Ty) -> IrTy {
        match t {
            Ty::Int | Ty::I32 | Ty::I16 | Ty::I8 => IrTy::I64,
            Ty::Double | Ty::F32 => IrTy::F64,
            Ty::Boolean => IrTy::Bool,
            Ty::String => IrTy::Str,
            Ty::Bit => IrTy::Bit,
            Ty::BitReg => IrTy::Bits,
            Ty::ShotInt => IrTy::ShotInt,
            Ty::ShotBinary => IrTy::ShotBinary,
            Ty::Qubit => IrTy::Qubit,
            Ty::QReg => IrTy::QReg,
            Ty::Array(id) => IrTy::Array(id),
            Ty::Struct(id) => IrTy::Struct(id),
            Ty::Opt(id) => IrTy::Opt(id),
            Ty::Enum(id) => IrTy::Enum(id),
            Ty::Iface(id) => IrTy::Iface(id),
            Ty::Native(id) => IrTy::Native(id),
            // Monomorphization leaves no type parameter in a lowered program.
            Ty::Void | Ty::Error | Ty::Param(_) => IrTy::Unit,
        }
    }

    /// The element type of an array.
    pub fn elem(self) -> Option<IrTy> {
        match self {
            IrTy::Array(id) => Ty::Array(id).elem().map(IrTy::of),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IrTy::I64 => "i64",
            IrTy::F64 => "f64",
            IrTy::Bool => "bool",
            IrTy::Str => "str",
            IrTy::Bit => "bit",
            IrTy::Bits => "bits",
            IrTy::ShotInt => "bits.int",
            IrTy::ShotBinary => "bits.bin",
            IrTy::Qubit => "qubit",
            IrTy::QReg => "qreg",
            IrTy::Unit => "unit",
            IrTy::Array(id) => Ty::Array(id).name(),
            IrTy::Struct(id) => Ty::Struct(id).name(),
            IrTy::Enum(id) => Ty::Enum(id).name(),
            IrTy::Iface(id) => Ty::Iface(id).name(),
            IrTy::Native(id) => Ty::Native(id).name(),
            IrTy::Opt(id) => Ty::Opt(id).name(),
        }
    }

    pub fn is_quantum(self) -> bool {
        matches!(self, IrTy::Qubit | IrTy::QReg)
    }
}

/// How a function receives a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    // Classical values are copied.
    Copy,
    // Quantum handles are borrowed by default: the callee may apply gates but not consume them.
    Borrow,
    // `consume`: the callee owns the qubits.
    Consume,
}

#[derive(Debug, Clone)]
pub enum Const {
    I64(i64),
    F64(f64),
    Bool(bool),
}

/// One instruction. Instructions that can fail carry the span the diagnostic points at.
#[derive(Debug, Clone)]
pub enum Inst {
    /// Interpreter steps charged in source order, `(amount, span)` each; consecutive charges
    /// are merged into one instruction (`Func::charges[first..first + len]`).
    Charge {
        total: u64,
        first: u32,
        len: u32,
    },
    Const {
        dst: Reg,
        value: Const,
    },
    /// A `String` literal used as a value: charged per byte, then shared.
    Str {
        dst: Reg,
        text: Rc<str>,
        span: Span,
    },
    Load {
        dst: Reg,
        slot: SlotId,
    },
    Store {
        slot: SlotId,
        src: Reg,
    },
    /// `int` to `double` (Java widening at declarations, assignments, calls and returns).
    Widen {
        dst: Reg,
        src: Reg,
    },
    /// A struct or enum value used where an interface is expected: the same value.
    // `null`, `x!` (`Q0423`), and `==` or `!=` of references.
    Null {
        dst: Reg,
    },
    NonNull {
        dst: Reg,
        src: Reg,
        span: Span,
    },
    // The object if it is a `ty`, else `null`.
    As {
        dst: Reg,
        src: Reg,
        ty: Ty,
    },
    Same {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Upcast {
        dst: Reg,
        src: Reg,
    },
    /// Checked `int` arithmetic and comparisons (overflow `Q0401`, division by zero `Q0402`).
    IntOp {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
        span: Span,
    },
    /// IEEE 754 `double` arithmetic and comparisons.
    FloatOp {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
        span: Span,
    },
    /// `boolean` `==` and `!=` (`&&` and `||` are lowered to branches).
    BoolOp {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
        span: Span,
    },
    /// `String` `+`, `==` and `!=`, charged per byte.
    StrOp {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
        span: Span,
    },
    /// Any other operand types: checked at run time like the tree-walking interpreter.
    DynOp {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
        span: Span,
    },
    Unary {
        op: UnOp,
        dst: Reg,
        src: Reg,
        span: Span,
    },
    Cast {
        ty: Ty,
        dst: Reg,
        src: Reg,
        span: Span,
    },
    /// `r[i]` on a `QReg` or `BitReg` (out of bounds `Q0403`).
    Index {
        dst: Reg,
        base: Reg,
        index: Reg,
        span: Span,
    },
    /// `r.asInt()` or `r.toBinary()`.
    View {
        dst: Reg,
        src: Reg,
        name: &'static str,
        span: Span,
    },
    /// `new T[d1]...`: an array of type `ty` with the given lengths (src/lang/array.rs).
    NewArray {
        dst: Reg,
        ty: Ty,
        dims: Box<[Reg]>,
        span: Span,
    },
    /// `{a, b}` or `new T[]{a, b}` of array type `ty`.
    ArrayLit {
        dst: Reg,
        ty: Ty,
        elems: Box<[Reg]>,
        span: Span,
    },
    /// `new Point(a, b)`: one register per field, already widened.
    NewStruct {
        dst: Reg,
        ty: Ty,
        args: Box<[Reg]>,
        span: Span,
    },
    /// `Shape.Circle(r)`: the variant with tag `tag`, one register per payload field (widened).
    NewEnum {
        dst: Reg,
        ty: Ty,
        tag: u32,
        args: Box<[Reg]>,
        span: Span,
    },
    /// The variant tag of an enum value, as an `int`.
    EnumTag {
        dst: Reg,
        src: Reg,
        span: Span,
    },
    /// Payload field `index` of an enum value of variant `tag`, which a preceding test
    /// established.
    EnumField {
        dst: Reg,
        src: Reg,
        tag: u32,
        index: u32,
        span: Span,
    },
    /// `p.f` by field index.
    GetField {
        dst: Reg,
        recv: Reg,
        index: u32,
        span: Span,
    },
    /// `p.f = v` or `p.f op= v` by field index.
    SetField {
        base: Reg,
        index: u32,
        op: Option<BinOp>,
        value: Reg,
        span: Span,
    },
    /// `a[i] = v` or `a[i] op= v`.
    SetIndex {
        base: Reg,
        index: Reg,
        op: Option<BinOp>,
        value: Reg,
        span: Span,
    },
    /// A method of a `String` value (src/lang/pure.rs), charged per byte.
    StrMethod {
        name: &'static str,
        dst: Reg,
        recv: Reg,
        args: Box<[Reg]>,
        span: Span,
    },
    // `new List<int>()`, `new Map<K, V>()`, `new Random(seed)`.
    NewNative {
        dst: Reg,
        ty: Ty,
        args: Box<[Reg]>,
        span: Span,
    },
    // A method of a `List`, `Map` or `Random` (`Machine::native_method`).
    NativeMethod {
        name: Rc<str>,
        dst: Reg,
        recv: Reg,
        args: Box<[Reg]>,
        span: Span,
    },
    QAlloc {
        dst: Reg,
        span: Span,
    },
    QAllocReg {
        dst: Reg,
        size: Reg,
        size_span: Span,
        span: Span,
    },
    Gate {
        gate: Gate1,
        q: Reg,
        span: Span,
    },
    Rotate {
        rot: Rot,
        q: Reg,
        angle: Reg,
        angle_span: Span,
        span: Span,
    },
    Cx {
        a: Reg,
        b: Reg,
        span: Span,
    },
    Ccx {
        a: Reg,
        b: Reg,
        t: Reg,
        span: Span,
    },
    /// Any gate without an instruction of its own (`Machine::std_gate`).
    StdGate {
        gate: qxide::StandardGate,
        qubits: Box<[Reg]>,
        angles: Box<[(Reg, Span)]>,
        span: Span,
    },
    /// `call`, a gate, a call or another `Modified`, inverted or under the controls (qubits and
    /// registers).
    Modified {
        adjoint: bool,
        controls: Box<[Reg]>,
        call: Box<Inst>,
        span: Span,
    },
    Measure {
        dst: Reg,
        src: Reg,
        span: Span,
    },
    Discard {
        src: Reg,
        span: Span,
    },
    Len {
        dst: Reg,
        src: Reg,
        span: Span,
    },
    /// `println`: format pieces `Func::formats[fmt]`, one register per `{}`.
    Print {
        fmt: u32,
        args: Box<[Reg]>,
        span: Span,
    },
    /// Charges a `String` argument of a std call as it is handed to the host.
    HostText {
        src: Reg,
        span: Span,
    },
    /// `std.module.function(args)`: a build-time effect run by the host.
    StdCall {
        name: Rc<str>,
        dst: Reg,
        args: Box<[(Reg, Span)]>,
        span: Span,
    },
    Call {
        func: FuncId,
        dst: Reg,
        args: Box<[Reg]>,
        span: Span,
    },
    /// `v.m(args)` on an interface value `v` (`args[0]`): the method `m` of the run-time type
    /// of `v` (`Module::methods`).
    CallDyn {
        method: Rc<str>,
        dst: Reg,
        args: Box<[Reg]>,
        span: Span,
    },
    // Where the code of a call begins and ends that native code copied into its caller
    // (jit/inline.rs), `level` calls deep after each. No lowered program has them. `Leave` empties
    // the callee's slots `clear` and moves the result from its slot.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    Enter {
        level: u32,
        span: Span,
    },
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    Leave {
        level: u32,
        clear: Box<[SlotId]>,
        result: Option<(Reg, SlotId)>,
    },
    /// `if` on a measured bit: records the regions as conditional blocks of the circuit.
    /// Each region is a sub-graph entered at its block and left by `Term::RegionEnd`.
    IfBit {
        bit: Reg,
        then: BlockId,
        els: Option<BlockId>,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub enum Term {
    Jump(BlockId),
    Br {
        cond: Reg,
        then: BlockId,
        els: BlockId,
    },
    Ret(Option<Reg>),
    /// End of an `IfBit` region.
    RegionEnd,
    /// The end of a non-`void` function without `return` (`Q0409`).
    FallOff {
        span: Span,
    },
    /// A runtime error the tree-walking interpreter reports at this point.
    Trap(Box<Diagnostic>),
}

#[derive(Debug, Clone)]
pub struct Block {
    pub insts: Vec<Inst>,
    pub term: Term,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub ty: IrTy,
    pub mode: Mode,
}

#[derive(Debug, Clone)]
pub struct Slot {
    pub name: String,
    pub ty: IrTy,
}

#[derive(Debug, Clone)]
pub struct Func {
    pub name: String,
    pub span: Span,
    /// Parameters occupy the first slots, in order.
    pub params: Vec<Param>,
    pub ret: IrTy,
    // `Ty` of the parameters, for widening arguments passed in from outside (desktop commands).
    pub param_tys: Vec<Ty>,
    pub slots: Vec<Slot>,
    pub regs: Vec<IrTy>,
    pub blocks: Vec<Block>,
    pub charges: Vec<(u64, Span)>,
    pub formats: Vec<Vec<FmtPiece>>,
    /// A `std` declaration: calls go to the host, the body is never run.
    pub host: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Module {
    pub funcs: Vec<Func>,
    pub index: HashMap<String, FuncId>,
    // Struct field layouts of the lowered program.
    pub layouts: Rc<super::record::Layouts>,
    // Method functions by receiver type, then method name.
    pub methods: HashMap<Ty, HashMap<String, FuncId>>,
}

impl Module {
    /// Every method function named `method`, of any type.
    pub fn methods_named<'a>(&'a self, method: &'a str) -> impl Iterator<Item = FuncId> + 'a {
        self.methods
            .values()
            .filter_map(move |ms| ms.get(method).copied())
    }
}

/// Lowers a checked program and, in debug builds and tests, verifies the result.
pub fn build(p: &super::ast::Program) -> Module {
    let m = lower::lower(p);
    // `cargo test` builds with debug assertions too; release benchmarks skip the verifier.
    if cfg!(debug_assertions) {
        if let Err(e) = verify::verify(&m) {
            panic!("IR verifier: {e}\n{m}");
        }
    }
    m
}

// Text dump in the notation of docs/design/qx-ir.md, for snapshot tests.

impl fmt::Display for Module {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for func in self.funcs.iter().filter(|g| !g.host) {
            if !first {
                writeln!(f)?;
            }
            first = false;
            func.dump(self, f)?;
        }
        Ok(())
    }
}

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Copy => "copy",
        Mode::Borrow => "borrow",
        Mode::Consume => "consume",
    }
}

fn op_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
        BinOp::Eq => "eq",
        BinOp::Same => "same",
        BinOp::NotSame => "notsame",
        BinOp::Ne => "ne",
        BinOp::Lt => "lt",
        BinOp::Le => "le",
        BinOp::Gt => "gt",
        BinOp::Ge => "ge",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::BitAnd => "band",
        BinOp::BitOr => "bor",
        BinOp::BitXor => "bxor",
        BinOp::Shl => "shl",
        BinOp::Shr => "shr",
        BinOp::UShr => "ushr",
        BinOp::In(num, a) => {
            const NAMES: [[&str; 8]; 6] = [
                [
                    "add.i64", "sub.i64", "mul.i64", "div.i64", "rem.i64", "shl.i64", "shr.i64",
                    "ushr.i64",
                ],
                [
                    "add.i32", "sub.i32", "mul.i32", "div.i32", "rem.i32", "shl.i32", "shr.i32",
                    "ushr.i32",
                ],
                [
                    "add.c32", "sub.c32", "mul.c32", "div.c32", "rem.c32", "shl.c32", "shr.c32",
                    "ushr.c32",
                ],
                [
                    "add.c16", "sub.c16", "mul.c16", "div.c16", "rem.c16", "shl.c16", "shr.c16",
                    "ushr.c16",
                ],
                [
                    "add.c8", "sub.c8", "mul.c8", "div.c8", "rem.c8", "shl.c8", "shr.c8", "ushr.c8",
                ],
                [
                    "add.f32", "sub.f32", "mul.f32", "div.f32", "rem.f32", "shl.f32", "shr.f32",
                    "ushr.f32",
                ],
            ];
            NAMES[num as usize][a as usize]
        }
    }
}

impl Inst {
    /// Whether `adjoint` and `control` can be put before it: a gate or a call.
    pub fn can_be_modified(&self) -> bool {
        match self {
            Inst::Gate { gate, .. } => *gate != Gate1::Reset,
            Inst::Rotate { .. }
            | Inst::Cx { .. }
            | Inst::Ccx { .. }
            | Inst::StdGate { .. }
            | Inst::Modified { .. }
            | Inst::Call { .. }
            | Inst::CallDyn { .. } => true,
            _ => false,
        }
    }
}

impl Func {
    fn slot(&self, s: SlotId) -> String {
        format!("${}", self.slots[s as usize].name)
    }

    fn dump(&self, m: &Module, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<String> = self
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "{} {}: {}",
                    mode_name(p.mode),
                    self.slot(i as SlotId),
                    p.ty.name()
                )
            })
            .collect();
        writeln!(
            f,
            "fn {}({}) -> {} {{",
            self.name,
            params.join(", "),
            self.ret.name()
        )?;
        for s in &self.slots[self.params.len()..] {
            writeln!(f, "    slot ${}: {}", s.name, s.ty.name())?;
        }
        for (i, b) in self.blocks.iter().enumerate() {
            writeln!(f, "bb{i}:")?;
            for inst in &b.insts {
                writeln!(f, "    {}", self.inst(m, inst))?;
            }
            writeln!(f, "    {}", self.term(&b.term))?;
        }
        writeln!(f, "}}")
    }

    fn r(&self, r: Reg) -> String {
        format!("%{r}")
    }

    fn inst(&self, m: &Module, i: &Inst) -> String {
        let r = |x: Reg| self.r(x);
        let ty = |x: Reg| self.regs[x as usize].name();
        match i {
            Inst::Charge { total, .. } => format!("charge {total}"),
            Inst::Const { dst, value } => {
                let v = match value {
                    Const::I64(n) => n.to_string(),
                    Const::F64(v) => format!("{v:?}"),
                    Const::Bool(b) => b.to_string(),
                };
                format!("{} = const.{} {v}", r(*dst), ty(*dst))
            }
            Inst::Str { dst, text, .. } => format!("{} = str {text:?}", r(*dst)),
            Inst::Load { dst, slot } => format!("{} = load {}", r(*dst), self.slot(*slot)),
            Inst::Store { slot, src } => format!("store {}, {}", self.slot(*slot), r(*src)),
            Inst::Widen { dst, src } => format!("{} = widen {}", r(*dst), r(*src)),
            Inst::Null { dst } => format!("{} = null", r(*dst)),
            Inst::NonNull { dst, src, .. } => format!("{} = nonnull {}", r(*dst), r(*src)),
            Inst::As { dst, src, ty } => format!("{} = as {} {}", r(*dst), ty.name(), r(*src)),
            Inst::Same { op, dst, a, b } => {
                format!("{} = {} {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::Upcast { dst, src } => format!("{} = upcast {}", r(*dst), r(*src)),
            Inst::IntOp { op, dst, a, b, .. } => {
                format!("{} = {}.i64 {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::FloatOp { op, dst, a, b, .. } => {
                format!("{} = {}.f64 {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::BoolOp { op, dst, a, b, .. } => {
                format!("{} = {}.bool {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::StrOp { op, dst, a, b, .. } => {
                format!("{} = {}.str {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::DynOp { op, dst, a, b, .. } => {
                format!("{} = {}.dyn {}, {}", r(*dst), op_name(*op), r(*a), r(*b))
            }
            Inst::Unary { op, dst, src, .. } => {
                let n = match op {
                    UnOp::Neg => "neg",
                    UnOp::Not => "not",
                    UnOp::BitNot => "bnot",
                };
                format!("{} = {n}.{} {}", r(*dst), ty(*dst), r(*src))
            }
            Inst::Cast { dst, src, .. } => format!("{} = cast.{} {}", r(*dst), ty(*dst), r(*src)),
            Inst::Index {
                dst, base, index, ..
            } => {
                format!("{} = index {}, {}", r(*dst), r(*base), r(*index))
            }
            Inst::View { dst, src, name, .. } => format!("{} = {name} {}", r(*dst), r(*src)),
            Inst::QAlloc { dst, .. } => format!("{} = qalloc", r(*dst)),
            Inst::QAllocReg { dst, size, .. } => format!("{} = qalloc.reg {}", r(*dst), r(*size)),
            Inst::Gate { gate, q, .. } => format!("{} {}", gate.name(), r(*q)),
            Inst::Rotate { rot, q, angle, .. } => {
                format!("{} {}, {}", rot.name(), r(*q), r(*angle))
            }
            Inst::Cx { a, b, .. } => format!("cx {}, {}", r(*a), r(*b)),
            Inst::Ccx { a, b, t, .. } => format!("ccx {}, {}, {}", r(*a), r(*b), r(*t)),
            Inst::StdGate {
                gate,
                qubits,
                angles,
                ..
            } => {
                let angles = angles.iter().map(|(a, _)| a);
                let args: Vec<String> = qubits.iter().chain(angles).map(|a| r(*a)).collect();
                format!("{} {}", gate.name(), args.join(", "))
            }
            Inst::Modified {
                adjoint,
                controls,
                call,
                ..
            } => {
                let by: Vec<String> = controls.iter().map(|a| r(*a)).collect();
                let word = if *adjoint {
                    "adjoint".to_string()
                } else {
                    format!("control({})", by.join(", "))
                };
                format!("{word} {}", self.inst(m, call))
            }
            Inst::Measure { dst, src, .. } => {
                let suffix = if self.regs[*src as usize] == IrTy::QReg {
                    ".reg"
                } else {
                    ""
                };
                format!("{} = measure{suffix} {}", r(*dst), r(*src))
            }
            Inst::Discard { src, .. } => format!("discard {}", r(*src)),
            Inst::Len { dst, src, .. } => format!("{} = len {}", r(*dst), r(*src)),
            Inst::Print { fmt, args, .. } => {
                let mut text = String::new();
                for p in &self.formats[*fmt as usize] {
                    match p {
                        FmtPiece::Lit(s) => text.push_str(&s.replace('{', "{{").replace('}', "}}")),
                        FmtPiece::Hole => text.push_str("{}"),
                    }
                }
                let mut s = format!("print {text:?}");
                for a in args.iter() {
                    s.push_str(", ");
                    s.push_str(&r(*a));
                }
                s
            }
            Inst::HostText { src, .. } => format!("host.text {}", r(*src)),
            Inst::StdCall {
                name, dst, args, ..
            } => {
                let args: Vec<String> = args.iter().map(|(a, _)| r(*a)).collect();
                format!("{} = call.host {name}({})", r(*dst), args.join(", "))
            }
            Inst::NewArray { dst, ty, dims, .. } => {
                let dims: Vec<String> = dims.iter().map(|a| r(*a)).collect();
                format!("{} = new {} [{}]", r(*dst), ty.name(), dims.join(", "))
            }
            Inst::ArrayLit { dst, ty, elems, .. } => {
                let elems: Vec<String> = elems.iter().map(|a| r(*a)).collect();
                format!("{} = array {} {{{}}}", r(*dst), ty.name(), elems.join(", "))
            }
            Inst::NewStruct { dst, ty, args, .. } => {
                let args: Vec<String> = args.iter().map(|a| r(*a)).collect();
                format!("{} = new {}({})", r(*dst), ty.name(), args.join(", "))
            }
            Inst::NewEnum {
                dst, ty, tag, args, ..
            } => {
                let args: Vec<String> = args.iter().map(|a| r(*a)).collect();
                format!(
                    "{} = enum {}#{tag}({})",
                    r(*dst),
                    ty.name(),
                    args.join(", ")
                )
            }
            Inst::EnumTag { dst, src, .. } => format!("{} = tag {}", r(*dst), r(*src)),
            Inst::EnumField {
                dst,
                src,
                tag,
                index,
                ..
            } => format!("{} = payload {}.{tag}.{index}", r(*dst), r(*src)),
            Inst::GetField {
                dst, recv, index, ..
            } => format!("{} = field {}.{index}", r(*dst), r(*recv)),
            Inst::SetField {
                base,
                index,
                op,
                value,
                ..
            } => match op {
                Some(op) => format!(
                    "setfield.{} {}.{index}, {}",
                    op_name(*op),
                    r(*base),
                    r(*value)
                ),
                None => format!("setfield {}.{index}, {}", r(*base), r(*value)),
            },
            Inst::SetIndex {
                base,
                index,
                op,
                value,
                ..
            } => match op {
                Some(op) => format!(
                    "set.{} {}[{}], {}",
                    op_name(*op),
                    r(*base),
                    r(*index),
                    r(*value)
                ),
                None => format!("set {}[{}], {}", r(*base), r(*index), r(*value)),
            },
            Inst::StrMethod {
                name,
                dst,
                recv,
                args,
                ..
            } => {
                let args: Vec<String> = std::iter::once(recv)
                    .chain(args.iter())
                    .map(|a| r(*a))
                    .collect();
                format!("{} = str.{name} {}", r(*dst), args.join(", "))
            }
            Inst::NewNative { dst, ty, args, .. } => {
                let args: Vec<String> = args.iter().map(|a| r(*a)).collect();
                format!("{} = new {}({})", r(*dst), ty.name(), args.join(", "))
            }
            Inst::NativeMethod {
                name,
                dst,
                recv,
                args,
                ..
            } => {
                let args: Vec<String> = std::iter::once(recv)
                    .chain(args.iter())
                    .map(|a| r(*a))
                    .collect();
                format!("{} = native.{name} {}", r(*dst), args.join(", "))
            }
            Inst::Call {
                func, dst, args, ..
            } => {
                let args: Vec<String> = args.iter().map(|a| r(*a)).collect();
                let name = &m.funcs[*func as usize].name;
                if self.regs[*dst as usize] == IrTy::Unit {
                    format!("call {name}({})", args.join(", "))
                } else {
                    format!("{} = call {name}({})", r(*dst), args.join(", "))
                }
            }
            Inst::CallDyn {
                method, dst, args, ..
            } => {
                let args: Vec<String> = args.iter().map(|a| r(*a)).collect();
                if self.regs[*dst as usize] == IrTy::Unit {
                    format!("call.dyn {method}({})", args.join(", "))
                } else {
                    format!("{} = call.dyn {method}({})", r(*dst), args.join(", "))
                }
            }
            Inst::Enter { level, .. } => format!("enter {level}"),
            Inst::Leave { level, result, .. } => match result {
                Some((dst, s)) => format!("{} = leave {level} {}", r(*dst), self.slot(*s)),
                None => format!("leave {level}"),
            },
            Inst::IfBit { bit, then, els, .. } => match els {
                Some(e) => format!("if.bit {} then bb{then} else bb{e}", r(*bit)),
                None => format!("if.bit {} then bb{then}", r(*bit)),
            },
        }
    }

    fn term(&self, t: &Term) -> String {
        match t {
            Term::Jump(b) => format!("jump bb{b}"),
            Term::Br { cond, then, els } => format!("br {}, bb{then}, bb{els}", self.r(*cond)),
            Term::Ret(Some(r)) => format!("ret {}", self.r(*r)),
            Term::Ret(None) => "ret".into(),
            Term::RegionEnd => "end.region".into(),
            Term::FallOff { .. } => "trap.no_return".into(),
            Term::Trap(d) => format!("trap {}", d.code.as_str()),
        }
    }
}
