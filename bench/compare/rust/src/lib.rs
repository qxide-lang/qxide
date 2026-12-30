//! The allocator of every program here: the one the `qxide` command uses, so that a comparison
//! shows the language and not the system allocator. The `system` feature leaves it out.

#[cfg(not(feature = "system"))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;
