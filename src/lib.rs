//! # qxide — A small experiment expressing qubit ownership with Rust types
//!
//! Uses the Rust compiler to enforce two rules of quantum mechanics.
//!
//! 1. **No-cloning theorem**: Qubits cannot be copied.
//!    → [`Qubit`] does not implement `Clone`/`Copy`.
//! 2. **Measurement destroys the quantum state**: A measured qubit can no longer be used in quantum operations.
//!    → [`Circuit::measure`] consumes `Qubit` by value (move) and returns a classical bit [`Bit`].
//!
//! As a bonus, Rust's borrow rules prevent the two-qubit gate `cx(&mut a, &mut b)` from
//! using the same qubit as both control and target (`cx(&mut q, &mut q)` is a compile error).
//!
//! The built circuit can be sent to two targets.
//! - [`Circuit::to_qasm`]: an OpenQASM 3 string commonly accepted by real quantum hardware providers
//! - [`Circuit::simulate`]: a small state-vector simulator that runs on a regular computer
//!
//! ```
//! use qxide::Circuit;
//!
//! let mut c = Circuit::new();
//! let mut a = c.qubit();
//! let mut b = c.qubit();
//! c.h(&mut a);
//! c.cx(&mut a, &mut b); // Bell state (entanglement)
//! let ma = c.measure(a);
//! let mb = c.measure(b);
//!
//! let shot = c.simulate(42);
//! assert_eq!(shot.get(ma), shot.get(mb)); // Entangled qubits always yield the same value
//! ```
//!
//! ## Mistakes prevented by the compiler
//!
//! Cloning a qubit (violating the no-cloning theorem):
//! ```compile_fail
//! let mut c = qxide::Circuit::new();
//! let q = c.qubit();
//! let copy = q.clone();
//! ```
//!
//! Reusing a measured qubit:
//! ```compile_fail
//! let mut c = qxide::Circuit::new();
//! let mut q = c.qubit();
//! let _bit = c.measure(q);
//! c.h(&mut q);
//! ```
//!
//! Using the same qubit as both control and target:
//! ```compile_fail
//! let mut c = qxide::Circuit::new();
//! let mut q = c.qubit();
//! c.cx(&mut q, &mut q);
//! ```
//!
//! Cloning a qubit register (`QReg` also violates the no-cloning theorem):
//! ```compile_fail
//! let mut c = qxide::Circuit::new();
//! let r = c.qreg(2);
//! let copy = r.clone();
//! ```
//!
//! Mutably borrowing the same register twice via indexing:
//! ```compile_fail
//! let mut c = qxide::Circuit::new();
//! let mut r = c.qreg(2);
//! c.cx(&mut r[0], &mut r[1]);
//! ```
//!
//! Borrowing two distinct qubits simultaneously with `get_disjoint_mut` (duplicate indices are checked at runtime):
//! ```
//! let mut c = qxide::Circuit::new();
//! let mut r = c.qreg(3);
//! let [a, b] = r.get_disjoint_mut([0, 2]).unwrap();
//! c.cx(a, b);
//! ```
//!
//! ## Automatic uncomputation
//!
//! `with_ancilla` computes a value into an ancilla qubit, allows using it only as a control, and automatically emits the inverse operations. Example that compiles:
//! ```
//! let mut c = qxide::Circuit::new();
//! let mut a = c.qubit();
//! let mut t = c.qubit();
//! c.h(&mut a);
//! c.with_ancilla(
//!     |u, anc| {
//!         u.cx(&a, anc);
//!         u.x(anc);
//!     },
//!     |c, anc| {
//!         c.cx_ctrl(anc, &mut t);
//!         c.cx_ctrl(&a, &mut t);
//!     },
//! );
//! ```
//!
//! Using a basis-changing gate (`h`) not provided by `ReversibleCircuit` in the compute phase:
//! ```compile_fail,E0599
//! let mut c = qxide::Circuit::new();
//! let mut a = c.qubit();
//! let mut t = c.qubit();
//! c.h(&mut a);
//! c.with_ancilla(
//!     |u, anc| {
//!         u.cx(&a, anc);
//!         u.h(anc);
//!     },
//!     |c, anc| {
//!         c.cx_ctrl(anc, &mut t);
//!         c.cx_ctrl(&a, &mut t);
//!     },
//! );
//! ```
//!
//! Mutating the `&Qubit` ancilla qubit in the apply phase (`c.x(anc)`):
//! ```compile_fail,E0308
//! let mut c = qxide::Circuit::new();
//! let mut a = c.qubit();
//! let mut t = c.qubit();
//! c.h(&mut a);
//! c.with_ancilla(
//!     |u, anc| {
//!         u.cx(&a, anc);
//!         u.x(anc);
//!     },
//!     |c, anc| {
//!         c.cx_ctrl(anc, &mut t);
//!         c.x(anc);
//!     },
//! );
//! ```
//!
//! Mutating an input qubit read in the compute phase during the apply phase (`c.h(&mut a)`, rejected by the borrow checker):
//! ```compile_fail,E0502
//! let mut c = qxide::Circuit::new();
//! let mut a = c.qubit();
//! let mut t = c.qubit();
//! c.h(&mut a);
//! c.with_ancilla(
//!     |u, anc| {
//!         u.cx(&a, anc);
//!         u.x(anc);
//!     },
//!     |c, anc| {
//!         c.cx_ctrl(anc, &mut t);
//!         c.h(&mut a);
//!     },
//! );
//! ```
#![doc(
    html_logo_url = "https://raw.githubusercontent.com/qxide-lang/qxide/main/assets/brand/png/qxide-icon-512.png",
    html_favicon_url = "https://raw.githubusercontent.com/qxide-lang/qxide/main/assets/brand/png/qxide-icon-32.png"
)]

