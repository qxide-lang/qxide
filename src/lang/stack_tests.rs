// Deep recursion: `MAX_CALL_DEPTH` calls on a thread that says how large its stack is, an error
// before the stack ends, and the old limit on any other thread. `run` compares the engines, with
// their steps.

use super::edition_tests::{on, run};
#[cfg(feature = "jit")]
use super::features;
use super::{stack, Engine, STACK_SIZE};

fn on_own_stack(size: usize, f: impl FnOnce() + Send + 'static) {
    let worker = std::thread::Builder::new().stack_size(size);
    let run = move || {
        stack::own(size);
        f();
    };
    worker.spawn(run).unwrap().join().unwrap();
}

fn down(n: usize) -> String {
    format!(
        "int down(int n) {{ if n == 0 {{ return 0; }} return 1 + down(n - 1); }}
void main() {{ println(\"<{{}}>\", down({n})); }}"
    )
}

#[test]
fn calls_nest_ten_thousand_deep() {
    // Half of the stack, since frames differ between systems.
    on_own_stack(STACK_SIZE / 2, || {
        // `main` is a call too, and so is `down(0)`.
        assert!(run(&down(9_998)).contains("<9998>"));
        let out = run(&down(9_999));
        assert!(out.contains("Q0405"), "{out}");
        assert!(out.contains("limit of 10000"), "{out}");
    });
}

#[test]
fn deep_calls_of_every_kind_give_what_is_worked_out() {
    let src = "struct P { int a; double b; }
class Node {
    int v; Node? next;
    int sum() { Node? n = this.next; if n == null { return this.v; } return this.v + n.sum(); }
}
interface Step { int go(Step s, int n); }
class One implements Step {
    int k;
    int go(Step s, int n) { if n == 0 { return this.k; } return this.k + s.go(s, n - 1); }
}
Node chain(int n) { if n == 0 { return new Node(0, null); } return new Node(n, chain(n - 1)); }
int a(P p, int n) { p.a += 1; if n == 0 { return p.a; } return b(p, n - 1); }
int b(P p, int n) { return c(p, new int[]{n, n + 1}); }
int c(P p, int[] xs) { P q = p; q.b += 0.5; return a(q, xs[1] - 1); }
void main() {
    println(\"<{}>\", chain(3000).sum());
    println(\"<{}>\", a(new P(5, 1.0), 3000));
    Step s = new One(2);
    println(\"<{}>\", s.go(s, 9000));
}";
    on_own_stack(STACK_SIZE, move || {
        let out = run(src);
        // 0 + 1 + .. + 3000; `a` adds 1 to `p.a` 3001 times; `go` runs 9001 times.
        for want in ["<4501500>", "<3006>", "<18002>"] {
            assert!(out.contains(want), "{want}: {out}");
        }
    });
}

#[test]
fn a_small_stack_ends_in_an_error() {
    // Many levels in each call, which only the tree-walking interpreter keeps on the stack.
    let deep = format!("{}down(n - 1){}", "(1 + ".repeat(60), ")".repeat(60));
    let src = down(9000).replace("1 + down(n - 1)", &deep);
    for engine in [Engine::Ast, Engine::Ir, Engine::Jit] {
        let src = src.clone();
        on_own_stack(33 << 20, move || {
            let out = on(engine, &src);
            if engine == Engine::Ast {
                assert!(out.contains("Q0405"), "{out}");
                assert!(out.contains("use up the stack"), "{out}");
            } else {
                let stopped = out.contains("Q0405") && out.contains("use up the stack");
                assert!(stopped || out.contains("<540000>"), "{engine:?}: {out}");
            }
        });
    }
}

// Structs in the frame of a native function take room there without a register for each word.
#[test]
#[cfg(feature = "jit")]
fn native_code_with_structs_in_its_frame_looks_at_the_stack() {
    let w = |k: usize| format!("W w{k} = new W(a); s += w{k}.a.p + n;");
    let src = format!(
        "struct A {{ long p; long q; long r; long s; long t; long u; long v; long w; }}
struct W {{ A a; }}
long f(A a, int n) {{ long s = 0L; if n == 0 {{ return s; }} {} return s - s + 1L + f(a, n - 1); }}
void main() {{ println(\"<{{}}>\", f(new A(1L, 2L, 3L, 4L, 5L, 6L, 7L, 8L), 9000)); }}",
        (0..6).map(w).collect::<String>()
    );
    let small = src.clone();
    // Room for a part of the calls only.
    on_own_stack(33 << 20, move || {
        let out = features::with_edition(true, || on(Engine::Jit, &small));
        assert!(out.contains("use up the stack"), "{out}");
    });
    on_own_stack(STACK_SIZE, move || {
        let out = run(&src);
        assert!(out.contains("<9000>"), "{out}");
    });
}

#[test]
fn other_threads_stop_at_two_hundred_calls() {
    assert!(run(&down(198)).contains("<198>"));
    let out = run(&down(199));
    assert!(out.contains("Q0405"), "{out}");
    assert!(out.contains("limit of 200"), "{out}");
}
