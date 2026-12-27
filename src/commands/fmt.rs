// `qxide fmt`.

use super::*;

pub(crate) fn fmt_command(args: &[String]) -> ExitCode {
    let (mut path, mut check) = (None, false);
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            p if path.is_none() && !p.starts_with('-') => path = Some(p.to_string()),
            _ => {
                eprintln!("qxide: unexpected argument `{arg}` for `fmt`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(path) = path else {
        eprintln!("qxide: command `fmt` requires a .qx file path");
        eprint!("{}", usage());
        return ExitCode::from(2);
    };
    let src = match read_source(&path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (name, text) = (path.clone(), src.clone());
    let formatted = match on_lang_stack(move || {
        lang::features::with_edition(file_edition(Path::new(&name)), || {
            lang::format(&name, &text)
        })
    }) {
        Some(Ok(out)) => out,
        Some(Err(lang::Failure(diags))) => {
            eprint!("{diags}");
            return ExitCode::from(1);
        }
        None => return ExitCode::from(101),
    };
    if formatted == src {
        return ExitCode::SUCCESS;
    }
    if check {
        eprintln!("qxide: `{path}` is not formatted; run `qxide fmt {path}` to format it");
        return ExitCode::from(1);
    }
    if let Err(e) = std::fs::write(&path, formatted) {
        eprintln!("qxide: failed to write `{path}`: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
