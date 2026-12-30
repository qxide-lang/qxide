// User-facing diagnostic text for the `.qx` language, kept in one place.

use super::diag::Code;

pub fn desc_string() -> String {
    "string literal".into()
}

pub fn desc_eof() -> String {
    "end of file".into()
}

pub fn unexpected_char(ch: char) -> String {
    format!("unexpected character `{ch}`")
}

pub fn unterminated_string() -> String {
    "unterminated string literal".into()
}

pub fn invalid_escape(ch: char) -> String {
    format!("unknown escape sequence `\\{ch}`")
}

pub fn edition_with_values() -> String {
    "edition 2026 does not work with `--experimental value-semantics`".into()
}

pub fn not_constant() -> String {
    "a top-level constant must be made of literals, operators and other constants".into()
}

pub fn constant_type(ty: &str) -> String {
    format!("a top-level constant is a number, `boolean` or `String`; found `{ty}`")
}

pub fn null_value() -> String {
    "this value is `null`".into()
}

pub fn no_value_pattern(ty: &str) -> String {
    format!("`instanceof` cannot name a `{ty}`: it is a value, not an object")
}

pub fn help_no_value_pattern(ty: &str) -> String {
    format!("test with `x instanceof {ty}` and take a copy with `({ty}) x`")
}

pub fn store_to_copy(ty: &str) -> String {
    format!("this changes a copy: `{ty}` is a struct, and the value here is not kept")
}

pub fn help_store_to_copy() -> String {
    "store through the index (`xs[i].f = v`), or change a variable and store it back, or declare the type as a `class`".into()
}

pub fn bad_parent(ty: &str) -> String {
    format!("`{ty}` cannot be extended: a class extends one class without type parameters")
}

pub fn parent_cycle(ty: &str) -> String {
    format!("class `{ty}` extends itself")
}

pub fn override_mismatch(m: &str, parent: &str) -> String {
    format!("`{m}` replaces a method of `{parent}` and needs the same parameter types, `consume` markers and return type")
}

pub fn never_is(from: &str, to: &str) -> String {
    format!("a value of type `{from}` is never a `{to}`")
}

pub fn bind_shadows(name: &str) -> String {
    format!("variable `{name}` already exists here")
}

pub fn wrong_object(found: &str, want: &str) -> String {
    format!("the object is a `{found}`, not a `{want}`")
}

pub fn maybe_null(ty: &str) -> String {
    format!("a value of type `{ty}` may be `null` here")
}

pub fn help_maybe_null() -> String {
    "test it first (`if x != null { ... }`; a field goes into a variable), or write `x!` to stop the program if it is `null`".into()
}

pub fn bad_nullable(ty: &str) -> String {
    format!("`{ty}?` is not a type: only classes, interfaces, arrays, `String`, `List` and `Map` can be `null`")
}

pub fn null_needs_type() -> String {
    "`null` needs a declared type such as `Body? x = null;`".into()
}

pub fn no_default_class(ty: &str) -> String {
    format!("elements of class `{ty}` have no default value")
}

pub fn help_no_default_class(ty: &str) -> String {
    format!("make each one, `fill(n, i -> new {ty}(...))`, or start with `null`: `new {ty}?[n]`")
}

pub fn lambda_target(found: Option<&str>) -> String {
    match found {
        Some(t) => format!("a lambda needs an interface with exactly one method here, not `{t}`"),
        None => "a lambda needs a declared type: an interface with exactly one method".into(),
    }
}

pub fn lambda_unknown() -> String {
    "cannot tell the types of this lambda from the call; store it in a variable with a declared type first".into()
}

pub fn lambda_reassigned(name: &str) -> String {
    format!("a lambda cannot capture `{name}`, which is assigned again; copy it to another variable first")
}

pub fn lambda_consume(method: &str) -> String {
    format!("a lambda cannot implement `{method}`, which consumes a qubit; write a struct that implements the interface")
}

pub fn lambda_quantum(name: &str) -> String {
    format!(
        "a lambda cannot capture `{name}`: qubits and measurement results stay in their function"
    )
}

pub fn constant_main() -> String {
    "`main` is the program's entry function and cannot be a constant".into()
}

pub fn constant_cycle(name: &str) -> String {
    format!("the constant `{name}` depends on itself")
}

pub fn int32_too_large() -> String {
    "integer literal is too large for `int`; add `L` for a `long`".into()
}

pub fn bad_radix_number() -> String {
    "this hexadecimal or binary literal has no digits or does not fit 64 bits".into()
}

pub fn help_narrow(ty: &str) -> String {
    format!("convert it with a cast: `({ty}) value`")
}

pub fn help_float_literal() -> String {
    "write a `float` literal with `f`, as in `1.5f`, or cast with `(float)`".into()
}

pub fn int_too_large() -> String {
    "integer literal is too large for `int`".into()
}

pub fn reserved_keyword(word: &str) -> String {
    format!("reserved keyword `{word}` is not supported yet")
}

pub fn expected_token(want: &str, found: &str) -> String {
    format!("expected {want}, found {found}")
}

pub fn expected_ident(found: &str) -> String {
    format!("expected identifier, found {found}")
}

pub fn expected_type(found: &str) -> String {
    format!("expected type, found {found}")
}

pub fn expected_expr(found: &str) -> String {
    format!("expected expression, found {found}")
}

pub fn unknown_type(name: &str) -> String {
    format!("unknown type `{name}`")
}

pub fn too_deep(limit: usize) -> String {
    format!("nesting depth exceeds the limit of {limit} levels")
}

pub fn chained_comparison() -> String {
    "comparison operators cannot be chained".into()
}

pub fn help_chained_comparison() -> String {
    "split the comparison with `&&`, for example `a < b && b < c`".into()
}

pub fn bad_format() -> String {
    "invalid format string in `println`".into()
}

pub fn unknown_var(name: &str) -> String {
    format!("cannot find value `{name}` in this scope")
}

pub fn unknown_fn(name: &str) -> String {
    format!("cannot find function `{name}` in this scope")
}

/// Gates by the names other quantum languages give them.
pub fn help_missing_gate(name: &str) -> Option<String> {
    let gate = match name {
        "cnot" | "CNOT" | "CX" => "cx",
        "toffoli" | "ccnot" | "CCNOT" => "ccx",
        "fredkin" => "cswap",
        "phase" => "p",
        "cphase" => "cp",
        "SWAP" => "swap",
        "H" => "h",
        "X" => "x",
        "Y" => "y",
        "Z" => "z",
        "S" => "s",
        "T" => "t",
        "Rx" => "rx",
        "Ry" => "ry",
        "Rz" => "rz",
        _ => return None,
    };
    Some(format!("the gate is called `{gate}` in Qxide"))
}

pub fn double_negation() -> String {
    "prefix `--` is double negation, not a decrement".into()
}

