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

/// Makes `to(r)` of every register `r` that `i` reads or defines.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub fn rename(i: &mut Inst, to: &dyn Fn(Reg) -> Reg) {
    use Inst::*;
    let all = |rs: &mut [&mut Reg]| rs.iter_mut().for_each(|r| **r = to(**r));
    let list = |rs: &mut [Reg]| rs.iter_mut().for_each(|r| *r = to(*r));
    match i {
        Charge { .. } | Enter { .. } => {}
        Const { dst, .. }
        | Str { dst, .. }
        | Load { dst, .. }
        | Null { dst }
        | QAlloc { dst, .. } => all(&mut [dst]),
        Leave { result, .. } => {
            if let Some((dst, _)) = result {
                all(&mut [dst]);
            }
        }
        Store { src, .. } | Discard { src, .. } | HostText { src, .. } => all(&mut [src]),
        IfBit { bit, .. } => all(&mut [bit]),
        Gate { q, .. } => all(&mut [q]),
        Rotate { q, angle, .. } => all(&mut [q, angle]),
        QAllocReg { dst, size, .. } => all(&mut [dst, size]),
        Widen { dst, src, .. }
        | NonNull { dst, src, .. }
        | As { dst, src, .. }
        | Upcast { dst, src, .. }
        | Unary { dst, src, .. }
        | Cast { dst, src, .. }
        | View { dst, src, .. }
        | EnumTag { dst, src, .. }
        | EnumField { dst, src, .. }
        | Measure { dst, src, .. }
        | Len { dst, src, .. } => all(&mut [dst, src]),
        Same { dst, a, b, .. }
        | IntOp { dst, a, b, .. }
        | FloatOp { dst, a, b, .. }
        | BoolOp { dst, a, b, .. }
        | StrOp { dst, a, b, .. }
        | DynOp { dst, a, b, .. } => all(&mut [dst, a, b]),
        Cx { a, b, .. } => all(&mut [a, b]),
        Ccx { a, b, t, .. } => all(&mut [a, b, t]),
        Index {
            dst, base, index, ..
        } => all(&mut [dst, base, index]),
        GetField { dst, recv, .. } => all(&mut [dst, recv]),
        SetField { base, value, .. } => all(&mut [base, value]),
        SetIndex {
            base, index, value, ..
        } => all(&mut [base, index, value]),
        NewArray { dst, dims: rs, .. }
        | ArrayLit { dst, elems: rs, .. }
        | NewStruct { dst, args: rs, .. }
        | NewEnum { dst, args: rs, .. }
        | NewNative { dst, args: rs, .. }
        | Call { dst, args: rs, .. }
        | CallDyn { dst, args: rs, .. } => {
            all(&mut [dst]);
            list(rs);
        }
        StrMethod {
            dst, recv, args, ..
        }
        | NativeMethod {
            dst, recv, args, ..
        } => {
            all(&mut [dst, recv]);
            list(args);
        }
        Print { args, .. } => list(args),
        StdCall { dst, args, .. } => {
            all(&mut [dst]);
            args.iter_mut().for_each(|(r, _)| *r = to(*r));
        }
        StdGate { qubits, angles, .. } => {
            list(qubits);
            angles.iter_mut().for_each(|(r, _)| *r = to(*r));
        }
        Modified { controls, call, .. } => {
            list(controls);
            rename(call, to);
        }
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
