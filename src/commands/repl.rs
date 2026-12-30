// `qxide repl`.

use super::*;

pub(crate) fn repl_command(args: &[String]) -> ExitCode {
    let (mut seed, mut engine) = (None, None);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let parsed = match flag.as_str() {
            "--seed" => parse_count(flag, rest.next(), 0).map(|n| seed = Some(n)),
            "--engine" => {
                parse_engine(flag, rest.next().map(String::as_str)).map(|e| engine = Some(e))
            }
            _ => {
                eprintln!("qxide: unexpected argument `{flag}` for `repl`");
                Err(ExitCode::from(2))
            }
        };
        if let Err(code) = parsed {
            return code;
        }
    }
    let engine = match engine.map_or_else(default_engine, Ok) {
        Ok(e) => e,
        Err(code) => return code,
    };
    let (seed, announce) = seed.map_or_else(|| (random_seed(), true), |s| (s, false));
    let code = on_lang_stack(move || {
        lang::set_engine(engine);
        use std::io::IsTerminal;
        let stdin = std::io::stdin();
        let interactive = stdin.is_terminal();
        let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
        lang::repl::run(
            stdin.lock(),
            &mut out,
            &mut err,
            seed,
            announce,
            interactive,
        )
    });
    ExitCode::from(code.unwrap_or(101))
}