pub fn help_double_negation(target: &str) -> String {
    format!("use `{target} -= 1;` to decrement, or `-(-{target})` to keep the double negation")
}

pub fn deprecated_name(old: &str, new: &str) -> String {
    format!("deprecated name `{old}`; use `{new}` instead")
}

pub fn arity(name: &str, want: usize, got: usize) -> String {
    format!("function `{name}` takes {want} argument(s) but {got} were supplied")
}

pub fn type_mismatch(want: &str, found: &str) -> String {
    format!("mismatched types: expected `{want}`, found `{found}`")
}

pub fn no_comparison(op: &str, ty: &str) -> String {
    format!("`{op}` does not work on `{ty}`")
}

pub fn help_compare_struct() -> String {
    "compare the fields instead, as in `a.x == b.x`".to_string()
}

pub fn help_compare_enum() -> String {
    "use `match` to find out which variant a value is".to_string()
}

pub fn help_compare_array() -> String {
    "compare the lengths and then each element in a loop".to_string()
}

pub fn help_order_string() -> String {
    "strings can be compared only with `==` and `!=`".to_string()
}

pub fn duplicate_def(name: &str) -> String {
    format!("the name `{name}` is defined multiple times")
}

pub fn builtin_redefined(name: &str) -> String {
    format!("cannot redefine built-in function `{name}`")
}

pub fn missing_main() -> String {
    "missing `void main()` entry point".into()
}

pub fn exit_code_range(n: i64) -> String {
    format!("`main` returned {n}; exit codes must be between 0 and 255")
}

pub fn main_signature() -> String {
    "function `main` must have signature `void main()`, `int main()`, `void main(String[] args)`, or `int main(String[] args)`".into()
}

pub fn immutable_assign(name: &str) -> String {
    format!("cannot assign twice to immutable variable `{name}`")
}

pub fn not_indexable(ty: &str) -> String {
    format!("cannot index into a value of type `{ty}`")
}

pub fn format_arg_count(holes: usize, args: usize) -> String {
    format!("format string has {holes} placeholder(s), but {args} argument(s) were given")
}

pub fn println_format() -> String {
    "first argument to `println` must be a string literal".into()
}

pub fn not_printable(ty: &str) -> String {
    format!("cannot print a value of type `{ty}`")
}

pub fn missing_return(name: &str, ty: &str) -> String {
    format!("function `{name}` does not return a value of type `{ty}` on all paths")
}

pub fn string_not_allowed() -> String {
    "string literal contains `{}` placeholders, which are only allowed in the format string of `println`; write literal braces as `{{` and `}}`".into()
}

pub fn bad_condition(ty: &str) -> String {
    format!("an `if` condition must be `boolean` or `Bit`, found `{ty}`")
}

pub fn while_condition(ty: &str) -> String {
    format!("a `while` condition must be `boolean`, found `{ty}`")
}

pub fn loop_control_outside(word: &str) -> String {
    format!("`{word}` outside of a loop")
}

pub fn note_loop_exits_here(word: &str) -> String {
    format!("`{word}` exits the iteration here")
}

pub fn unknown_field(field: &str, ty: &str) -> String {
    format!("no field `{field}` on type `{ty}`")
}

pub fn bad_field_type(ty: &str) -> String {
    format!("struct field cannot have type `{ty}`")
}

pub fn recursive_struct(name: &str) -> String {
    format!("struct `{name}` cannot recursively contain itself")
}

pub fn bad_array_element(ty: &str) -> String {
    format!("arrays cannot have element type `{ty}`")
}

pub fn array_lit_needs_type() -> String {
    "array initializer `{...}` requires a declared array type".into()
}

pub fn element_not_assignable(ty: &str) -> String {
    format!("cannot assign to element of non-array type `{ty}`")
}

pub fn negative_array_size(n: i64) -> String {
    format!("array length must not be negative, got {n}")
}

pub fn bit_at_build_time(ty: &str) -> String {
    format!("measurement result `{ty}` is only known per shot and cannot be used here")
}

pub fn use_after_consume(name: &str) -> String {
    format!("use of consumed qubit `{name}`")
}

pub fn note_consumed_here() -> String {
    "qubit consumed here".into()
}

pub fn never_consumed(name: &str) -> String {
    format!("qubit `{name}` is never measured or discarded")
}

pub fn note_scope_ends() -> String {
    "goes out of scope here".into()
}

pub fn note_returns_here() -> String {
    "function returns here".into()
}

pub fn note_declared_here() -> String {
    "declared here".into()
}

pub fn duplicate_qubit(gate: &str) -> String {
    format!("same qubit passed to `{gate}` more than once")
}

pub fn note_first_use() -> String {
    "first passed here".into()
}

pub fn short_circuit_consume(name: &str, op: &str) -> String {
    format!("qubit `{name}` is consumed on the right of `{op}`, which is skipped when the left operand decides the result")
}

pub fn branch_mismatch(name: &str) -> String {
    format!("qubit `{name}` is consumed in only one branch of this `if`")
}

pub fn consumed_in_loop(name: &str) -> String {
    format!("qubit `{name}` is consumed inside a loop")
}

pub fn partial_move() -> String {
    "cannot move a single qubit out of a register".into()
}

pub fn quantum_assign(name: &str) -> String {
    format!("cannot reassign quantum variable `{name}`")
}

pub fn forbidden_in_bit_if(op: &str) -> String {
    format!("cannot use `{op}` inside an `if` on a measurement result")
}

pub fn note_bit_if_here() -> String {
    "condition is a measurement result".into()
}

pub fn outer_assign_in_bit_if(name: &str) -> String {
    format!("cannot assign to `{name}` inside an `if` on a measurement result because it is declared outside the `if`")
}

pub fn shadow_live(name: &str) -> String {
    format!("declaration shadows qubit `{name}`, which is still alive")
}

pub fn internal_error() -> String {
    "internal error in qxide: checked program failed to run; please report this bug".into()
}

pub fn place_required() -> String {
    "gate operand must be a qubit variable or register element such as `r[i]`".into()
}

pub fn temp_dropped() -> String {
    "newly allocated qubit is never measured or discarded".into()
}

pub fn overflow() -> String {
    "attempt to compute a value that overflows `int`".into()
}

pub fn div_by_zero() -> String {
    "attempt to divide by zero".into()
}

pub fn substring_range(start: i64, end: i64, len: usize) -> String {
    format!("invalid substring range: the range is {start}..{end} for length {len}")
}

pub fn negative_exponent(e: i64) -> String {
    format!("cannot raise integer to negative exponent `{e}`")
}

pub fn negative_repeat(k: i64) -> String {
    format!("string repeat count `{k}` cannot be negative")
}

pub fn empty_separator() -> String {
    "cannot split string with an empty separator; use `chars()` to split into characters".into()
}

pub fn random_bound(bound: i64) -> String {
    format!("invalid bound for `nextInt`: bound must be positive, got {bound}")
}

