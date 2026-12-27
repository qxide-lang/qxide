//! `qxide-differential`: see README.md.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};

use qxide_differential::model::{eval, Known, Program, Stop};
use qxide_differential::{gen, run, shrink, Outcome, ENGINES};

const USAGE: &str = "usage: qxide-differential [--seed N] [--count N] [--jobs N] [--wasm FILE] [--known] [--out DIR] [--print]
  --seed N    first seed (default 1); a seed always makes the same program
  --count N   how many seeds (default 2000)
  --jobs N    worker processes, at most 4 (default 1)
  --wasm FILE also run the wasm build of this crate (needs node)
  --known     report the known differences too (README.md)
  --out DIR   where smaller failing programs go (default target/differential)
  --print     print the program of --seed and what each engine makes of it";

#[derive(Clone)]
struct Options {
    seed: u64,
    count: u64,
    jobs: u64,
    step: u64,
    wasm: Option<String>,
    known: bool,
    out: PathBuf,
    print: bool,
    worker: bool,
    exec: Option<String>,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        seed: 1,
        count: 2000,
        jobs: 1,
        step: 1,
        wasm: None,
        known: false,
        out: "target/differential".into(),
        print: false,
        worker: false,
        exec: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(format!("{a} needs a value"));
        let number = |s: String| s.parse::<u64>().map_err(|e| format!("{s}: {e}"));
        match a.as_str() {
            "--seed" => o.seed = number(value()?)?,
            "--count" => o.count = number(value()?)?,
            "--jobs" => o.jobs = number(value()?)?.clamp(1, 4),
            "--step" => o.step = number(value()?)?,
            "--wasm" => o.wasm = Some(value()?),
            "--known" => o.known = true,
            "--out" => o.out = value()?.into(),
            "--print" => o.print = true,
            "--worker" => o.worker = true,
            "--exec" => o.exec = Some(value()?),
            _ => return Err(format!("unknown option {a}")),
        }
    }
    Ok(o)
}

// `run`, with a panic (a `dual` mismatch, a broken invariant) as an outcome.
fn run_caught(engine: &str, src: &str) -> Outcome {
    std::panic::catch_unwind(|| run(engine, src)).unwrap_or_else(|e| {
        let text = e.downcast_ref::<String>().cloned();
        let text = text.or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()));
        Outcome::Panic(text.unwrap_or_default())
    })
}

struct Wasm {
    child: Child,
    to: ChildStdin,
    from: ChildStdout,
}

impl Wasm {
    fn start(file: &str) -> Result<Wasm, String> {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/wasm.mjs");
        let mut child = Command::new("node")
            .args([script, file])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("node: {e}"))?;
        let (to, from) = (child.stdin.take(), child.stdout.take());
        let (Some(to), Some(from)) = (to, from) else {
            return Err("node: no pipes".into());
        };
        Ok(Wasm { child, to, from })
    }

    fn run(&mut self, engine: u8, src: &str) -> Result<String, std::io::Error> {
        let mut m = vec![engine];
        m.extend_from_slice(&(src.len() as u32).to_le_bytes());
        m.extend_from_slice(src.as_bytes());
        self.to.write_all(&m)?;
        self.to.flush()?;
        let mut n = [0; 4];
        self.from.read_exact(&mut n)?;
        let mut out = vec![0; u32::from_le_bytes(n) as usize];
        self.from.read_exact(&mut out)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

impl Drop for Wasm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Clone)]
enum Found {
    Same { stopped: bool },
    Skipped,
    // The kind of failure, which shrinking keeps, and what was seen.
    Fail(String, String),
}

struct Checker {
    known: bool,
    wasm: Option<Wasm>,
}

// Codes a running program can stop with here; others mean that the checker refused it.
const RUNTIME: [&str; 4] = ["Q0401", "Q0402", "Q0403", "Q0424"];

