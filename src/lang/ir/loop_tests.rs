// Random loops over arrays whose indices end at, or one past, the ends of the array. A model in
// this file works out what each program prints and whether it fails, and every engine must agree
// with it, not only with the others (`ranges`).
//
//   QXIDE_STRESS_SEED=5000 QXIDE_STRESS_CASES=2000 \
//       cargo test --features jit --bin qxide random_loops -- --ignored --nocapture

use super::super::edition_tests::run;
use super::super::Engine;
use super::random_tests::{setting, Rng};

// An `int` index: the variable of the loop, a number, or the parameter `n`.
enum E {
    Var,
    Num(i32),
    N,
    Op(char, Box<E>, Box<E>),
}

impl E {
    fn new(r: &mut Rng, deep: usize) -> E {
        match r.below(if deep == 0 { 5 } else { 9 }) {
            0..=2 => E::Var,
            3 => E::Num([0, 1, 2, 3, -1, 7, 1_000_000_007][r.below(7)]),
            4 => E::N,
            k => {
                let (a, b) = (E::new(r, deep - 1), E::new(r, deep - 1));
                E::Op(['+', '-', '*', '+'][k - 5], Box::new(a), Box::new(b))
            }
        }
    }

    fn at(&self, q: i32, n: i32) -> i32 {
        match self {
            E::Var => q,
            E::Num(c) => *c,
            E::N => n,
            E::Op(op, a, b) => {
                let (a, b) = (a.at(q, n), b.at(q, n));
                match op {
                    '+' => a.wrapping_add(b),
                    '-' => a.wrapping_sub(b),
                    _ => a.wrapping_mul(b),
                }
            }
        }
    }

    fn text(&self) -> String {
        match self {
            E::Var => "q".into(),
            E::Num(c) if *c < 0 => format!("({c})"),
            E::Num(c) => c.to_string(),
            E::N => "n".into(),
            E::Op(op, a, b) => format!("({} {op} {})", a.text(), b.text()),
        }
    }
}

// What stands before the accesses in the body, and when it acts.
#[derive(Clone, Copy, PartialEq)]
enum Extra {
    None,
    Continue(i32),
    Break(i32),
    Return(i32),
    // `n += 1` after them.
    Grow,
}

struct Case {
    from: i32,
    to: i32,
    n: i32,
    extra: Extra,
    // Read from `a`, written to `b`; each with what is added to it and the length of the array.
    read: (E, i32, i32),
    write: (E, i32, i32),
}

impl Case {
    fn new(r: &mut Rng) -> Case {
        let from = [0, 0, 1, -3, 5, 2_147_483_600, -2_147_483_648][r.below(7)];
        let to = from + [0, 1, 2, 3, 8, 13, 30][r.below(7)];
        let n = [1, 2, 5, 10, -4, 65_536][r.below(6)];
        let k = from + r.below(12) as i32;
        let extra = match r.below(9) {
            0 => Extra::Continue(k),
            1 => Extra::Break(k),
            2 => Extra::Return(k),
            3 => Extra::Grow,
            _ => Extra::None,
        };
        let mut fit = || {
            let e = E::new(r, 3);
            // The numbers it takes, as if no access failed.
            let (mut lo, mut hi, mut m) = (i32::MAX, i32::MIN, n);
            for q in from..to {
                match extra {
                    Extra::Continue(k) if q == k => continue,
                    Extra::Break(k) | Extra::Return(k) if q == k => break,
                    _ => {}
                }
                (lo, hi) = (lo.min(e.at(q, m)), hi.max(e.at(q, m)));
                m += i32::from(extra == Extra::Grow);
            }
            if lo > hi {
                (lo, hi) = (0, 0);
            }
            let off: i32 = [0, 0, 0, 0, 0, 0, -1, 1][r.below(8)];
            let len = i64::from(hi) - i64::from(lo) + 1;
            (e, off.wrapping_sub(lo), len.min(300) as i32)
        };
        let (read, write) = (fit(), fit());
        Case {
            from,
            to,
            n,
            extra,
            read,
            write,
        }
    }

    fn source(&self) -> String {
        let extra = match self.extra {
            Extra::Continue(k) => format!("if q == {k} {{ continue; }} "),
            Extra::Break(k) => format!("if q == {k} {{ break; }} "),
            Extra::Return(k) => format!("if q == {k} {{ return s; }} "),
            _ => String::new(),
        };
        let grow = if self.extra == Extra::Grow {
            " n += 1;"
        } else {
            ""
        };
        let place = |(e, plus, _): &(E, i32, i32)| format!("{} + ({plus})", e.text());
        format!(
            "int f(int[] a, int[] b, int from, int to, int n) {{
    int s = 1;
    for q in from..to {{ {extra}s = s * 31 + a[{}]; b[{}] += s;{grow} }}
    return s + 1;
}}
void main() {{
    int[] a = new int[{}];
    int[] b = new int[{}];
    for i in 0..len(a) {{ a[i] = i * 7 + 3; }}
    println(\"{{}}\", f(a, b, {}, {}, {}));
    int t = 0;
    for i in 0..len(b) {{ t = t * 17 + b[i]; }}
    println(\"<{{}}>\", t);
}}",
            place(&self.read),
            place(&self.write),
            self.read.2,
            self.write.2,
            self.from,
            self.to,
            self.n
        )
    }

