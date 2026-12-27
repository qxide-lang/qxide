// `qxide new`.

use super::*;

const TEMPLATE_MAIN: &str = include_str!("../template/main.qx");
pub(crate) const TEMPLATE_README: &str = include_str!("../template/README.md");

// Templates are checked out with CRLF on some Windows setups; projects are always written with LF.
pub(crate) fn lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

// A valid package name (`[a-z][a-z0-9-]*`, see `pkg::valid_name`) for a project folder name:
// other characters become single hyphens, and a name that cannot start with a letter gets `app`.
pub(crate) fn package_name(folder: &str) -> String {
    let mut name = String::new();
    for c in folder.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let mut name = match name.trim_end_matches('-') {
        "" => "app".to_string(),
        // `std` is reserved for the standard library.
        "std" => "std-app".to_string(),
        n if n.starts_with(|c: char| c.is_ascii_digit()) => format!("app-{n}"),
        n => n.to_string(),
    };
    name.truncate(64);
    let name = name.trim_end_matches('-').to_string();
    debug_assert!(pkg::valid_name(&name), "{name}");
    name
}

pub(crate) fn new_command(args: &[String]) -> ExitCode {
    if let Some(flag) = args.iter().find(|a| a.starts_with('-')) {
        eprintln!("qxide: unexpected argument `{flag}` for `new`");
        return ExitCode::from(2);
    }
    let [dir] = args else {
        match args.get(1) {
            Some(extra) => eprintln!("qxide: unexpected argument `{extra}` for `new`"),
            None => {
                eprintln!("qxide: command `new` requires a project name");
                eprint!("{}", usage());
            }
        }
        return ExitCode::from(2);
    };
    let root = Path::new(dir);
    let Some(name) = root.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        eprintln!("qxide: cannot determine a project name from `{dir}`");
        return ExitCode::from(2);
    };
    if root.exists() {
        eprintln!("qxide: destination `{dir}` already exists");
        return ExitCode::from(1);
    }
    // `create_dir`, not `create_dir_all`: it also fails if the folder appeared in the meantime.
    if let Err(e) = std::fs::create_dir(root) {
        eprintln!("qxide: failed to create directory `{dir}`: {e}");
        return ExitCode::from(1);
    }
    let (major, minor) = VERSION.split_once('.').map_or((VERSION, "0"), |(a, rest)| {
        (a, rest.split('.').next().unwrap_or("0"))
    });
    let manifest = format!(
        "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nqxide = \">={major}.{minor}\"\n\n[dependencies]\n",
        package_name(&name)
    );
    let files = [
        ("qxide.toml", manifest),
        ("src/main.qx", lf(TEMPLATE_MAIN)),
        ("README.md", lf(TEMPLATE_README).replace("{name}", &name)),
        (".gitignore", "target/\n".to_string()),
    ];
    let written = std::fs::create_dir(root.join("src")).and_then(|()| {
        files
            .iter()
            .try_for_each(|(file, text)| std::fs::write(root.join(file), text))
    });
    if let Err(e) = written {
        // Everything in `root` was created just now, so removing it loses nothing of the user's.
        let _ = std::fs::remove_dir_all(root);
        eprintln!("qxide: failed to create directory `{dir}`: {e}");
        return ExitCode::from(1);
    }
    let main = root.join("src").join("main.qx");
    let main = main.display();
    print!("Created project `{name}` in `{dir}` with `qxide.toml`, `src/main.qx`, `README.md`, and `.gitignore`\nNext:\n  qxide run {main}\n  qxide fmt {main}\n");
    ExitCode::SUCCESS
}