impl Checker {
    fn check(&mut self, p: &Program) -> Found {
        let known = Known {
            late_index: !self.known,
            unchecked_bits: !self.known,
        };
        let want = match eval(p, known) {
            Err(Stop::Skip(_)) => return Found::Skipped,
            w => w,
        };
        let src = p.source();
        let base = run_caught(ENGINES[0], &src);
        if let Outcome::Panic(m) = &base {
            return Found::Fail("panic ast".into(), m.clone());
        }
        // Too long for the engines' step limit, which the model does not count.
        if base.code() == Some("Q0413") {
            return Found::Skipped;
        }
        if let Some(c) = base.code().filter(|c| !RUNTIME.contains(c)) {
            return Found::Fail(format!("rejected {c}"), base.text());
        }
        for e in &ENGINES[1..] {
            let got = run_caught(e, &src);
            if got != base {
                let text = format!("--- ast\n{}--- {e}\n{}", base.text(), got.text());
                return Found::Fail(format!("engine {e}"), text);
            }
        }
        // Steps, circuits and host calls as well.
        if let Outcome::Panic(m) = run_caught("dual", &src) {
            return Found::Fail("dual".into(), m);
        }
        if let Some(w) = &mut self.wasm {
            for (k, e) in ["ast", "ir"].iter().enumerate() {
                let got = w.run(k as u8, &src).unwrap_or_else(|e| e.to_string());
                if got != base.text() {
                    let text = format!("--- native\n{}--- wasm {e}\n{got}", base.text());
                    return Found::Fail(format!("wasm {e}"), text);
                }
            }
        }
        let same = match (&want, &base) {
            (Ok(w), Outcome::Output(o)) => w == o,
            (Err(Stop::Code(c)), o) => o.code() == Some(c),
            _ => false,
        };
        if !same {
            let want = match want {
                Ok(s) => s,
                Err(s) => format!("{s:?}\n"),
            };
            let text = format!("--- expected\n{want}--- engines\n{}", base.text());
            return Found::Fail("model".into(), text);
        }
        Found::Same {
            stopped: want.is_err(),
        }
    }
}

fn save(o: &Options, seed: u64, kind: &str, p: &Program, note: &str) {
    let _ = std::fs::create_dir_all(&o.out);
    let name = format!("{seed}-{}", kind.replace(' ', "-"));
    let head = format!("// seed {seed}: {kind}\n// --edition 2026 --experimental classes\n");
    let _ = std::fs::write(o.out.join(format!("{name}.qx")), head + &p.source());
    let _ = std::fs::write(o.out.join(format!("{name}.txt")), note);
}

// Tells the parent each seed before it runs, so that the parent knows which one crashed.
fn worker(o: &Options) -> Result<(), String> {
    let wasm = o.wasm.as_deref().map(Wasm::start).transpose()?;
    let mut c = Checker {
        known: o.known,
        wasm,
    };
    let mut seed = o.seed;
    while seed < o.seed + o.count {
        println!("seed {seed}");
        let p = gen::program(seed);
        match c.check(&p) {
            Found::Same { stopped } => println!("{}", if stopped { "stopped" } else { "same" }),
            Found::Skipped => println!("skipped"),
            Found::Fail(kind, _) => {
                let small = shrink::shrink(
                    p,
                    |q| matches!(c.check(q), Found::Fail(k, _) if k == kind),
                    4000,
                );
                if let Found::Fail(_, note) = c.check(&small) {
                    save(o, seed, &kind, &small, &note);
                }
                println!("fail {kind}");
            }
        }
        seed += o.step;
    }
    Ok(())
}

fn exe() -> Command {
    Command::new(std::env::current_exe().expect("own path"))
}

// Whether `p` still ends the process on some engine.
fn crashes(p: &Program) -> bool {
    if matches!(eval(p, Known::default()), Err(Stop::Skip(_))) {
        return false;
    }
    ENGINES.iter().any(|e| {
        let mut child = match exe()
            .args(["--exec", e])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(p.source().as_bytes());
        }
        child.wait().is_ok_and(|s| !s.success())
    })
}

#[derive(Default)]
struct Totals {
    same: u64,
    stopped: u64,
    skipped: u64,
    fails: std::collections::BTreeMap<String, Vec<u64>>,
}

