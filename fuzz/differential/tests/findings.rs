// Smallest programs for the mistakes the review of 2026-12-23 found. Each test says what should
// happen; remove `ignore` with the fix. Run them with `cargo test --test findings -- --ignored`.

use qxide_differential::{run, Outcome, ENGINES};

fn everywhere(src: &str) -> Outcome {
    let first = run(ENGINES[0], src);
    for e in ENGINES {
        assert_eq!(run(e, src), first, "{e}");
    }
    first
}

// `check::match_stmt` keeps what an arm learned about `p` for the arms after it and for the code
// after the `match`.
#[test]
#[ignore = "null checks leak out of match arms"]
fn an_arm_does_not_prove_a_variable_for_others() {
    let head = "class P { int x; } enum K { A, B }\n";
    for body in [
        "match k { A => { p = new P(1); } B => { } } return p.x;",
        "match k { A => { p = new P(1); } B => { return p.x; } } return 0;",
    ] {
        let src = format!(
            "{head}int f(K k) {{ P? p = null; {body} }}\nvoid main() {{ println(\"{{}}\", f(K.B)); }}"
        );
        assert_eq!(everywhere(&src).code(), Some("Q0236"), "{body}");
    }
}

// `e.pos.x = v` takes the struct in `e.pos` first; when `v` replaces it, the store goes to the
// old one and is lost.
#[test]
#[ignore = "stores into a replaced value struct are lost"]
fn a_store_reaches_the_field_after_its_value_ran() {
    let src = "struct V { int x; int y; }
class E { V pos;
    int reset() { this.pos = new V(50, 60); return 7; }
    int set() { this.pos.x = this.reset(); return this.pos.x; }
    int add() { this.pos.x += this.reset(); return this.pos.x; } }
int swap(V[] a) { a[0] = new V(50, 60); return 7; }
int elem() { V[] a = new V[1]; a[0].x = swap(a); return a[0].x; }
void main() { println(\"{} {} {}\", new E(new V(1, 2)).set(), new E(new V(1, 2)).add(), elem()); }";
    assert_eq!(everywhere(src), Outcome::Output("7 8 7\n".into()));
}

// `x <<= 1` on a `byte` variable is `Q0401` in `checked`; on an element or field it is cut off.
#[test]
#[ignore = "checked shifts and bit operations into elements and fields are not checked"]
fn checked_covers_bit_operations_into_elements() {
    let main = "void main() { byte[] a = {100}; println(\"{}\", f(a, new P(100))); }";
    for store in ["a[0] <<= 1;", "a[0] ^= 1000;", "p.b <<= 1;", "p.b |= 1000;"] {
        let src = format!(
            "class P {{ byte b; }}\nint f(byte[] a, P p) {{ checked {{ {store} }} return a[0] + p.b; }}\n{main}"
        );
        assert_eq!(everywhere(&src).code(), Some("Q0401"), "{store}");
    }
}

// JLS 15.26.2: `a[i]` is read before `v` runs, so its error comes first.
#[test]
#[ignore = "a[i] op= v evaluates v before it checks i"]
fn a_compound_store_checks_its_index_first() {
    let src = "int f(int[] a, int i, int z) { a[i] += 1 / z; return 0; }
void main() { int[] a = {1}; println(\"{}\", f(a, 5, 0)); }";
    assert_eq!(everywhere(src).code(), Some("Q0403"));
}

// Java allows a statement to start with `new`; the parser reads it as a type.
#[test]
#[ignore = "a statement cannot start with new"]
fn a_statement_can_start_with_new() {
    let src = "class P { int x; int f() { return this.x; } }\nvoid main() { new P(1).f(); }";
    assert_eq!(everywhere(src), Outcome::Output(String::new()));
}

// `numbers::lower` folds `-` of an integer literal in 64 bits, and the parser already made
// `-2147483648` a literal: the result is no `int`. Found by seeds 489 and 1056.
#[test]
#[ignore = "-(-2147483648) is 2147483648"]
fn negating_the_smallest_int_literal_wraps() {
    let src = "int wrapped() { return -(-2147483648); }
boolean negative() { return -(-2147483648) < 0; }
void main() { println(\"{} {}\", wrapped(), negative()); }";
    assert_eq!(
        everywhere(src),
        Outcome::Output("-2147483648 true\n".into())
    );
    let src =
        "int f() { checked { return -(-2147483648); } } void main() { println(\"{}\", f()); }";
    assert_eq!(everywhere(src).code(), Some("Q0401"));
}
