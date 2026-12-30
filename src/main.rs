//! `qxide` command-line entry point.
//!
//! The crate is a library first; this binary is a thin wrapper so the project
//! can be installed as a standalone tool (cargo-dist installers, PyPI wheel).

// Programs that build many small values (trees, text) spend a large share of their time in the
// allocator; mimalloc is measured in docs/perf/RUST_COMPARISON.md.
#[cfg(all(feature = "mimalloc", not(target_family = "wasm")))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

// The binary's own `print!` family, defined before the modules so that they use it too. std's
// macros panic when the reader has closed the pipe (`qxide run x.qx | head`); these drop the rest
// of that write instead, so the command still ends with its normal exit status. Any other write
// error panics as std's would.
macro_rules! print {
    ($($t:tt)*) => { $crate::write_std(false, false, ::std::format_args!($($t)*)) };
}
macro_rules! println {
    () => { $crate::write_std(false, true, ::std::format_args!("")) };
    ($($t:tt)*) => { $crate::write_std(false, true, ::std::format_args!($($t)*)) };
}
macro_rules! eprint {
    ($($t:tt)*) => { $crate::write_std(true, false, ::std::format_args!($($t)*)) };
}
macro_rules! eprintln {
    () => { $crate::write_std(true, true, ::std::format_args!("")) };
    ($($t:tt)*) => { $crate::write_std(true, true, ::std::format_args!($($t)*)) };
}

fn write_std(to_stderr: bool, newline: bool, args: std::fmt::Arguments) {
    use std::io::Write;
    fn emit(w: &mut dyn Write, newline: bool, args: std::fmt::Arguments) -> std::io::Result<()> {
        w.write_fmt(args)?;
        if newline {
            w.write_all(b"\n")?;
        }
        Ok(())
    }
    let (r, name) = if to_stderr {
        (emit(&mut std::io::stderr().lock(), newline, args), "stderr")
    } else {
        (emit(&mut std::io::stdout().lock(), newline, args), "stdout")
    };
    if let Err(e) = r {
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            panic!("failed printing to {name}: {e}");
        }
    }
}

mod app;
mod bundle;
mod commands;
mod lang;
mod lsp;
mod pkg;
mod qpu;
mod term;

use std::process::ExitCode;

use commands::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");

// The tree-walking interpreter recurses per nested call/block; give it more stack than the
// 1 MiB Windows main thread so the call-depth limit, not a stack overflow, is what stops it.
const LANG_STACK: usize = lang::STACK_SIZE;

fn usage() -> String {
    format!(
        "Usage: qxide <COMMAND>

Commands:
  run [FILE] [--shots N] [--seed S] [-- ARGS...]
                                     Run a .qx program and simulate it (default: 1 shot, random seed, printed to stderr)
  run [FILE] --backend ibm:DEVICE    {}
                                     {}
  check [FILE]                       Check a .qx program for errors without running it
  qasm [FILE] [--optimize] [-- ARGS...]
                                     Print the OpenQASM 3 circuit built by a .qx program or read from a .qasm file (--optimize: with fewer two-qubit gates)
  build [FILE] [-o OUT] [--engine E] [--shots N] [--seed S] [--allow fs|ffi]
                                     {}
  test [FILE|DIR] [--filter TEXT]    {}
  doc [FILE|DIR]                     {}
  bench [FILE|DIR] [--filter TEXT] [--iterations N]
                                     {}
  fmt <FILE> [--check]               Format a .qx file in place (--check exits non-zero if it would change)
  fix --classes <FILE> [--dry-run]   Turn the structs of a file moved to the 2026 edition into classes
  repl [--seed S]                    Start an interactive .qx session (default: random seed, printed to stderr)
  explain <CODE>                     Explain an error code with an example and fix (e.g. Q0302)
  new <NAME>                         Create a new project folder with main.qx and README.md
  bell [SHOTS]                       Print the Bell-state circuit as OpenQASM 3 and simulate it (default: 1000 shots)
  lsp                                {}
{}{}
Options:
  --engine ast|ir|jit                {}
  --trusted                          {}
  --no-budget                        {}
  --edition 2026                     Read a file outside a package in the 2026 edition
  --experimental value-semantics     {}
  --experimental old-heap            {}
  --experimental boxed-structs       {}
  -V, --version                      Print version
  -h, --help                         Print help
",
        BACKEND_HELP,
        BACKEND_FLAGS_HELP,
        BUILD_HELP,
        TEST_HELP,
        DOC_HELP,
        BENCH_HELP,
        LSP_HELP,
        pkg::cli::usage(),
        app::usage(),
        ENGINE_HELP,
        TRUSTED_HELP,
        NO_BUDGET_HELP,
        EXPERIMENTAL_HELP,
        OLD_HEAP_HELP,
        BOXED_STRUCTS_HELP
    )
}

const EXPERIMENTAL_HELP: &str =
    "Turn on value semantics (unstable, docs/design/memory-model.md; also QXIDE_EXPERIMENTAL)";

const OLD_HEAP_HELP: &str =
    "Make --engine ir and jit count references instead of collecting garbage (also QXIDE_EXPERIMENTAL)";

