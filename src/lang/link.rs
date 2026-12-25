// Module loading and name resolution for `import` (docs/design/qx-packages.md).
// Loads every module the entry file reaches, rejects cycles and private access, rewrites calls
// to qualified names (`bell_utils.prepare`), and merges all functions into one `Program`, so
// the checker and interpreter see a single program and enforce linearity across modules
// through ordinary function signatures.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::ast::*;
use super::check::BUILTINS;
use super::diag::{Code, Diagnostic, Note, SourceMap, Span};
use super::stdlib::{self, Access, Permissions};
use super::{features, lexer, msg, parser};

/// One package whose modules can be imported.
#[derive(Debug, Clone)]
pub struct PackageRoot {
    /// Name used in `import` paths: `bell_utils` for the package `bell-utils`.
    pub name: String,
    /// Directory holding `lib.qx` and the other module files.
    pub src_dir: PathBuf,
    /// Indices into `Project::packages` of the packages this one may import.
    pub deps: Vec<usize>,
    /// Written in the 2026 edition (`edition = "2026"` in its `qxide.toml`).
    pub modern: bool,
}

/// The packages an entry file can import from; built by the package manager from `qxide.toml`.
#[derive(Debug, Clone)]
pub struct Project {
    pub packages: Vec<PackageRoot>,
    pub entry_package: usize,
    /// Module path of the entry file if it is itself a module of the entry package (`[]` for
    /// `lib.qx`), so that importing it back is reported as a cycle.
    pub entry_module: Option<Vec<String>>,
}

pub type ReadFn<'a> = &'a dyn Fn(&Path) -> std::io::Result<String>;

// Caps the module graph so hostile input fails with a diagnostic instead of exhausting memory.
const MAX_MODULES: usize = 4096;

// Package index of the built-in standard library (`std`), which is not part of any `Project`.
const STD_PKG: usize = usize::MAX;

struct Module {
    pkg: Option<usize>,
    // `bell_utils.gates`; empty for the entry file.
    display: String,
    // Prefix of qualified function names: empty for the entry file, `bell_utils.gates.` otherwise.
    prefix: String,
    program: Program,
    // Target module of each import; `None` once an error has been reported for it.
    targets: Vec<Option<usize>>,
    // For each import, the alias of a module import (`import std.fs;` -> `fs`).
    aliases: Vec<Option<String>>,
    // The text, where it starts in the source map and whether it is of the 2026 edition.
    source: (String, usize, bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    Active,
    Done,
}

struct Linker<'a> {
    project: Option<&'a Project>,
    perms: &'a Permissions,
    read: ReadFn<'a>,
    map: SourceMap,
    modules: Vec<Module>,
    by_key: HashMap<(usize, Vec<String>), usize>,
    visit: Vec<Option<Visit>>,
    // Imports on the current DFS path as (importing module, import span).
    path: Vec<(usize, Span)>,
    errors: Vec<Diagnostic>,
    // Qualified names of the top-level constants, and where they may be named (`Program::consts`).
    constants: HashSet<String>,
    consts: super::constants::Uses,
}

/// Lexes, parses and links `src` plus every module it imports. The source map covers all files
/// loaded so far, also when errors are returned.
pub fn link(
    name: &str,
    src: &str,
    project: Option<&Project>,
    read: ReadFn,
    perms: &Permissions,
) -> (SourceMap, Result<Program, Vec<Diagnostic>>) {
    let mut l = Linker {
        project,
        perms,
        read,
        map: SourceMap::new(name, src),
        modules: Vec::new(),
        by_key: HashMap::new(),
        visit: Vec::new(),
        path: Vec::new(),
        errors: Vec::new(),
        constants: HashSet::new(),
        consts: HashMap::new(),
    };
    let entry = project.and_then(|p| p.packages.get(p.entry_package));
    let modern = entry.map_or_else(features::modern, |p| p.modern);
    let program = match features::with_edition(modern, || parse_at(src, 0)) {
        Ok(p) => p,
        Err(d) => return (l.map, Err(vec![d])),
    };
    // Single-file programs without imports take the old path unchanged; constants need resolving.
    if program.imports.is_empty() && !program.fns.iter().any(|f| f.constant) {
        let errors = extern_errors(&program, perms, true);
        if !errors.is_empty() {
            return (l.map, Err(errors));
        }
        let mut program = program;
        add_prelude(&mut l.map, &mut program);
        program.inherit();
        program.lift_methods();
        return (l.map, Ok(program));
    }
    let pkg = project.map(|p| p.entry_package);
    l.push_module(
        pkg,
        String::new(),
        String::new(),
        program,
        (src.to_string(), 0, modern),
    );
    if let (Some(p), Some(path)) = (project, project.and_then(|p| p.entry_module.clone())) {
        l.by_key.insert((p.entry_package, path), 0);
    }
    l.dfs(0);
    for (m, module) in l.modules.iter().enumerate() {
        if module.pkg != Some(STD_PKG) {
            l.errors
                .extend(extern_errors(&module.program, perms, m == 0));
        }
    }
    if l.errors.is_empty() {
        l.free_parameters();
        l.resolve_names();
    }
    if !l.errors.is_empty() {
        let mut errors = std::mem::take(&mut l.errors);
        errors.sort_by_key(|d| (d.span.start, d.code.as_str()));
        return (l.map, Err(errors));
    }
    let fns = l
        .modules
        .iter_mut()
        .flat_map(|m| std::mem::take(&mut m.program.fns))
        .collect();
    // Struct and enum names stay unqualified: they must be unique across the program (v1).
    let structs = l
        .modules
        .iter_mut()
        .flat_map(|m| std::mem::take(&mut m.program.structs))
        .collect();
    let enums = l
        .modules
        .iter_mut()
        .flat_map(|m| std::mem::take(&mut m.program.enums))
        .collect();
    let ifaces = l
        .modules
        .iter_mut()
        .flat_map(|m| std::mem::take(&mut m.program.ifaces))
        .collect();
    let mut program = Program {
        imports: Vec::new(),
        structs,
        enums,
        ifaces,
        fns,
        consts: std::mem::take(&mut l.consts),
    };
    add_prelude(&mut l.map, &mut program);
    program.inherit();
    program.lift_methods();
    (l.map, Ok(program))
}

