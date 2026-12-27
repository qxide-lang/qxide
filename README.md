<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/qxide-lang/qxide/main/assets/brand/qxide-mark-light.svg">
    <img src="https://raw.githubusercontent.com/qxide-lang/qxide/main/assets/brand/qxide-mark.svg" alt="Qxide logo" width="96" height="96">
  </picture>
</p>

# Qxide

[Korean](README.ko.md) · [qxide.dev](https://qxide.dev)

Qxide (pronounced "Q-oxide") is a programming language for classical and quantum computers with Java/C-style syntax and compile-time qubit safety that compiles quantum code to OpenQASM 3.

The `qxide` command-line tool simulates `.qx` programs with built-in state-vector and stabilizer simulators (`qxide run`), checks them (`qxide check`), and exports them to OpenQASM 3 (`qxide qasm`). The same `qxide` crate can also be used directly as a Rust library. Version 0.9.0 is still an early experiment. It adds general-purpose features for the classical part of a program (`while`, arrays, structs, enums and `match`, generics, `Result`/`Option` with `?`, interfaces, collections, command-line arguments and `std.io`), the `build`, `test`, `doc` and `bench` commands, and ships the Cranelift JIT (`--engine jit`) in the prebuilt binaries; both the language and APIs may still change.

## Install

There are three ways to install the `qxide` command; all of them install the same binary.

Install a prebuilt binary from GitHub Releases using the install script at qxide.dev:

```sh
# Linux / macOS
curl --proto '=https' --tlsv1.2 -LsSf https://qxide.dev/install.sh | sh
```

```powershell
# Windows
powershell -ExecutionPolicy Bypass -c "irm https://qxide.dev/install.ps1 | iex"
```

Install from crates.io (requires a Rust toolchain):

```sh
cargo install qxide
```

Install from PyPI (the wheel bundles the same command-line binary, not a Python API):

```sh
pip install qxide
```

Verify the installation with:

```sh
qxide --version
```

### Checking a download

From 0.9.0 on, every file of a GitHub Release is listed in `SHA256SUMS` and has a build provenance attestation from this repository's release workflow. To check the install script before running it, or an archive you downloaded by hand (`gh` is the GitHub CLI):

```sh
curl --proto '=https' --tlsv1.2 -LsSfO https://github.com/qxide-lang/qxide/releases/latest/download/qxide-installer.sh
curl --proto '=https' --tlsv1.2 -LsSfO https://github.com/qxide-lang/qxide/releases/latest/download/SHA256SUMS
sha256sum -c SHA256SUMS --ignore-missing
gh attestation verify qxide-installer.sh --repo qxide-lang/qxide
sh qxide-installer.sh
```

On Windows, compare `(Get-FileHash qxide-installer.ps1).Hash` with its line in `SHA256SUMS`, and run `gh attestation verify` the same way. PyPI wheels are uploaded with Trusted Publishing, and PyPI shows their provenance on each file's page.

## Quick start with `.qx`

The following `.qx` program entangles two qubits into a Bell pair using Java/C-style declarations. Additional examples (`bell.qx`, `ghz.qx`, `teleport.qx`) are in `examples/qx/`.

```java
// examples/qx/bell.qx
void main() {
    Qubit a = qubit();
    Qubit b = qubit();
    h(a);
    cx(a, b);
    Bit ma = measure(a);
    Bit mb = measure(b);
    println("a={} b={}", ma, mb);
}
```

Run the program with `qxide run`: a single shot prints the program's output, while `--shots N` executes N shots. Without `--seed`, each `qxide run` picks a fresh random seed so counts differ from run to run and prints the seed used to `stderr` as a single `seed: S (pass --seed S to reproduce)` line; passing `--seed S` reproduces the exact same output and prints no seed line. When nothing printed depends on measurement outcomes (for example, a single shot that prints no measured bit or a program with no measurements), no simulation runs and no seed is printed.

For command-line programs, anything after `--` is passed to `main(String[] args)` and an `int main()` return value sets the process exit code. In the CLI, `std.io` and `std.env` also provide standard input, immediate standard output, and environment variables, as in `qxide run examples/cli/wc.qx --allow fs -- -w < notes.txt`.

`qxide build` packages a `.qx` program or package project into a standalone executable (`qxide build examples/cli/wc.qx --allow fs -o wc.exe`, then `wc.exe -f < notes.txt`), so the resulting binary runs without the `qxide` CLI, source files, or package cache. Rather than compiling ahead of time to native code, it bundles the checked sources, imported modules, and build-time options (`--engine`, `--shots`, `--seed`, `--allow fs`) onto a copy of the `qxide` binary. Every command-line argument passed to the built executable goes directly to `main(String[] args)` without `--`, and without `--seed` each run picks a fresh random seed without printing the seed line to `stderr`. Passing no file inside a project builds `src/main.qx` under the package name, and omitting `-o` writes the executable to the current directory (appending `.exe` on Windows when no extension is given).

In a `qxide` built with `--features ffi`, a program can call C functions from shared libraries through top-level `extern` declarations (`extern "m" double cos(double x);`, `int` and `double` values only; see [examples/cli/ffi.qx](examples/cli/ffi.qx)). Native code runs outside qxide's checks and step limits, so it needs `--allow ffi` on `qxide run`, `check` or `build`, only the entry file may declare `extern` functions, and the playground, Studio, the REPL and desktop apps never offer them.

```text
$ qxide run examples/qx/bell.qx
seed: 12059043656824605579 (pass --seed 12059043656824605579 to reproduce)
a=0 b=0
$ qxide run examples/qx/bell.qx --shots 1000
seed: 15940593722917789681 (pass --seed 15940593722917789681 to reproduce)
[0, 0]  0b00 = 0  ×521
  a=0 b=0
[1, 1]  0b11 = 3  ×479
  a=1 b=1
```

In the multi-shot table, each row represents one measurement record followed by its count: shown as an array with `c[0]` first (`[0, 1, 1]`), in binary with the highest bit first (`0b110`), and as an integer with `c[0]` as the least significant bit (`= 6`). The program's own output for that outcome is indented below the row. Use `qxide check` to validate a program without running it, or `qxide qasm` to emit OpenQASM 3.

```text
$ qxide check examples/qx/bell.qx
examples/qx/bell.qx: ok
$ qxide qasm examples/qx/bell.qx
OPENQASM 3.0;
include "stdgates.inc";
qubit[2] q;
bit[2] c;
h q[0];
cx q[0], q[1];
c[0] = measure q[0];
c[1] = measure q[1];
```

Qubits are linear values: they cannot be copied, reused after measurement, or passed twice to the same gate, and every qubit must be measured or explicitly discarded (with `discard`) before it goes out of scope. In the example below, using a qubit after measuring it produces a compile-time error with line and column numbers, caught by `qxide check` before anything runs.

```java
void main() {
    Qubit q = qubit();
    Bit m = measure(q);
    h(q);
}
```

```text
$ qxide check use_after_measure.qx
error[Q0301]: use of consumed qubit `q`
 --> use_after_measure.qx:4:7
  |
4 |     h(q);
  |       ^
note: qubit consumed here
 --> use_after_measure.qx:3:13
  |
3 |     Bit m = measure(q);
  |             ^^^^^^^^^^
```

- Types: `int` (64-bit), `double`, `boolean`, `Qubit`, `QReg`, `Bit`, `BitReg`, and `final` declarations
- Gates and operations: `h`, `x`, `z`, `s`, `sdg`, `t`, `tdg`, `rx`, `ry`, `rz`, `cx`, `ccx`, `reset`, `measure`, `discard`
- Standard gates under their OpenQASM and Qiskit names (`y`, `cz`, `swap`, `cp`, `u`, `rzz`, `ecr` and more, 53 in all), with angles after the qubits: `cp(a, b, PI / 4)`
- `adjoint f(q);` and `control(c) f(q);` for every function that only applies gates (see `examples/qx/fourier.qx`)
- OpenQASM: `qxide qasm program.qx` writes OpenQASM 3, `qxide qasm circuit.qasm` reads OpenQASM 2 or 3 and writes it back; `--optimize` removes two-qubit gates that are not needed
- Control flow: `if` on a measured `Bit` lowers to a classical feed-forward branch in OpenQASM 3
- Register output: `r.toBinary()` and `r.asInt()`
- Qubit functions: parameters borrowed by default or moved with `consume`, `Qubit`/`QReg` return values, and gate-only calls inside `if` on a measured `Bit` (see `examples/qx/functions.qx`, `examples/qx/teleport_fn.qx`)
- Type inference, casts, and constants: `var` for `int`/`double`/`boolean` locals, Java-style `(int) x` and `(double) n` casts, and `PI` (see `examples/qx/rotation.qx`)

See [docs/design/qx-language.md](docs/design/qx-language.md) for the full language design document.

## More `qxide` commands

Besides `run`, `check`, and `qasm`, the `qxide` command can start a project with `qxide new`, format code with `qxide fmt`, run an interactive session with `qxide repl`, and explain error codes with `qxide explain`.

`qxide new <NAME>` creates a new package project containing `qxide.toml` (with a package name derived from the folder name, version `0.1.0`, and the required `qxide` version), a Bell-pair `src/main.qx`, a short `README.md`, and a `.gitignore` that ignores `target/`; inside the folder, `qxide run` with no file runs `src/main.qx`. It fails with exit code 1 without creating or overwriting anything if the path already exists, and removes the folder again if writing a file fails. `qxide fmt <FILE>` rewrites a file in place to use standard 4-space indentation, brace placement, spacing, and blank-line rules while preserving comments and exact literal spelling; if the file does not parse, it prints the diagnostic and leaves the file untouched (type and ownership errors do not block formatting). Passing `--check` never writes to the file, exiting with 1 if the file would change and 0 if it is already formatted.

```text
$ qxide new hello
Created project `hello` in `hello` with `qxide.toml`, `src/main.qx`, `README.md`, and `.gitignore`
Next:
  qxide run hello/src/main.qx
  qxide fmt hello/src/main.qx
$ cat messy.qx
void main(){
Qubit q=qubit();h( q );
Bit m=measure(q);println("{}",m);}
$ qxide fmt --check messy.qx
qxide: `messy.qx` is not formatted; run `qxide fmt messy.qx` to format it
$ qxide fmt messy.qx
$ cat messy.qx
void main() {
    Qubit q = qubit();
    h(q);
    Bit m = measure(q);
    println("{}", m);
}
```

`qxide repl` starts an interactive session where you can enter statements, function definitions, or bare expressions whose values are printed, with variables, functions, and qubits persisting across inputs. Each entry is checked under the same rules as `qxide run`, so errors such as reusing a measured qubit (`Q0301`) are reported and the rejected input is not kept; qubits may stay live while you work, and any left unmeasured or undiscarded when the session ends are reported as `Q0302` with exit code 1. Built-in commands include `:help` for a summary, `:qasm` to print the OpenQASM 3 circuit built so far, `:reset` to clear the session, and `:quit` to exit. Like `qxide run`, `qxide repl` uses a random seed unless `--seed S` is given, printing the seed once to `stderr` as `seed: S (pass --seed S to reproduce)` when an input first prints a measured bit; `qxide repl --seed S` replays the same outcomes.

```text
$ qxide repl
qxide 0.9.0 interactive .qx session; type :help for commands and :quit to exit.
qx> Qubit q = qubit();
qx> h(q);
qx> Bit m = measure(q);
qx> m
seed: 10159202627767585087 (pass --seed 10159202627767585087 to reproduce)
1
qx> h(q);
error[Q0301]: use of consumed qubit `q`
 --> <repl>:5:3
  |
5 | h(q);
  |   ^
note: qubit consumed here
 --> <repl>:3:9
  |
3 | Bit m = measure(q);
  |         ^^^^^^^^^^
qx> :quit
```

`qxide explain <CODE>` prints what triggers an error code and why the rule exists, along with an erroneous example, how to fix it, and the corrected program (codes are case-insensitive). The text comes from [docs/error-codes.md](docs/error-codes.md), which lists every error code and can also be read directly on GitHub.

````text
$ qxide explain Q0301
Q0301: use of a consumed qubit

A `Qubit` was used after it had already been consumed by being measured, discarded, or moved. In `.qx`, qubits have linear types checked at compile time, so once a qubit is consumed it is no longer available for further operations. This prevents a program from applying gates or other operations to a qubit whose quantum state has already been measured, discarded, or transferred.

Erroneous code example:

```qx
void main() {
    Qubit q = qubit();
    Bit b = measure(q);
    h(q);  // error[Q0301]
    println("{}", b);
}
```
...
````

## Rust library

The same linear-qubit rules are available in the `qxide` Rust library, where the Rust compiler enforces ownership directly. `Qubit` does not implement `Clone`, `measure` consumes the qubit by value, and `cx(&mut a, &mut b)` prevents passing the same qubit twice.

```sh
cargo add qxide
```

```rust
use qxide::Circuit;

let mut c = Circuit::new();
let mut a = c.qubit();
let mut b = c.qubit();
c.h(&mut a);           // superposition
c.cx(&mut a, &mut b);  // entanglement
let ma = c.measure(a); // `a` is consumed; only a classical bit remains
let mb = c.measure(b);

println!("{}", c.to_qasm());   // OpenQASM 3 for real quantum hardware
let shot = c.simulate(42);     // simulate on an ordinary computer
assert_eq!(shot.get(ma), shot.get(mb));
```

The library also provides registers, mid-circuit measurement with `if_one`/`if_zero`, `reset`, scoped uncomputation with `with_ancilla`, automatic backend selection, and an optional GPU state-vector prototype behind the `gpu` feature; API documentation is available on [docs.rs](https://docs.rs/qxide).

## Status

- `.qx` programs run in a tree-walking interpreter by default. `--engine ir` runs them on a typed IR, and `--engine jit` compiles the classical part to native code with Cranelift. The prebuilt binaries include the JIT; a build from source needs `--features jit`. An LLVM backend has not been started.
- `qxide run --backend ibm:<device>` submits a circuit to IBM Quantum. It has only been tested against a local stand-in server, so look at the circuit with `--dry-run` first.
- See [ROADMAP.md](ROADMAP.md) (Korean) and [docs/design/qx-language.md](docs/design/qx-language.md) for current plans and design details.

## Links

- Website: https://qxide.dev
- Korean README: [README.ko.md](README.ko.md)
- Language design: [docs/design/qx-language.md](docs/design/qx-language.md)
- Releases: https://github.com/qxide-lang/qxide/releases
- crates.io: https://crates.io/crates/qxide
- PyPI: https://pypi.org/project/qxide/

## License

Licensed under either of MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)) at your option.
