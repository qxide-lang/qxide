// Which registers an instruction reads and defines, for the passes over the IR and for native code.

use super::{Inst, Reg};

/// The register an instruction defines.
pub fn defined(i: &Inst) -> Option<Reg> {
    use Inst::*;
    match i {
        Const { dst, .. }
        | Str { dst, .. }
        | Load { dst, .. }
        | Widen { dst, .. }
        | Null { dst }
        | NonNull { dst, .. }
        | Same { dst, .. }
        | As { dst, .. }
        | Upcast { dst, .. }
        | IntOp { dst, .. }
        | FloatOp { dst, .. }
        | BoolOp { dst, .. }
        | StrOp { dst, .. }
        | DynOp { dst, .. }
        | Unary { dst, .. }
        | Cast { dst, .. }
        | Index { dst, .. }
        | View { dst, .. }
        | NewArray { dst, .. }
        | ArrayLit { dst, .. }
        | NewStruct { dst, .. }
        | NewEnum { dst, .. }
        | EnumTag { dst, .. }
        | EnumField { dst, .. }
        | GetField { dst, .. }
        | StrMethod { dst, .. }
        | NewNative { dst, .. }
        | NativeMethod { dst, .. }
        | QAlloc { dst, .. }
        | QAllocReg { dst, .. }
        | Measure { dst, .. }
        | Len { dst, .. }
        | StdCall { dst, .. }
        | Call { dst, .. }
        | CallDyn { dst, .. } => Some(*dst),
        Leave { result, .. } => result.map(|(dst, _)| dst),
        Charge { .. }
        | Enter { .. }
        | Store { .. }
        | SetField { .. }
        | SetIndex { .. }
        | Gate { .. }
        | Rotate { .. }
        | Cx { .. }
        | Ccx { .. }
        | StdGate { .. }
        | Modified { .. }
        | Discard { .. }
        | Print { .. }
        | HostText { .. }
        | IfBit { .. } => None,
    }
}

/// The registers an instruction reads.
pub fn read_regs(i: &Inst) -> Vec<Reg> {
    use Inst::*;
    match i {
        Charge { .. }
        | Const { .. }
        | Str { .. }
        | Load { .. }
        | Null { .. }
        | QAlloc { .. }
        | Enter { .. }
        | Leave { .. } => Vec::new(),
        Same { a, b, .. } => vec![*a, *b],
        Store { src, .. }
        | Widen { src, .. }
        | NonNull { src, .. }
        | As { src, .. }
        | Upcast { src, .. }
        | Unary { src, .. }
        | Cast { src, .. }
        | View { src, .. }
        | EnumTag { src, .. }
        | EnumField { src, .. }
        | Measure { src, .. }
        | Discard { src, .. }
        | Len { src, .. }
        | HostText { src, .. } => vec![*src],
        IntOp { a, b, .. }
        | FloatOp { a, b, .. }
        | BoolOp { a, b, .. }
        | StrOp { a, b, .. }
        | DynOp { a, b, .. }
        | Cx { a, b, .. } => vec![*a, *b],
        Ccx { a, b, t, .. } => vec![*a, *b, *t],
        Index { base, index, .. } => vec![*base, *index],
        NewArray { dims: rs, .. }
        | ArrayLit { elems: rs, .. }
        | NewStruct { args: rs, .. }
        | NewEnum { args: rs, .. }
        | NewNative { args: rs, .. }
        | Print { args: rs, .. }
        | Call { args: rs, .. }
        | CallDyn { args: rs, .. } => rs.to_vec(),
        GetField { recv, .. } => vec![*recv],
        SetField { base, value, .. } => vec![*base, *value],
        SetIndex {
            base, index, value, ..
        } => vec![*base, *index, *value],
        StrMethod { recv, args, .. } | NativeMethod { recv, args, .. } => {
            let mut v = vec![*recv];
            v.extend_from_slice(args);
            v
        }
        QAllocReg { size, .. } => vec![*size],
        Gate { q, .. } => vec![*q],
        Rotate { q, angle, .. } => vec![*q, *angle],
        StdCall { args, .. } => args.iter().map(|(r, _)| *r).collect(),
        StdGate { qubits, angles, .. } => {
            let angles = angles.iter().map(|(r, _)| r);
            qubits.iter().chain(angles).copied().collect()
        }
        Modified { controls, call, .. } => {
            let mut v = controls.to_vec();
            v.extend(read_regs(call));
            v
        }
        IfBit { bit, .. } => vec![*bit],
    }
}