mod circuit;
mod gates;
#[cfg(feature = "gpu")]
mod gpu;
mod groups;
// The `.qx` front end and interpreters (also built into the `qxide` binary, the playground and
// the app runtime). Only the items `lang` re-exports are public.
#[cfg(feature = "unstable-lang")]
#[allow(dead_code, unused_imports)]
#[path = "lang/mod.rs"]
mod lang_impl;
// `src/lang` names this crate `qxide`, as the binary does.
#[cfg(feature = "unstable-lang")]
extern crate self as qxide;

#[cfg(feature = "unstable-lang")]
pub mod lang {
    //! Check and run `.qx` programs from Rust using the same front end and interpreters as the
    //! `qxide` CLI.
    //!
    //! Use `check`, `run`, and `run_with` with a file name and source text. For configured runs,
    //! `check_input` and `run_input` take an `Input` (entry file, optional package `Project`, a
    //! file reader such as `read_file`, and `Permissions`) and a `Host` that handles
    //! standard-library calls (`native_host` provides the CLI's host). Use `test_input` to run
    //! `void testName()` functions like `qxide test`. Errors are returned as `Failure` holding
    //! rendered diagnostics.
    //!
    //! Available with the `unstable-lang` Cargo feature. Unstable until 1.0: any item in this
    //! module may change in a minor version.
    pub use crate::lang_impl::stdlib::{
        Access, Host, HostValue, Permissions, StdError, StdErrorKind, StdResult,
    };
    pub use crate::lang_impl::{
        check, check_input, qasm, read_file, run, run_input, run_with, test_input, Failure, Input,
        Limits, PackageRoot, Project, ReadFn, TestOutcome,
    };

    /// Returns the host used by `qxide run`: `std.log` to stderr, `std.time`, `std.io`, `std.env`,
    /// and `std.fs` for paths inside `data_root`.
    pub fn native_host(data_root: std::path::PathBuf) -> crate::lang_impl::stdlib::NativeStd {
        crate::lang_impl::cli_host(data_root)
    }

    pub use crate::lang_impl::stdlib::NativeStd;
}
mod qasm;
mod rng;
mod sim;
mod stabilizer;
mod statevector;
mod transpile;
mod uncompute;
mod unitary;

pub use uncompute::ReversibleCircuit;

use circuit::{check_distinct_controls, Gate, Op};
pub use circuit::{Bit, BitReg, Circuit, QReg, Qubit};
pub use gates::StandardGate;
pub use qasm::QasmError;
pub use sim::{shot_seed, state_vector_bytes, Backend, Shot, SimError, DEFAULT_MEMORY_LIMIT};
pub use transpile::{Compiled, Device, DeviceTooSmall};
