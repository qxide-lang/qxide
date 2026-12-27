// `qxide fix`.

use super::*;

// `qxide fix --classes FILE [--dry-run]`.
pub(crate) fn fix_command(args: &[String]) -> ExitCode {
    let (mut path, mut dry, mut classes) = (None, false, false);
    for arg in args {
        match arg.as_str() {
            "--dry-run" => dry = true,
            "--classes" => classes = true,
            p if path.is_none() && !p.starts_with('-') => path = Some(p.to_string()),
            _ => {
                eprintln!("qxide: unexpected argument `{arg}` for `fix`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(path) = path else {
        eprintln!("qxide: command `fix` requires a .qx file path");
        eprint!("{}", usage());
        return ExitCode::from(2);
    };
    if !classes {
        eprintln!("qxide: `fix` needs `--classes`: run `qxide fix --classes {path}`");
        return ExitCode::from(2);
    }
    fix_classes(&path, dry)
}

// `qxide fix --classes FILE`: a file moved to the 2026 edition whose structs were shared, which is
// what a `class` is there.
fn fix_classes(path: &str, dry: bool) -> ExitCode {
    let src = match read_source(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (name, text) = (path.to_string(), src.clone());
    let Some(done) = on_lang_stack(move || lang::to_classes(&name, &text)) else {
        return ExitCode::from(101);
    };
    let (out, left) = match done {
        Ok(done) => done,
        Err(e) => {
            eprint!("{}", e.0);
            return ExitCode::from(1);
        }
    };
    if dry {
        print!("{out}");
    } else if out != src {
        if let Err(e) = std::fs::write(path, &out) {
            eprintln!("qxide: failed to write `{path}`: {e}");
            return ExitCode::from(1);
        }
    }
    for line in &left {
        eprintln!(
            "{path}:{line}: change this array by hand: its default value cannot be written here"
        );
    }
    ExitCode::from(u8::from(!left.is_empty()))
}
