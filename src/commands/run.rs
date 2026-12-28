// `qxide run`, `qxide check` and `qxide qasm`, which share their flags and set-up.

use super::*;

// Runs one `.qx` command: `run`, `check` or `qasm`.
pub(crate) fn lang_command(cmd: &str, args: &[String]) -> ExitCode {
    if cmd == "run" {
        term::enable_ansi();
    }
    // Flags may come before or after the file (`run --shots 9 a.qx` or `run a.qx --shots 9`).
    let (mut shots, mut seed, mut file, mut allow_fs) = (1, None, None, false);
    let mut allow_ffi = false;
    let mut engine = None;
    // `--trusted`: `Limits::TRUSTED` instead of `Limits::CLI`. A command-line flag only.
    let mut trusted = false;
    // `run --no-budget`: no step budget (`Limits::without_budget`).
    let mut no_budget = false;
    // `qasm --optimize`: print the circuit after `Circuit::optimize`.
    let mut optimize = false;
    // `run --backend PROVIDER:DEVICE` (src/qpu): a quantum computer service instead of the simulator.
    let (mut backend, mut dry_run, mut yes) = (None, false, false);
    let (mut max_seconds, mut device_config) = (None, None);
    // `run f.qx -- a b`: everything after `--` goes to `main(String[] args)`.
    let mut program_args = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let parsed = match (cmd, arg.as_str()) {
            ("run" | "qasm", "--") => {
                program_args.extend(rest.by_ref().cloned());
                Ok(())
            }
            ("run" | "qasm", "--engine") => {
                parse_engine(arg, rest.next().map(String::as_str)).map(|e| engine = Some(e))
            }
            ("run" | "qasm", "--trusted") => {
                trusted = true;
                Ok(())
            }
            ("run", "--no-budget") => {
                no_budget = true;
                Ok(())
            }
            ("qasm", "--optimize") => {
                optimize = true;
                Ok(())
            }
            ("run", "--shots") => parse_count(arg, rest.next(), 1).map(|n| shots = n),
            ("run", "--seed") => parse_count(arg, rest.next(), 0).map(|n| seed = Some(n)),
            ("run" | "check", "--allow") => parse_allow(rest.next(), &mut allow_fs, &mut allow_ffi),
            ("run", "--backend") => parse_value(arg, rest.next()).map(|v| backend = Some(v)),
            ("run", "--dry-run") => {
                dry_run = true;
                Ok(())
            }
            ("run", "--yes") => {
                yes = true;
                Ok(())
            }
            ("run", "--max-seconds") => {
                parse_count(arg, rest.next(), 1).map(|n| max_seconds = Some(n))
            }
            ("run", "--device-config") => {
                parse_value(arg, rest.next()).map(|v| device_config = Some(v))
            }
            (_, p) if file.is_none() && !p.starts_with('-') => {
                file = Some(p.to_string());
                Ok(())
            }
            _ => {
                eprintln!("qxide: unexpected argument `{arg}` for `{cmd}`");
                Err(ExitCode::from(2))
            }
        };
        if let Err(code) = parsed {
            return code;
        }
    }
    let checked = qpu::check_flags(
        backend.is_some(),
        dry_run,
        yes,
        max_seconds,
        device_config.is_some(),
        seed.is_some(),
        allow_fs || allow_ffi,
    )
    .and_then(|()| {
        backend
            .as_deref()
            .map_or(Ok(()), |b| qpu::provider(b).map(drop))
    });
    if let Err(e) = checked {
        eprintln!("qxide: {e}");
        return ExitCode::from(2);
    }
    let settings = qpu::Settings {
        dry_run,
        yes,
        max_seconds: max_seconds.unwrap_or(qpu::DEFAULT_MAX_SECONDS),
        device_config,
    };
    let engine = match engine.map_or_else(default_engine, Ok) {
        Ok(e) => e,
        Err(code) => return code,
    };
    // Without a file, use `src/main.qx` of the project around the current directory.
    let path = match file {
        Some(p) => p,
        None => match pkg::project::default_entry() {
            Ok(p) => p.display().to_string(),
            Err(_) => {
                eprintln!("qxide: command `{cmd}` requires a .qx file path");
                eprint!("{}", usage());
                return ExitCode::from(2);
            }
        },
    };
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("qxide: failed to read `{path}`: {e}");
            return ExitCode::from(1);
        }
    };
    // `qxide qasm circuit.qasm` reads the circuit and writes it in Qxide's own form.
    if cmd == "qasm" && path.ends_with(".qasm") {
        return match qxide::Circuit::from_qasm(&src) {
            Ok(mut circuit) => {
                if optimize {
                    circuit = circuit.optimize();
                }
                print!("{}", circuit.to_qasm());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("qxide: {path}:{e}");
                ExitCode::from(1)
            }
        };
    }
    // Inside a project (a `qxide.toml` above the file), imports resolve to its locked packages.
    let project = match pkg::project::for_entry(std::path::Path::new(&path)) {
        Ok(p) => p,
        Err(e) => {
            eprint!("{}", e.render());
            return ExitCode::from(1);
        }
    };
    let (seed, announce) = seed.map_or_else(|| (random_seed(), true), |s| (s, false));
    let cmd = cmd.to_string();
    // `std.fs` paths of `qxide run --allow fs` live in `data/` next to `qxide.toml` (or here).
    let data_root = project_data_dir(std::path::Path::new(&path));
    // `qxide check` of an app's modules uses the app's `[app] permissions`.
    let app_perms = match cmd.as_str() {
        "check" => app::permissions_for(std::path::Path::new(&path)),
        _ => None,
    };
    let worker = std::thread::Builder::new()
        .stack_size(LANG_STACK)
        .spawn(move || {
            lang::stack::own(LANG_STACK);
            lang::set_engine(engine);
            let limits = if trusted {
                lang::Limits::TRUSTED
            } else {
                lang::Limits::CLI
            };
            let limits = if no_budget {
                limits.without_budget()
            } else {
                limits
            };
            let input = lang::Input {
                name: &path,
                src: &src,
                project: project.as_ref(),
                read: &lang::read_file,
                perms: app_perms.unwrap_or_else(|| {
                    lang::stdlib::Permissions::cli(allow_fs).with_ffi(allow_ffi)
                }),
            };
            let result = match cmd.as_str() {
                "check" => lang::check_input(&input).map(|()| {
                    let mut line = format!("{path}: ok");
                    line.push('\n');
                    (line, false, 0)
                }),
                "qasm" => {
                    let mut out = lang::qasm_input_with(&input, &limits, program_args)?;
                    if optimize {
                        out = qxide::Circuit::from_qasm(&out)
                            .map_err(|e| lang::Failure(format!("qxide: internal error: {e}\n")))?
                            .optimize()
                            .to_qasm();
                    }
                    Ok((out, false, 0))
                }
                _ if backend.is_some() => {
                    let spec = backend.as_deref().unwrap_or_default();
                    let exported = lang::export_input(&input, program_args)?;
                    qpu::provider(spec)
                        .and_then(|p| {
                            qpu::run(&exported, &*p, shots, &settings, &mut qpu::TerminalUi)
                        })
                        .map(|out| (out, false, 0))
                        .map_err(|e| lang::Failure(format!("qxide: {e}\n")))
                }
                _ => {
                    let mut host = lang::cli_host(data_root);
                    host.args = program_args;
                    host.ffi.enabled = allow_ffi;
                    lang::run_input_report_with(&input, shots, seed, limits, &mut host)
                        .map(|r| (r.text, r.simulated, r.exit_code))
                }
            };
            eprint!("{}", lang::take_warnings());
            if result.is_err() && cmd == "run" && backend.is_none() && shots == 1 {
                print!("{}", lang::take_unfinished());
            }
            result
        });
    match worker.map(|h| h.join()) {
        Ok(Ok(Ok((out, simulated, code)))) => {
            // Only a run whose output depended on the random seed needs it to be reproducible.
            if simulated && announce {
                eprint!("{}", lang::seed_note(seed));
            }
            print!("{out}");
            ExitCode::from(code)
        }
        Ok(Ok(Err(lang::Failure(diags)))) => {
            eprint!("{diags}");
            ExitCode::from(1)
        }
        // The worker only fails if the interpreter itself panicked; the panic message is already on stderr.
        _ => ExitCode::from(101),
    }
}