    // What `main` prints; `None` if an access is outside its array.
    fn model(&self) -> Option<String> {
        let mut b = vec![0i32; self.write.2 as usize];
        let (mut s, mut n) = (1i32, self.n);
        let mut result = None;
        for q in self.from..self.to {
            match self.extra {
                Extra::Continue(k) if q == k => continue,
                Extra::Break(k) if q == k => break,
                Extra::Return(k) if q == k => {
                    result = Some(s);
                    break;
                }
                _ => {}
            }
            let place = |(e, plus, len): &(E, i32, i32)| {
                let i = e.at(q, n).wrapping_add(*plus);
                (0..*len).contains(&i).then_some(i)
            };
            let read = place(&self.read)?;
            s = s.wrapping_mul(31).wrapping_add(read * 7 + 3);
            let write = place(&self.write)? as usize;
            b[write] = b[write].wrapping_add(s);
            n += i32::from(self.extra == Extra::Grow);
        }
        let result = result.unwrap_or(s.wrapping_add(1));
        let t = b
            .iter()
            .fold(0i32, |t, x| t.wrapping_mul(17).wrapping_add(*x));
        // `run` shows the text as a Rust string.
        Some(format!("\"{result}\\n<{t}>\\n\""))
    }
}

// Runs `cases` programs; how many fail, and how many have a loop that is made twice.
fn check(first: u64, cases: u64) -> (usize, usize) {
    let (mut failed, mut twice) = (0, 0);
    for seed in first..first + cases {
        let case = Case::new(&mut Rng::new(seed));
        let src = case.source();
        let out = run(&src);
        match case.model() {
            Some(want) => assert!(
                out.contains(&want),
                "seed {seed}: want {want}\n{out}\n{src}"
            ),
            None => {
                failed += 1;
                assert!(out.contains("Q0403"), "seed {seed}: no Q0403\n{out}\n{src}");
            }
        }
        let p = super::super::features::with_edition(true, || super::super::front(&src));
        let m = super::build(&p.unwrap());
        let f = &m.funcs[m.index["f"] as usize];
        twice += usize::from(super::ranges::split(f).is_some());
    }
    (failed, twice)
}

#[test]
fn loops_over_arrays_do_what_a_model_says() {
    let (failed, twice) = check(0, 300);
    // Both kinds of both.
    assert!((60..=240).contains(&failed), "{failed} failed");
    assert!((60..=290).contains(&twice), "{twice} made twice");
}

// In the first edition an `int` has 64 bits, and arithmetic that leaves them is an error.
#[test]
fn loops_of_the_first_edition_fail_where_they_did() {
    for (body, last, code) in [
        ("a[i] = i;", 10, "Q0403"),
        ("a[9 - i] = i;", 10, "Q0403"),
        ("a[i * 4611686018427387904 * 2] = i;", 1, "Q0401"),
        (
            "a[9223372036854775807 + i - 9223372036854775807] = i;",
            1,
            "Q0401",
        ),
    ] {
        // The first `last` iterations are fine, and the next one fails.
        let src = |to: i64| {
            format!("void main() {{ int[] a = new int[10]; for i in 0..{to} {{ {body} }} println(\"end\"); }}")
        };
        let on = super::super::edition_tests::on;
        let want = on(Engine::Ast, &src(40));
        assert!(want.contains(code), "{body}: {want}");
        assert!(on(Engine::Ast, &src(last)).contains("end"), "{body}");
        for e in [Engine::Ir, Engine::Jit] {
            assert_eq!(on(e, &src(40)), want, "{body}");
            assert_eq!(on(e, &src(last)), on(Engine::Ast, &src(last)), "{body}");
        }
    }
}

#[test]
#[ignore = "takes minutes; see the top of this file"]
fn random_loops_over_arrays_do_what_a_model_says() {
    let first = setting("QXIDE_STRESS_SEED", 1000);
    let cases = setting("QXIDE_STRESS_CASES", 1000);
    let (failed, twice) = check(first, cases);
    println!("{cases} from {first}: {failed} failed, {twice} with a loop made twice");
}
