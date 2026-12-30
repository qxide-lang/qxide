// Experimental language features, off by default. `value-semantics` turns on the memory model
// of docs/design/memory-model.md (`inout` and classical `consume` parameters, moves, `.copy()`,
// `Shared<T>`); without it the language, its diagnostics and its step counts are unchanged.
// `--experimental value-semantics` or `QXIDE_EXPERIMENTAL=value-semantics` on the command line
// turns it on for the whole CLI process (`qxide lsp` included); tests set it per thread like the
// engine (src/lang/engine.rs). Bundled programs, the desktop app runtime and the Rust API keep
// it off.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

/// The name of the value-semantics feature on the command line and in `QXIDE_EXPERIMENTAL`.
pub const VALUE_SEMANTICS: &str = "value-semantics";

/// Reference counted values instead of the traced heap in the `ir` and `jit` engines
/// (docs/design/heap.md). It changes no result, so it goes with every edition and feature.
pub const OLD_HEAP: &str = "old-heap";

/// Arrays, lists, maps and objects hold the addresses of value structs, not the structs
/// themselves, in the `ir` and `jit` engines with the traced heap. It changes no result.
pub const BOXED_STRUCTS: &str = "boxed-structs";

// The traced heap and structs in place, from when they were not the default. Accepted, and
// change nothing.
const NOW_DEFAULT: [&str; 2] = ["heap", "flat"];

/// Every experimental feature this build knows.
pub const ALL: &[&str] = &[VALUE_SEMANTICS, OLD_HEAP, BOXED_STRUCTS];

thread_local! {
    static VALUES: Cell<Option<bool>> = const { Cell::new(None) };
}

// `--experimental value-semantics` on the command line: the default of every thread.
static CLI_VALUES: AtomicBool = AtomicBool::new(false);

/// Takes `--experimental NAME` out of command-line arguments (anywhere before `--`) and turns
/// those features on for the whole process. Returns the other arguments, or the unknown name.
pub fn take_cli_flags(args: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len());
    let mut rest = args.into_iter();
    while let Some(a) = rest.next() {
        if a == "--" {
            out.push(a);
            out.extend(rest.by_ref());
            break;
        }
        if a == "--edition" {
            match rest.next() {
                Some(e) if e == EDITION_2026 => set_cli_modern(true),
                e => return Err(format!("--edition {}", e.unwrap_or_default())),
            }
            continue;
        }
        if a != "--experimental" {
            out.push(a);
            continue;
        }
        match rest.next() {
            Some(name) if name == VALUE_SEMANTICS => CLI_VALUES.store(true, Ordering::Relaxed),
            Some(name) if name == OLD_HEAP => CLI_OLD_HEAP.store(true, Ordering::Relaxed),
            Some(name) if name == BOXED_STRUCTS => CLI_BOXED.store(true, Ordering::Relaxed),
            Some(name) if NOW_DEFAULT.contains(&name.as_str()) => {}
            Some(name) => return Err(name),
            None => return Err(String::new()),
        }
    }
    Ok(out)
}

/// Turns value semantics on or off for programs checked and run on this thread (tests, the
/// debug-build check of `values::lower`).
#[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
pub fn set_value_semantics(on: bool) {
    VALUES.with(|v| v.set(Some(on)));
}

/// Whether value semantics is on for this thread: set explicitly, else from the command line.
pub fn value_semantics() -> bool {
    VALUES.with(|v| match v.get() {
        Some(on) => on,
        None => {
            let on = CLI_VALUES.load(Ordering::Relaxed);
            v.set(Some(on));
            on
        }
    })
}

/// `QXIDE_EXPERIMENTAL=value-semantics,old-heap` for the command line (`qxide lsp` included). Only the
/// CLI calls this, after it has handled a bundled program: bundles, the desktop app runtime and
/// the Rust API never read the variable.
pub fn take_env() {
    if from_env(OLD_HEAP) {
        CLI_OLD_HEAP.store(true, Ordering::Relaxed);
    }
    if from_env(BOXED_STRUCTS) {
        CLI_BOXED.store(true, Ordering::Relaxed);
    }
    if from_env(VALUE_SEMANTICS) {
        CLI_VALUES.store(true, Ordering::Relaxed);
    }
}

// `QXIDE_EXPERIMENTAL=a,b` names the features to turn on.
fn from_env(name: &str) -> bool {
    std::env::var("QXIDE_EXPERIMENTAL").is_ok_and(|s| s.split(',').any(|f| f.trim() == name))
}

// `--experimental boxed-structs` on the command line.
static CLI_BOXED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HELD_FLAT: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether `--experimental boxed-structs` was given.
pub fn cli_boxed_structs() -> bool {
    CLI_BOXED.load(Ordering::Relaxed)
}