pub fn map_key(ty: &str, structs: bool) -> String {
    if structs {
        return format!("invalid key type `{ty}`: `Map` keys must be integers, `String`, `boolean`, enums whose variants hold no values, or structs with only such fields");
    }
    format!("invalid key type `{ty}`: `Map` keys must be `int`, `String`, or `boolean`")
}

pub fn native_needs_option(method: &str) -> String {
    format!("cannot use method `{method}` because user-defined `Option` does not match built-in `Option<T>`")
}

pub fn for_each_needs_collection(found: &str) -> String {
    format!("expected an array or `List` in `for` loop, found `{found}`; use `for i in a..b` for a counting loop")
}

pub fn shift_range() -> String {
    "shift amount out of bounds: must be in the range 0 to 63".into()
}

pub fn json_kind(found: &str, want: &str) -> String {
    format!("expected JSON `{want}`, found `{found}`")
}

pub fn json_syntax(line: usize, col: usize, what: &str) -> String {
    format!("invalid JSON at line {line}, column {col}: {what}")
}

pub fn json_end() -> String {
    "unexpected end of input".into()
}

pub fn json_unexpected(c: char) -> String {
    format!("unexpected character {c:?}")
}

pub fn json_bad_number() -> String {
    "invalid number".into()
}

pub fn json_bad_escape() -> String {
    "invalid escape sequence".into()
}

pub fn json_control_char() -> String {
    "unescaped control character in string".into()
}

pub fn json_trailing() -> String {
    "trailing characters after value".into()
}

pub fn json_too_deep(max: usize) -> String {
    format!("exceeded maximum JSON nesting depth of {max}")
}

pub fn json_not_finite(x: f64) -> String {
    format!("non-finite value {x}; JSON numbers must be finite")
}

pub fn assert_failed(message: &str) -> String {
    format!("assertion failed: {message}")
}

pub fn assert_not_equal(expected: &str, actual: &str) -> String {
    format!("assertion failed: expected {expected}, got {actual}")
}

pub fn std_list_too_large(path: &str, max: usize) -> String {
    format!("directory `{path}` has more than {max} entries")
}

pub fn std_named_read_only(path: &str) -> String {
    format!("command-line path `{path}` is read-only; write files inside the data folder instead")
}

pub fn parse_number(text: &str, ty: &str) -> String {
    format!("cannot parse `{text}` as `{ty}`")
}

pub fn index_out_of_bounds(index: i64, len: usize) -> String {
    format!("index out of bounds: the length is {len} but the index is {index}")
}

pub fn recursion_limit(limit: usize) -> String {
    format!("call depth exceeded the limit of {limit}")
}

pub fn simulation_failed(err: &str) -> String {
    format!("simulation failed: {err}")
}

pub fn stabilizer_too_large(qubits: usize, required: &str, limit: &str) -> String {
    format!("stabilizer simulation of {qubits} qubits requires {required}, exceeding the {limit} memory limit")
}

pub fn state_vector_too_large(qubits: usize, required: &str, limit: &str) -> String {
    format!("state-vector simulation of {qubits} qubits requires {required}, exceeding the {limit} memory limit")
}

pub fn help_too_large() -> String {
    "use fewer qubits, or run `qxide qasm` to export the circuit without simulating it".into()
}

pub fn playground_qubit_limit(qubits: usize, limit: usize) -> String {
    format!("state-vector simulation of {qubits} qubits exceeds the browser playground limit of {limit} qubits")
}

pub fn help_playground_qubit_limit() -> String {
    "use fewer qubits, or install `qxide` to run locally with `qxide run` (no qubit cap); the QASM button still exports the circuit".into()
}

pub fn app_qubit_limit(qubits: usize, limit: usize) -> String {
    format!("state-vector simulation of {qubits} qubits exceeds the desktop app limit of {limit} qubits per call")
}

pub fn help_app_qubit_limit() -> String {
    "use fewer qubits, or run the program with `qxide run`, which has no qubit cap".into()
}

pub fn no_return(name: &str) -> String {
    format!("function `{name}` ended without returning a value")
}

pub fn negative_size(n: i64) -> String {
    format!("register size for `qreg` must not be negative, got {n}")
}

pub fn too_many_qubits(limit: usize) -> String {
    format!("program allocates more than {limit} qubits in total")
}

pub fn step_limit(limit: u64) -> String {
    format!("program exceeded the limit of {limit} execution steps")
}

pub fn op_limit(limit: u64) -> String {
    format!("circuit exceeded the limit of {limit} operations")
}

pub fn output_limit(limit: u64) -> String {
    format!("program output exceeded the limit of {limit} bytes")
}

pub fn qasm_limit(estimate: u64, limit: u64) -> String {
    format!("OpenQASM output of about {estimate} bytes exceeds the limit of {limit} bytes")
}

pub fn shots_output_limit(shots: u64, limit: u64) -> String {
    format!("output of {shots} shots exceeded the limit of {limit} bytes")
}

pub fn cond_depth_limit(limit: usize) -> String {
    format!("`if` blocks on measured bits are nested more than {limit} levels deep")
}

pub fn sim_work_limit(shots: u64, qubits: usize, ops: u64, limit: u64) -> String {
    let shots = if shots == 1 {
        "1 shot".to_string()
    } else {
        format!("{shots} shots")
    };
    format!("simulating {shots} of a circuit with {qubits} qubits and {ops} operations exceeds the simulation work limit of {limit}")
}

pub fn too_many_diagnostics(omitted: usize, limit: usize) -> String {
    let more = if omitted == 1 {
        "1 more error was".to_string()
    } else {
        format!("{omitted} more errors were")
    };
    format!("{more} not shown; at most {limit} errors are printed")
}

pub fn diagnostics_too_long(omitted: usize, limit: u64) -> String {
    match omitted {
        0 => format!("error report was cut at the limit of {limit} bytes"),
        1 => format!(
            "error report was cut at the limit of {limit} bytes; 1 more error was not shown"
        ),
        n => format!(
            "error report was cut at the limit of {limit} bytes; {n} more errors were not shown"
        ),
    }
}

pub fn fmt_changed_tokens(name: &str) -> String {
    format!("qxide: internal error: formatting `{name}` would change tokens or comments; nothing was written; please report this bug in qxide\n")
}

/// Stderr line naming the random seed `run`/`repl` chose because `--seed` was not given.
pub fn seed_note(seed: u64) -> String {
    format!("seed: {seed} (pass --seed {seed} to reproduce)\n")
}

pub fn repl_banner(version: &str) -> String {
    format!("qxide {version} interactive .qx session; type :help for commands and :quit to exit.\n")
}

