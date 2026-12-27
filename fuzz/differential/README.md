# Differential testing

`qxide-differential` makes small random `.qx` programs (2026 edition, classes on), runs each one on every engine and compares the output or the whole diagnostic:

- the tree-walking interpreter, the IR interpreter and the JIT, in one process, and once more with `dual`, which also compares step counts
- with `--wasm`, the same engines built for wasm32 and run in Node (the tree-walking and IR interpreters; there is no JIT there)
- a model in `src/model.rs` that computes the result from Java's rules and shares no code with `src/lang`. The engines share a front end, so a mistake in it looks the same on all of them; only the model can see it.

Most of the functions a program prints add up what they store and give the sum back as a `long` or `double`, so a value that was not cut to its own type shows. To check that the comparison still notices such mistakes, build this crate against the sources of `10f6b48`, before the JIT fix in `ff46931`: seeds 169 and 686 then fail with `engine jit`.

The programs use all number types with their edge values, `checked`, compound stores into variables, fields and elements, value structs, classes with an overridden method, arrays, loops, casts and `std.math`. They do not use `T?`, `instanceof`, collections, enums, generics, strings, closures that capture variables, or qubits.

## Running

From this directory. The crate is a workspace of its own.

```sh
cargo run --release -- --seed 1 --count 2000 --jobs 4
```

A seed always makes the same program. `--print --seed N` shows it with every result. The exit status is 1 if anything differed.

With wasm:

```sh
cargo build --release --lib --no-default-features --target wasm32-unknown-unknown
cargo run --release -- --wasm target/wasm32-unknown-unknown/release/qxide_differential.wasm
```

`--profile checked` turns on debug assertions, and with them the IR verifier.

## Failures

A failing program is made smaller and saved in `target/differential/` as `SEED-KIND.qx`, with what each side said in the `.txt` file next to it. The kinds are:

- `engine ir`, `engine jit`, `dual`, `wasm ast`, `wasm ir`: differs from the tree-walking interpreter
- `model`: the engines agree with each other and not with Java's rules
- `rejected Q....`: the checker refused a program that should be valid
- `crash`: the process died. Work runs in child processes, so the other seeds go on.

Run a saved program with `qxide run --engine jit --edition 2026 --experimental classes FILE`.

## Known differences

`tests/findings.rs` has a small program for each open mistake, as ignored tests. The model follows the engines on two of them unless `--known` is given, and the generator avoids stores that hit a third (a call on the right side of a store into a value struct). `-(-2147483648)` still turns up now and then, for example with seeds 489 and 1056. When one is fixed, remove its exception here too.
