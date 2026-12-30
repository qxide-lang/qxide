// `qxide doc`.

use super::*;

// `qxide doc [FILE|DIR]`: the Markdown reference of each file (src/lang/doc.rs) on stdout, in
// path order; exit code 1 when a file cannot be read or parsed.
pub(crate) fn doc_command(args: &[String]) -> ExitCode {
    let mut target = None;
    for arg in args {
        match arg.as_str() {
            p if target.is_none() && !p.starts_with('-') => target = Some(p.to_string()),
            _ => return unexpected_argument(arg, "doc"),
        }
    }
    let files = match qx_files(target.as_deref(), "src") {
        Ok(f) => f,
        Err(e) => {
            eprint!("{e}");
            if !e.ends_with('\n') {
                eprintln!();
            }
            return ExitCode::from(1);
        }
    };
    let mut ok = true;
    let mut first = true;
    for path in &files {
        let name = path.display().to_string();
        let doc = std::fs::read_to_string(path)
            .map_err(|e| read_failed(&name, &e))
            .and_then(|src| {
                lang::features::with_edition(file_edition(path), || {
                    lang::doc::markdown(&name, &src).map_err(|f| f.0)
                })
            });
        match doc {
            Ok(text) => {
                if !first {
                    println!();
                }
                first = false;
                print!("{text}");
            }
            Err(e) => {
                ok = false;
                eprint!("{e}");
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