pub fn repl_help() -> String {
    "Type statements in main, function definitions, or expressions to print; missing\nsemicolons are added. Variables, functions, and qubits stay until :reset, with\nqxide run rules (measured qubits cannot be reused) and state-vector simulation.\n\n  :help   Show this help\n  :qasm   Print the OpenQASM 3 circuit built so far\n  :reset  Forget all variables, functions, and qubits\n  :quit   Exit; any qubit never measured or discarded is reported (exit code 1)\n".into()
}

pub fn repl_reset() -> String {
    "Session reset; all variables, functions, and qubits cleared\n".into()
}

pub fn repl_unknown_command(cmd: &str) -> String {
    format!("error: unknown command `:{cmd}`; type `:help` for a list of commands\n")
}

pub fn repl_unbalanced() -> String {
    "error: input closes a bracket it did not open, which is not allowed in the REPL\n".into()
}

pub fn repl_return() -> String {
    "error: top-level `return` is not allowed in the REPL because it would end the session's `main` function and skip later input\n".into()
}

/// Generic advice for an error code, shown as a `help:` line.
pub fn help(code: Code) -> Option<String> {
    Some(match code {
        Code::InvalidEscape => "supported escapes are `\\n`, `\\t`, `\\r`, `\\\\`, `\\\"`, and `\\uXXXX` (four hex digits for Unicode, e.g. `\\u001B`)".into(),
        Code::TooDeep => "split the expression into smaller parts and store them in local variables".into(),
        Code::UnknownType => "use one of the available types: `int`, `double`, `boolean`, `String`, `Bit`, `BitReg`, `Qubit`, `QReg`, or `void` for functions that return nothing".into(),
        Code::BadFormat => "use `{}` to insert a value, and `{{` or `}}` to print literal braces".into(),
        Code::ImmutableAssign => "remove `final` from its declaration".into(),
        Code::BuiltinRedefined => "rename the function to avoid conflicting with a built-in".into(),
        Code::BitAtBuildTime => "a `Bit` can be used as an `if` condition or printed with `println`".into(),
        Code::NeverConsumed => "call `measure` or `discard` on it before the end of its scope".into(),
        Code::ShortCircuitConsume => "consume the qubit in a separate statement before the condition and store the result in a variable".into(),
        Code::BranchMismatch => "consume the qubit in both branches or in neither".into(),
        Code::ConsumedInLoop => "allocate the qubit inside the loop body instead".into(),
        Code::PartialMove => "measure or discard the whole register; gates may still use `r[i]`".into(),
        Code::ForbiddenInBitIf => "move this operation before or after the `if`; only gates, `reset`, `for`, nested `if`, classical variable declarations, and calls to gate-only functions are allowed inside".into(),
        Code::OuterAssignInBitIf => "this assignment would not depend on the shot; use a variable declared inside the `if` body instead".into(),
        Code::ShadowLive => "consume the qubit first or choose another name".into(),
        Code::TempDropped => "store it in a variable such as `Qubit q = qubit();`, then call `measure` or `discard`".into(),
        Code::RecursionLimit => "check for recursion without a base case".into(),
        Code::StepLimit => "check for a loop bound or recursion that is much larger than intended; every evaluated expression, loop iteration and call counts as a step".into(),
        Code::OpLimit => "check for a loop that applies gates far more often than intended; gates, measurements, resets and `if` blocks on measured bits each count as one operation".into(),
        Code::OutputLimit => "print less, or print outside loops; with several shots, each distinct measurement record prints its own copy of the output".into(),
        Code::CondDepth => "nesting is counted across function calls, so call the function before or after the outer `if`, or combine the conditions".into(),
        Code::SimWorkLimit => "use fewer shots, qubits or operations, or run `qxide qasm` to export the circuit without simulating it".into(),
        Code::TooManyDiagnostics => "fix the errors shown first, then run the command again to see the rest".into(),
        Code::RemovedSyntax => "declare variables like `int x = 1;` or `Qubit q = qubit();`, functions like `void main()` or `int add(int a, int b)`, and use `final` for constants".into(),
        Code::UnknownMethod => "use `toBinary()` or `asInt()`, the available methods on `BitReg` values".into(),
        Code::VarNotAllowed => "write the type explicitly, such as `int n` or `double theta`".into(),
        Code::TypeNameAsIdent => "choose a different name".into(),
        Code::ConsumeNonQuantum => "remove `consume`; classical values are always copied".into(),
        Code::VarInfer => "use `var` only for `int`, `double`, and `boolean` values; otherwise write the type explicitly, such as `Qubit q = qubit();` or `Bit m = measure(q);`".into(),
        Code::InvalidCast => "only `int` and `double` can be cast to each other, such as `(int) x` or `(double) n`".into(),
        Code::BorrowedConsume => "add `consume` before the parameter type, such as `void f(consume Qubit q)`, to take ownership and become responsible for measuring or discarding it".into(),
        Code::ConditionalCall => "a function called inside an `if` on a measurement result may only apply gates and `reset` to borrowed qubits, so it cannot allocate, measure, discard, print, take a `consume` parameter, or return a qubit; call it before or after the `if`".into(),
        Code::NonFiniteAngle => "check the arithmetic computing the angle, such as division by zero".into(),
        Code::AsIntTooWide => "print it with `toBinary()` or as an array using a plain placeholder instead".into(),
        Code::UnknownPackage => "declare the dependency by running `qxide add <package>`, which edits `qxide.toml`".into(),
        Code::PrivateFunction => "add `public` before the function declaration, e.g. `public void prepare(Qubit q)`".into(),
        Code::ImportCycle => "move the shared functions into a separate module that both modules import".into(),
        Code::ImportOutsideProject => "put the file in a project with a `qxide.toml` manifest and sources under `src/`".into(),
        Code::BadImportPath => "use `import package.function;`, `import package.module.function;`, or `import package.module.*;`".into(),
        Code::MisplacedImport => "move every `import` to the top of the file, before the first function".into(),
        Code::AmbiguousName => "import the function by full path, e.g. `import pkg.module.function;`, to override wildcard imports".into(),
        Code::ImportConflict => "rename the local function or remove one of the conflicting imports".into(),
        Code::StdUnknown => {
            let names: Vec<String> = super::stdlib::MODULES
                .iter()
                .map(|(n, _)| format!("`std.{n}`"))
                .collect();
            help_std_modules(&names.join(", "))
        }
        Code::StdUnavailable => "apps built with `qxide app build` offer more standard modules than this command, and `std.app` is only available in apps".into(),
        Code::StdDenied => "add the module name to `permissions` in the `[app]` section of `qxide.toml`, or pass `--allow fs` to `qxide run` for `std.fs`".into(),
        Code::StdIo => "check that the file exists in the data folder (use `fs.exists` first) and is UTF-8 text no larger than 16 MiB".into(),
        Code::StdPath => "use a relative path such as `results/run.txt`, without `..`, drive letters, or a leading slash".into(),
        Code::StdArgument => "pass a value within the documented range for this standard function".into(),
        Code::UnknownCommand => "add the function to `commands` in the `[app]` section of `qxide.toml`, or fix the name passed to `qxide.invoke`".into(),
        Code::BadArguments => "pass an object whose keys match the exact parameter names with values of the expected types; `qxide.commands()` lists them".into(),
        Code::Cancelled => "the run was stopped by the page or because the window closed, so you can simply start it again".into(),
        Code::BadCommand => "mark the function `public` and use only `int`, `double`, `boolean`, or `String` parameters".into(),
        Code::BadAppConfig => "see the `[app]` section reference in `docs/design/qx-app.md`".into(),
        Code::BadExtern => "declare native functions with `int` and `double` parameters only, such as `extern \"m\" double pow(double x, double y);`".into(),
        Code::Ffi => "check the library name and that it exports the function; a bare name is searched only in the system directories, so give a path for any other library".into(),
        Code::Deprecated => "rename the call to the camelCase name above; run `qxide explain Q0801` to list all renamed names".into(),
        Code::UseAfterMove => "arrays, strings, collections and structs holding them move when they are assigned, stored, returned or passed to `consume`; write `.copy()` where the value moved to keep using it".into(),
        Code::CopyRequired => "write `.copy()` to keep a separate copy; a parameter can also take the caller's value with `consume`".into(),
        Code::OverlappingInout => "pass a copy (`x.copy()`) to the other parameter, or change the value in two separate calls".into(),
        Code::MovedInLoop => "keep a copy with `.copy()` inside the loop, or give the variable a new value before the next iteration".into(),
        Code::ValueCopy => "copy the parts you need yourself, or share the value through a `Shared<T>` handle".into(),
        _ => return None,
    })
}