// `extern` declarations (src/lang/ffi.rs) of one module: their types, then where they may appear
// and whether this host and the user allow native code. Nothing is loaded here.
fn extern_errors(p: &Program, perms: &Permissions, entry: bool) -> Vec<Diagnostic> {
    use super::ffi::{Kind, MAX_PARAMS, PREFIX};
    let mut errors = Vec::new();
    for f in p.fns.iter().filter(|f| f.name.name.starts_with(PREFIX)) {
        let before = errors.len();
        for prm in &f.params {
            if Kind::of(prm.ty, false).is_none() {
                errors.push(Diagnostic::new(
                    Code::BadExtern,
                    prm.ty_span,
                    msg::bad_extern_type(prm.ty.name()),
                ));
            }
        }
        if Kind::of(f.ret, true).is_none() {
            errors.push(Diagnostic::new(
                Code::BadExtern,
                f.ret_span,
                msg::bad_extern_type(f.ret.name()),
            ));
        }
        if f.params.len() > MAX_PARAMS {
            errors.push(Diagnostic::new(
                Code::BadExtern,
                f.params[MAX_PARAMS].ty_span,
                msg::extern_too_many(MAX_PARAMS),
            ));
        }
        if errors.len() > before {
            continue;
        }
        let denied = if !entry {
            Some((
                Code::StdDenied,
                msg::ffi_not_entry(),
                msg::help_ffi_not_entry(),
            ))
        } else {
            match perms.ffi() {
                Access::Allowed => None,
                Access::Unavailable(host) => Some((
                    Code::StdUnavailable,
                    msg::ffi_unavailable(host),
                    msg::help_ffi_unavailable(),
                )),
                Access::Denied(how) => Some((
                    Code::StdDenied,
                    msg::ffi_denied(how),
                    msg::help_ffi_denied(),
                )),
            }
        };
        if let Some((code, m, help)) = denied {
            errors.push(Diagnostic::new(code, f.name.span, m).with_help(help));
        }
    }
    errors
}

