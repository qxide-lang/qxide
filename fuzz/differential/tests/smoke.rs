// A few seeds of the comparison, so that `cargo test` notices when the harness or an engine breaks.

use qxide_differential::model::{eval, Known, Program, Stop};
use qxide_differential::{gen, run, shrink, Outcome, ENGINES};

fn on_big_stack(f: fn()) {
    let t = std::thread::Builder::new().stack_size(256 << 20).spawn(f);
    t.expect("thread").join().expect("no failure");
}

#[test]
fn engines_and_model_agree() {
    on_big_stack(|| {
        let known = Known {
            late_index: true,
            unchecked_bits: true,
        };
        let mut compared = 0;
        for seed in 0..120 {
            let p = gen::program(seed);
            let want = match eval(&p, known) {
                Err(Stop::Skip(_)) => continue,
                w => w,
            };
            let src = p.source();
            let base = run("ast", &src);
            for e in ENGINES {
                assert_eq!(run(e, &src), base, "seed {seed} {e}\n{src}");
            }
            match (&want, &base) {
                (Ok(w), Outcome::Output(o)) => assert_eq!(w, o, "seed {seed}\n{src}"),
                (Err(Stop::Code(c)), o) => assert_eq!(o.code(), Some(*c), "seed {seed}\n{src}"),
                _ => panic!("seed {seed}: want {want:?}, got {base:?}\n{src}"),
            }
            compared += 1;
        }
        assert!(compared > 90, "{compared}");
    });
}

#[test]
fn a_seed_always_makes_the_same_program() {
    on_big_stack(|| assert_eq!(gen::program(7).source(), gen::program(7).source()));
}

// Shrinking keeps the failure and removes what does not matter for it.
#[test]
fn shrinking_keeps_the_failure() {
    on_big_stack(|| {
        let stops = |p: &Program| {
            eval(p, Known::default()) == Err(Stop::Code("Q0402"))
                && run("ast", &p.source()).code() == Some("Q0402")
        };
        let mut seeds = (0..5000).map(gen::program);
        let p = seeds.find(|p| stops(p)).expect("a division by zero");
        let before = p.source().len();
        let small = shrink::shrink(p, stops, 20_000);
        assert!(stops(&small));
        assert!(small.source().len() * 2 < before, "{}", small.source());
    });
}