pub fn double_out_of_range() -> String {
    "floating-point literal is out of range for `double`".into()
}

pub fn c_style_for() -> String {
    "parentheses are not used in Qxide `for` loops".into()
}

pub fn help_c_for(var: &str) -> String {
    format!("write a counted loop as `for {var} in 0..n {{ ... }}` (end bound excluded), or use `while cond {{ ... }}` for other loops")
}

pub fn help_c_for_each(var: &str) -> String {
    format!("rewrite as `for {var} in xs {{ ... }}` to iterate over an array or `List`")
}

pub fn no_incdec(op: &str) -> String {
    format!("operator `{op}` does not exist in Qxide")
}

pub fn help_incdec(target: &str, compound: &str) -> String {
    format!("write `{target} {compound} 1;` as a separate statement")
}

pub fn body_needs_braces(keyword: &str) -> String {
    format!("body of `{keyword}` must be a block in braces")
}

pub fn help_body_braces(example: &str) -> String {
    format!(
        "wrap the body in braces, e.g. `{example}` (parentheses around the condition are optional)"
    )
}

pub fn no_do_while() -> String {
    "there is no `do`-`while` loop in Qxide".into()
}

pub fn help_do_while() -> String {
    "rewrite as `while true { ...; if !cond { break; } }`".into()
}

pub fn removed_syntax(word: &str) -> String {
    format!("keyword `{word}` is no longer supported since qxide 0.5.0")
}

pub fn void_variable() -> String {
    "type `void` can only be used as a function return type".into()
}

pub fn unknown_method(name: &str, ty: &str) -> String {
    format!("no method named `{name}` found for type `{ty}`")
}

pub fn non_finite_angle(gate: &str, value: f64) -> String {
    format!("rotation angle for `{gate}` must be a finite number, got {value}")
}

pub fn as_int_too_wide(len: usize) -> String {
    format!("method `asInt()` supports at most 64 bits, but the register has {len}")
}

pub fn var_not_allowed() -> String {
    "cannot use `var` as a parameter or return type; it is only allowed in local variable declarations".into()
}

pub fn type_name_as_ident(name: &str) -> String {
    format!("cannot use type name `{name}` as an identifier")
}

pub fn consume_non_quantum(ty: &str) -> String {
    format!("cannot use `consume` on classical parameter type `{ty}`; it applies only to `Qubit` or `QReg`")
}

pub fn var_infer(ty: &str) -> String {
    format!("cannot use `var` with type `{ty}`")
}

pub fn invalid_cast(from: &str, to: &str) -> String {
    format!("cannot cast `{from}` to `{to}`")
}

pub fn borrowed_consume(name: &str) -> String {
    format!("cannot consume borrowed parameter `{name}`")
}

pub fn note_borrowed_here() -> String {
    "borrowed here without `consume`".into()
}

pub fn borrow_place_required() -> String {
    "borrowed quantum argument must be a `Qubit` or `QReg` variable or register element such as `r[i]`".into()
}

pub fn constant_redefined(name: &str) -> String {
    format!("cannot declare `{name}`; it is a built-in constant")
}

pub fn constant_assign(name: &str) -> String {
    format!("cannot assign to built-in constant `{name}`")
}

pub fn help_constant_assign() -> String {
    "declare a local variable instead, such as `double angle = PI;`, and modify that variable"
        .into()
}

pub fn help_constant_redefined() -> String {
    "choose another name because `PI` always refers to the built-in constant".into()
}

pub fn help_borrow_temp() -> String {
    "store the qubit in a variable first (e.g., `Qubit q = qubit();`), pass `q`, and measure or discard it after the call".into()
}

pub fn conditional_call(name: &str) -> String {
    format!("cannot call function `{name}` inside an `if` on a measurement result")
}

pub fn note_cond_consume(param: &str) -> String {
    format!("parameter `{param}` takes ownership via `consume`, which a conditional call cannot do")
}

pub fn note_cond_returns(ty: &str) -> String {
    format!("returns a quantum value (`{ty}`), which cannot be created inside a conditional block")
}

pub fn note_cond_op(op: &str) -> String {
    format!("uses `{op}`, which cannot run inside a conditional block")
}

pub fn note_cond_calls(callee: &str) -> String {
    format!("calls `{callee}`, which cannot run inside a conditional block")
}

// `adjoint` and `control` (Q0331, Q0332).

pub fn not_reversible(name: &str) -> String {
    format!("`{name}` cannot run under `adjoint` or `control`")
}

pub fn help_not_reversible() -> String {
    "only gates and functions that apply nothing but gates can be inverted or controlled".into()
}

pub fn note_rev_consume(param: &str) -> String {
    format!("parameter `{param}` takes ownership via `consume`, which has no inverse")
}

pub fn note_rev_returns(ty: &str) -> String {
    format!("returns a quantum value (`{ty}`), which has no inverse")
}

pub fn note_rev_op(op: &str) -> String {
    format!("uses `{op}`, which has no inverse")
}

pub fn note_rev_calls(callee: &str) -> String {
    format!("calls `{callee}`, which cannot run under `adjoint` or `control`")
}

pub fn bad_modifier(word: &str) -> String {
    format!("`{word}` must be followed by the call of a gate or function")
}