const BOXED_STRUCTS_HELP: &str =
    "Keep value structs apart from the arrays and objects they are in with --engine ir and jit (also QXIDE_EXPERIMENTAL)";

const BACKEND_HELP: &str =
    "Run a .qx program on an IBM quantum computer (prompts before submitting; uses QPU time)";

const BACKEND_FLAGS_HELP: &str = "--dry-run (preview), --yes (no prompt), --max-seconds S (QPU cap, default 120), --device-config FILE (dry-run)";

const BUILD_HELP: &str = "Package a .qx program into a standalone executable";

const TEST_HELP: &str = "Run test functions in .qx files and report results";

const DOC_HELP: &str =
    "Print Markdown docs for public functions and ///-documented declarations (default: src)";

const BENCH_HELP: &str =
    "Time void benchName() benchmarks in .qx files and report time per iteration and steps";

const TRUSTED_HELP: &str = "Raise the step, operation, simulation and output limits of run and qasm (only for programs you trust)";

const NO_BUDGET_HELP: &str = "Run (or build) without the step limit and its checks: fastest, but a program that loops forever runs until you stop it (Ctrl+C)";

const LSP_HELP: &str = "Start a .qx language server (LSP) on stdin/stdout";

const ENGINE_HELP: &str = "Select engine for run, qasm, and repl (default: QXIDE_ENGINE or ast; ir: typed IR; jit: IR + native, needs jit feature)";

fn main() -> ExitCode {
    // A bundled program (`qxide build`) runs instead of the command-line interface.
    match bundle::current() {
        Ok(Some(b)) => return run_bundle(b),
        Ok(None) => {}
        Err(e) => {
            eprintln!("qxide: the program bundled into this executable cannot be loaded ({e}); the file may be truncated or modified, so rebuild it with `qxide build`");
            return ExitCode::from(1);
        }
    }
    let args = match lang::features::take_cli_flags(std::env::args().skip(1).collect()) {
        Ok(a) => a,
        Err(flag) if flag.starts_with("--edition") => {
            eprintln!("qxide: unknown edition in `{flag}` (known: 2026)");
            return ExitCode::from(2);
        }
        Err(name) => {
            let known = lang::features::ALL.join(", ");
            eprintln!("qxide: unknown experimental feature `{name}` (known: {known})");
            return ExitCode::from(2);
        }
    };
    lang::features::take_env();
    // A bundle or an app runs later without the feature.
    if let Some(cmd @ ("build" | "app")) = args.first().map(String::as_str) {
        let feature = if lang::features::value_semantics() {
            Some(lang::features::VALUE_SEMANTICS)
        } else if lang::features::cli_boxed_structs() {
            Some(lang::features::BOXED_STRUCTS)
        } else {
            lang::features::cli_old_heap().then_some(lang::features::OLD_HEAP)
        };
        if let Some(name) = feature {
            eprintln!("qxide: `{cmd}` does not support `--experimental {name}` yet");
            return ExitCode::from(2);
        }
    }
    match args.first().map(String::as_str) {
        Some(flag @ ("--version" | "-V" | "--help" | "-h")) if args.len() > 1 => {
            eprintln!("qxide: unexpected argument `{}` for `{flag}`", args[1]);
            return ExitCode::from(2);
        }
        Some("--version" | "-V") => println!("qxide {VERSION}"),
        Some("--help" | "-h") | None => print!("{}", usage()),
        Some(cmd @ ("run" | "check" | "qasm")) => return lang_command(cmd, &args[1..]),
        Some("build") => return build_command(&args[1..]),
        Some("test") => return test_command(&args[1..]),
        Some("doc") => return doc_command(&args[1..]),
        Some("bench") => return bench_command(&args[1..]),
        Some("fmt") => return fmt_command(&args[1..]),
        Some("fix") => return fix_command(&args[1..]),
        Some("explain") => return explain_command(&args[1..]),
        Some("new") => return new_command(&args[1..]),
        Some("app") => return app::command(&args[1..]),
        Some("repl") => return repl_command(&args[1..]),
        // Language clients may pass `--stdio`; stdio is the only transport anyway.
        Some("lsp") if args.len() > 1 && !(args.len() == 2 && args[1] == "--stdio") => {
            eprintln!("qxide: unexpected argument `{}` for `lsp`", args[1]);
            return ExitCode::from(2);
        }
        Some("lsp") => return lsp::main(LANG_STACK),
        Some(cmd) if pkg::cli::COMMANDS.contains(&cmd) => return pkg::cli::main(cmd, &args[1..]),
        Some("bell") if args.len() > 2 => {
            eprintln!("qxide: unexpected argument `{}` for `bell`", args[2]);
            return ExitCode::from(2);
        }
        Some("bell") => {
            let shots = match args.get(1) {
                None => 1000,
                Some(s) => match s.parse::<u64>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        eprintln!("qxide: invalid shot count `{s}`");
                        return ExitCode::from(2);
                    }
                },
            };
            bell(shots);
        }
        Some(other) => {
            eprintln!("qxide: unknown command `{other}`");
            eprint!("{}", usage());
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