// One worker process after another over every `jobs`-th seed; a crash costs only its seed.
fn supervise(o: &Options, k: u64) -> Totals {
    let mut t = Totals::default();
    let end = o.seed + o.count;
    let mut from = o.seed + k;
    while from < end {
        let mut cmd = exe();
        cmd.args(["--worker", "--seed", &from.to_string()]);
        cmd.args(["--count", &(end - from).to_string()]);
        cmd.args(["--step", &o.jobs.to_string(), "--out"])
            .arg(&o.out);
        if o.known {
            cmd.arg("--known");
        }
        if let Some(w) = &o.wasm {
            cmd.args(["--wasm", w]);
        }
        let mut child = cmd.stdout(Stdio::piped()).spawn().expect("worker starts");
        let mut last = None;
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                match line.split_once(' ') {
                    Some(("seed", n)) => last = n.parse::<u64>().ok(),
                    Some(("fail", kind)) => {
                        let seed = last.take().unwrap_or_default();
                        println!("seed {seed}: {kind}");
                        t.fails.entry(kind.into()).or_default().push(seed);
                    }
                    _ => {
                        last = None;
                        match line.as_str() {
                            "same" => t.same += 1,
                            "stopped" => t.stopped += 1,
                            _ => t.skipped += 1,
                        }
                    }
                }
            }
        }
        let status = child.wait();
        let Some(seed) = last else {
            if !status.is_ok_and(|s| s.success()) {
                t.fails.entry("worker did not start".into()).or_default();
            }
            break;
        };
        println!("seed {seed}: crash ({status:?})");
        let small = shrink::shrink(gen::program(seed), crashes, 1500);
        save(o, seed, "crash", &small, &format!("{status:?}\n"));
        t.fails.entry("crash".into()).or_default().push(seed);
        from = seed + o.jobs;
    }
    t
}

fn real_main() -> Result<ExitCode, String> {
    let o = options().map_err(|e| format!("{e}\n{USAGE}"))?;
    if let Some(engine) = &o.exec {
        let mut src = String::new();
        let read = std::io::stdin().read_to_string(&mut src);
        read.map_err(|e| e.to_string())?;
        println!("{}", run_caught(engine, &src).text());
        return Ok(ExitCode::SUCCESS);
    }
    if o.print {
        let p = gen::program(o.seed);
        println!("{}\n// model: {:?}", p.source(), eval(&p, Known::default()));
        for e in ENGINES {
            println!("// {e}: {:?}", run_caught(e, &p.source()));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if o.worker {
        worker(&o)?;
        return Ok(ExitCode::SUCCESS);
    }
    let handles: Vec<_> = (0..o.jobs)
        .map(|k| {
            let o = o.clone();
            std::thread::spawn(move || supervise(&o, k))
        })
        .collect();
    let mut all = Totals::default();
    for h in handles {
        let t = h.join().map_err(|_| "a supervisor thread failed")?;
        all.same += t.same;
        all.stopped += t.stopped;
        all.skipped += t.skipped;
        for (k, mut v) in t.fails {
            all.fails.entry(k).or_default().append(&mut v);
        }
    }
    println!(
        "{} programs agree ({} of them stop with an error), {} skipped",
        all.same + all.stopped,
        all.stopped,
        all.skipped
    );
    for (k, v) in &all.fails {
        let some: Vec<String> = v.iter().take(8).map(u64::to_string).collect();
        println!("{k}: {} (seeds {})", v.len(), some.join(", "));
    }
    Ok(ExitCode::from(u8::from(!all.fails.is_empty())))
}

fn main() -> ExitCode {
    // The deepest programs need the CLI's stack.
    std::panic::set_hook(Box::new(|_| {}));
    let main = std::thread::Builder::new().stack_size(256 << 20);
    let done = main.spawn(real_main).map(|h| h.join());
    match done {
        Ok(Ok(Ok(code))) => code,
        Ok(Ok(Err(e))) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
        _ => ExitCode::from(101),
    }
}