pub fn help_bad_modifier() -> String {
    "for example `adjoint f(q);` or `control(c) f(q);`".into()
}

pub fn control_needs_qubits() -> String {
    "`control` needs at least one qubit in its parentheses".into()
}

// Modules and imports (Q05xx).

pub fn misplaced_import() -> String {
    "`import` declarations must appear before function declarations".into()
}

pub fn bad_import_path() -> String {
    "import path must name a package or module and a function, or end with `.*`".into()
}

pub fn note_imported_by(module: &str) -> String {
    format!("`{module}` imports the next module here")
}

pub fn import_cycle(chain: &str) -> String {
    format!("import cycle detected: {chain}")
}

pub fn help_std_modules(list: &str) -> String {
    format!("check the spelling; available standard modules: {list}")
}

pub fn help_std_prefix(module: &str) -> String {
    format!("add the `std.` prefix: `import std.{module};` (standard modules work in a single file without a project)")
}

pub fn invalid_unicode_escape() -> String {
    "invalid Unicode escape; expected `\\uXXXX` (four hex digits, non-surrogate)".into()
}

pub fn import_outside_project() -> String {
    "cannot resolve `import` outside a project with a `qxide.toml` manifest".into()
}

pub fn unknown_package(name: &str) -> String {
    format!("unknown package `{name}` in import")
}

pub fn too_many_modules(limit: usize) -> String {
    format!("exceeded maximum of {limit} imported modules")
}

pub fn module_not_found(module: &str) -> String {
    format!("failed to load module `{module}`")
}

pub fn note_module_file(path: &str, err: &str) -> String {
    format!("tried reading `{path}`: {err}")
}

pub fn note_device_module(segment: &str) -> String {
    format!(
        "`{segment}` is a Windows device name, so it cannot be the name of a module file or folder"
    )
}

pub fn unknown_import(name: &str, module: &str) -> String {
    format!("cannot find function `{name}` in module `{module}`")
}

pub fn private_function(name: &str, module: &str) -> String {
    format!("function `{name}` in module `{module}` is private")
}

pub fn import_conflicts_local(name: &str) -> String {
    format!("imported function `{name}` conflicts with a local function")
}

pub fn import_conflicts_import(name: &str) -> String {
    format!("conflicting imports for function `{name}`")
}

pub fn note_first_import() -> String {
    "first imported here".into()
}

pub fn ambiguous_name(name: &str, modules: &str) -> String {
    format!("ambiguous call to `{name}`: imported via wildcard from {modules}")
}

// ---- standard library and app commands (docs/design/qx-app.md) ----

pub fn std_unknown_module(name: &str) -> String {
    format!("unknown standard library module `std.{name}`")
}

pub fn std_unknown_fn(name: &str, module: &str) -> String {
    format!("standard module `{module}` has no public function `{name}`")
}

pub fn std_unavailable(what: &str, host: &str) -> String {
    format!("standard library item `{what}` is not available in {host}")
}

pub fn std_denied(module: &str, how: &str) -> String {
    format!("standard module `std.{module}` is not permitted here; grant access with {how}")
}

pub fn std_dependency_denied(module: &str, package: &str) -> String {
    format!("dependency package `{package}` cannot import `std.{module}`; dependencies may only import `std.log`")
}

// Native calls (`extern`, src/lang/ffi.rs). Native code runs outside qxide's checks, so these
// messages say how to grant it rather than suggest it.
pub fn ffi_unavailable(host: &str) -> String {
    format!("native functions (`extern`) are not available in {host}")
}

pub fn ffi_denied(how: &str) -> String {
    format!("`extern` functions run native code outside qxide's safety checks and limits, so they need permission; grant it with {how}")
}

pub fn ffi_not_entry() -> String {
    "`extern` functions can only be declared in a program's entry file; imported modules and dependency packages cannot load native libraries".into()
}

pub fn help_ffi_denied() -> String {
    "grant it only to programs you trust: native code can read and change anything this process can, and the step limit does not apply to it".into()
}

pub fn help_ffi_unavailable() -> String {
    "native functions only run from the `qxide` command line, in a build with the `ffi` feature"
        .into()
}

pub fn help_ffi_not_entry() -> String {
    "declare the `extern` function in the program's entry file and pass the values it returns to the module".into()
}

pub fn bad_extern_type(ty: &str) -> String {
    format!("`extern` functions take and return only `{}` (C `int64_t`) and `double`, or return `void`; found `{ty}`", super::ast::Ty::Int.name())
}

pub fn extern_too_many(max: usize) -> String {
    format!("`extern` functions can have at most {max} parameters")
}

pub fn ffi_bad_stub(f: &str) -> String {
    format!("invalid native function signature `{f}`")
}

pub fn ffi_load(file: &str, err: &str) -> String {
    format!("cannot load native library `{file}`: {}", err.trim_end())
}

pub fn ffi_symbol(file: &str, sym: &str) -> String {
    format!("native library `{file}` has no function `{sym}`")
}

pub fn std_sleep_range(ms: i64, max: i64) -> String {
    format!("duration {ms} ms for `sleep` is outside the allowed range 0 to {max}")
}

pub fn std_io(path: &str, err: &str) -> String {
    format!("file operation on `{path}` failed: {err}")
}

pub fn std_file_too_large(path: &str, mib: u64) -> String {
    format!("file `{path}` exceeds the {mib} MiB read limit")
}

pub fn std_not_utf8(path: &str) -> String {
    format!("file `{path}` is not valid UTF-8 text")
}

pub fn http_bad_url(url: &str) -> String {
    format!("invalid URL `{url}`; only `https://` URLs on port 443 without user info are accepted")
}

pub fn http_host_denied(host: &str) -> String {
    format!("host `{host}` is not listed in `[app]` `http_hosts` in `qxide.toml`; add it to `http_hosts` to allow requests")
}

pub fn http_failed(url: &str, reason: &str) -> String {
    format!("request to `{url}` failed: {reason}")
}

pub fn http_status(url: &str, status: u16) -> String {
    format!("request to `{url}` returned HTTP status {status}; only 200-299 is accepted (redirects are not followed)")
}

pub fn http_too_large(url: &str, mib: usize) -> String {
    format!("response from `{url}` exceeds the {mib} MiB size limit")
}

pub fn http_not_utf8(url: &str) -> String {
    format!("response from `{url}` is not valid UTF-8 text")
}

pub fn std_bad_path(path: &str) -> String {
    format!("path `{path}` is not allowed: `std.fs` paths must be relative paths inside the data folder")
}

pub fn cancelled() -> String {
    "call was cancelled before it finished".into()
}

pub fn unknown_command(name: &str) -> String {
    format!("unknown app command `{name}`: not listed in `[app]` `commands`")
}

