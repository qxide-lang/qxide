// `qxide test`.

use super::*;

// `qxide test [FILE|DIR] [--filter TEXT] [--engine E] [--allow fs]`: runs every test function
// (`void testName()`) and reports each one; exit code 1 when any test or file fails.
pub(crate) fn test_command(args: &[String]) -> ExitCode {
    let (mut target, mut filter, mut engine) = (None, String::new(), None);
    let (mut allow_fs, mut allow_ffi) = (false, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let parsed = match arg.as_str() {
            "--filter" => parse_value(arg, rest.next()).map(|v| filter = v),
            "--engine" => {
                parse_engine(arg, rest.next().map(String::as_str)).map(|e| engine = Some(e))
            }
            "--allow" => parse_allow(rest.next(), &mut allow_fs, &mut allow_ffi),
            p if target.is_none() && !p.starts_with('-') => {
                target = Some(p.to_string());
                Ok(())
            }
            _ => Err(unexpected_argument(arg, "test")),
        };
        if let Err(code) = parsed {
            return code;
        }
    }
    let engine = match engine.map_or_else(default_engine, Ok) {
        Ok(e) => e,
        Err(code) => return code,
    };
    let files = match qx_files(target.as_deref(), "tests") {
        Ok(f) => f,
        Err(e) => {
            eprint!("{e}");
            if !e.ends_with('\n') {
                eprintln!();
            }
            return ExitCode::from(1);
        }
    };
    let worker = std::thread::Builder::new()
        .stack_size(LANG_STACK)
        .spawn(move || {
            lang::stack::own(LANG_STACK);
            lang::set_engine(engine);
            let (mut passed, mut failed) = (0usize, 0usize);
            let mut failures = String::new();
            for path in &files {
                let name = path.display().to_string();
                let src = match std::fs::read_to_string(path) {
                    Ok(s) => s,
                    Err(e) => {
                        failures.push_str(&read_failed(&name, &e));
                        failed += 1;
                        continue;
                    }
                };
                let project = match pkg::project::for_entry(path) {
                    Ok(p) => p,
                    Err(e) => {
                        failures.push_str(&e.render());
                        failed += 1;
                        continue;
                    }
                };
                let input = lang::Input {
                    name: &name,
                    src: &src,
                    project: project.as_ref(),
                    read: &lang::read_file,
                    perms: lang::stdlib::Permissions::cli(allow_fs).with_ffi(allow_ffi),
                };
                let mut host = lang::cli_host(project_data_dir(path));
                host.ffi.enabled = allow_ffi;
                match lang::test_input(&input, &filter, &mut host, &lang::Limits::CLI) {
                    Ok(outcomes) => {
                        for t in outcomes {
                            let status = if t.result.is_ok() { "ok" } else { "FAILED" };
                            println!("test {name}::{} ... {status}", t.name);
                            match t.result {
                                Ok(()) => passed += 1,
                                Err(d) => {
                                    failed += 1;
                                    failures
                                        .push_str(&format!("---- {name}::{} ----\n{d}", t.name));
                                }
                            }
                        }
                    }
                    Err(lang::Failure(d)) => {
                        println!("test {name} ... FAILED");
                        failed += 1;
                        failures.push_str(&format!("---- {name} ----\n{d}"));
                    }
                }
                eprint!("{}", lang::take_warnings());
            }
            if !failures.is_empty() {
                println!("\nfailures:\n{failures}");
            }
            let result = if failed == 0 { "ok" } else { "FAILED" };
            println!("\ntest result: {result}. {passed} passed; {failed} failed");
            failed == 0
        });
    match worker.map(|h| h.join()) {
        Ok(Ok(true)) => ExitCode::SUCCESS,
        Ok(Ok(false)) => ExitCode::from(1),
        _ => ExitCode::from(101),
    }
}