/// Whether arrays, lists, maps and objects hold value structs in place. Tests turn it off with
/// `QXIDE_TEST_FLAT=off`.
pub fn flat() -> bool {
    let cli = || !cli_boxed_structs();
    #[cfg(test)]
    let cli = || cli() && std::env::var("QXIDE_TEST_FLAT").as_deref() != Ok("off");
    HELD_FLAT.with(|f| f.get()).unwrap_or_else(cli)
}

/// Sets `flat` for this thread; `None` leaves it to the command line (tests).
#[cfg(test)]
pub fn hold_flat(on: Option<bool>) {
    HELD_FLAT.with(|f| f.set(on));
}

/// Whether `--experimental old-heap` was given.
pub fn cli_old_heap() -> bool {
    CLI_OLD_HEAP.load(Ordering::Relaxed)
}

thread_local! {
    static CLASSES: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the program has the types of the 2026 edition: `class`, `struct` values and `T?`
/// (docs/design/classes.md). While reading a file its edition decides; `with_classes` decides for
/// a whole program, whose files may differ.
pub fn classes() -> bool {
    CLASSES.with(|c| c.get()).unwrap_or_else(modern)
}

/// Runs `f`, which handles a whole program, with classes on or off (`Program::has_classes`).
pub fn with_classes<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            CLASSES.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(CLASSES.with(|c| c.replace(Some(on))));
    f()
}

/// How the traced heap collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum HeapMode {
    // Not used: values are reference counted.
    Off,
    On,
    // Tests: a whole collection at every safe point, which shows a missing root.
    Always,
    // Tests: marking is nearly always under way, which shows a missing barrier.
    Busy,
}

thread_local! {
    static HEAP_MODE: Cell<Option<HeapMode>> = const { Cell::new(None) };
}

// `--experimental old-heap` on the command line.
static CLI_OLD_HEAP: AtomicBool = AtomicBool::new(false);

// Native code can use the traced heap on two kinds of machine only (`jit::traced`), and elsewhere
// native code matters more. The WebAssembly build has the interpreter, which can use it anywhere.
const DEFAULT_HEAP: HeapMode = if cfg!(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "wasm32"
)) {
    HeapMode::On
} else {
    HeapMode::Off
};

/// The heap of programs run on this thread is `mode` until the result is dropped (tests).
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn hold_heap(mode: HeapMode) -> HeldHeap {
    HeldHeap(HEAP_MODE.with(|h| h.replace(Some(mode))))
}

/// `hold_heap`: puts back the mode there was.
#[cfg_attr(not(test), allow(dead_code))]
pub struct HeldHeap(Option<HeapMode>);

impl Drop for HeldHeap {
    fn drop(&mut self) {
        HEAP_MODE.with(|h| h.set(self.0));
    }
}

/// The heap of the `ir` and `jit` engines. The `ast` engine always counts references.
pub fn heap() -> HeapMode {
    let cli = || match cli_old_heap() {
        true => HeapMode::Off,
        false => DEFAULT_HEAP,
    };
    #[cfg(test)]
    let cli = || match std::env::var("QXIDE_TEST_HEAP").as_deref() {
        Ok("off") => HeapMode::Off,
        Ok("on") => HeapMode::On,
        Ok("always") => HeapMode::Always,
        Ok("busy") => HeapMode::Busy,
        _ => cli(),
    };
    HEAP_MODE.with(|h| h.get()).unwrap_or_else(cli)
}

thread_local! {
    // The edition of the source being lexed, parsed or named on this thread, and of its types in
    // diagnostics; `None` until first asked, then the command line's.
    static MODERN: Cell<Option<bool>> = const { Cell::new(None) };
}

// `--edition 2026` on the command line: the edition of a file outside a package.
static CLI_MODERN: AtomicBool = AtomicBool::new(false);

/// The edition with Java's number rules (docs/design/edition-2026.md), as `edition` names it.
pub const EDITION_2026: &str = "2026";

/// Makes files outside a package use the 2026 edition in the whole process (`--edition 2026`).
pub fn set_cli_modern(on: bool) {
    CLI_MODERN.store(on, Ordering::Relaxed);
}

/// Whether the source at hand uses the 2026 edition.
pub fn modern() -> bool {
    MODERN
        .with(|m| m.get())
        .unwrap_or_else(|| CLI_MODERN.load(Ordering::Relaxed))
}

/// Runs `f` with the source at hand in the 2026 edition (`on`) or the first one.
pub fn with_edition<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MODERN.with(|m| m.set(self.0));
        }
    }
    let _reset = Reset(MODERN.with(|m| m.replace(Some(on))));
    f()
}
