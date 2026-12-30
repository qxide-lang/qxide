// `qxide explain`.

use super::*;

pub(crate) fn explain_command(args: &[String]) -> ExitCode {
    match args {
        [code] => match lang::explain(code) {
            Some(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("qxide: unknown error code `{code}` (codes look like `Q0302`)");
                ExitCode::from(2)
            }
        },
        [] => {
            eprintln!("qxide: command `explain` requires an error code (e.g. `Q0302`)");
            eprint!("{}", usage());
            ExitCode::from(2)
        }
        [_, extra, ..] => {
            eprintln!("qxide: unexpected argument `{extra}` for `explain`");
            ExitCode::from(2)
        }
    }
}
