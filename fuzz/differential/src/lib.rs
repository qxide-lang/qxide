//! Random `.qx` programs on every engine (README.md). This crate compiles `src/lang` unchanged, as
//! crates/qxide-wasm does, and runs programs of the 2026 edition with classes on.

#[allow(dead_code, unused_imports)]
#[path = "../../../src/lang/mod.rs"]
mod lang;

pub mod gen;
pub mod model;
pub mod shrink;

/// What a program did on one engine: its output, or its diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Output(String),
    Error(String),
    Panic(String),
}

impl Outcome {
    /// `Q0401` of `error[Q0401]: ...`.
    pub fn code(&self) -> Option<&str> {
        match self {
            Outcome::Error(e) => e.split("error[").nth(1)?.split(']').next(),
            _ => None,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Outcome::Output(s) => format!("ok\n{s}"),
            Outcome::Error(s) => format!("error\n{s}"),
            Outcome::Panic(s) => format!("panic\n{s}"),
        }
    }
}

pub const ENGINES: &[&str] = if cfg!(feature = "jit") {
    &["ast", "ir", "jit"]
} else {
    &["ast", "ir"]
};

/// Runs `src` on `engine`: a name of `ENGINES`, or `dual`, which also compares step counts and
/// panics where the engines differ.
pub fn run(engine: &str, src: &str) -> Outcome {
    let Some(e) = lang::Engine::parse(engine) else {
        return Outcome::Panic(format!("no engine {engine}"));
    };
    lang::features::set_cli_modern(true);
    lang::features::set_classes(true);
    lang::set_engine(e);
    let input = lang::Input::file("t.qx", src);
    let mut host = lang::stdlib::LogOnly::default();
    // The step limit of every engine and target: long loops are the generator's fault.
    match lang::run_input_with(&input, 1, 0, lang::Limits::PLAYGROUND, &mut host) {
        Ok(out) => Outcome::Output(out),
        Err(lang::Failure(d)) => Outcome::Error(d),
    }
}

#[cfg(target_family = "wasm")]
mod wasm {
    /// Allocates `len` bytes for the source.
    #[no_mangle]
    pub extern "C" fn diff_alloc(len: usize) -> *mut u8 {
        Box::leak(vec![0u8; len.max(1)].into_boxed_slice()).as_mut_ptr()
    }

    /// Runs the source on engine 0 (ast) or 1 (ir); a `u32` length and the outcome's text.
    ///
    /// # Safety
    /// `src` must point to `len` bytes from `diff_alloc`.
    #[no_mangle]
    pub unsafe extern "C" fn diff_run(engine: u32, src: *const u8, len: usize) -> *const u8 {
        // SAFETY: the caller's promise.
        let src = unsafe { std::slice::from_raw_parts(src, len) };
        let src = String::from_utf8_lossy(src);
        let text = super::run(if engine == 0 { "ast" } else { "ir" }, &src).text();
        let mut out = (text.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(text.as_bytes());
        Box::leak(out.into_boxed_slice()).as_ptr()
    }
}
