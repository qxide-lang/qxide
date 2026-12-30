// The `.qx` standard library (docs/design/qx-app.md §6): module signatures as `.qx` stubs, the
// per-host permission sets, the `Host` trait every std call goes through, and `NativeStd`, the
// shared implementation of `std.log`, `std.time` and `std.fs`.
//
// Std functions are build-time effects: the interpreter calls the host while it elaborates, once
// per run, before any shot is simulated. The stub bodies below are never executed.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::msg;

/// Every standard module, with the `.qx` declarations the checker sees.
pub const MODULES: &[(&str, &str)] = &[
    (
        "log",
        "public void info(String message) {}
public void warn(String message) {}
public void error(String message) {}
",
    ),
    (
        "time",
        "public int currentTimeMillis() { return 0; }
public String nowIso() { return \"\"; }
public void sleep(int ms) {}
public int monotonicMillis() { return 0; }
",
    ),
    (
        "io",
        "public void write(String text) {}
public void writeLine(String text) {}
public void writeErr(String text) {}
public void writeErrLine(String text) {}
public Option<String> readLine() { return Option.None; }
public String readAll() { return \"\"; }
",
    ),
    (
        "env",
        "public Option<String> get(String name) { return Option.None; }
",
    ),
    (
        "fs",
        "public String readString(String path) { return \"\"; }
public void writeString(String path, String text) {}
public void appendString(String path, String text) {}
public boolean exists(String path) { return false; }
public void remove(String path) {}
public boolean isDirectory(String path) { return false; }
public String[] list(String path) { return new String[0]; }
",
    ),
    (
        "path",
        "public String join(String base, String child) { return \"\"; }
public String fileName(String path) { return \"\"; }
public String parent(String path) { return \"\"; }
public String extension(String path) { return \"\"; }
public String stem(String path) { return \"\"; }
public boolean isAbsolute(String path) { return false; }
public String normalize(String path) { return \"\"; }
",
    ),
    (
        "test",
        "public void assertTrue(boolean condition, String message) {}
public void assertFalse(boolean condition, String message) {}
public void assertEquals(String expected, String actual) {}
public void fail(String message) {}
",
    ),
    (
        "json",
        "public Result<Json, String> parse(String text) { return Result.Err(\"\"); }
public String stringify(Json value) { return \"\"; }
public String pretty(Json value) { return \"\"; }
public Json ofNull() { return new Json(); }
public Json ofBoolean(boolean value) { return new Json(); }
public Json ofInt(int value) { return new Json(); }
public Json ofDouble(double value) { return new Json(); }
public Json ofString(String value) { return new Json(); }
public Json ofArray(Json[] items) { return new Json(); }
public Json ofList(List<Json> items) { return new Json(); }
public Json ofMap(Map<String, Json> fields) { return new Json(); }
",
    ),
    (
        "app",
        "public void setTitle(String title) {}
public void setSize(int width, int height) {}
public void close() {}
public void emit(String event, String payload) {}
",
    ),
    (
        "math",
        "public double sqrt(double x) { return 0.0; }
public double cbrt(double x) { return 0.0; }
public double exp(double x) { return 0.0; }
public double log(double x) { return 0.0; }
public double log10(double x) { return 0.0; }
public double log2(double x) { return 0.0; }
public double sin(double x) { return 0.0; }
public double cos(double x) { return 0.0; }
public double tan(double x) { return 0.0; }
public double asin(double x) { return 0.0; }
public double acos(double x) { return 0.0; }
public double atan(double x) { return 0.0; }
public double sinh(double x) { return 0.0; }
public double cosh(double x) { return 0.0; }
public double tanh(double x) { return 0.0; }
public double floor(double x) { return 0.0; }
public double ceil(double x) { return 0.0; }
public double round(double x) { return 0.0; }
public double trunc(double x) { return 0.0; }
public double abs(double x) { return 0.0; }
public double pow(double x, double y) { return 0.0; }
public double atan2(double y, double x) { return 0.0; }
public double hypot(double x, double y) { return 0.0; }
public double min(double a, double b) { return 0.0; }
public double max(double a, double b) { return 0.0; }
public boolean isNaN(double x) { return false; }
public boolean isFinite(double x) { return false; }
public int absInt(int x) { return 0; }
public int minInt(int a, int b) { return 0; }
public int maxInt(int a, int b) { return 0; }
public int powInt(int base, int exponent) { return 0; }
public int wrappingAdd(int a, int b) { return 0; }
public int wrappingSub(int a, int b) { return 0; }
public int wrappingMul(int a, int b) { return 0; }
public int doubleToLongBits(double x) { return 0; }
public double longBitsToDouble(int bits) { return 0.0; }
public int floatToIntBits(double x) { return 0; }
public double intBitsToFloat(int bits) { return 0.0; }
",
    ),
    (
        "http",
        "public String get(String url) { return \"\"; }
",
    ),
    (
        "qxide",
        "public String check(String source) { return \"\"; }
public String run(String source, int shots, int seed) { return \"\"; }
public String qasm(String source) { return \"\"; }
public String format(String source) { return \"\"; }
",
    ),
];

/// The reserved package name of the standard library.
pub const PACKAGE: &str = "std";

/// The prelude: generic enums every file may use without an import (`parser::PRELUDE_TYPES`).
/// `Shared<T>` of `--experimental value-semantics` (docs/design/memory-model.md): copying a
/// handle shares its `value`, which anyone holding a handle may change.
pub const SHARED_PRELUDE: &str = "struct Shared<T> {
    T value;
}
";

/// `fill(n, i -> new Body(i))` in the 2026 edition: an array whose
/// elements a function makes, for types without a default value.
pub const CLASSES_PRELUDE: &str = "interface FillFunction<T> {
    T at(int index);
}

<T> T[] fill(int n, FillFunction<T> make) {
    List<T> items = new List();
    for i in 0..n {
        items.add(make.at(i));
    }
    return items.toArray();
}
";

pub const PRELUDE: &str = "enum Result<T, E> {
    Ok(T value),
    Err(E error);

    boolean isOk() {
        match this {
            Ok(_) => {
                return true;
            }
            Err(_) => {
                return false;
            }
        }
    }

    boolean isErr() {
        return !this.isOk();
    }

    T orElse(T fallback) {
        match this {
            Ok(v) => {
                return v;
            }
            Err(_) => {
                return fallback;
            }
        }
    }
}

enum Option<T> {
    None,
    Some(T value);

    boolean isPresent() {
        match this {
            None => {
                return false;
            }
            Some(_) => {
                return true;
            }
        }
    }

    boolean isEmpty() {
        return !this.isPresent();
    }

    T orElse(T fallback) {
        match this {
            None => {
                return fallback;
            }
            Some(v) => {
                return v;
            }
        }
    }
}
";

/// The declarations of standard module `name`, followed by stubs for its deprecated function
/// names (`super::names`), which the checker accepts with a warning.
pub fn module_source(name: &str) -> Option<&'static str> {
    static SOURCES: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();
    let all = SOURCES.get_or_init(|| {
        MODULES
            .iter()
            .map(|&(n, s)| (n, format!("{s}{}", super::names::std_alias_stubs(n, s))))
            .collect()
    });
    all.iter()
        .find(|(n, _)| *n == name)
        .map(|(_, s)| s.as_str())
}

/// Std functions that return the prelude's `Option<String>`: the host answers with the text
/// (`Some`) or `HostValue::Unit` (`None`).
pub fn returns_option(module: &str, function: &str) -> bool {
    matches!((module, function), ("io", "readLine") | ("env", "get"))
}

// Process-level modules: they reach the terminal and the environment of the user who started
// `qxide run`, so only the CLI offers them (never the playground, the REPL or a desktop app,
// and never to dependencies; see `link::std_import`).
const PROCESS_MODULES: [&str; 2] = ["io", "env"];

/// Whether code may import a standard module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// Not offered by this host at all (`std.app` in `qxide run`): names the host.
    Unavailable(&'static str),
    /// Offered, but not granted: says how to grant it.
    Denied(&'static str),
}

/// Which standard modules a host offers and the program was granted.
#[derive(Debug, Clone)]
pub struct Permissions {
    access: Vec<(&'static str, Access)>,
    // `extern` declarations (src/lang/ffi.rs): native code outside the interpreter's checks.
    ffi: Access,
}

const IN_CLI: &str = "`qxide run`";
const IN_PLAYGROUND: &str = "the playground";
const IN_REPL: &str = "the REPL";
const GRANT_CLI_FS: &str = "`--allow fs`";
const GRANT_APP: &str = "`[app] permissions` in `qxide.toml`";
const IN_APP: &str = "a desktop app";
const GRANT_CLI_FFI: &str = "`--allow ffi`";

impl Permissions {
    // Pure modules (`std.math`) have no effects, so every host allows them.
    fn with(f: impl Fn(&str) -> Access) -> Self {
        let access = |m: &str| {
            if super::pure::is_pure_module(m) {
                Access::Allowed
            } else {
                f(m)
            }
        };
        Permissions {
            access: MODULES.iter().map(|(m, _)| (*m, access(m))).collect(),
            ffi: Access::Unavailable(IN_CLI),
        }
    }

    // Hosts other than the CLI never load native code.
    fn without_ffi(mut self, host: &'static str) -> Self {
        self.ffi = Access::Unavailable(host);
        self
    }

    /// `qxide run`/`check`: logging, the clock, the terminal and the environment always, files
    /// with `--allow fs`.
    pub fn cli(allow_fs: bool) -> Self {
        Self::with(|m| match m {
            "log" | "time" | "io" | "env" => Access::Allowed,
            "fs" if allow_fs => Access::Allowed,
            "fs" => Access::Denied(GRANT_CLI_FS),
            _ => Access::Unavailable(IN_CLI),
        })
        .with_ffi(false)
    }

    /// `extern` declarations: offered by the CLI only when this build can call native code, and
    /// granted only with `--allow ffi`.
    pub fn with_ffi(mut self, allow: bool) -> Self {
        self.ffi = if !super::ffi::SUPPORTED {
            Access::Unavailable(super::ffi::NO_FFI)
        } else if allow {
            Access::Allowed
        } else {
            Access::Denied(GRANT_CLI_FFI)
        };
        self
    }

    pub fn ffi(&self) -> Access {
        self.ffi
    }

    /// The browser playground: logging only.
    #[allow(dead_code)]
    pub fn playground() -> Self {
        Self::with(|m| match m {
            "log" => Access::Allowed,
            _ => Access::Unavailable(IN_PLAYGROUND),
        })
        .without_ffi(IN_PLAYGROUND)
    }

    /// The REPL replays the session on every input, so effects other than logging are refused.
    pub fn repl() -> Self {
        Self::with(|m| match m {
            "log" => Access::Allowed,
            _ => Access::Unavailable(IN_REPL),
        })
        .without_ffi(IN_REPL)
    }

    /// A desktop app: `std.log` always, every other module only if listed in `[app] permissions`.
    #[allow(dead_code)]
    pub fn app(granted: &[String]) -> Self {
        Self::with(|m| {
            if PROCESS_MODULES.contains(&m) {
                Access::Unavailable(IN_APP)
            } else if m == "log" || granted.iter().any(|g| g == m) {
                Access::Allowed
            } else {
                Access::Denied(GRANT_APP)
            }
        })
        .without_ffi(IN_APP)
    }

    pub fn access(&self, module: &str) -> Option<Access> {
        self.access
            .iter()
            .find(|(m, _)| *m == module)
            .map(|(_, a)| *a)
    }

    /// Permission names accepted in `[app] permissions`.
    #[allow(dead_code)]
    pub fn known(name: &str) -> bool {
        module_source(name).is_some() && !PROCESS_MODULES.contains(&name)
    }
}

/// A build-time value passed to or returned from a std function.
#[derive(Debug, Clone, PartialEq)]
pub enum HostValue {
    Unit,
    Int(i64),
    Double(f64),
    Bool(bool),
    Str(String),
    /// A `String[]` result (`std.fs.list`).
    Texts(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdErrorKind {
    /// The module is not offered by this host (Q0702).
    Unavailable,
    /// A file operation failed (Q0704).
    Io,
    /// A path outside the data folder or otherwise not allowed (Q0705).
    Path,
    /// An argument out of range (Q0706).
    Argument,
    /// An HTTP request failed: network error, status other than 2xx, body too large or not
    /// UTF-8 (Q0707).
    Http,
    /// A URL that is not https or whose host is not in `[app] http_hosts` (Q0708).
    Url,
    /// The call was cancelled (Q0713).
    Cancelled,
    /// A native library or function of an `extern` declaration could not be loaded (Q0717).
    Ffi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdError {
    pub kind: StdErrorKind,
    pub message: String,
}

impl StdError {
    pub fn new(kind: StdErrorKind, message: String) -> Self {
        StdError { kind, message }
    }
}

pub type StdResult = Result<HostValue, StdError>;

/// Runs standard-library calls for the interpreter. `module` is `fs` for `std.fs.readString`.
pub trait Host {
    fn call(&mut self, module: &str, function: &str, args: Vec<HostValue>) -> StdResult;

    /// Polled between shots and every few thousand interpreter steps.
    fn cancelled(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

/// `info: message`, the line `std.log` writes in the CLI, the REPL and the playground.
pub fn log_line(level: LogLevel, message: &str) -> String {
    format!("{}: {message}", level.as_str())
}

pub type LogSink = Box<dyn FnMut(LogLevel, &str) + Send>;

/// `std.log`, `std.time`, `std.fs` and (when the embedder supplies a transport) `std.http` on
/// the real OS. Other modules are left to the embedder.
pub struct NativeStd {
    /// Root of every `std.fs` path.
    pub data_root: PathBuf,
    pub log: LogSink,
    pub cancel: Option<Arc<AtomicBool>>,
    /// `std.http`; `None` where the host has no network access.
    pub http: Option<HttpAccess>,
    /// The arguments after `--` of `qxide run`, passed to `main(String[] args)`.
    pub args: Vec<String>,
    /// Native calls of `extern` declarations; enabled only by `--allow ffi`.
    pub ffi: super::ffi::Ffi,
}

/// An HTTP response as the transport read it; the body is at most `MAX_HTTP_BYTES + 1` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Performs one GET of an already validated https URL. It must stop reading after
/// `MAX_HTTP_BYTES + 1` body bytes and give up when the second argument reports cancellation.
pub type HttpGet = Box<dyn Fn(&str, &dyn Fn() -> bool) -> Result<HttpReply, String> + Send>;

/// The hosts an app may reach and how requests are made (the app runtime supplies `curl`).
pub struct HttpAccess {
    /// Lowercase host names from `[app] http_hosts`, matched exactly.
    pub hosts: Vec<String>,
    pub get: HttpGet,
}

/// Largest file `std.fs.readString` reads.
pub const MAX_READ_BYTES: u64 = 16 << 20;
/// Largest response body `std.http.get` returns.
pub const MAX_HTTP_BYTES: usize = 16 << 20;
/// Longest URL `std.http.get` accepts.
pub const MAX_URL_LEN: usize = 2048;
/// Longest single `std.time.sleep`.
pub const MAX_SLEEP_MS: i64 = 60_000;
/// Most entries `std.fs.list` returns.
pub const MAX_LIST_ENTRIES: usize = 1 << 20;

fn str_arg(args: &[HostValue], i: usize) -> &str {
    match args.get(i) {
        Some(HostValue::Str(s)) => s,
        // The checker guarantees argument types; an empty string fails path validation anyway.
        _ => "",
    }
}

fn int_arg(args: &[HostValue], i: usize) -> i64 {
    match args.get(i) {
        Some(HostValue::Int(n)) => *n,
        _ => 0,
    }
}

impl NativeStd {
    pub fn new(data_root: PathBuf, log: LogSink) -> Self {
        NativeStd {
            data_root,
            log,
            cancel: None,
            http: None,
            args: Vec::new(),
            ffi: super::ffi::Ffi::default(),
        }
    }

    /// `std.http.get`: an https URL on an allowed host, a 2xx status and a UTF-8 body of at most
    /// `MAX_HTTP_BYTES`.
    fn http_get(&self, url: &str) -> StdResult {
        let Some(http) = &self.http else {
            return Err(StdError::new(
                StdErrorKind::Unavailable,
                msg::std_unavailable("std.http", "this host"),
            ));
        };
        let url = allowed_url(url, &http.hosts)?;
        let fail = |m: String| StdError::new(StdErrorKind::Http, m);
        let reply = (http.get)(url, &|| self.is_cancelled()).map_err(|e| {
            if self.is_cancelled() {
                StdError::new(StdErrorKind::Cancelled, msg::cancelled())
            } else {
                fail(msg::http_failed(url, &e))
            }
        })?;
        if !(200..300).contains(&reply.status) {
            return Err(fail(msg::http_status(url, reply.status)));
        }
        if reply.body.len() > MAX_HTTP_BYTES {
            return Err(fail(msg::http_too_large(url, MAX_HTTP_BYTES >> 20)));
        }
        String::from_utf8(reply.body)
            .map(HostValue::Str)
            .map_err(|_| fail(msg::http_not_utf8(url)))
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// Handles `log`, `time` and `fs`; anything else is `Unavailable`.
    pub fn call(&mut self, module: &str, function: &str, args: &[HostValue]) -> StdResult {
        match (module, function) {
            ("log", level) => {
                let level = match level {
                    "warn" => LogLevel::Warn,
                    "error" => LogLevel::Error,
                    _ => LogLevel::Info,
                };
                (self.log)(level, str_arg(args, 0));
                Ok(HostValue::Unit)
            }
            ("time", "currentTimeMillis") => Ok(HostValue::Int(now_millis())),
            ("time", "nowIso") => Ok(HostValue::Str(iso_utc(now_millis()))),
            ("time", "sleep") => self.sleep(int_arg(args, 0)),
            ("time", "monotonicMillis") => Ok(HostValue::Int(monotonic_millis())),
            ("io", f) => terminal(f, str_arg(args, 0)),
            ("env", "get") => {
                Ok(std::env::var(str_arg(args, 0)).map_or(HostValue::Unit, HostValue::Str))
            }
            ("process", "arg_count") => Ok(HostValue::Int(self.args.len() as i64)),
            ("process", "arg") => Ok(usize::try_from(int_arg(args, 0))
                .ok()
                .and_then(|i| self.args.get(i))
                .map_or(HostValue::Unit, |a| HostValue::Str(a.clone()))),
            ("fs", f) => self.fs(f, args),
            ("http", "get") => self.http_get(str_arg(args, 0)),
            ("ffi", f) => self.ffi.call(f, args),
            _ => Err(StdError::new(
                StdErrorKind::Unavailable,
                msg::std_unavailable(&format!("std.{module}"), "this host"),
            )),
        }
    }

    fn sleep(&self, ms: i64) -> StdResult {
        if !(0..=MAX_SLEEP_MS).contains(&ms) {
            return Err(StdError::new(
                StdErrorKind::Argument,
                msg::std_sleep_range(ms, MAX_SLEEP_MS),
            ));
        }
        let mut left = Duration::from_millis(ms as u64);
        let step = Duration::from_millis(20);
        while !left.is_zero() {
            if self.is_cancelled() {
                return Err(StdError::new(StdErrorKind::Cancelled, msg::cancelled()));
            }
            let d = left.min(step);
            std::thread::sleep(d);
            left -= d;
        }
        Ok(HostValue::Unit)
    }

    // A path a program names: a file or folder given on the command line (`qxide run f.qx
    // --allow fs -- notes.txt`) or a path below such a folder, read-only and relative to the
    // current directory; otherwise a path inside the data folder.
    fn fs_path(&self, rel: &str, write: bool) -> Result<PathBuf, StdError> {
        for a in self.args.iter().filter(|a| !a.is_empty()) {
            let below = rel
                .strip_prefix(a.as_str())
                .filter(|r| a.ends_with(['/', '\\']) || r.starts_with(['/', '\\']))
                .map(|r| r.trim_start_matches(['/', '\\']))
                .filter(|r| !r.is_empty());
            if rel != a && below.is_none() {
                continue;
            }
            if write {
                return Err(StdError::new(
                    StdErrorKind::Path,
                    msg::std_named_read_only(rel),
                ));
            }
            let named = PathBuf::from(a);
            return match below {
                None => Ok(named),
                // The rest must stay inside the named folder, like data-folder paths.
                Some(r) => {
                    let root = named
                        .canonicalize()
                        .map_err(|_| StdError::new(StdErrorKind::Path, msg::std_bad_path(rel)))?;
                    confine(&root, r)
                }
            };
        }
        confine(&self.data_root, rel)
    }

    fn fs(&self, function: &str, args: &[HostValue]) -> StdResult {
        let rel = str_arg(args, 0);
        let write = matches!(function, "writeString" | "appendString" | "remove");
        let path = self.fs_path(rel, write)?;
        let io =
            |e: std::io::Error| StdError::new(StdErrorKind::Io, msg::std_io(rel, &e.to_string()));
        match function {
            "readString" => {
                let meta = std::fs::metadata(&path).map_err(io)?;
                if meta.len() > MAX_READ_BYTES {
                    return Err(StdError::new(
                        StdErrorKind::Io,
                        msg::std_file_too_large(rel, MAX_READ_BYTES >> 20),
                    ));
                }
                let bytes = std::fs::read(&path).map_err(io)?;
                String::from_utf8(bytes)
                    .map(HostValue::Str)
                    .map_err(|_| StdError::new(StdErrorKind::Io, msg::std_not_utf8(rel)))
            }
            "writeString" | "appendString" => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(io)?;
                }
                // Re-check after creating folders: a symlinked folder may point elsewhere.
                confine(&self.data_root, rel)?;
                let text = str_arg(args, 1);
                if function == "writeString" {
                    std::fs::write(&path, text).map_err(io)?;
                } else {
                    use std::io::Write;
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .and_then(|mut f| f.write_all(text.as_bytes()))
                        .map_err(io)?;
                }
                Ok(HostValue::Unit)
            }
            "exists" => Ok(HostValue::Bool(path.is_file())),
            "isDirectory" => Ok(HostValue::Bool(path.is_dir())),
            // Entry names in byte order, so every platform lists a folder the same way; at most
            // `MAX_LIST_ENTRIES`.
            "list" => {
                let mut names = Vec::new();
                for entry in std::fs::read_dir(&path).map_err(io)? {
                    let entry = entry.map_err(io)?;
                    let Ok(name) = entry.file_name().into_string() else {
                        return Err(StdError::new(StdErrorKind::Io, msg::std_not_utf8(rel)));
                    };
                    names.push(name);
                    if names.len() > MAX_LIST_ENTRIES {
                        return Err(StdError::new(
                            StdErrorKind::Io,
                            msg::std_list_too_large(rel, MAX_LIST_ENTRIES),
                        ));
                    }
                }
                names.sort();
                Ok(HostValue::Texts(names))
            }
            "remove" => match std::fs::remove_file(&path) {
                Ok(()) => Ok(HostValue::Unit),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HostValue::Unit),
                Err(e) => Err(io(e)),
            },
            _ => Err(StdError::new(
                StdErrorKind::Unavailable,
                msg::std_unavailable(&format!("std.fs.{function}"), "this host"),
            )),
        }
    }
}

impl Host for NativeStd {
    fn call(&mut self, module: &str, function: &str, args: Vec<HostValue>) -> StdResult {
        NativeStd::call(self, module, function, &args)
    }

    fn cancelled(&self) -> bool {
        self.is_cancelled()
    }
}

/// A host that refuses every effect: for `qxide qasm` (only `std.time` is read) and as a
/// fallback. `std.log` is discarded.
pub struct NoEffects {
    pub what: &'static str,
    /// The arguments of `main(String[] args)`: the circuit may depend on them.
    pub args: Vec<String>,
}

impl Host for NoEffects {
    fn call(&mut self, module: &str, function: &str, args: Vec<HostValue>) -> StdResult {
        match (module, function) {
            ("process", "arg_count") => Ok(HostValue::Int(self.args.len() as i64)),
            ("process", "arg") => Ok(usize::try_from(int_arg(&args, 0))
                .ok()
                .and_then(|i| self.args.get(i))
                .map_or(HostValue::Unit, |a| HostValue::Str(a.clone()))),
            ("log", _) => Ok(HostValue::Unit),
            ("time", "currentTimeMillis") => Ok(HostValue::Int(now_millis())),
            ("time", "nowIso") => Ok(HostValue::Str(iso_utc(now_millis()))),
            ("time", "sleep") => Ok(HostValue::Unit),
            ("time", "monotonicMillis") => Ok(HostValue::Int(monotonic_millis())),
            _ => Err(StdError::new(
                StdErrorKind::Unavailable,
                msg::std_unavailable(&format!("std.{module}.{function}"), self.what),
            )),
        }
    }
}

/// Collects `std.log` lines and refuses everything else: the REPL and the playground.
#[derive(Default)]
pub struct LogOnly {
    pub lines: Vec<String>,
}

impl Host for LogOnly {
    fn call(&mut self, module: &str, function: &str, args: Vec<HostValue>) -> StdResult {
        if module == "log" {
            let level = match function {
                "warn" => LogLevel::Warn,
                "error" => LogLevel::Error,
                _ => LogLevel::Info,
            };
            self.lines.push(log_line(level, str_arg(&args, 0)));
            return Ok(HostValue::Unit);
        }
        Err(StdError::new(
            StdErrorKind::Unavailable,
            msg::std_unavailable(&format!("std.{module}"), "this host"),
        ))
    }
}

// `std.io` on the process's own stdin and stdout. Output is written and flushed at once, so it
// appears while the program runs (before any `println` output, which is rendered per shot).
fn terminal(function: &str, text: &str) -> StdResult {
    use std::io::{BufRead, Read, Write};
    let io =
        |e: std::io::Error| StdError::new(StdErrorKind::Io, msg::std_io("stdin", &e.to_string()));
    let utf8 = |bytes: Vec<u8>| {
        String::from_utf8(bytes)
            .map_err(|_| StdError::new(StdErrorKind::Io, msg::std_not_utf8("stdin")))
    };
    let too_large = || {
        StdError::new(
            StdErrorKind::Io,
            msg::std_file_too_large("stdin", MAX_READ_BYTES >> 20),
        )
    };
    match function {
        "write" | "writeLine" | "writeErr" | "writeErrLine" => {
            let nl: &[u8] = if function.ends_with("Line") {
                b"\n"
            } else {
                b""
            };
            let err = function.starts_with("writeErr");
            let mut out: Box<dyn Write> = if err {
                Box::new(std::io::stderr().lock())
            } else {
                Box::new(std::io::stdout().lock())
            };
            out.write_all(text.as_bytes())
                .and_then(|()| out.write_all(nl))
                .and_then(|()| out.flush())
                .map_err(|e| {
                    let name = if err { "stderr" } else { "stdout" };
                    StdError::new(StdErrorKind::Io, msg::std_io(name, &e.to_string()))
                })?;
            Ok(HostValue::Unit)
        }
        "readLine" => {
            let mut buf = Vec::new();
            std::io::stdin()
                .lock()
                .take(MAX_READ_BYTES + 1)
                .read_until(b'\n', &mut buf)
                .map_err(io)?;
            if buf.is_empty() {
                return Ok(HostValue::Unit);
            }
            if buf.len() as u64 > MAX_READ_BYTES {
                return Err(too_large());
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
            }
            utf8(buf).map(HostValue::Str)
        }
        "readAll" => {
            let mut buf = Vec::new();
            std::io::stdin()
                .lock()
                .take(MAX_READ_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(io)?;
            if buf.len() as u64 > MAX_READ_BYTES {
                return Err(too_large());
            }
            utf8(buf).map(HostValue::Str)
        }
        _ => Err(StdError::new(
            StdErrorKind::Unavailable,
            msg::std_unavailable(&format!("std.io.{function}"), "this host"),
        )),
    }
}

/// Milliseconds since the first call in this process: only differences are meaningful.
pub fn monotonic_millis() -> i64 {
    // `Instant` is not available on wasm32-unknown-unknown (the playground has no `std.time`).
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = *START.get_or_init(std::time::Instant::now);
        i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `2026-11-21T02:03:04.005Z` for Unix milliseconds (proleptic Gregorian, UTC).
pub fn iso_utc(ms: i64) -> String {
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

// Device names Windows reserves in every directory, with or without an extension; the same list
// as `RESERVED` in src/pkg/archive.rs.
const RESERVED: &[&str] = &[
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

/// Whether `h` may appear in `[app] http_hosts`: a lowercase DNS name (letters, digits, `-` and
/// `.`; labels of 1 to 63 characters that neither start nor end with `-`), at most 253 long.
pub fn valid_http_host(h: &str) -> bool {
    h.len() <= 253
        && h.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Checks a `std.http.get` URL: `https://` (scheme in any case), a host listed in `hosts`, port
/// 443 or none, no user info, no spaces, control characters or backslashes, and at most
/// `MAX_URL_LEN` bytes. Returns the URL unchanged.
pub fn allowed_url<'a>(url: &'a str, hosts: &[String]) -> Result<&'a str, StdError> {
    let bad = || StdError::new(StdErrorKind::Url, msg::http_bad_url(url));
    if url.len() > MAX_URL_LEN
        || url
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b == b'\\' || b >= 0x80)
    {
        return Err(bad());
    }
    let rest = url
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..])
        .ok_or_else(bad)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(bad());
    }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => return Err(bad()),
        None => authority,
    };
    let host = host.to_ascii_lowercase();
    if !valid_http_host(&host) {
        return Err(bad());
    }
    if !hosts.contains(&host) {
        return Err(StdError::new(
            StdErrorKind::Url,
            msg::http_host_denied(&host),
        ));
    }
    Ok(url)
}

/// Whether path segment `seg` names a Windows device (`CON`, `nul.txt`, `COM1`), with or without
/// an extension. Windows ignores spaces at the end of the stem too, so `CON .txt` is `CON`.
pub fn reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
    RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r))
}

/// Resolves a `std.fs` path inside `root`. Only plain relative paths are accepted: no absolute
/// paths, drive letters, UNC prefixes, `..`, reserved device names or empty segments, and no
/// existing part of the path may lead (through a symlink) outside `root`.
pub fn confine(root: &Path, rel: &str) -> Result<PathBuf, StdError> {
    let bad = || StdError::new(StdErrorKind::Path, msg::std_bad_path(rel));
    if rel.is_empty() || rel.len() > 1024 || rel.contains('\0') || rel.contains(':') {
        return Err(bad());
    }
    let norm = rel.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(bad());
    }
    let mut out = root.to_path_buf();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            if seg.is_empty() {
                return Err(bad());
            }
            continue;
        }
        if seg == ".." || reserved_name(seg) || seg.ends_with(['.', ' ']) {
            return Err(bad());
        }
        out.push(seg);
    }
    if !Path::new(&norm)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(bad());
    }
    // Security: the root itself must not be a symlink or junction (B-A2); an absent root has
    // nothing below it yet.
    let root_c = match root.symlink_metadata() {
        Ok(m) if m.file_type().is_symlink() => return Err(bad()),
        Ok(_) => root.canonicalize().map_err(|_| bad())?,
        Err(_) => return Ok(out),
    };
    // Symlinks: the deepest existing ancestor must still be inside the canonical root, and an
    // entry that exists but does not resolve (a dangling symlink) is refused (B-A1).
    let mut probe = out.clone();
    loop {
        match probe.canonicalize() {
            Ok(c) if c.starts_with(&root_c) => break,
            Ok(_) => return Err(bad()),
            Err(_) if probe.symlink_metadata().is_ok() => return Err(bad()),
            Err(_) => {}
        }
        if !probe.pop() || !probe.starts_with(root) {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_795_226_584_005), "2026-11-21T02:03:04.005Z");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_utc(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn confine_rejects_escapes() {
        let root = std::env::temp_dir().join("qxide-confine-test");
        std::fs::create_dir_all(&root).unwrap();
        for bad in [
            "",
            "/etc/passwd",
            "\\x",
            "C:\\x",
            "c:x",
            "\\\\server\\share\\x",
            "../x",
            "a/../../x",
            "a//b",
            "CON",
            "nul.txt",
            "a/aux",
            "x.",
            "x ",
            "a\0b",
            // B-A11: the rest of the device names `src/pkg/archive.rs` rejects, and a stem with
            // trailing spaces, which Windows strips.
            "CONIN$",
            "conout$.txt",
            "COM\u{b9}",
            "lpt\u{b3}.log",
            "CON .txt",
            "a/nul  .x",
        ] {
            assert!(confine(&root, bad).is_err(), "{bad:?} should be rejected");
        }
        for good in ["a.txt", "dir/b.txt", "./c.txt", "dir\\d.txt", ".hidden"] {
            let p = confine(&root, good).unwrap();
            assert!(p.starts_with(&root), "{good:?}");
        }
    }

    #[test]
    fn fs_round_trip_and_errors() {
        let root = std::env::temp_dir().join(format!("qxide-fs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut s = NativeStd::new(root.clone(), Box::new(|_, _| {}));
        let p = |v: &str| HostValue::Str(v.into());
        s.call("fs", "writeString", &[p("d/a.txt"), p("one")])
            .unwrap();
        s.call("fs", "appendString", &[p("d/a.txt"), p(" two")])
            .unwrap();
        assert_eq!(
            s.call("fs", "readString", &[p("d/a.txt")]).unwrap(),
            p("one two")
        );
        assert_eq!(
            s.call("fs", "exists", &[p("d/a.txt")]).unwrap(),
            HostValue::Bool(true)
        );
        s.call("fs", "remove", &[p("d/a.txt")]).unwrap();
        s.call("fs", "remove", &[p("d/a.txt")]).unwrap();
        let e = s.call("fs", "readString", &[p("d/a.txt")]).unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Io);
        let e = s.call("fs", "readString", &[p("../a.txt")]).unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Path);
        let e = s
            .call("time", "sleep", &[HostValue::Int(60_001)])
            .unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Argument);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Makes a symlink for the escape tests. Windows needs Developer Mode or admin rights: without
    /// them the test is skipped locally, but fails on CI so the check never silently disappears.
    fn symlink(target: &Path, link: &Path, dir: bool) -> bool {
        #[cfg(unix)]
        let r = {
            let _ = dir;
            std::os::unix::fs::symlink(target, link)
        };
        #[cfg(windows)]
        let r = if dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        };
        #[cfg(not(any(unix, windows)))]
        let r: std::io::Result<()> = {
            let _ = (target, link, dir);
            Err(std::io::ErrorKind::Unsupported.into())
        };
        match r {
            Ok(()) => true,
            Err(e) if std::env::var_os("CI").is_none() => {
                eprintln!("skipping symlink test: cannot create symlinks here ({e})");
                false
            }
            Err(e) => panic!("cannot create a symlink on CI: {e}"),
        }
    }

    // Stage 2c: files and folders named on the command line are readable (and listable)
    // relative to the current directory; they cannot be written, and paths below a named folder
    // stay inside it. Anything else is still confined to the data folder.
    #[test]
    fn fs_reads_paths_named_on_the_command_line() {
        let base = scratch("named");
        let (root, dir) = (base.join("data"), base.join("in"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("b.txt"), "bee").unwrap();
        std::fs::write(dir.join("a.txt"), "ay").unwrap();
        std::fs::write(base.join("secret.txt"), "no").unwrap();
        let named = dir.join("a.txt").to_string_lossy().into_owned();
        let folder = dir.to_string_lossy().into_owned();
        let mut s = NativeStd::new(root.clone(), Box::new(|_, _| {}));
        s.args = vec![named.clone(), folder.clone(), String::new()];
        let p = |v: &str| HostValue::Str(v.into());
        assert_eq!(s.call("fs", "readString", &[p(&named)]).unwrap(), p("ay"));
        assert_eq!(
            s.call("fs", "exists", &[p(&named)]).unwrap(),
            HostValue::Bool(true)
        );
        let below = format!("{folder}/b.txt");
        assert_eq!(s.call("fs", "readString", &[p(&below)]).unwrap(), p("bee"));
        let below = format!("{folder}\\b.txt");
        assert_eq!(s.call("fs", "readString", &[p(&below)]).unwrap(), p("bee"));
        assert_eq!(
            s.call("fs", "list", &[p(&folder)]).unwrap(),
            HostValue::Texts(vec!["a.txt".into(), "b.txt".into(), "sub".into()])
        );
        assert_eq!(
            s.call("fs", "isDirectory", &[p(&format!("{folder}/sub"))])
                .unwrap(),
            HostValue::Bool(true)
        );
        // Read-only: writing, appending and removing a named path fail.
        for f in ["writeString", "appendString", "remove"] {
            let e = s.call("fs", f, &[p(&named), p("x")]).unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Path, "{f}");
            let e = s
                .call("fs", f, &[p(&format!("{folder}/new.txt")), p("x")])
                .unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Path, "{f}");
        }
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "ay");
        // Below a named folder, `..` cannot climb out.
        for bad in ["/../secret.txt", "/sub/../../secret.txt"] {
            let e = s
                .call("fs", "readString", &[p(&format!("{folder}{bad}"))])
                .unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Path, "{bad}");
        }
        // A prefix of a name is not the name: `in2/x` is not below `in`.
        let e = s
            .call("fs", "readString", &[p(&format!("{folder}2/x.txt"))])
            .unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Path);
        // Paths nobody named still resolve inside the data folder.
        let other = base.join("secret.txt").to_string_lossy().into_owned();
        let e = s.call("fs", "readString", &[p(&other)]).unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Path);
        s.call("fs", "writeString", &[p("out/r.txt"), p("ok")])
            .unwrap();
        assert_eq!(
            s.call("fs", "list", &[p(".")]).unwrap(),
            HostValue::Texts(vec!["out".into()])
        );
        assert_eq!(
            s.call("fs", "isDirectory", &[p("out/r.txt")]).unwrap(),
            HostValue::Bool(false)
        );
        // Without arguments (every host but `qxide run`), nothing outside the data folder.
        s.args.clear();
        let e = s.call("fs", "readString", &[p(&named)]).unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Path);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qxide-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // B-A1: a symlink inside the data root whose target does not exist yet must not let
    // `writeString`/`appendString` create that target outside the root.
    #[test]
    fn fs_refuses_dangling_symlink_escape() {
        let base = scratch("ba1");
        let (root, outside) = (base.join("data"), base.join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("victim.txt");
        if !symlink(&target, &root.join("notes.txt"), false)
            || !symlink(&outside.join("newdir"), &root.join("sub"), true)
        {
            return;
        }
        let mut s = NativeStd::new(root.clone(), Box::new(|_, _| {}));
        let p = |v: &str| HostValue::Str(v.into());
        for f in ["writeString", "appendString"] {
            let e = s.call("fs", f, &[p("notes.txt"), p("x")]).unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Path, "{f}");
            let e = s.call("fs", f, &[p("sub/x.txt"), p("x")]).unwrap_err();
            assert_eq!(
                e.kind,
                StdErrorKind::Path,
                "{f} through a dangling folder link"
            );
        }
        assert!(!target.exists(), "write escaped the data root");
        assert!(
            !outside.join("newdir").exists(),
            "folder created outside the data root"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // B-A2: the data root itself may be a symlink (or a Windows junction) to another folder.
    #[test]
    fn fs_refuses_symlinked_data_root() {
        let base = scratch("ba2");
        let outside = base.join("home");
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(windows)]
        {
            // A junction needs no privilege on Windows, so this part runs even without symlinks.
            let jroot = base.join("jdata");
            let ok = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&jroot)
                .arg(&outside)
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "mklink /J failed");
            let p = |v: &str| HostValue::Str(v.into());
            let mut s = NativeStd::new(jroot.clone(), Box::new(|_, _| {}));
            let e = s
                .call("fs", "writeString", &[p("b.txt"), p("x")])
                .unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Path);
            assert!(
                !outside.join("b.txt").exists(),
                "write went through the junction"
            );
        }
        let root = base.join("data");
        if !symlink(&outside, &root, true) {
            return;
        }
        let mut s = NativeStd::new(root.clone(), Box::new(|_, _| {}));
        let p = |v: &str| HostValue::Str(v.into());
        let e = s
            .call("fs", "writeString", &[p("a.txt"), p("x")])
            .unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Path);
        assert!(confine(&root, "a.txt").is_err());
        assert!(
            !outside.join("a.txt").exists(),
            "write went through the root link"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fs_allows_symlinks_that_stay_inside() {
        let base = scratch("fsin");
        let root = base.join("data");
        std::fs::create_dir_all(root.join("real")).unwrap();
        if !symlink(&root.join("real"), &root.join("alias"), true) {
            return;
        }
        let mut s = NativeStd::new(root.clone(), Box::new(|_, _| {}));
        let p = |v: &str| HostValue::Str(v.into());
        s.call("fs", "writeString", &[p("alias/a.txt"), p("ok")])
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("real").join("a.txt")).unwrap(),
            "ok"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn http_urls_must_be_https_on_listed_hosts() {
        let hosts = vec!["api.example.com".to_string(), "10.0.0.1".to_string()];
        for ok in [
            "https://api.example.com",
            "https://api.example.com/v1/items?q=a&b=%20#top",
            "HTTPS://API.Example.COM/x",
            "https://api.example.com:443/x",
            "https://10.0.0.1/",
        ] {
            assert_eq!(allowed_url(ok, &hosts), Ok(ok), "{ok}");
        }
        for (bad, kind) in [
            ("http://api.example.com/", StdErrorKind::Url),
            ("ftp://api.example.com/", StdErrorKind::Url),
            ("https://", StdErrorKind::Url),
            ("https:/api.example.com", StdErrorKind::Url),
            ("https://evil.com/", StdErrorKind::Url),
            ("https://api.example.com.evil.com/", StdErrorKind::Url),
            ("https://evil.com#@api.example.com", StdErrorKind::Url),
            ("https://user@api.example.com/", StdErrorKind::Url),
            ("https://api.example.com:8443/", StdErrorKind::Url),
            ("https://api.example.com:/", StdErrorKind::Url),
            ("https://[::1]/", StdErrorKind::Url),
            ("https://api.example.com/a b", StdErrorKind::Url),
            ("https://api.example.com\\@evil.com/", StdErrorKind::Url),
            ("https://api.example.com/\n", StdErrorKind::Url),
            ("https://api%2eexample.com/", StdErrorKind::Url),
            ("https://äpi.example.com/", StdErrorKind::Url),
        ] {
            let e = allowed_url(bad, &hosts).unwrap_err();
            assert_eq!(e.kind, kind, "{bad}");
        }
        let long = format!("https://api.example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(allowed_url(&long, &hosts).is_err());
        assert!(valid_http_host("a-1.b.example"));
        for h in [
            "", "A.com", "-a.com", "a-.com", "a..com", "a.com.", "*.a.com", "a_b.com",
        ] {
            assert!(!valid_http_host(h), "{h:?}");
        }
    }

    fn with_http(
        reply: Result<HttpReply, String>,
    ) -> (NativeStd, Arc<std::sync::Mutex<Vec<String>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let mut s = NativeStd::new(std::env::temp_dir(), Box::new(|_, _| {}));
        s.http = Some(HttpAccess {
            hosts: vec!["api.example.com".into()],
            get: Box::new(move |url, _cancelled| {
                log.lock().unwrap().push(url.to_string());
                reply.clone()
            }),
        });
        (s, seen)
    }

    #[test]
    fn http_get_returns_text_bodies_of_2xx_replies() {
        let url = HostValue::Str("https://api.example.com/v1".into());
        let ok = |status, body: &[u8]| {
            Ok(HttpReply {
                status,
                body: body.to_vec(),
            })
        };
        let (mut s, seen) = with_http(ok(200, "héllo".as_bytes()));
        assert_eq!(
            s.call("http", "get", std::slice::from_ref(&url)),
            Ok(HostValue::Str("héllo".into()))
        );
        assert_eq!(*seen.lock().unwrap(), ["https://api.example.com/v1"]);
        let (mut s, _) = with_http(ok(204, b""));
        assert_eq!(
            s.call("http", "get", std::slice::from_ref(&url)),
            Ok(HostValue::Str(String::new()))
        );
        for reply in [
            ok(404, b"not found"),
            ok(301, b""),
            ok(200, &[0xff, 0xfe]),
            ok(200, &vec![b'a'; MAX_HTTP_BYTES + 1]),
            Err("could not resolve host".into()),
        ] {
            let (mut s, _) = with_http(reply);
            let e = s
                .call("http", "get", std::slice::from_ref(&url))
                .unwrap_err();
            assert_eq!(e.kind, StdErrorKind::Http, "{}", e.message);
        }
        // Refused URLs never reach the transport.
        let (mut s, seen) = with_http(ok(200, b"x"));
        let e = s
            .call("http", "get", &[HostValue::Str("https://evil.com/".into())])
            .unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Url);
        assert!(seen.lock().unwrap().is_empty());
        // A cancelled request is reported as a cancellation, not as a network error.
        let (mut s, _) = with_http(Err("killed".into()));
        s.cancel = Some(Arc::new(AtomicBool::new(true)));
        let e = s.call("http", "get", &[url]).unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Cancelled);
        // Hosts without a transport (the CLI) do not offer `std.http`.
        let mut cli = NativeStd::new(std::env::temp_dir(), Box::new(|_, _| {}));
        let e = cli
            .call(
                "http",
                "get",
                &[HostValue::Str("https://api.example.com/".into())],
            )
            .unwrap_err();
        assert_eq!(e.kind, StdErrorKind::Unavailable);
    }

    #[test]
    fn permissions_by_host() {
        let cli = Permissions::cli(false);
        assert_eq!(cli.access("time"), Some(Access::Allowed));
        assert!(matches!(cli.access("fs"), Some(Access::Denied(_))));
        assert!(matches!(cli.access("app"), Some(Access::Unavailable(_))));
        assert_eq!(Permissions::cli(true).access("fs"), Some(Access::Allowed));
        let app = Permissions::app(&["fs".into()]);
        assert_eq!(app.access("log"), Some(Access::Allowed));
        assert_eq!(app.access("fs"), Some(Access::Allowed));
        assert!(matches!(app.access("time"), Some(Access::Denied(_))));
        // `std.http` is only for apps that list it; no other host offers it.
        assert!(matches!(app.access("http"), Some(Access::Denied(_))));
        let net = Permissions::app(&["http".into()]);
        assert_eq!(net.access("http"), Some(Access::Allowed));
        // Pure modules have no effects: every host allows them without a grant.
        for host in [
            Permissions::cli(false),
            Permissions::playground(),
            Permissions::repl(),
            Permissions::app(&[]),
        ] {
            assert_eq!(host.access("math"), Some(Access::Allowed));
        }
        for host in [
            Permissions::cli(true),
            Permissions::playground(),
            Permissions::repl(),
        ] {
            assert!(matches!(host.access("http"), Some(Access::Unavailable(_))));
        }
        // The terminal and the environment: only the CLI offers them, and an app cannot be
        // granted them.
        for m in PROCESS_MODULES {
            assert_eq!(cli.access(m), Some(Access::Allowed));
            for host in [
                Permissions::playground(),
                Permissions::repl(),
                Permissions::app(&[m.to_string()]),
            ] {
                assert!(matches!(host.access(m), Some(Access::Unavailable(_))));
            }
            assert!(!Permissions::known(m));
        }
        assert_eq!(app.access("shell"), None);
        assert!(matches!(
            Permissions::playground().access("time"),
            Some(Access::Unavailable(_))
        ));
    }
}