// Adds the prelude types the program's files mention (`tryParseInt` returns a `Result`) and do
// not declare themselves: a program-wide `Result` or `Option` replaces the prelude's. Programs
// that mention neither are unchanged.
fn add_prelude(map: &mut SourceMap, p: &mut Program) {
    let declared = |p: &Program, n: &str| {
        p.structs.iter().any(|s| s.name.name == n) || p.enums.iter().any(|e| e.name.name == n)
    };
    let wanted: Vec<&str> = parser::PRELUDE_TYPES
        .iter()
        .copied()
        .filter(|n| !declared(p, n))
        .filter(|n| {
            map.mentions(n)
                || (*n == "Result" && (map.mentions("tryParse") || map.mentions("try_parse_")))
                // `get`, `pop` and `remove` of `List` and `Map` return an `Option`.
                || (*n == "Option" && (map.mentions("List") || map.mentions("Map")))
        })
        .collect();
    if p.has_classes()
        && map.mentions("fill")
        && !p.fns.iter().any(|f| f.name.name == "fill")
        && !p.ifaces.iter().any(|i| i.name.name == "FillFunction")
    {
        let base = map.add("std/classes.qx", stdlib::CLASSES_PRELUDE);
        let parsed = prelude(stdlib::CLASSES_PRELUDE, base, true, p);
        if let Ok(fill) = parsed {
            p.fns.extend(fill.fns);
            p.ifaces.extend(fill.ifaces);
        }
    }
    // `Shared<T>` with `--experimental value-semantics`: a handle that shares one value.
    if let Some(name) = parser::values_prelude_struct() {
        if !declared(p, name) && map.mentions(name) {
            let base = map.add("std/shared.qx", stdlib::SHARED_PRELUDE);
            if let Ok(shared) = prelude(stdlib::SHARED_PRELUDE, base, false, p) {
                let structs = shared.structs.into_iter();
                p.structs
                    .extend(structs.map(|s| StructDecl { prelude: true, ..s }));
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let base = map.add("std/prelude.qx", stdlib::PRELUDE);
    let Ok(prelude) = prelude(stdlib::PRELUDE, base, false, p) else {
        return;
    };
    p.enums.extend(
        prelude
            .enums
            .into_iter()
            .filter(|e| wanted.contains(&e.name.name.as_str()))
            .map(|e| EnumDecl { prelude: true, ..e }),
    );
}

fn shift(s: Span, base: usize) -> Span {
    Span::new(s.start + base, s.end + base)
}

fn shift_diag(mut d: Diagnostic, base: usize) -> Diagnostic {
    d.span = shift(d.span, base);
    for n in &mut d.notes {
        n.span = n.span.map(|s| shift(s, base));
    }
    for f in &mut d.fixes {
        for (s, _) in &mut f.edits {
            *s = shift(*s, base);
        }
    }
    d
}

// The prelude and the standard library are written in the first edition.
fn first_edition(src: &str, base: usize) -> Result<Program, Diagnostic> {
    features::with_edition(false, || parse_at(src, base))
}

// A prelude source for the program `p`. A type parameter is known by its name (`Option<T>`), so
// one that `p` has a type of (`struct T`) goes by a name `p` does not use.
fn prelude(src: &str, base: usize, modern: bool, p: &Program) -> Result<Program, Diagnostic> {
    let structs = p.structs.iter().map(|s| &s.name.name);
    let enums = p.enums.iter().map(|e| &e.name.name);
    let ifaces = p.ifaces.iter().map(|i| &i.name.name);
    let types: HashSet<&str> = structs.chain(enums).chain(ifaces).map(|n| &**n).collect();
    let clash: Vec<&str> = PRELUDE_PARAMS
        .iter()
        .copied()
        .filter(|n| types.contains(n))
        .collect();
    parse_renamed(src, base, modern, &clash, &types)
}

// `src` with each name of `clash` replaced by a new one, which is not in `types` or `src` either.
fn parse_renamed(
    src: &str,
    base: usize,
    modern: bool,
    clash: &[&str],
    types: &HashSet<&str>,
) -> Result<Program, Diagnostic> {
    features::with_edition(modern, || {
        let mut toks = lex_at(src, base)?;
        let word = |t: &lexer::Token| match &t.tok {
            lexer::Tok::Ident(n) => Some(n.clone()),
            _ => None,
        };
        let used: HashSet<String> = toks.iter().filter_map(word).collect();
        let free = |name: &str| {
            let mut all = (1..).map(|i| format!("{name}{i}"));
            all.find(|n| !types.contains(n.as_str()) && !used.contains(n))
        };
        let new: HashMap<&str, String> =
            clash.iter().filter_map(|n| Some((*n, free(n)?))).collect();
        for t in &mut toks {
            if let lexer::Tok::Ident(name) = &mut t.tok {
                if let Some(n) = new.get(name.as_str()) {
                    *name = n.clone();
                }
            }
        }
        parser::parse(toks)
    })
}

fn types_of(p: &Program) -> HashSet<String> {
    let structs = p.structs.iter().map(|s| &s.name.name);
    let enums = p.enums.iter().map(|e| &e.name.name);
    let ifaces = p.ifaces.iter().map(|i| &i.name.name);
    structs.chain(enums).chain(ifaces).cloned().collect()
}

// The type parameters of the module, and the names of its functions, fields, methods, variants and
// imports.
fn names_of(p: &Program) -> (HashSet<String>, HashSet<String>) {
    let methods = p.structs.iter().flat_map(|s| &s.methods);
    let methods = methods.chain(p.enums.iter().flat_map(|e| &e.methods));
    let fns: Vec<&FnDecl> = methods.chain(&p.fns).collect();
    let params = p.structs.iter().flat_map(|s| &s.params);
    let params = params
        .chain(p.enums.iter().flat_map(|e| &e.params))
        .chain(p.ifaces.iter().flat_map(|i| &i.params))
        .chain(fns.iter().flat_map(|f| &f.tparams));
    let visible = p
        .structs
        .iter()
        .flat_map(|s| s.fields.iter().map(|f| &f.name));
    let visible = visible
        .chain(
            p.enums
                .iter()
                .flat_map(|e| e.variants.iter().map(|v| &v.name)),
        )
        .chain(
            p.ifaces
                .iter()
                .flat_map(|i| i.methods.iter().map(|m| &m.name)),
        )
        .chain(p.imports.iter().flat_map(|i| &i.module))
        .chain(fns.iter().map(|f| &f.name));
    let text = |i: &Ident| i.name.clone();
    (params.map(text).collect(), visible.map(text).collect())
}

// The type parameters of the prelude sources (`stdlib::PRELUDE` and its companions).
const PRELUDE_PARAMS: &[&str] = &["T", "E"];

fn lex_at(src: &str, base: usize) -> Result<Vec<lexer::Token>, Diagnostic> {
    let mut toks = lexer::lex(src).map_err(|d| shift_diag(d, base))?;
    for t in &mut toks {
        t.span = shift(t.span, base);
    }
    Ok(toks)
}

fn parse_at(src: &str, base: usize) -> Result<Program, Diagnostic> {
    let toks = lex_at(src, base)?;
    // Token spans are already shifted, so parser diagnostics are too.
    parser::parse(toks)
}

fn note(span: Span, message: String) -> Note {
    Note {
        span: Some(span),
        message,
    }
}

/// Module file of `path` inside a package: `lib.qx` for the package root, `a/b.qx` for `pkg.a.b`.
pub fn module_file(src_dir: &Path, path: &[String]) -> PathBuf {
    match path.split_last() {
        None => src_dir.join("lib.qx"),
        Some((last, dirs)) => {
            let mut p = src_dir.to_path_buf();
            for d in dirs {
                p.push(d);
            }
            p.push(format!("{last}.qx"));
            p
        }
    }
}

impl Linker<'_> {
    fn push_module(
        &mut self,
        pkg: Option<usize>,
        display: String,
        prefix: String,
        p: Program,
        source: (String, usize, bool),
    ) {
        let n = p.imports.len();
        self.modules.push(Module {
            pkg,
            display,
            prefix,
            program: p,
            targets: vec![None; n],
            aliases: vec![None; n],
            source,
        });
        self.visit.push(None);
    }

    // A type parameter of one module may have the name of a type of another (`<T>` and `struct T`),
    // which neither can see: the parameter gets a new name. In one module it is an error (`Q0205`).
    fn free_parameters(&mut self) {
        let types: Vec<HashSet<String>> =
            self.modules.iter().map(|m| types_of(&m.program)).collect();
        for (k, m) in self.modules.iter_mut().enumerate() {
            let others = types.iter().enumerate().filter(|(o, _)| *o != k);
            let others: HashSet<&str> = others.flat_map(|(_, t)| t).map(String::as_str).collect();
            let (params, visible) = names_of(&m.program);
            let clash: Vec<&str> = params
                .iter()
                .map(String::as_str)
                // A name that other modules can use has to stay.
                .filter(|n| others.contains(n) && !types[k].contains(*n) && !visible.contains(*n))
                .collect();
            if clash.is_empty() {
                continue;
            }
            let (src, base, modern) = &m.source;
            if let Ok(p) = parse_renamed(src, *base, *modern, &clash, &others) {
                m.program = p;
            }
        }
    }

    fn err(&mut self, code: Code, span: Span, message: String) -> &mut Diagnostic {
        self.errors.push(Diagnostic::new(code, span, message));
        self.errors.last_mut().unwrap()
    }

    fn dfs(&mut self, m: usize) {
        self.visit[m] = Some(Visit::Active);
        for i in 0..self.modules[m].program.imports.len() {
            let imp = self.modules[m].program.imports[i].clone();
            let resolved = if imp.module[0].name == stdlib::PACKAGE {
                self.std_import(m, i, &imp)
            } else {
                self.import_module(m, &imp)
            };
            let Some((pkg, path)) = resolved else {
                continue;
            };
            let key = (pkg, path);
            let target = match self.by_key.get(&key) {
                Some(&t) => t,
                None => match self.load(key, &imp) {
                    Some(t) => t,
                    None => continue,
                },
            };
            if self.visit[target] == Some(Visit::Active) {
                self.cycle(m, target, imp.span);
                continue;
            }
            self.modules[m].targets[i] = Some(target);
            if self.visit[target].is_none() {
                self.path.push((m, imp.span));
                self.dfs(target);
                self.path.pop();
            }
        }
        self.visit[m] = Some(Visit::Done);
    }

    fn module_name(&self, m: usize) -> String {
        let md = &self.modules[m];
        if md.display.is_empty() {
            let name = self.map.file_name(0).to_string();
            return name;
        }
        md.display.clone()
    }

    fn cycle(&mut self, from: usize, to: usize, at: Span) {
        // The DFS path from `to` down to `from`, closed by the import at `at`.
        let start = self
            .path
            .iter()
            .position(|&(m, _)| m == to)
            .unwrap_or(self.path.len());
        let mut edges: Vec<(usize, Span)> = self.path[start..].to_vec();
        edges.push((from, at));
        let mut chain: Vec<String> = edges.iter().map(|&(m, _)| self.module_name(m)).collect();
        chain.push(self.module_name(to));
        let notes: Vec<Note> = edges[..edges.len() - 1]
            .iter()
            .map(|&(m, s)| note(s, msg::note_imported_by(&self.module_name(m))))
            .collect();
        let d = self.err(
            Code::ImportCycle,
            at,
            msg::import_cycle(&chain.join(" -> ")),
        );
        d.notes = notes;
    }

    // `import std.fs;` (a module alias), `import std.fs.readString;` or `import std.fs.*;`:
    // checks that the module exists and that this host and the importing package may use it.
    fn std_import(&mut self, m: usize, i: usize, imp: &Import) -> Option<(usize, Vec<String>)> {
        let (module, alias) = match (imp.module.len(), &imp.item) {
            (1, Some(item)) => (item.clone(), true),
            (2, _) => (imp.module[1].clone(), false),
            _ => {
                let name: Vec<&str> = imp.module[1..].iter().map(|s| s.name.as_str()).collect();
                let name = if name.is_empty() {
                    "*".to_string()
                } else {
                    name.join(".")
                };
                self.err(Code::StdUnknown, imp.span, msg::std_unknown_module(&name));
                return None;
            }
        };
        if stdlib::module_source(&module.name).is_none() {
            self.err(
                Code::StdUnknown,
                module.span,
                msg::std_unknown_module(&module.name),
            );
            return None;
        }
        // Packages other than the entry package (dependencies) may only log.
        let dependency = match (self.project, self.modules[m].pkg) {
            (Some(p), Some(pkg)) if pkg != p.entry_package && pkg != STD_PKG => {
                Some(p.packages[pkg].name.clone())
            }
            _ => None,
        };
        let access = match &dependency {
            Some(_) if module.name != "log" && !super::pure::is_pure_module(&module.name) => None,
            _ => self.perms.access(&module.name),
        };
        match (access, dependency) {
            (Some(Access::Allowed), _) => {}
            (Some(Access::Unavailable(host)), _) => {
                let what = format!("std.{}", module.name);
                self.err(
                    Code::StdUnavailable,
                    imp.span,
                    msg::std_unavailable(&what, host),
                );
                return None;
            }
            (Some(Access::Denied(how)), _) => {
                self.err(
                    Code::StdDenied,
                    imp.span,
                    msg::std_denied(&module.name, how),
                );
                return None;
            }
            (None, dep) => {
                let dep = dep.unwrap_or_default();
                self.err(
                    Code::StdDenied,
                    imp.span,
                    msg::std_dependency_denied(&module.name, &dep),
                );
                return None;
            }
        }
        if alias {
            self.modules[m].aliases[i] = Some(module.name.clone());
        }
        Some((STD_PKG, vec![module.name]))
    }

    // Resolves the package and module path of an import, reporting unknown packages.
    fn import_module(&mut self, m: usize, imp: &Import) -> Option<(usize, Vec<String>)> {
        let first = &imp.module[0];
        // `import time.sleep;` for `import std.time.sleep;`: standard modules need no project.
        let std_hint = stdlib::module_source(&first.name)
            .is_some()
            .then(|| msg::help_std_prefix(&first.name));
        let Some(project) = self.project else {
            let d = self.err(
                Code::ImportOutsideProject,
                imp.span,
                msg::import_outside_project(),
            );
            if std_hint.is_some() {
                d.help = std_hint;
            }
            return None;
        };
        let from = self.modules[m].pkg.unwrap_or(project.entry_package);
        let own = &project.packages[from];
        let pkg = if own.name == first.name {
            Some(from)
        } else {
            own.deps
                .iter()
                .copied()
                .find(|&d| project.packages[d].name == first.name)
        };
        let Some(pkg) = pkg else {
            let d = self.err(
                Code::UnknownPackage,
                first.span,
                msg::unknown_package(&first.name),
            );
            if std_hint.is_some() {
                d.help = std_hint;
            }
            return None;
        };
        let mut path: Vec<String> = imp.module[1..].iter().map(|s| s.name.clone()).collect();
        // `pkg.lib` is the package root itself (`lib.qx`), not a second copy of it.
        if path == ["lib"] {
            path.clear();
        }
        Some((pkg, path))
    }

    fn load(&mut self, key: (usize, Vec<String>), imp: &Import) -> Option<usize> {
        if key.0 == STD_PKG {
            return self.load_std(key);
        }
        let project = self.project?;
        let root = &project.packages[key.0];
        let display = std::iter::once(root.name.clone())
            .chain(key.1.iter().cloned())
            .collect::<Vec<_>>()
            .join(".");
        if self.modules.len() >= MAX_MODULES {
            self.err(
                Code::ModuleNotFound,
                imp.span,
                msg::too_many_modules(MAX_MODULES),
            );
            return None;
        }
        // A device name would open the device instead of a file on older Windows (B-07).
        if let Some(seg) = key.1.iter().find(|s| stdlib::reserved_name(s)) {
            let d = self.err(
                Code::ModuleNotFound,
                imp.span,
                msg::module_not_found(&display),
            );
            d.notes.push(Note {
                span: None,
                message: msg::note_device_module(seg),
            });
            return None;
        }
        let file = module_file(&root.src_dir, &key.1);
        let src = match (self.read)(&file) {
            Ok(s) => s,
            Err(e) => {
                let d = self.err(
                    Code::ModuleNotFound,
                    imp.span,
                    msg::module_not_found(&display),
                );
                d.notes.push(Note {
                    span: None,
                    message: msg::note_module_file(&file.display().to_string(), &e.to_string()),
                });
                return None;
            }
        };
        let src = src.strip_prefix('\u{feff}').unwrap_or(&src).to_string();
        let base = self.map.add(&file.display().to_string(), &src);
        let modern = self
            .project
            .and_then(|p| p.packages.get(key.0))
            .is_some_and(|p| p.modern);
        let program = match features::with_edition(modern, || parse_at(&src, base)) {
            Ok(p) => p,
            Err(d) => {
                self.errors.push(d);
                return None;
            }
        };
        let prefix = format!("{display}.");
        let id = self.modules.len();
        self.push_module(Some(key.0), display, prefix, program, (src, base, modern));
        self.by_key.insert(key, id);
        Some(id)
    }

    // A standard module: its `.qx` declarations, shown in diagnostics as `std/fs.qx`.
    fn load_std(&mut self, key: (usize, Vec<String>)) -> Option<usize> {
        let name = key.1.first()?.clone();
        let src = stdlib::module_source(&name)?;
        let base = self.map.add(&format!("std/{name}.qx"), src);
        let program = match first_edition(src, base) {
            Ok(p) => p,
            Err(d) => {
                self.errors.push(d);
                return None;
            }
        };
        let display = format!("std.{name}");
        let prefix = format!("{display}.");
        let id = self.modules.len();
        self.push_module(
            Some(STD_PKG),
            display,
            prefix,
            program,
            (src.to_string(), base, false),
        );
        self.by_key.insert(key, id);
        Some(id)
    }

    fn find_fn(&self, m: usize, name: &str) -> Option<&FnDecl> {
        self.modules[m]
            .program
            .fns
            .iter()
            .find(|f| f.name.name == name)
    }

    fn resolve_names(&mut self) {
        // Every scope is built before any function is renamed, since scopes look up bare names.
        let scopes: Vec<Scope> = (0..self.modules.len()).map(|m| self.scope(m)).collect();
        for m in &self.modules {
            for f in m.program.fns.iter().filter(|f| f.constant) {
                self.constants
                    .insert(format!("{}{}", m.prefix, f.name.name));
            }
        }
        for (m, scope) in scopes.iter().enumerate() {
            let mut fns = std::mem::take(&mut self.modules[m].program.fns);
            for f in &mut fns {
                self.rewrite_block(scope, &mut f.body);
            }
            // Methods call the functions of their own module; they keep their names (the type
            // names them, `Program::lift_methods`).
            let mut structs = std::mem::take(&mut self.modules[m].program.structs);
            let mut enums = std::mem::take(&mut self.modules[m].program.enums);
            let mut ifaces = std::mem::take(&mut self.modules[m].program.ifaces);
            let methods = structs
                .iter_mut()
                .flat_map(|s| &mut s.methods)
                .chain(enums.iter_mut().flat_map(|e| &mut e.methods))
                .chain(ifaces.iter_mut().flat_map(|i| &mut i.defaults));
            for f in methods {
                self.rewrite_block(scope, &mut f.body);
            }
            self.modules[m].program.structs = structs;
            self.modules[m].program.enums = enums;
            self.modules[m].program.ifaces = ifaces;
            let prefix = self.modules[m].prefix.clone();
            for f in &mut fns {
                f.name.name = format!("{prefix}{}", f.name.name);
            }
            self.modules[m].program.fns = fns;
        }
    }

    // Names visible in module `m`, in priority order: its own functions, single-function
    // imports, then wildcard imports.
    fn scope(&mut self, m: usize) -> Scope {
        let prefix = self.modules[m].prefix.clone();
        let mut local = HashMap::new();
        for f in &self.modules[m].program.fns {
            local
                .entry(f.name.name.clone())
                .or_insert((format!("{prefix}{}", f.name.name), f.name.span));
        }
        let mut explicit: HashMap<String, (String, Span)> = HashMap::new();
        let mut wildcards = Vec::new();
        let imports = self.modules[m].program.imports.clone();
        let targets = self.modules[m].targets.clone();
        let module_aliases = self.modules[m].aliases.clone();
        let mut aliases = HashMap::new();
        for ((imp, target), alias) in imports.iter().zip(targets).zip(module_aliases) {
            let Some(t) = target else { continue };
            if let Some(a) = alias {
                aliases.insert(a, t);
                continue;
            }
            let Some(item) = &imp.item else {
                wildcards.push(t);
                continue;
            };
            let module = self.modules[t].display.clone();
            let found = self
                .find_fn(t, &item.name)
                .map(|f| (f.public.is_some(), f.name.span));
            let Some((public, decl)) = found else {
                self.err(
                    Code::UnknownImport,
                    item.span,
                    msg::unknown_import(&item.name, &module),
                );
                continue;
            };
            if !public {
                self.err(
                    Code::PrivateFunction,
                    item.span,
                    msg::private_function(&item.name, &module),
                )
                .notes
                .push(note(decl, msg::note_declared_here()));
                continue;
            }
            let qualified = format!("{}{}", self.modules[t].prefix, item.name);
            if let Some(&(_, at)) = local.get(&item.name) {
                self.err(
                    Code::ImportConflict,
                    item.span,
                    msg::import_conflicts_local(&item.name),
                )
                .notes
                .push(note(at, msg::note_declared_here()));
                continue;
            }
            match explicit.get(&item.name) {
                Some((q, at)) if *q != qualified => {
                    let at = *at;
                    self.err(
                        Code::ImportConflict,
                        item.span,
                        msg::import_conflicts_import(&item.name),
                    )
                    .notes
                    .push(note(at, msg::note_first_import()));
                }
                Some(_) => {}
                None => {
                    explicit.insert(item.name.clone(), (qualified, item.span));
                }
            }
        }
        // Public functions of each wildcard-imported module: bare name -> (qualified, module).
        let mut wild: HashMap<String, Vec<(String, String)>> = HashMap::new();
        wildcards.sort_unstable();
        wildcards.dedup();
        for t in wildcards {
            let md = &self.modules[t];
            for f in md.program.fns.iter().filter(|f| f.public.is_some()) {
                wild.entry(f.name.name.clone())
                    .or_default()
                    .push((format!("{}{}", md.prefix, f.name.name), md.display.clone()));
            }
        }
        Scope {
            prefix,
            aliases,
            local: local.into_iter().map(|(k, (q, _))| (k, q)).collect(),
            explicit: explicit.into_iter().map(|(k, (q, _))| (k, q)).collect(),
            wild,
        }
    }

    fn resolve_call(&mut self, scope: &Scope, name: &mut Ident) {
        let n = name.name.as_str();
        if BUILTINS.contains(&n) {
            return;
        }
        if let Some(q) = scope.local.get(n).or_else(|| scope.explicit.get(n)) {
            name.name = q.clone();
            return;
        }
        match scope.wild.get(n).map(Vec::as_slice) {
            Some([(q, _)]) => name.name = q.clone(),
            Some(all @ [(q, _), ..]) => {
                let modules: Vec<String> = all.iter().map(|(_, m)| format!("`{m}`")).collect();
                let q = q.clone();
                self.err(
                    Code::AmbiguousName,
                    name.span,
                    msg::ambiguous_name(n, &modules.join(", ")),
                );
                // Keep checking against the first candidate instead of cascading into Q0202.
                name.name = q;
            }
            // Unknown here: qualify it so it can never match a function of another module; the
            // checker then reports Q0202.
            _ => name.name = format!("{}{n}", scope.prefix),
        }
    }

    fn rewrite_block(&mut self, scope: &Scope, b: &mut Block) {
        for s in &mut b.stmts {
            match s {
                Stmt::Decl { init, .. } => self.rewrite_expr(scope, init),
                Stmt::Assign { value, .. } => self.rewrite_expr(scope, value),
                Stmt::If(i) => self.rewrite_if(scope, i),
                Stmt::For {
                    start, end, body, ..
                } => {
                    self.rewrite_expr(scope, start);
                    self.rewrite_expr(scope, end);
                    self.rewrite_block(scope, body);
                }
                Stmt::Checked(b) => self.rewrite_block(scope, b),
                Stmt::While { cond, body, .. } => {
                    self.rewrite_expr(scope, cond);
                    self.rewrite_block(scope, body);
                }
                Stmt::Break { .. } | Stmt::Continue { .. } => {}
                Stmt::Return { value, .. } => {
                    if let Some(e) = value {
                        self.rewrite_expr(scope, e);
                    }
                }
                Stmt::SetIndex {
                    base, index, value, ..
                } => {
                    self.rewrite_expr(scope, base);
                    self.rewrite_expr(scope, index);
                    self.rewrite_expr(scope, value);
                }
                Stmt::SetField { base, value, .. } => {
                    self.rewrite_expr(scope, base);
                    self.rewrite_expr(scope, value);
                }
                Stmt::Match {
                    scrutinee, arms, ..
                } => {
                    self.rewrite_expr(scope, scrutinee);
                    for a in arms {
                        // Which names are constants depends on the matched value.
                        for p in a.pat.choices() {
                            if let Some(n) = p.as_name() {
                                self.constant_use(scope, &n.name, p.span);
                            }
                        }
                        self.rewrite_block(scope, &mut a.body);
                    }
                }
                Stmt::Expr(e) => self.rewrite_expr(scope, e),
            }
        }
    }

    fn rewrite_if(&mut self, scope: &Scope, i: &mut IfStmt) {
        self.rewrite_expr(scope, &mut i.cond);
        self.rewrite_block(scope, &mut i.then);
        match &mut i.els {
            Some(Else::Block(b)) => self.rewrite_block(scope, b),
            Some(Else::If(inner)) => self.rewrite_if(scope, inner),
            None => {}
        }
    }

    fn rewrite_expr(&mut self, scope: &Scope, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Call { name, args } => {
                self.resolve_call(scope, name);
                for a in args {
                    self.rewrite_expr(scope, a);
                }
            }
            ExprKind::Index { base, index } => {
                self.rewrite_expr(scope, base);
                self.rewrite_expr(scope, index);
            }
            ExprKind::Method { recv, name, args } => {
                // `fs.readString(p)` through a module alias becomes a call of `std.fs.readString`.
                let target = match &recv.kind {
                    ExprKind::Var(a) => scope.aliases.get(a).copied(),
                    _ => None,
                };
                for a in args.iter_mut() {
                    self.rewrite_expr(scope, a);
                }
                let Some(t) = target else {
                    self.rewrite_expr(scope, recv);
                    return;
                };
                let public = self
                    .find_fn(t, &name.name)
                    .is_some_and(|f| f.public.is_some());
                if !public {
                    let module = self.modules[t].display.clone();
                    self.err(
                        Code::StdUnknown,
                        name.span,
                        msg::std_unknown_fn(&name.name, &module),
                    );
                }
                let call = ExprKind::Call {
                    name: Ident {
                        name: format!("{}{}", self.modules[t].prefix, name.name),
                        span: name.span,
                    },
                    args: std::mem::take(args),
                };
                e.kind = call;
            }
            ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => {
                self.rewrite_expr(scope, expr)
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.rewrite_expr(scope, lhs);
                self.rewrite_expr(scope, rhs);
            }
            ExprKind::NewArray { dims: items, .. }
            | ExprKind::ArrayLit { elems: items, .. }
            | ExprKind::NewStruct { args: items, .. }
            | ExprKind::Variant { args: items, .. } => {
                for a in items {
                    self.rewrite_expr(scope, a);
                }
            }
            ExprKind::Field { recv, .. }
            | ExprKind::Try { expr: recv, .. }
            | ExprKind::NonNull { expr: recv }
            | ExprKind::Is { expr: recv, .. }
            | ExprKind::Copy { expr: recv, .. }
            | ExprKind::Inout { expr: recv } => self.rewrite_expr(scope, recv),
            ExprKind::Null => {}
            ExprKind::Lambda { body, .. } => self.rewrite_block(scope, body),
            ExprKind::Int(_) | ExprKind::Double(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
            ExprKind::Var(n) => self.constant_use(scope, n, e.span),
        }
    }

    fn constant_use(&mut self, scope: &Scope, n: &str, at: Span) {
        let q = match (
            scope.local.get(n).or_else(|| scope.explicit.get(n)),
            scope.wild.get(n).map(Vec::as_slice),
        ) {
            (Some(q), _) | (None, Some([(q, _)])) => q,
            _ => return,
        };
        if self.constants.contains(q) {
            self.consts.insert((at.start, at.end), q.clone());
        }
    }
}

struct Scope {
    prefix: String,
    // Module aliases (`fs` for `import std.fs;`) and their modules.
    aliases: HashMap<String, usize>,
    local: HashMap<String, String>,
    explicit: HashMap<String, String>,
    wild: HashMap<String, Vec<(String, String)>>,
}