pub fn command_not_found(name: &str, module: &str) -> String {
    format!("command `{name}` listed in `[app]` `commands` is not a function in module `{module}`")
}

pub fn command_not_public(name: &str) -> String {
    format!("command `{name}` must be declared `public` to be called from the page")
}

pub fn command_bad_return(name: &str, ty: &str) -> String {
    format!("command `{name}` has unsupported return type `{ty}`; returning arrays, structs, or enums to JavaScript is not supported yet")
}

pub fn expected_pattern(found: &str) -> String {
    format!("expected pattern, found {found}")
}

pub fn unknown_variant(variant: &str, ty: &str) -> String {
    format!("no variant `{variant}` on enum `{ty}`")
}

pub fn variant_args(variant: &str, want: usize, got: usize) -> String {
    format!("variant `{variant}` takes {want} field(s) but {got} were supplied")
}

pub fn pattern_arity(variant: &str, want: usize, got: usize) -> String {
    format!("variant `{variant}` has {want} field(s), but pattern binds {got}")
}

pub fn unreachable_arm() -> String {
    "match arm is unreachable because an earlier arm already covers it".into()
}

pub fn pattern_mismatch(ty: &str) -> String {
    format!("pattern cannot match value of type `{ty}`")
}

pub fn bad_scrutinee(ty: &str) -> String {
    format!("a `match` value must be an enum, `int`, `String`, or `boolean`, found `{ty}`")
}

pub fn non_exhaustive(missing: &str) -> String {
    format!("non-exhaustive `match`: missing {missing}")
}

pub fn help_non_exhaustive() -> String {
    "add arms for the missing cases or a `_` wildcard arm to cover remaining values".into()
}

pub fn bad_payload_type(ty: &str) -> String {
    format!("enum variant field cannot have type `{ty}`")
}

pub fn recursive_shared(name: &str) -> String {
    format!("enum `{name}` cannot recursively contain itself through an array")
}

pub fn recursive_enum(name: &str) -> String {
    format!("first variant of enum `{name}` cannot recursively contain itself because it is used as the default value")
}

pub fn command_bad_param(name: &str, param: &str, ty: &str) -> String {
    format!("command `{name}` has parameter `{param}` of unsupported type `{ty}`; command parameters must be `int`, `double`, `boolean`, or `String`")
}

pub fn arg_missing(param: &str, name: &str) -> String {
    format!("missing argument `{param}` in call to command `{name}`")
}

pub fn arg_unknown(arg: &str, name: &str) -> String {
    format!("command `{name}` has no parameter named `{arg}`")
}

pub fn arg_type(param: &str, name: &str, want: &str, got: &str) -> String {
    format!("invalid argument `{param}` for command `{name}`: expected `{want}`, got {got}")
}

pub fn too_many_shots(shots: u64, max: u64) -> String {
    format!("requested {shots} shots, exceeding the app limit of {max} shots per call")
}

pub fn bad_app_config(reason: &str) -> String {
    format!("invalid `[app]` section in `qxide.toml`: {reason}")
}

pub fn std_size_range(width: i64, height: i64) -> String {
    format!("invalid window size {width}x{height} in `std.app.setSize`: each side must be between 200 and 8192 pixels")
}

pub fn type_args_count(ty: &str, want: usize, got: usize) -> String {
    format!("type `{ty}` takes {want} type argument(s) but {got} were supplied")
}

pub fn needs_type_args(ty: &str) -> String {
    format!("missing type arguments for generic type `{ty}`")
}

pub fn help_needs_type_args(ty: &str) -> String {
    format!("specify type arguments in angle brackets, as in `{ty}<int>`, or declare the variable with `var` to infer them")
}

pub fn bad_type_arg(ty: &str) -> String {
    format!("type argument `{ty}` must be a classical value type")
}

pub fn cannot_infer(ty: &str) -> String {
    format!("cannot infer type arguments for `{ty}`")
}

/// A type argument for an example where none is known: the error of a `Result` and the key of a
/// `Map` are most often text.
pub fn example_arg(ty: &str, i: usize) -> &'static str {
    match (ty, i) {
        ("Result", 1) | ("Map", 0) => "String",
        _ => "int",
    }
}

pub fn help_cannot_infer(example: &str) -> String {
    format!("specify the type arguments explicitly, as in `{example}`, or declare the variable with its full type")
}

pub fn unused_type_param(param: &str, name: &str) -> String {
    format!("type parameter `{param}` of function `{name}` does not appear in any parameter type and cannot be inferred")
}

pub fn type_param_op(ty: &str) -> String {
    format!("operation not supported on type parameter `{ty}`; values can only be moved")
}

pub fn instantiation_limit(limit: usize) -> String {
    format!("exceeded the limit of {limit} generic instantiations; check for infinitely recursive generic calls")
}

pub fn try_operand(ty: &str) -> String {
    format!("cannot use `?` on a value of type `{ty}`; `?` requires a `Result` or `Option` value")
}

pub fn try_return(operand: &str, ret: &str) -> String {
    format!("cannot use `?` on `{operand}` in a function returning `{ret}`")
}

pub fn note_try_returns_here() -> String {
    "function may return early here".into()
}

pub fn try_parse_needs_result(method: &str) -> String {
    format!("cannot use `String` method `{method}` because user-defined `Result` does not match built-in `Result<T, E>`")
}

pub fn type_too_large(limit: usize) -> String {
    format!("exceeded the generic type nesting limit of {limit}; check for infinitely recursive generic calls")
}

pub fn not_an_interface(ty: &str) -> String {
    format!("type `{ty}` is not an interface")
}

pub fn missing_iface_method(ty: &str, iface: &str, method: &str) -> String {
    format!("type `{ty}` does not implement method `{method}` required by interface `{iface}`")
}

pub fn iface_method_mismatch(method: &str, iface: &str, want: &str) -> String {
    format!("method `{method}` does not match its declaration in interface `{iface}`, which expects `{want}`")
}

pub fn bound_not_satisfied(arg: &str, bound: &str, param: &str) -> String {
    format!("type `{arg}` does not implement `{bound}`, required by type parameter `{param}`")
}

pub fn no_default(ty: &str) -> String {
    format!("cannot create an array of `{ty}` with a length because the element type has no default value")
}

pub fn help_no_default() -> String {
    "list the elements in an array initializer with braces instead".into()
}

// ---- `--experimental value-semantics` (src/lang/values.rs, docs/design/memory-model.md) ----

pub fn vs_borrowed_write(name: &str) -> String {
    format!("cannot change borrowed parameter `{name}`")
}

pub fn vs_help_borrowed_write(name: &str) -> String {
    format!("a parameter is read-only unless it is `inout` (the change reaches the caller) or `consume` (`{name}` becomes the function's own value)")
}

pub fn vs_help_mutating() -> String {
    "a method reads `this` unless it is declared `inout`, as in `inout void reset() { ... }`".into()
}

