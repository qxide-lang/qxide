// The commands of the command line, one file each, and what they share.

use crate::{app, bundle, lang, pkg, qpu, term, usage, LANG_STACK, VERSION};
use qxide::{Backend, Circuit};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod bell;
mod bench;
mod build;
mod doc;
mod explain;
mod fix;
mod fmt;
mod new;
mod repl;
mod run;
mod test;

pub(crate) use bell::bell;
pub(crate) use bench::bench_command;
pub(crate) use build::{build_command, run_bundle};
pub(crate) use doc::doc_command;
pub(crate) use explain::explain_command;
pub(crate) use fix::fix_command;
pub(crate) use fmt::fmt_command;
pub(crate) use new::{new_command, package_name};
pub(crate) use repl::repl_command;
pub(crate) use run::lang_command;
pub(crate) use test::test_command;

// `--engine` (or `QXIDE_ENGINE` when the flag is absent): which interpreter builds the circuit.
pub(crate) fn parse_engine(flag: &str, value: Option<&str>) -> Result<lang::Engine, ExitCode> {
    match value.and_then(lang::Engine::parse) {
        // `dual` (every engine, compared) is for tests and not advertised.
        Some(e) => Ok(e),
        None if value == Some("jit") => {
            eprintln!("qxide: `jit` not available for {flag} (this build has no JIT; rebuild with `cargo build --features jit`, or use `--engine ir`)");
            Err(ExitCode::from(2))
        }
        None => {
            let v = value.unwrap_or_default();
            eprintln!("qxide: invalid value `{v}` for {flag} (expected `ast`, `ir`, or `jit`)");
            Err(ExitCode::from(2))
        }
    }
}

// The engine of `run`, `qasm` and `repl` when `--engine` is not given.
pub(crate) fn default_engine() -> Result<lang::Engine, ExitCode> {
    match std::env::var("QXIDE_ENGINE") {
        Ok(v) => parse_engine("QXIDE_ENGINE", Some(&v)),
        Err(_) => Ok(lang::Engine::Ast),
    }
}

// A fresh seed for runs without `--seed`, from std only: `RandomState` keys come from the OS RNG,
// and the clock and pid are mixed in too; SplitMix64 finalises the hash.
pub(crate) fn random_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(nanos);
    h.write_u32(std::process::id());
    splitmix64(h.finish())
}

fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub(crate) fn parse_count(flag: &str, value: Option<&String>, min: u64) -> Result<u64, ExitCode> {
    match value.map(|s| (s, s.parse::<u64>())) {
        Some((_, Ok(n))) if n >= min => Ok(n),
        Some((s, _)) => {
            eprintln!("qxide: invalid value `{s}` for {flag}");
            Err(ExitCode::from(2))
        }
        None => {
            eprintln!("qxide: option {flag} requires a value");
            Err(ExitCode::from(2))
        }
    }
}

pub(crate) fn parse_value(flag: &str, value: Option<&String>) -> Result<String, ExitCode> {
    value.cloned().ok_or_else(|| {
        eprintln!("qxide: option {flag} requires a value");
        ExitCode::from(2)
    })
}

// Runs `f` on a thread with the interpreter's stack size; `None` if it panicked (the message is on stderr).
pub(crate) fn on_lang_stack<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let worker = std::thread::Builder::new().stack_size(LANG_STACK);
    let run = move || {
        lang::stack::own(LANG_STACK);
        f()
    };
    worker.spawn(run).ok()?.join().ok()
}

pub(crate) fn read_source(path: &str) -> Result<String, ExitCode> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!("qxide: failed to read `{path}`: {e}");
        ExitCode::from(1)
    })
}

// Whether the file is written in the 2026 edition: what its package says, else `--edition`.
pub(crate) fn file_edition(path: &Path) -> bool {
    path.parent()
        .and_then(pkg::manifest::find)
        .and_then(|dir| pkg::manifest::load(&dir).ok())
        .map_or_else(lang::features::modern, |m| m.modern)
}

// `--allow fs` (`std.fs` under `data/`) and `--allow ffi` (`extern` functions: native code
// outside qxide's checks, only in builds with the `ffi` feature). `std.log` and `std.time` need
// no permission.
pub(crate) fn parse_allow(
    value: Option<&String>,
    fs: &mut bool,
    ffi: &mut bool,
) -> Result<(), ExitCode> {
    match value.map(String::as_str) {
        Some("fs") => {
            *fs = true;
            Ok(())
        }
        Some("ffi") if lang::FFI_SUPPORTED => {
            *ffi = true;
            Ok(())
        }
        Some("ffi") => {
            eprintln!("qxide: --allow ffi needs a qxide built with the `ffi` feature (Windows x86-64, or Linux or macOS on x86-64 or AArch64)");
            Err(ExitCode::from(2))
        }
        other => {
            eprintln!(
                "qxide: invalid value `{}` for --allow (expected `fs` or `ffi`)",
                other.unwrap_or_default()
            );
            Err(ExitCode::from(2))
        }
    }
}

pub(crate) fn project_data_dir(entry: &std::path::Path) -> std::path::PathBuf {
    let dir = entry.parent().unwrap_or(std::path::Path::new("."));
    pkg::manifest::find(dir).map_or_else(|| std::path::PathBuf::from("data"), |d| d.join("data"))
}

// The `.qx` files of `qxide test` and `qxide doc`: the file itself, every `.qx` file below a
// folder (sorted), or folder `default` (`tests`, `src`) of the project around the current
// directory.
pub(crate) fn qx_files(target: Option<&str>, default: &str) -> Result<Vec<PathBuf>, String> {
    let root = match target {
        Some(t) => PathBuf::from(t),
        None => {
            let entry = pkg::project::default_entry().map_err(|e| e.render())?;
            let project = entry
                .parent()
                .and_then(Path::parent)
                .unwrap_or(Path::new(""));
            project.join(default)
        }
    };
    if root.is_file() {
        return Ok(vec![root]);
    }
    let mut files = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(d) = dirs.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "qx") {
                files.push(p);
            }
        }
    }
    files.sort();
    Ok(files)
}

pub(crate) fn unexpected_argument(arg: &str, command: &str) -> ExitCode {
    eprintln!("qxide: unexpected argument `{arg}` for `{command}`");
    ExitCode::from(2)
}

pub(crate) fn read_failed(name: &str, e: &std::io::Error) -> String {
    format!("qxide: failed to read `{name}`: {e}\n")
}
