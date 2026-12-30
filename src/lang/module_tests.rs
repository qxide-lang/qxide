// Multi-file programs: `import`, `public`, cycles, and linearity across module boundaries.
// Files live in memory; assertions use error codes, file names and line:column.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::*;

// Package `app` (the entry package) depends on `bell_utils` and `other`.
const BELL_LIB: &str = "\
public void prepare(Qubit a, Qubit b) {
    h(a);
    cx(a, b);
}

public Bit read(consume Qubit q) {
    return measure(q);
}

public void flip(Qubit q) {
    helper(q);
}

void helper(Qubit q) {
    x(q);
}
";

struct Files(HashMap<PathBuf, String>);

impl Files {
    fn new(files: &[(&str, &str)]) -> Self {
        Self(
            files
                .iter()
                .map(|(p, s)| (PathBuf::from(p), s.to_string()))
                .collect(),
        )
    }

    fn read(&self, p: &Path) -> std::io::Result<String> {
        self.0
            .get(p)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
}

fn project(entry_module: Option<Vec<String>>) -> Project {
    let root = |name: &str, deps: Vec<usize>| PackageRoot {
        name: name.into(),
        src_dir: PathBuf::from(name).join("src"),
        deps,
        modern: false,
    };
    Project {
        packages: vec![
            root("app", vec![1, 2]),
            root("bell_utils", vec![]),
            root("other", vec![]),
        ],
        entry_package: 0,
        entry_module,
    }
}

fn path(p: &str) -> String {
    p.split('/').collect::<PathBuf>().display().to_string()
}

/// (code, file, line, column) of every error, or empty when the program checks.
fn errs(entry: &str, files: &[(&str, &str)]) -> Vec<(&'static str, String, usize, usize)> {
    errs_in(entry, files, None)
}

fn errs_in(
    entry: &str,
    files: &[(&str, &str)],
    entry_module: Option<Vec<String>>,
) -> Vec<(&'static str, String, usize, usize)> {
    let files = Files::new(files);
    let read = |p: &Path| files.read(p);
    let p = project(entry_module.clone());
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    let (map, result) = front_input(&input, entry_module.is_none());
    match result {
        Ok(_) => Vec::new(),
        Err(e) => e
            .iter()
            .map(|d| {
                let (l, c) = map.line_col(d.span.start);
                (
                    d.code.as_str(),
                    map.file_name(d.span.start).to_string(),
                    l,
                    c,
                )
            })
            .collect(),
    }
}

fn run_files(entry: &str, files: &[(&str, &str)], shots: u64) -> Result<String, String> {
    run_editions(entry, files, shots, [false; 3])
}

// `run_files` with the packages `app`, `bell_utils` and `other` in the 2026 edition or not.
fn run_editions(
    entry: &str,
    files: &[(&str, &str)],
    shots: u64,
    modern: [bool; 3],
) -> Result<String, String> {
    let files = Files::new(files);
    let read = |p: &Path| files.read(p);
    let mut p = project(None);
    for (pkg, on) in p.packages.iter_mut().zip(modern) {
        pkg.modern = on;
    }
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    run_input(&input, shots, 0, &mut super::cli_host("data".into())).map_err(|Failure(d)| d)
}

fn bell_files() -> Vec<(&'static str, &'static str)> {
    vec![("bell_utils/src/lib.qx", BELL_LIB)]
}

#[test]
fn imported_functions_run_like_local_ones() {
    let entry = "\
import bell_utils.prepare;
import bell_utils.read;

void main() {
    Qubit a = qubit();
    Qubit b = qubit();
    prepare(a, b);
    Bit ma = read(a);
    Bit mb = measure(b);
    println(\"{}{}\", ma, mb);
}
";
    let out = run_files(entry, &bell_files(), 200).unwrap();
    // Only correlated outcomes: the Bell pair was prepared by the imported function.
    for line in out.lines().filter(|l| l.starts_with('[')) {
        assert!(
            line.starts_with("[0, 0]") || line.starts_with("[1, 1]"),
            "{out}"
        );
    }
    // Same circuit as the single-file program.
    let inline = "\
void main() {
    Qubit a = qubit();
    Qubit b = qubit();
    h(a);
    cx(a, b);
    Bit ma = measure(a);
    Bit mb = measure(b);
    println(\"{}{}\", ma, mb);
}
";
    let files = Files::new(&bell_files());
    let read = |p: &Path| files.read(p);
    let p = project(None);
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    assert_eq!(
        qasm_input(&input).unwrap_or_else(|Failure(d)| panic!("{d}")),
        qasm("t.qx", inline).unwrap_or_else(|Failure(d)| panic!("{d}"))
    );
}

#[test]
fn wildcard_imports_bring_in_public_functions_only() {
    let entry = "\
import bell_utils.*;

void main() {
    Qubit q = qubit();
    flip(q);
    helper(q);
    discard(q);
}
";
    // `helper` is private, so the wildcard does not import it: unknown function.
    assert_eq!(
        errs(entry, &bell_files()),
        vec![("Q0202", "main.qx".into(), 6, 5)]
    );
    let ok = entry.replace("    helper(q);\n", "");
    assert_eq!(errs(&ok, &bell_files()), vec![]);
}

#[test]
fn private_functions_cannot_be_imported() {
    let entry = "import bell_utils.helper;\nvoid main() {}\n";
    assert_eq!(
        errs(entry, &bell_files()),
        vec![("Q0504", "main.qx".into(), 1, 19)]
    );
    let files = Files::new(&bell_files());
    let read = |p: &Path| files.read(p);
    let p = project(None);
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    let Err(Failure(d)) = check_input(&input) else {
        panic!("expected Q0504")
    };
    // The note points at the private declaration in the other file, and help suggests `public`.
    let lib = path("bell_utils/src/lib.qx");
    assert!(
        d.contains(&format!("--> {lib}:14:6")) && d.contains("help: "),
        "{d}"
    );
}

#[test]
fn private_helpers_with_the_same_name_do_not_collide() {
    let other =
        "public void g(Qubit q) {\n    helper(q);\n}\nvoid helper(Qubit q) {\n    z(q);\n}\n";
    let entry = "\
import bell_utils.flip;
import other.g;

void helper() {}

void main() {
    Qubit q = qubit();
    flip(q);
    g(q);
    helper();
    discard(q);
}
";
    let mut files = bell_files();
    files.push(("other/src/lib.qx", other));
    let out = run_files(entry, &files, 1).unwrap();
    assert_eq!(out, "");
    let files = Files::new(&files);
    let read = |p: &Path| files.read(p);
    let p = project(None);
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    let qasm = qasm_input(&input).unwrap_or_else(|Failure(d)| panic!("{d}"));
    // `flip` reaches bell_utils' `helper` (x) and `g` reaches other's `helper` (z).
    assert!(
        qasm.contains("x q[0];") && qasm.contains("z q[0];"),
        "{qasm}"
    );
}

#[test]
fn import_errors_have_codes() {
    let main = |imports: &str| format!("{imports}\nvoid main() {{}}\n");
    let files = bell_files();
    assert_eq!(
        errs(&main("import nope.f;"), &files),
        vec![("Q0501", "main.qx".into(), 1, 8)]
    );
    assert_eq!(
        errs(&main("import bell_utils.gates.f;"), &files),
        vec![("Q0502", "main.qx".into(), 1, 1)]
    );
    assert_eq!(
        errs(&main("import bell_utils.nothing;"), &files),
        vec![("Q0503", "main.qx".into(), 1, 19)]
    );
    assert_eq!(
        errs(&main("import bell_utils;"), &files),
        vec![("Q0509", "main.qx".into(), 1, 1)]
    );
    assert_eq!(
        errs("void main() {}\nimport bell_utils.flip;\n", &files),
        vec![("Q0510", "main.qx".into(), 2, 1)]
    );
    // Clashes with a local function and between two imports.
    assert_eq!(
        errs(
            "import bell_utils.flip;\nvoid flip(Qubit q) {}\nvoid main() {}\n",
            &files
        ),
        vec![("Q0506", "main.qx".into(), 1, 19)]
    );
    let mut two = bell_files();
    two.push((
        "other/src/lib.qx",
        "public void flip(Qubit q) {\n    z(q);\n}\n",
    ));
    assert_eq!(
        errs(&main("import bell_utils.flip;\nimport other.flip;"), &two),
        vec![("Q0506", "main.qx".into(), 2, 14)]
    );
    // Two wildcards providing `flip`: only the call is ambiguous; an explicit import settles it.
    let wild = "import bell_utils.*;\nimport other.*;\nvoid main() {\n    Qubit q = qubit();\n    flip(q);\n    discard(q);\n}\n";
    assert_eq!(errs(wild, &two), vec![("Q0507", "main.qx".into(), 5, 5)]);
    let settled = wild.replace("import other.*;", "import other.*;\nimport other.flip;");
    assert_eq!(errs(&settled, &two), vec![]);
    // Importing the same function twice is harmless.
    assert_eq!(
        errs(
            &main("import bell_utils.flip;\nimport bell_utils.flip;"),
            &files
        ),
        vec![]
    );
}

#[test]
fn imports_need_a_project() {
    let src = "import bell_utils.flip;\nvoid main() {}\n";
    let (_, r) = front_input(&Input::file("t.qx", src), true);
    let codes: Vec<&str> = r.unwrap_err().iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["Q0508"]);
}

#[test]
fn import_cycles_are_rejected() {
    // main -> app.a -> app.b -> app.a
    let files = [
        ("app/src/a.qx", "import app.b.g;\npublic void f() {}\n"),
        ("app/src/b.qx", "import app.a.f;\npublic void g() {}\n"),
    ];
    let e = errs("import app.a.f;\nvoid main() {}\n", &files);
    assert_eq!(
        e,
        vec![("Q0505", path("app/src/b.qx"), 1, 1)],
        "the import closing the cycle is reported"
    );
    // A library that imports a module which imports the library back.
    let files = [
        ("app/src/lib.qx", "import app.a.f;\npublic void top() {}\n"),
        ("app/src/a.qx", "import app.top;\npublic void f() {}\n"),
    ];
    let e = errs_in(files[0].1, &files, Some(Vec::new()));
    assert_eq!(e, vec![("Q0505", path("app/src/a.qx"), 1, 1)]);
    // A module importing itself.
    let files = [("app/src/a.qx", "import app.a.f;\npublic void f() {}\n")];
    let e = errs("import app.a.f;\nvoid main() {}\n", &files);
    assert_eq!(e, vec![("Q0505", path("app/src/a.qx"), 1, 1)]);
}

#[test]
fn diamond_imports_are_not_cycles() {
    let files = [
        (
            "app/src/a.qx",
            "import app.c.h1;\npublic void f(Qubit q) {\n    h1(q);\n}\n",
        ),
        (
            "app/src/b.qx",
            "import app.c.h1;\npublic void g(Qubit q) {\n    h1(q);\n}\n",
        ),
        ("app/src/c.qx", "public void h1(Qubit q) {\n    h(q);\n}\n"),
    ];
    let entry = "import app.a.f;\nimport app.b.g;\nvoid main() {\n    Qubit q = qubit();\n    f(q);\n    g(q);\n    discard(q);\n}\n";
    assert_eq!(errs(entry, &files), vec![]);
}

#[test]
fn linearity_holds_across_modules() {
    let files = bell_files();
    // `read` takes ownership: using the qubit afterwards is a use after consume.
    let after = "import bell_utils.read;\nvoid main() {\n    Qubit q = qubit();\n    Bit m = read(q);\n    h(q);\n}\n";
    assert_eq!(errs(after, &files), vec![("Q0301", "main.qx".into(), 5, 7)]);
    // `prepare` only borrows: the caller still has to measure or discard.
    let leak = "import bell_utils.prepare;\nvoid main() {\n    Qubit a = qubit();\n    Qubit b = qubit();\n    prepare(a, b);\n    discard(a);\n}\n";
    assert_eq!(errs(leak, &files), vec![("Q0302", "main.qx".into(), 4, 11)]);
    // The same qubit twice into an imported two-qubit function.
    let dup = "import bell_utils.prepare;\nvoid main() {\n    Qubit a = qubit();\n    prepare(a, a);\n    discard(a);\n}\n";
    assert_eq!(errs(dup, &files), vec![("Q0303", "main.qx".into(), 4, 16)]);
    // A dependency that breaks the rules is reported in its own file.
    let bad = [(
        "bell_utils/src/lib.qx",
        "public void oops(Qubit q) {\n    discard(q);\n}\n",
    )];
    let entry = "import bell_utils.oops;\nvoid main() {\n    Qubit q = qubit();\n    oops(q);\n    discard(q);\n}\n";
    assert_eq!(
        errs(entry, &bad),
        vec![("Q0313", path("bell_utils/src/lib.qx"), 2, 13)]
    );
    // An imported function that measures cannot run inside an `if` on a measurement result.
    let cond = "import bell_utils.read;\nvoid main() {\n    Qubit a = qubit();\n    Bit m = measure(a);\n    Qubit t = qubit();\n    if m {\n        Bit r = read(t);\n    }\n    discard(t);\n}\n";
    let e = errs(cond, &files);
    assert!(e.iter().any(|x| x.0 == "Q0314"), "{e:?}");
}

#[test]
fn library_modules_need_no_main() {
    assert_eq!(
        errs_in(BELL_LIB, &[], Some(Vec::new())),
        vec![],
        "lib.qx checks without `main`"
    );
    // Syntax errors in imported files point into those files.
    let files = [("bell_utils/src/lib.qx", "public void f( {}\n")];
    let e = errs("import bell_utils.f;\nvoid main() {}\n", &files);
    assert_eq!(e, vec![("Q0105", path("bell_utils/src/lib.qx"), 1, 16)]);
}

// Struct names are unique across the program; a struct type is named only in its own file, but
// its values may cross files through `var`.
// A public generic function is instantiated by the module that calls it.
#[test]
fn generic_functions_across_modules() {
    let lib = "public <T> T pick(boolean c, T a, T b) {\n    if c {\n        return a;\n    }\n    return b;\n}\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.pick;\n\nvoid main() {\n    println(\"{} {}\", pick(true, 1, 2), pick(false, \"a\", \"b\"));\n}\n";
    assert_eq!(run_files(entry, &files, 1), Ok("1 b\n".to_string()));
}

#[test]
fn structs_across_modules() {
    let lib = "struct Pt {\n    int x;\n}\n\npublic int make(int n) {\n    Pt p = new Pt(n);\n    return p.x;\n}\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.make;\n\nvoid main() {\n    println(\"{}\", make(4));\n}\n";
    assert_eq!(run_files(entry, &files, 1), Ok("4\n".to_string()));
    // The same struct name in the entry module is a duplicate.
    let dup = "import bell_utils.make;\n\nstruct Pt {\n    int y;\n}\n\nvoid main() {\n    println(\"{}\", make(1));\n}\n";
    let e = errs(dup, &files);
    // (The dependency's own uses of its struct may then also be reported.)
    assert_eq!(e[0].0, "Q0205", "{e:?}");
    // Another file cannot name the type...
    let named = "import bell_utils.make;\n\nvoid main() {\n    Pt p = new Pt(1);\n}\n";
    assert_eq!(errs(named, &files)[0].0, "Q0108");
    // ...but receives its values through `var`.
    let lib2 = "struct Pt {\n    int x;\n}\n\npublic Pt make(int n) {\n    return new Pt(n);\n}\n";
    let via_var = "import bell_utils.make;\n\nvoid main() {\n    var p = make(5);\n    p.x += 1;\n    println(\"{}\", p.x);\n}\n";
    assert_eq!(
        run_files(via_var, &[("bell_utils/src/lib.qx", lib2)], 1),
        Ok("6\n".to_string())
    );
}

// A type's methods travel with its values: another file calls them on a value it receives
// through `var`, statically on a struct and dynamically on an interface value.
#[test]
fn methods_across_modules() {
    let lib = "interface Shape {\n    double area();\n}\n\nstruct Sq implements Shape {\n    double s;\n\n    double area() {\n        return helper(this.s);\n    }\n\n    void grow() {\n        this.s += 1;\n    }\n}\n\ndouble helper(double s) {\n    return s * s;\n}\n\npublic Sq square(double s) {\n    return new Sq(s);\n}\n\npublic Shape shape(double s) {\n    return new Sq(s);\n}\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.square;\nimport bell_utils.shape;\n\nvoid main() {\n    var a = square(2);\n    a.grow();\n    var b = shape(4);\n    println(\"{} {}\", a.area(), b.area());\n}\n";
    assert_eq!(run_files(entry, &files, 1), Ok("9.0 16.0\n".to_string()));
    // The interface name, like a struct name, belongs to its file.
    let named = "import bell_utils.shape;\n\nvoid main() {\n    Shape s = shape(1);\n}\n";
    assert_eq!(errs(named, &files)[0].0, "Q0108");
}

// The prelude's types work across modules: a dependency returns a `Result` the entry matches.
#[test]
fn prelude_types_across_modules() {
    let lib = "public Result<int, String> parse(String s) {\n    int v = s.tryParseInt()?;\n    return Result.Ok(v * 2);\n}\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.parse;\n\nvoid main() {\n    match parse(\"21\") {\n        Ok(v) => {\n            println(\"{}\", v);\n        }\n        Err(e) => {\n            println(\"{}\", e);\n        }\n    }\n}\n";
    assert_eq!(run_files(entry, &files, 1), Ok("42\n".to_string()));
}

#[test]
fn dependencies_may_only_import_std_log() {
    let lib =
        "import std.log;\nimport std.time;\n\npublic void note() {\n    log.info(\"x\");\n}\n";
    let entry = "import bell_utils.note;\nimport std.time;\n\nvoid main() {\n    note();\n}\n";
    let e = errs(entry, &[("bell_utils/src/lib.qx", lib)]);
    assert_eq!(e, vec![("Q0703", path("bell_utils/src/lib.qx"), 2, 1)]);
    let ok = "import std.log;\n\npublic void note() {\n    log.info(\"x\");\n}\n";
    assert_eq!(errs(entry, &[("bell_utils/src/lib.qx", ok)]), vec![]);
    // Nor may they reach the terminal or the environment.
    for module in ["io", "env"] {
        let lib = format!("import std.{module};\n\npublic void note() {{}}\n");
        let e = errs(entry, &[("bell_utils/src/lib.qx", &lib)]);
        assert_eq!(e, vec![("Q0703", path("bell_utils/src/lib.qx"), 1, 1)]);
    }
    // Pure modules have no effects, so dependencies may use them too.
    let math = "import std.math;\n\npublic void note() {\n    double d = math.sqrt(2.0);\n}\n";
    assert_eq!(errs(entry, &[("bell_utils/src/lib.qx", math)]), vec![]);
    // Nor may they load native code, whatever the entry program was granted: the error points at
    // the library name of the `extern` declaration.
    let native = "extern \"m\" double cos(double x);\n\npublic void note() {}\n";
    let e = errs(entry, &[("bell_utils/src/lib.qx", native)]);
    assert_eq!(e, vec![("Q0703", path("bell_utils/src/lib.qx"), 1, 8)]);
}

// Quick fixes with imports: a fix in the entry file is applied with the entry's own offsets, and
// an error inside an imported module is left alone (its fix would edit another file).
#[test]
fn fix_edits_only_the_entry_file() {
    super::features::set_value_semantics(true);
    let module = "public void zero(int[] a) {\n    a[0] = 0;\n}\n";
    let files = Files::new(&[("bell_utils/src/arr.qx", module)]);
    let read = |p: &Path| files.read(p);
    let p = project(None);
    let entry = "import bell_utils.arr.zero;\n\nvoid push(int[] a) {\n    a[0] = 1;\n}\n\nvoid main() {\n    int[] a = {5};\n    push(a);\n    println(\"{}\", a[0]);\n}\n";
    let input = Input {
        name: "main.qx",
        src: entry,
        project: Some(&p),
        read: &read,
        perms: super::stdlib::Permissions::cli(false),
    };
    let fixed = fix(&input);
    assert!(
        fixed.src.contains("void push(inout int[] a)") && fixed.src.contains("push(inout a)"),
        "{}",
        fixed.src
    );
    assert!(fixed.src.starts_with("import bell_utils.arr.zero;\n"));
    // The module's own error (`zero` changes a borrowed parameter) stays, unfixed.
    let remaining = fixed.remaining.expect("the module's error is left");
    assert!(
        remaining.contains("Q0320") && remaining.contains("arr.qx"),
        "{remaining}"
    );
    assert_eq!(fixed.applied.len(), 2, "{:?}", fixed.applied);
    super::features::set_value_semantics(false);
}

// B-07 (docs/security/BASELINE_FINDINGS.md): module paths that name a Windows device (`con`,
// `nul`, `COM1`) would open the device on older Windows and cannot be files on any Windows, so
// the linker refuses them before reading anything.
#[test]
fn device_names_are_not_module_names() {
    let files = [
        ("app/src/con.qx", "public void f() {}\n"),
        ("app/src/nul/x.qx", "public void f() {}\n"),
        ("app/src/COM1.qx", "public void f() {}\n"),
        ("app/src/console.qx", "public void f() {}\n"),
    ];
    for import in [
        "import app.con.f;",
        "import app.nul.x.f;",
        "import app.COM1.f;",
    ] {
        let e = errs(&format!("{import}\nvoid main() {{}}\n"), &files);
        assert_eq!(
            e.iter().map(|d| d.0).collect::<Vec<_>>(),
            ["Q0502"],
            "{import}: {e:?}"
        );
    }
    assert!(errs("import app.console.f;\nvoid main() {}\n", &files).is_empty());
}

// Each package keeps the number rules of its own edition, on every engine.
#[test]
fn packages_of_different_editions_call_each_other() {
    use super::engine::{self, Engine};
    let new = "\
struct Box { int n; float f; byte b; }
public int next(int n) { return n + 1; }
public long wide(long n) { return n + 1; }
public float half(float x) { return x / 2; }
public int[] ints(int n) { int[] a = new int[n]; for i in 0..n { a[i] = 2147483647; } return a; }
public Box box(int n) { return new Box(n, 0.1f, 7); }
public <T> T same(T x) { return x; }
interface Op { int at(int a); }
public Op adder(int n) { return a -> a + n; }
public int twice(Op f, int x) { return f.at(f.at(x)); }
";
    let old = "\
import other.next; import other.wide; import other.half; import other.ints; import other.box;
import other.same; import other.adder; import other.twice;
int sum(int[] a) { int t = 0; for x in a { t += x; } return t; }
void main() {
    int big = 2147483647;
    var a = next(big);
    println(\"{} {} {}\", next(5), a, a - 1);
    println(\"{} {}\", wide(9223372036854775807), half(3));
    println(\"{} {}\", half(0.1), half(big));
    println(\"{} {}\", ints(2)[1] + 1, ints(2)[0] * 2);
    var b = box(3);
    b.n = 9; b.f = 0.5; b.b = 100;
    println(\"{} {} {} {}\", b.n + big, b.f, b.b, same(big) + 1);
    int[] mine = {big, 1}; println(\"{}\", sum(mine));
    println(\"{} {}\", twice(adder(big), 1), adder(1).at(5) + big);
}
";
    let want = "\
6 -2147483648 -2147483649
-9223372036854775808 1.5
0.05000000074505806 1073741824.0
2147483648 4294967294
2147483656 0.5 100 2147483648
2147483648
-1 2147483653
";
    let files = [("other/src/lib.qx", new)];
    let fails = [
        ("next(big + 1)", "Q0401"),
        ("next(0 - big - 2)", "Q0401"),
        ("box(big + 1).n", "Q0401"),
        ("big * big * big", "Q0401"),
    ];
    let engines = [
        Engine::Ast,
        Engine::Ir,
        #[cfg(feature = "jit")]
        Engine::Jit,
    ];
    for e in engines {
        engine::set(e);
        assert_eq!(
            run_editions(old, &files, 1, [false, false, true]).as_deref(),
            Ok(want)
        );
        for (x, code) in fails {
            let src = format!(
                "import other.next; import other.box;\nvoid main() {{ int big = 2147483647; println(\"{{}} {{}}\", next(1), {x}); }}"
            );
            let err = run_editions(&src, &files, 1, [false, false, true]).unwrap_err();
            assert!(err.contains(code), "{x}: {err}");
        }
        // The other way: a new program calls a package of the first edition.
        let lib = [(
            "other/src/lib.qx",
            "public int twice(int n) { return n * 2; }\npublic double third(double x) { return x / 3; }",
        )];
        let app = "import other.twice; import other.third;
void main() {
    int n = 2147483647;
    long d = twice(n);
    println(\"{} {} {} {}\", d, (int) twice(n), n * 2, third(1f));
}";
        assert_eq!(
            run_editions(app, &lib, 1, [true, false, false]).as_deref(),
            Ok("4294967294 -2 -2 0.3333333333333333\n")
        );
        // Constants are imported like functions, by either edition.
        let lib = [(
            "other/src/lib.qx",
            "public final int SEA = LOW + 60; final int LOW = 3; public final float PART = 0.1f;",
        )];
        let app = "import other.*; void main() { println(\"{} {}\", SEA, PART); }";
        for (modern, want) in [(true, "63 0.1\n"), (false, "63 0.10000000149011612\n")] {
            assert_eq!(
                run_editions(app, &lib, 1, [modern, false, true]).as_deref(),
                Ok(want)
            );
        }
        let private = "import other.LOW; void main() {}";
        let err = run_editions(private, &lib, 1, [true, false, true]).unwrap_err();
        assert!(err.contains("Q0504"), "{err}");
        let lib = [(
            "other/src/lib.qx",
            "public int twice(int n) { return n * 2; }\npublic double third(double x) { return x / 3; }",
        )];
        let over = "import other.twice; import other.third;
void main() { println(\"{} {}\", twice(9223372036854775807L), third(1)); }";
        let err = run_editions(over, &lib, 1, [true, false, false]).unwrap_err();
        assert!(err.contains("Q0401"), "{err}");
    }
    engine::set(Engine::Ast);
}

// A program's own `T`, `E` and `T1` are not the type parameters of the prelude.
#[test]
fn own_types_may_be_named_like_prelude_parameters() {
    let src = "struct T { int n; }\nenum E { A, B(int k) }\ninterface T1 { int n(); }\n\nResult<T, E> half(int n) {\n    if n % 2 == 1 {\n        return Result.Err(E.B(n));\n    }\n    return Result.Ok(new T(n / 2));\n}\n\nResult<int, E> twice(int n) {\n    T t = half(n)?;\n    return Result.Ok(t.n * 4);\n}\n\nvoid main() {\n    List<T> l = new List();\n    l.add(new T(3));\n    Option<int> o = Option.Some(8);\n    Map<String, E> m = new Map();\n    m.put(\"a\", E.A);\n    println(\"{} {} {}\", l.get(0).n, o.orElse(0), m.size());\n    println(\"{} {}\", twice(6).orElse(0), half(4).orElse(new T(0)).n);\n    match twice(5) {\n        Ok(_) => {}\n        Err(e) => {\n            match e {\n                A => {}\n                B(k) => {\n                    println(\"B{}\", k);\n                }\n            }\n        }\n    }\n}\n";
    for engine in [super::engine::Engine::Ast, super::engine::Engine::Ir] {
        super::engine::set(engine);
        let out = run_files(src, &[], 1);
        super::engine::set(super::engine::Engine::Ast);
        assert_eq!(out, Ok("3 8 1\n12 2\nB5\n".to_string()));
    }
}

// `<T>` of a dependency and the program's `struct T` do not see each other, nor the other way
// round; in one file they still clash.
#[test]
fn parameters_and_types_of_other_modules_do_not_clash() {
    let lib = "struct Q {\n    int n;\n}\n\npublic <T> T same(T x) {\n    T T1 = x;\n    return T1;\n}\n\npublic <T> int count(List<T> l) {\n    return l.size();\n}\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.same;\nimport bell_utils.count;\n\nstruct T {\n    int n;\n}\n\n<Q> Q mine(Q q) {\n    return same(q);\n}\n\nvoid main() {\n    List<T> l = new List();\n    l.add(mine(new T(4)));\n    println(\"{} {} {}\", same(5), same(l.get(0)).n, count(l));\n}\n";
    assert_eq!(run_files(entry, &files, 1), Ok("5 4 1\n".to_string()));
    let own = "struct T {\n    int n;\n}\n\n<T> T same(T x) {\n    return x;\n}\n\nvoid main() {\n    println(\"{}\", same(5));\n}\n";
    assert_eq!(errs(own, &files)[0].0, "Q0205");
}

// Each `struct` is what its own file's edition says: shared in the first, a value in the 2026 one.
#[test]
fn structs_follow_the_edition_of_their_file() {
    let entry = "import bell_utils.cell;
void main() {
    var a = cell(); var b = a; b.n = 5;
    println(\"{}\", a.n);
}";
    let old = "struct Cell { int n; } public Cell cell() { return new Cell(1); }";
    let class = "class Cell { int n; } public Cell cell() { return new Cell(1); }";
    let run = |lib: &str, modern| {
        let out = run_editions(entry, &[("bell_utils/src/lib.qx", lib)], 1, modern);
        out.map(|o| {
            o.contains(if modern[1] && lib == old {
                "1\n"
            } else {
                "5\n"
            })
        })
    };
    for app in [false, true] {
        assert_eq!(run(old, [app, false, false]), Ok(true), "shared, {app}");
        assert_eq!(run(old, [app, true, false]), Ok(true), "value, {app}");
        assert_eq!(run(class, [app, true, false]), Ok(true), "class, {app}");
        assert!(run(class, [app, false, false]).is_err(), "{app}");
    }
}

// The body of a default method calls the functions of its own file.
#[test]
fn default_methods_across_modules() {
    let lib = "interface Base { int n(); default int more() { return helper(this.n()); } }\ninterface Top extends Base { }\nclass A implements Top { int k; int n() { return this.k; } }\nint helper(int n) { return n * 10; }\npublic A make(int n) { return new A(n); }\npublic Top top(int n) { return new A(n); }\npublic <T extends Base> int of(T t) { return t.more(); }\n";
    let files = [("bell_utils/src/lib.qx", lib)];
    let entry = "import bell_utils.make;\nimport bell_utils.top;\nimport bell_utils.of;\n\nint helper(int n) { return 0; }\nvoid main() {\n    var a = make(2);\n    var b = top(3);\n    println(\"{} {} {} {}\", a.more(), b.more(), of(a), helper(1));\n}\n";
    for main in [true, false] {
        let out = run_editions(entry, &files, 1, [main, true, false]);
        assert_eq!(out, Ok("20 30 20 0\n".to_string()));
    }
}

#[test]
fn patterns_name_imported_constants() {
    let files = [(
        "bell_utils/src/lib.qx",
        "public final int STONE = 4;\npublic final int DIRT = STONE + 1;\n",
    )];
    for import in [
        "import bell_utils.*;",
        "import bell_utils.STONE; import bell_utils.DIRT;",
    ] {
        let entry = format!("{import}\nvoid main() {{ for i in 3..7 {{ match i {{ STONE | DIRT => {{ println(\"y\"); }} _ => {{ println(\"n\"); }} }} }} }}\n");
        let out = run_editions(&entry, &files, 1, [true, true, false]);
        assert_eq!(out, Ok("n\ny\ny\nn\n".to_string()));
    }
}