pub fn vs_fix_mutating() -> String {
    "declare the method `inout`".into()
}

pub fn vs_view_write(name: &str) -> String {
    format!("cannot change `{name}`, a read-only view of a value kept elsewhere")
}

pub fn vs_help_foreach_write() -> String {
    "the variable of `for x in xs` reads each element; to change elements, loop over the indices: `for i in 0..len(xs) { xs[i] = ...; }`".into()
}

pub fn vs_help_bound_write() -> String {
    "a `match` binding reads the payload; copy it into a variable with `.copy()` to change it"
        .into()
}

pub fn vs_fix_param(word: &str, name: &str) -> String {
    format!("declare `{name}` with `{word}`")
}

pub fn vs_use_after_move(name: &str) -> String {
    format!("use of moved value `{name}`")
}

pub fn vs_note_moved_here() -> String {
    "value moved here".into()
}

pub fn vs_fix_copy(what: &str) -> String {
    format!("pass a copy: `{what}.copy()`")
}

pub fn vs_move_borrowed(name: &str) -> String {
    format!("cannot move `{name}`: it is borrowed, not owned by this function")
}

pub fn vs_copy_required(ty: &str) -> String {
    format!("keeping this `{ty}` needs `.copy()`: the value stays where it is")
}

pub fn vs_moved_in_loop(name: &str) -> String {
    format!("`{name}` is moved inside a loop, so the next iteration would find it gone")
}

pub fn vs_overlapping_inout(name: &str) -> String {
    format!("`{name}` is passed to an `inout` parameter and again in the same call")
}

pub fn vs_inout_unmarked() -> String {
    "this argument is passed to an `inout` parameter: write `inout` before it".into()
}

pub fn vs_fix_share(a: &str, b: &str) -> String {
    format!("share one value: make `{a}` and `{b}` `Shared<...>` handles")
}

pub fn vs_fix_add_inout() -> String {
    "add `inout`".into()
}

pub fn vs_inout_extra() -> String {
    "`inout` here, but the parameter is not `inout`".into()
}

pub fn vs_fix_remove(word: &str) -> String {
    format!("remove `{word}`")
}

pub fn vs_inout_place() -> String {
    "an `inout` argument must be a variable, a field or an element".into()
}

pub fn vs_inout_not_argument() -> String {
    "`inout` marks only the argument of an `inout` parameter".into()
}

pub fn vs_inout_qubit(ty: &str) -> String {
    format!("a `{ty}` parameter does not need `inout`: gates already change the caller's qubits")
}

pub fn vs_inout_qubit_arg() -> String {
    "qubit arguments are never marked `inout`".into()
}

pub fn vs_inout_consume() -> String {
    "a parameter is either `inout` or `consume`, not both".into()
}

pub fn vs_iface_inout() -> String {
    "interface methods cannot have `inout` parameters yet".into()
}

pub fn vs_iface_mutating(method: &str, iface: &str) -> String {
    format!("an `inout` method cannot implement `{method}` of interface `{iface}` yet")
}

pub fn vs_cannot_copy(ty: &str, inner: &str) -> String {
    if ty == inner {
        format!("`.copy()` cannot copy a `{ty}` yet")
    } else {
        format!("`.copy()` cannot copy a `{ty}` yet: it holds a `{inner}`")
    }
}

pub fn vs_copy_changed(name: &str, src: &str) -> String {
    format!("`{name}` is a copy of `{src}`, so this change does not reach `{src}`")
}

pub fn vs_note_copied_here() -> String {
    "copied here".into()
}

pub fn vs_help_copy_changed(name: &str, src: &str) -> String {
    format!("with value semantics a small struct is copied; change `{src}` directly, or write the copy back with `{src} = {name};`")
}

pub fn vs_inout_short_circuit() -> String {
    "this `inout` argument is prepared before the statement runs, so it cannot be on the right of `&&` or `||`; call the function in its own statement".into()
}

pub fn vs_inout_final(name: &str) -> String {
    format!("`{name}` is `final`, so it cannot be passed to an `inout` parameter")
}

pub fn vs_help_copy_by_hand() -> String {
    "`.copy()` cannot copy this value yet; `match` on it and copy the parts you keep".into()
}

pub fn copy_changed(n: &str, of: &str) -> String {
    format!("this changes only `{n}`, a copy: `{of}` stays as it was")
}

pub fn copy_of_argument(n: &str) -> String {
    format!("this changes only `{n}`, a copy: the value the caller passed stays as it was")
}

pub fn copied_away(n: &str, to: &str) -> String {
    format!("this changes only `{n}`: the copy that went into `{to}` stays as it was")
}

pub fn copy_not_changed(what: &str, n: &str) -> String {
    format!("this changes `{what}` but not `{n}`, a copy that is used later")
}

pub fn copy_dropped(of: &str) -> String {
    format!("this changes a copy that is then dropped: `{of}` gives a copy of a stored struct")
}

pub fn note_copied(param: bool) -> String {
    if param {
        "a `struct` argument is copied".into()
    } else {
        "copied here".into()
    }
}

pub fn help_copy_only(back: Option<String>) -> String {
    let back = back.map_or(String::new(), |b| format!(", or put it back with `{b}`"));
    format!("a `struct` of the 2026 edition is a value; to share one as in Java, declare it as a `class`{back}")
}

pub fn help_copy_dropped() -> String {
    "a `struct` of the 2026 edition is a value; keep it in a variable and store it again, or declare it as a `class` to share it as in Java".into()
}

pub fn bits_beside_equality() -> String {
    "`&`, `|` and `^` next to `==` or `!=` need parentheses on `boolean`".into()
}

pub fn help_bits_beside_equality() -> String {
    "they bind tighter than `==` here and looser in Java; write `(a == b) & c` for what Java reads, or `a == (b & c)`".into()
}

pub fn unclear_default(ty: &str, method: &str, a: &str, b: &str) -> String {
    format!("`{ty}` has the method `{method}` from both `{a}` and `{b}`")
}

pub fn help_unclear_default(method: &str) -> String {
    format!("write `{method}` in it to choose what it does")
}

pub fn help_default_method() -> String {
    "a method with a body in an interface begins with `default`: `default int size() { ... }`"
        .into()
}

pub fn binding_in_choice(name: &str) -> String {
    format!("a pattern with `|` cannot give a value the name `{name}`; write `_`")
}

pub fn help_pattern_variable(name: &str) -> String {
    format!("`{name}` is a variable here; a pattern can only name a constant, so compare with `if`")
}

pub fn help_pattern_constant(name: &str) -> String {
    format!("a name in a pattern is a constant of the same type, such as `final int {name} = 1;`")
}

pub fn help_generic_override() -> String {
    "a method with type parameters cannot replace another or be replaced; give it a name of its own"
        .into()
}

pub fn stack_full() -> String {
    "the calls in progress use up the stack".into()
}
