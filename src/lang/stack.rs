// How deep calls may go. Every engine keeps the calls of a program on the stack of its thread,
// so the limit depends on what is known about that stack: a thread that says how large it is
// (`own`) runs programs to `MAX_CALL_DEPTH`, and a call that would use the last of the stack is
// an error (`Q0405`) even before that. Any other thread, and the playground, stops at
// `UNKNOWN_DEPTH`, which was measured to fit in what such threads have.

use std::cell::Cell;

use super::machine::MAX_CALL_DEPTH;

const UNKNOWN_DEPTH: usize = 200;
// Left for the last call (its own nesting is 128 levels, about 0.5 MiB unoptimized), the runtime
// functions it calls, and `MAX_CALL_DEPTH` calls of native functions with small frames, which do
// not look at the stack (`SMALL_FRAME`).
#[allow(dead_code)]
const RESERVE: usize = 32 << 20;

/// Native code with at most this many slots and registers, and no structs in its frame, makes
/// calls without a look at the stack. If each took two words there, `MAX_CALL_DEPTH` frames would
/// take 16 MiB.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub const SMALL_FRAME: usize = 100;

thread_local! {
    // No call begins below this address; 0 if the size of the stack is not known.
    static FLOOR: Cell<usize> = const { Cell::new(0) };
}

/// Tells the engines that this thread was started with a stack of `size` bytes. To be called
/// first on that thread. The playground never does.
#[allow(dead_code)]
pub fn own(size: usize) {
    if size > RESERVE {
        FLOOR.set(here().saturating_sub(size - RESERVE));
    }
}

/// The lowest address at which a call may begin on this thread.
pub fn floor() -> usize {
    FLOOR.get()
}

/// The most calls that may be in progress on this thread.
pub fn max_depth() -> usize {
    match floor() {
        0 => UNKNOWN_DEPTH,
        _ => MAX_CALL_DEPTH,
    }
}

/// About where the stack ends now.
#[inline(always)]
pub fn here() -> usize {
    let mark = 0u8;
    std::ptr::from_ref(std::hint::black_box(&mark)).addr()
}
