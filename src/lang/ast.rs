// Untyped AST produced by the parser; the checker validates it in place.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::diag::Span;
use super::features;

/// A compound type registered in the process-wide interner: an array type (keyed by its
/// element type) or a struct or enum name. Programs in one process (LSP, parallel tests) share ids
/// safely: an array id means the same element type everywhere, and struct fields are kept per
/// program (`record::Layouts`), never here. Structs and enums share one namespace of names. Ids never appear in output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TyId(u32);

impl TyId {
    /// The number native code compares (`jit::class_test`).
    pub fn raw(self) -> u32 {
        self.0
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Array(Ty),
    Opt(Ty),
    Named(String),
    Param(String),
    // `List`, `Map<String, int>`: built-in types and their instances, apart from any program
    // type of the same name.
    Native(String),
    // An instance with a type parameter among its arguments.
    Open(Ty, Vec<Ty>),
}

// Append-only: (element type of an array, name, name in the 2026 edition), with a hash index so N types intern in
// O(N). Bounded by the distinct array types, struct and enum names (generic instances included:
// `Pair<int, String>` is the named type of that text) and type parameters ever written.
#[derive(Default)]
struct Interner {
    entries: Vec<(Option<Ty>, &'static str, &'static str)>,
    index: HashMap<Key, u32>,
    // Instance id -> (generic base type, type arguments).
    insts: HashMap<u32, (Ty, Vec<Ty>)>,
}

fn types() -> MutexGuard<'static, Interner> {
    static TYPES: OnceLock<Mutex<Interner>> = OnceLock::new();
    TYPES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// `name` runs before the lock is taken: naming an element type locks the interner too.
fn intern(key: Key, elem: Option<Ty>, name: String) -> TyId {
    intern_as(key, elem, name, None)
}

// `modern`: the name in the 2026 edition where it differs.
fn intern_as(key: Key, elem: Option<Ty>, name: String, modern: Option<String>) -> TyId {
    let mut t = types();
    if let Some(&i) = t.index.get(&key) {
        return TyId(i);
    }
    let i = t.entries.len() as u32;
    let name: &'static str = Box::leak(name.into_boxed_str());
    let modern = match modern {
        Some(m) if m != name => Box::leak(m.into_boxed_str()),
        _ => name,
    };
    t.entries.push((elem, name, modern));
    t.index.insert(key, i);
    TyId(i)
}

fn named(name: &str) -> TyId {
    intern(Key::Named(name.to_string()), None, name.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    // 64 bits: `int` in the first edition, `long` in the 2026 edition.
    Int,
    Double,
    // `int`, `short`, `byte` and `float` of the 2026 edition (docs/design/edition-2026.md). Values
    // are a sign-extended `Value::Int` and a `Value::Double` that an `f32` represents.
    I32,
    I16,
    I8,
    F32,
    Boolean,
    // Immutable text; a build-time value like `int`.
    String,
    Bit,
    BitReg,
    Qubit,
    QReg,
    Void,
    // Per-shot views of a `BitReg` (`r.asInt()`, `r.toBinary()`); printable only.
    ShotInt,
    ShotBinary,
    // Placeholder after an error, so one mistake does not cascade.
    Error,
    // `int[]`, `double[][]`: a reference to a mutable array of classical values.
    Array(TyId),
    // `Point`: a reference to a value of a `struct` declared in the program.
    Struct(TyId),
    // `Shape`: an immutable value of an `enum` declared in the program.
    Enum(TyId),
    // `T` inside a generic declaration: an opaque classical type until monomorphization.
    Param(TyId),
    // `Shape`: a reference to a value of any struct or enum that implements the `interface`.
    Iface(TyId),
    // `List<int>`, `Map<String, int>`, `Random`: built-in reference types (src/lang/native.rs).
    Native(TyId),
    // `Body?`: a reference or `null` (docs/design/classes.md).
    Opt(TyId),
}

impl Ty {
    /// The array type with elements of type `elem`.
    pub fn array_of(elem: Ty) -> Ty {
        let name = format!("{}[]", elem.key_name());
        let modern = format!("{}[]", elem.modern_name());
        Ty::Array(intern_as(Key::Array(elem), Some(elem), name, Some(modern)))
    }

    /// `t?`: `t` or `null`.
    pub fn opt_of(t: Ty) -> Ty {
        let name = format!("{}?", t.key_name());
        let modern = format!("{}?", t.modern_name());
        Ty::Opt(intern_as(Key::Opt(t), Some(t), name, Some(modern)))
    }

    /// The type of `null` itself, which any `T?` takes.
    pub fn null() -> Ty {
        let t = Ty::Error;
        Ty::Opt(intern_as(Key::Opt(t), Some(t), "null".to_string(), None))
    }

    /// `T` of `T?`.
    pub fn opt(self) -> Option<Ty> {
        match self {
            Ty::Opt(TyId(i)) => types().entries.get(i as usize).and_then(|(e, ..)| *e),
            _ => None,
        }
    }

    /// The type without the arrays and `?` around it.
    pub fn innermost(self) -> Ty {
        let mut t = self;
        while let Some(e) = t.elem().or_else(|| t.opt()) {
            t = e;
        }
        t
    }

    /// The type of the `struct` named `name`.
    pub fn struct_named(name: &str) -> Ty {
        Ty::Struct(named(name))
    }

    /// The type of the `enum` named `name`.
    pub fn enum_named(name: &str) -> Ty {
        Ty::Enum(named(name))
    }

    /// The type of the `interface` named `name`.
    pub fn iface_named(name: &str) -> Ty {
        Ty::Iface(named(name))
    }

    /// The built-in type named `name` (`List`, `Map`, `Random`), without type arguments.
    pub fn native(name: &str) -> Ty {
        Ty::Native(intern(
            Key::Native(name.to_string()),
            None,
            name.to_string(),
        ))
    }

    /// The type parameter named `name`.
    pub fn param_named(name: &str) -> Ty {
        Ty::Param(intern(Key::Param(name.to_string()), None, name.to_string()))
    }

    /// `Base<args>`: an instance of the generic struct or enum `base`. Its name is the source
    /// text, so `struct_named("Pair<int, String>")` is the same type.
    pub fn instance(base: Ty, args: &[Ty]) -> Ty {
        let text = |of: fn(Ty) -> &'static str| {
            let names: Vec<&str> = args.iter().map(|a| of(*a)).collect();
            format!("{}<{}>", of(base), names.join(", "))
        };
        let (name, modern) = (text(Ty::key_name), text(Ty::modern_name));
        let key = match base {
            // `Option<T>` of a parameter `T` reads like that of a `struct T`, which it is not.
            _ if args.iter().any(|a| a.has_param()) => Key::Open(base, args.to_vec()),
            Ty::Native(_) => Key::Native(name.clone()),
            _ => Key::Named(name.clone()),
        };
        let id = intern_as(key, None, name, Some(modern));
        types()
            .insts
            .entry(id.0)
            .or_insert_with(|| (base, args.to_vec()));
        match base {
            Ty::Enum(_) => Ty::Enum(id),
            Ty::Iface(_) => Ty::Iface(id),
            Ty::Native(_) => Ty::Native(id),
            _ => Ty::Struct(id),
        }
    }

    /// The generic base and type arguments of an instance type.
    pub fn generic_args(self) -> Option<(Ty, Vec<Ty>)> {
        match self {
            Ty::Struct(TyId(i)) | Ty::Enum(TyId(i)) | Ty::Iface(TyId(i)) | Ty::Native(TyId(i)) => {
                types().insts.get(&i).cloned()
            }
            _ => None,
        }
    }

    /// The type with each type parameter replaced by `f` (unchanged where `f` gives `None`).
    pub fn subst(self, f: &dyn Fn(Ty) -> Option<Ty>) -> Ty {
        if !self.has_param() {
            return self;
        }
        match self {
            Ty::Param(_) => f(self).unwrap_or(self),
            Ty::Array(_) => match self.elem() {
                Some(e) => Ty::array_of(e.subst(f)),
                None => self,
            },
            Ty::Opt(_) => match self.opt() {
                Some(e) => Ty::opt_of(e.subst(f)),
                None => self,
            },
            _ => match self.generic_args() {
                Some((base, args)) => {
                    let args: Vec<Ty> = args.iter().map(|a| a.subst(f)).collect();
                    Ty::instance(base, &args)
                }
                None => self,
            },
        }
    }

    /// Whether a type parameter occurs in the type.
    pub fn has_param(self) -> bool {
        match self {
            Ty::Param(_) => true,
            Ty::Array(_) => self.elem().is_some_and(Ty::has_param),
            Ty::Opt(_) => self.opt().is_some_and(Ty::has_param),
            Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_) | Ty::Native(_) => self
                .generic_args()
                .is_some_and(|(_, a)| a.iter().any(|t| t.has_param())),
            _ => false,
        }
    }

    /// The number of type constructors in the type (`Pair<int, int[]>` is 4).
    pub fn size(self) -> usize {
        match self {
            Ty::Array(_) => 1 + self.elem().map_or(0, Ty::size),
            Ty::Opt(_) => 1 + self.opt().map_or(0, Ty::size),
            Ty::Struct(_) | Ty::Enum(_) | Ty::Iface(_) | Ty::Native(_) => {
                1 + self
                    .generic_args()
                    .map_or(0, |(_, a)| a.iter().map(|t| t.size()).sum())
            }
            _ => 1,
        }
    }

    /// The element type of an array type.
    pub fn elem(self) -> Option<Ty> {
        match self {
            Ty::Array(TyId(i)) => types().entries.get(i as usize).and_then(|(e, ..)| *e),
            _ => None,
        }
    }

    /// Types arrays, struct fields and enum payloads may hold: build-time classical values,
    /// arrays, structs and enums.
    pub fn is_element(self) -> bool {
        matches!(
            self,
            Ty::Int
                | Ty::I32
                | Ty::I16
                | Ty::I8
                | Ty::F32
                | Ty::Double
                | Ty::Boolean
                | Ty::String
                | Ty::Array(_)
                | Ty::Struct(_)
                | Ty::Enum(_)
                | Ty::Param(_)
                | Ty::Iface(_)
                | Ty::Native(_)
                | Ty::Opt(_)
        )
    }

    /// The name in diagnostics, as the edition at hand writes it.
    pub fn name(self) -> &'static str {
        if features::modern() {
            self.modern_name()
        } else {
            self.key_name()
        }
    }

    fn entry_name(self, modern: bool) -> &'static str {
        match self {
            Ty::Array(TyId(i))
            | Ty::Struct(TyId(i))
            | Ty::Enum(TyId(i))
            | Ty::Param(TyId(i))
            | Ty::Iface(TyId(i))
            | Ty::Native(TyId(i))
            | Ty::Opt(TyId(i)) => types()
                .entries
                .get(i as usize)
                .map_or("{error}", |(_, n, m)| if modern { *m } else { *n }),
            _ => "{error}",
        }
    }

    /// The name in the 2026 edition.
    fn modern_name(self) -> &'static str {
        match self {
            Ty::Int => "long",
            Ty::I32 => "int",
            Ty::I16 => "short",
            Ty::I8 => "byte",
            Ty::F32 => "float",
            Ty::Array(_)
            | Ty::Struct(_)
            | Ty::Enum(_)
            | Ty::Param(_)
            | Ty::Iface(_)
            | Ty::Native(_)
            | Ty::Opt(_) => self.entry_name(true),
            _ => self.key_name(),
        }
    }

    /// The name that identifies the type in every edition: instances and method functions are
    /// named with it. The narrow types' names cannot be written in a program.
    pub fn key_name(self) -> &'static str {
        match self {
            Ty::Array(_)
            | Ty::Struct(_)
            | Ty::Enum(_)
            | Ty::Param(_)
            | Ty::Iface(_)
            | Ty::Native(_)
            | Ty::Opt(_) => self.entry_name(false),
            Ty::I32 => "int:32",
            Ty::I16 => "int:16",
            Ty::I8 => "int:8",
            Ty::F32 => "float:32",
            Ty::Int => "int",
            Ty::Double => "double",
            Ty::Boolean => "boolean",
            Ty::String => "String",
            Ty::Bit => "Bit",
            Ty::BitReg => "BitReg",
            Ty::Qubit => "Qubit",
            Ty::QReg => "QReg",
            Ty::Void => "void",
            Ty::ShotInt => "BitReg.asInt()",
            Ty::ShotBinary => "BitReg.toBinary()",
            Ty::Error => "{error}",
        }
    }

    /// Type names as written in source (`void` is only valid as a return type).
    pub fn from_name(s: &str) -> Option<Ty> {
        if features::modern() {
            match s {
                "int" => return Some(Ty::I32),
                "long" => return Some(Ty::Int),
                "short" => return Some(Ty::I16),
                "byte" => return Some(Ty::I8),
                "float" => return Some(Ty::F32),
                _ => {}
            }
        }
        Some(match s {
            "int" => Ty::Int,
            "double" => Ty::Double,
            "boolean" => Ty::Boolean,
            "String" => Ty::String,
            "Bit" => Ty::Bit,
            "BitReg" => Ty::BitReg,
            "Qubit" => Ty::Qubit,
            "QReg" => Ty::QReg,
            "void" => Ty::Void,
            _ => return None,
        })
    }

    pub fn is_quantum(self) -> bool {
        matches!(self, Ty::Qubit | Ty::QReg)
    }

    pub fn is_shot_time(self) -> bool {
        matches!(self, Ty::Bit | Ty::BitReg | Ty::ShotInt | Ty::ShotBinary)
    }

    pub fn is_numeric(self) -> bool {
        self.is_int() || matches!(self, Ty::F32 | Ty::Double)
    }

    /// An integer type of any width.
    pub fn is_int(self) -> bool {
        matches!(self, Ty::Int | Ty::I32 | Ty::I16 | Ty::I8)
    }

    /// Whether a value of type `from` is accepted here without a cast: Java's widening of
    /// numbers.
    pub fn widens_from(self, from: Ty) -> bool {
        let rank = |t| match t {
            Ty::I8 => 1,
            Ty::I16 => 2,
            Ty::I32 => 3,
            Ty::Int => 4,
            Ty::F32 => 5,
            Ty::Double => 6,
            _ => 0,
        };
        rank(from) != 0 && rank(from) < rank(self)
    }
}

#[derive(Debug, Clone)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Program {
    pub imports: Vec<Import>,
    pub structs: Vec<StructDecl>,
    pub enums: Vec<EnumDecl>,
    pub ifaces: Vec<IfaceDecl>,
    pub fns: Vec<FnDecl>,
    // Names that stand for a constant unless a variable in scope hides it, found when linking:
    // their span and the constant's qualified name.
    pub consts: super::constants::Uses,
}

impl Program {
    /// Whether a file of the program is in the 2026 edition, whose types need more work
    /// (`features::with_classes`). The entry's edition is the one at hand.
    pub fn has_classes(&self) -> bool {
        super::features::modern()
            || self.structs.iter().any(|s| s.class || s.value)
            || self.fns.iter().any(|f| f.modern)
    }

    /// Moves the methods of every struct and enum into `fns` as ordinary functions: `len` of
    /// `Vec2` becomes `Vec2.len` with a first parameter `this` of the type (`Box<T>` for a generic
    /// type, whose parameters the method shares). Linking and the IDE call this once the bodies
    /// are final; later passes see methods only through `FnDecl::method`.
    /// The classes above each class, nearest first; empty for one whose parents form a cycle or
    /// are not ordinary classes (the checker reports those).
    pub fn ancestors(&self) -> HashMap<Ty, Vec<Ty>> {
        let parents: HashMap<Ty, Ty> = self
            .structs
            .iter()
            .filter(|s| s.class && s.params.is_empty())
            .map(|s| {
                let t = Ty::struct_named(&s.name.name);
                (t, s.parent.map_or(t, |(p, _)| p))
            })
            .collect();
        let mut out = HashMap::new();
        for (&t, &p) in &parents {
            let (mut above, mut at) = (Vec::new(), (t, p));
            while at.0 != at.1 {
                let Some(&next) = parents.get(&at.1) else {
                    above.clear();
                    break;
                };
                if at.1 == t || above.contains(&at.1) {
                    above.clear();
                    break;
                }
                above.push(at.1);
                at = (at.1, next);
            }
            out.insert(t, above);
        }
        out
    }

    /// Every interface above the interface `t`, nearest first; `t` itself is among them if its
    /// parents form a cycle.
    pub fn supers(&self, t: Ty) -> Vec<Ty> {
        let mut out: Vec<Ty> = Vec::new();
        let mut next = vec![t];
        while !next.is_empty() {
            let mut level = Vec::new();
            for t in next {
                let (base, args) = t.generic_args().unwrap_or((t, Vec::new()));
                let mut all = self.ifaces.iter();
                let Some(d) = all.find(|d| Ty::iface_named(&d.name.name) == base) else {
                    continue;
                };
                let params = d.params.iter().map(|p| Ty::param_named(&p.name));
                let map: HashMap<Ty, Ty> = params.zip(args).collect();
                for (up, _) in &d.extends {
                    let up = up.subst(&|p| map.get(&p).copied());
                    let same = |o: &Ty| base_of(*o) == base_of(up);
                    // `interface A<T> extends A<List<T>>` never ends.
                    let endless = out.iter().filter(|o| same(o)).count() > MAX_SAME_IFACE;
                    if matches!(up, Ty::Iface(_)) && !out.contains(&up) && !endless {
                        out.push(up);
                        level.push(up);
                    }
                }
            }
            next = level;
        }
        out
    }

    // Gives every interface the methods of the ones above it, and every type the interfaces above
    // the ones it implements.
    fn inherit_ifaces(&mut self) {
        if self.ifaces.iter().all(|d| d.extends.is_empty()) {
            return;
        }
        let own = self.ifaces.clone();
        for k in 0..own.len() {
            let supers = self.supers(own[k].itself());
            for &up in &supers {
                let (base, args) = up.generic_args().unwrap_or((up, Vec::new()));
                let Some(d) = own.iter().find(|d| Ty::iface_named(&d.name.name) == base) else {
                    continue;
                };
                let params = d.params.iter().map(|p| Ty::param_named(&p.name));
                let map: HashMap<Ty, Ty> = params.zip(args).collect();
                let sub = |t: Ty| t.subst(&|p| map.get(&p).copied());
                let to = &mut self.ifaces[k];
                for m in &d.methods {
                    if to.methods.iter().any(|x| x.name.name == m.name.name) {
                        continue;
                    }
                    let mut m = m.clone();
                    m.ret = sub(m.ret);
                    m.params.iter_mut().for_each(|p| p.ty = sub(p.ty));
                    m.from = Some(up);
                    to.methods.push(m);
                }
            }
            self.ifaces[k].above = supers;
        }
        let above = |t: Ty| {
            let (base, args) = t.generic_args().unwrap_or((t, Vec::new()));
            let d = self
                .ifaces
                .iter()
                .find(|d| Ty::iface_named(&d.name.name) == base);
            let params = d.into_iter().flat_map(|d| &d.params);
            let map: HashMap<Ty, Ty> = params.map(|p| Ty::param_named(&p.name)).zip(args).collect();
            let list = d.into_iter().flat_map(|d| &d.above);
            list.map(|t| t.subst(&|p| map.get(&p).copied()))
                .collect::<Vec<Ty>>()
        };
        let structs = self.structs.iter_mut().map(|s| &mut s.implements);
        for list in structs.chain(self.enums.iter_mut().map(|e| &mut e.implements)) {
            for (t, at) in list.clone() {
                for up in above(t) {
                    if !list.iter().any(|(t, _)| *t == up) {
                        list.push((up, at));
                    }
                }
            }
        }
    }

    /// The default methods each struct, enum and interface gets from its interfaces, as it has no
    /// method of that name itself. A method an interface declares again hides the one above it.
    /// Two that remain, or one beside a method without a body, are ambiguous.
    pub fn defaults(&self) -> Defaults {
        let mut out = Defaults::default();
        if self
            .ifaces
            .iter()
            .all(|d| d.methods.iter().all(|m| !m.default))
        {
            return out;
        }
        let decls: HashMap<Ty, &IfaceDecl> = self
            .ifaces
            .iter()
            .map(|d| (Ty::iface_named(&d.name.name), d))
            .collect();
        let mut own: HashSet<(Ty, &str)> = HashSet::new();
        for f in &self.fns {
            if let (Some(m), Some(this)) = (&f.method, f.params.first()) {
                own.insert((base_of(this.ty), m));
            }
        }
        let classes = self.ancestors();
        let none = Vec::new();
        let list = |l: &[(Ty, Span)]| l.iter().map(|(t, _)| *t).collect::<Vec<Ty>>();
        let structs = self
            .structs
            .iter()
            .map(|s| (Ty::struct_named(&s.name.name), list(&s.implements)));
        let enums = self
            .enums
            .iter()
            .map(|e| (Ty::enum_named(&e.name.name), list(&e.implements)));
        let ifaces = self.ifaces.iter().map(|d| {
            let mut all = vec![d.itself()];
            all.extend(&d.above);
            (Ty::iface_named(&d.name.name), all)
        });
        for (t, list) in structs.chain(enums).chain(ifaces) {
            // An instance `Box<int>` has the methods of `Box`.
            let above = classes.get(&t).unwrap_or(&none);
            let has = |m: &str| {
                own.contains(&(base_of(t), m)) || above.iter().any(|a| own.contains(&(*a, m)))
            };
            let mut found: Vec<(&str, Vec<(Ty, bool)>)> = Vec::new();
            for &i in &list {
                let Some(d) = decls.get(&base_of(i)) else {
                    continue;
                };
                for m in d.methods.iter().filter(|m| m.from.is_none()) {
                    let name = m.name.name.as_str();
                    if has(name) {
                        continue;
                    }
                    match found.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, by)) => by.push((i, m.default)),
                        None => found.push((name, vec![(i, m.default)])),
                    }
                }
            }
            for (m, by) in found {
                let hidden = |i: Ty| {
                    let mut others = by.iter().filter(|(o, _)| *o != i);
                    others.any(|(o, _)| decls[&base_of(*o)].is_below(*o, i))
                };
                let left: Vec<(Ty, bool)> =
                    by.iter().copied().filter(|(i, _)| !hidden(*i)).collect();
                match left[..] {
                    [(iface, true)] => out.of.entry(t).or_default().push(DefaultMethod {
                        name: m.to_string(),
                        func: format!("{}.{m}", base_of(iface).name()),
                        iface,
                    }),
                    [(a, x), (b, y), ..] if left.iter().any(|(_, d)| *d) => {
                        // Name one with a body.
                        let (a, b) = if x || !y { (a, b) } else { (b, a) };
                        out.unclear.push((t, m.to_string(), a, b));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Gives every class the fields and interfaces of the classes above it, their fields first:
    /// a field has the same index in an object of a class and of the classes below it.
    pub fn inherit(&mut self) {
        self.inherit_ifaces();
        let above = self.ancestors();
        if above.values().all(Vec::is_empty) {
            return;
        }
        type Own = (Vec<Field>, Vec<(Ty, Span)>);
        let own: HashMap<Ty, Own> = self
            .structs
            .iter()
            .map(|s| {
                let t = Ty::struct_named(&s.name.name);
                (t, (s.fields.clone(), s.implements.clone()))
            })
            .collect();
        for s in &mut self.structs {
            let Some(list) = above.get(&Ty::struct_named(&s.name.name)) else {
                continue;
            };
            for a in list {
                let (fields, ifaces) = &own[a];
                s.fields.splice(0..0, fields.iter().cloned());
                for i in ifaces {
                    if !s.implements.iter().any(|(t, _)| *t == i.0) {
                        s.implements.push(*i);
                    }
                }
            }
        }
    }

    /// The method a call runs on an object of each type: its own or the nearest class's above.
    pub fn dispatch(&self) -> HashMap<(Ty, &str), usize> {
        let mut own: HashMap<Ty, Vec<(&str, usize)>> = HashMap::new();
        for (i, f) in self.fns.iter().enumerate() {
            if let (Some(m), Some(this)) = (f.method.as_deref(), f.params.first()) {
                own.entry(this.ty).or_default().push((m, i));
            }
        }
        let above = self.ancestors();
        let mut out = HashMap::new();
        for (&t, ms) in &own {
            out.extend(ms.iter().map(|&(m, i)| ((t, m), i)));
        }
        for (&t, list) in &above {
            for a in list {
                for &(m, i) in own.get(a).into_iter().flatten() {
                    out.entry((t, m)).or_insert(i);
                }
            }
        }
        out
    }

    pub fn lift_methods(&mut self) {
        let mut lifted = Vec::new();
        // A default method is a function for any type that implements the interface: `this` is a
        // type parameter with the name of the interface, bounded by it.
        for d in &mut self.ifaces {
            let (iface, name) = (d.itself(), &d.name);
            for mut f in std::mem::take(&mut d.defaults) {
                let method = std::mem::take(&mut f.name.name);
                f.name.name = format!("{}.{method}", name.name);
                f.tparams = std::iter::once(name).chain(&d.params).cloned().collect();
                f.bounds = vec![None; f.tparams.len()];
                f.bounds[0] = Some((iface, name.span));
                let this = Param {
                    consume: None,
                    inout: None,
                    name: Ident {
                        name: "this".to_string(),
                        span: f.name.span,
                    },
                    ty: Ty::param_named(&name.name),
                    ty_span: name.span,
                };
                f.params.insert(0, this);
                f.method = Some(method);
                lifted.push(f);
            }
        }
        let owners = self
            .structs
            .iter_mut()
            .map(|s| {
                (
                    Ty::struct_named(&s.name.name),
                    &s.name,
                    &s.params,
                    &mut s.methods,
                )
            })
            .chain(self.enums.iter_mut().map(|e| {
                (
                    Ty::enum_named(&e.name.name),
                    &e.name,
                    &e.params,
                    &mut e.methods,
                )
            }));
        for (base, name, params, methods) in owners {
            let this = if params.is_empty() {
                base
            } else {
                let args: Vec<Ty> = params.iter().map(|p| Ty::param_named(&p.name)).collect();
                Ty::instance(base, &args)
            };
            for mut f in std::mem::take(methods) {
                let method = std::mem::take(&mut f.name.name);
                f.name.name = format!("{}.{method}", name.name);
                // Its own type parameters, `<U>`, follow those of the type.
                f.tparams.splice(0..0, params.iter().cloned());
                f.bounds.splice(0..0, params.iter().map(|_| None));
                f.params.insert(
                    0,
                    Param {
                        consume: None,
                        inout: f.mutating,
                        name: Ident {
                            name: "this".to_string(),
                            span: f.name.span,
                        },
                        ty: this,
                        ty_span: name.span,
                    },
                );
                f.method = Some(method);
                lifted.push(f);
            }
        }
        self.fns.extend(lifted);
    }
}

impl FnDecl {
    /// The type parameters a method of a struct, class or enum has itself: `<U>` in
    /// `<U> List<U> map(Fn<T, U> f)`.
    pub fn own_tparams(&self) -> &[Ident] {
        let this = self.params.first().filter(|_| self.method.is_some());
        let of = match this.map(|p| p.ty) {
            // A default method of an interface.
            None | Some(Ty::Param(_)) => return &[],
            Some(t) => t.generic_args().map_or(0, |(_, a)| a.len()),
        };
        self.tparams.get(of..).unwrap_or(&[])
    }
}

// How often one generic interface may be above another with different type arguments.
const MAX_SAME_IFACE: usize = 16;

/// The generic type of an instance, or the type itself.
pub fn base_of(t: Ty) -> Ty {
    t.generic_args().map_or(t, |(b, _)| b)
}

/// A method a type takes from an interface (`Program::defaults`).
#[derive(Debug, Clone)]
pub struct DefaultMethod {
    pub name: String,
    /// The function `Shape.describe`, whose type arguments are the type and those of `iface`.
    pub func: String,
    /// The interface that has the body; it may mention the type's own parameters.
    pub iface: Ty,
}

#[derive(Debug, Default)]
pub struct Defaults {
    /// By type, a generic one by its base.
    pub of: HashMap<Ty, Vec<DefaultMethod>>,
    /// A type, a method and two interfaces of which neither is above the other.
    pub unclear: Vec<(Ty, String, Ty, Ty)>,
}

impl Defaults {
    pub fn get(&self, t: Ty, name: &str) -> Option<&DefaultMethod> {
        self.of.get(&base_of(t))?.iter().find(|m| m.name == name)
    }
}

impl IfaceDecl {
    /// The interface as a type: `Ordered<T>` for a generic one.
    pub fn itself(&self) -> Ty {
        let base = Ty::iface_named(&self.name.name);
        if self.params.is_empty() {
            return base;
        }
        let args: Vec<Ty> = self
            .params
            .iter()
            .map(|p| Ty::param_named(&p.name))
            .collect();
        Ty::instance(base, &args)
    }

    // Whether `up` is above `t`, which is this interface or an instance of it.
    fn is_below(&self, t: Ty, up: Ty) -> bool {
        let args = t.generic_args().map_or(Vec::new(), |(_, a)| a);
        let params = self.params.iter().map(|p| Ty::param_named(&p.name));
        let map: HashMap<Ty, Ty> = params.zip(args).collect();
        let mut above = self.above.iter();
        above.any(|a| a.subst(&|p| map.get(&p).copied()) == up)
    }
}

/// `interface Shape { double area(); }` or `interface Ordered<T> { int compare(T other); }`
#[derive(Debug, Clone)]
pub struct IfaceDecl {
    pub name: Ident,
    // Type parameters (`<T>`), empty for an ordinary interface.
    pub params: Vec<Ident>,
    // Its own, and after them those of the interfaces above (`Program::inherit`).
    pub methods: Vec<MethodSig>,
    // `extends Named, Ordered<int>` of the 2026 edition, and where each is written.
    pub extends: Vec<(Ty, Span)>,
    // Every interface above it (`Program::inherit`).
    pub above: Vec<Ty>,
    // The methods with a body (`Program::lift_methods` moves them to `fns`).
    pub defaults: Vec<FnDecl>,
}

/// A method an interface requires: `double area();`
#[derive(Debug, Clone)]
pub struct MethodSig {
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: Ty,
    pub ret_span: Span,
    // `default` of the 2026 edition: it has a body, which a type may keep or replace.
    pub default: bool,
    // The interface above that declares it (`Program::inherit`).
    pub from: Option<Ty>,
}

/// `enum Shape { Circle(double r), Empty }` or `enum Option<T> { None, Some(T value) }`
#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: Ident,
    // Type parameters (`<T>`), empty for an ordinary enum.
    pub params: Vec<Ident>,
    // `implements Shape, Ordered<Money>`: the interfaces and where each is written.
    pub implements: Vec<(Ty, Span)>,
    pub variants: Vec<Variant>,
    // Methods declared after the variants (`Program::lift_methods` moves them to `fns`).
    pub methods: Vec<FnDecl>,
    // `Result` or `Option` of the prelude (`link::add_prelude`), not a program's own type.
    pub prelude: bool,
}

/// One variant of an `enum`: its payload fields are named like parameters.
#[derive(Debug, Clone)]
pub struct Variant {
    pub name: Ident,
    pub fields: Vec<Field>,
}

/// `struct Point { double x; double y; }` or `struct Pair<A, B> { A first; B second; }`
#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: Ident,
    // `class` of the 2026 edition: a shared object; its fields may lead back to it.
    pub class: bool,
    // `struct` of the 2026 edition: a value, copied when it is
    // stored or passed (src/lang/copies.rs).
    pub value: bool,
    // Type parameters (`<A, B>`), empty for an ordinary struct.
    pub params: Vec<Ident>,
    // `extends Entity`, for a class: `Program::inherit` puts what it has before the class's own.
    pub parent: Option<(Ty, Span)>,
    // `implements Shape, Ordered<Money>`: the interfaces and where each is written.
    pub implements: Vec<(Ty, Span)>,
    pub fields: Vec<Field>,
    // Methods declared after the fields (`Program::lift_methods` moves them to `fns`).
    pub methods: Vec<FnDecl>,
    // The prelude's `Shared<T>` (`--experimental value-semantics`), not a program's own struct.
    pub prelude: bool,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub ty: Ty,
    pub ty_span: Span,
    pub name: Ident,
}

/// `import pkg.module.function;` or `import pkg.module.*;`
#[derive(Debug, Clone)]
pub struct Import {
    // Every segment before the function name (or `*`): the package, then nested modules.
    pub module: Vec<Ident>,
    // `None` for a wildcard import.
    pub item: Option<Ident>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    // Span of the `public` keyword: other modules may import the function.
    pub public: Option<Span>,
    // Type parameters of a generic function (`<T> T first(T[] a)`), empty otherwise.
    pub tparams: Vec<Ident>,
    // The bound of each type parameter (`<T extends Shape>`), `None` where there is none.
    pub bounds: Vec<Option<(Ty, Span)>>,
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: Ty,
    pub ret_span: Span,
    pub body: Block,
    // For a method moved out of its type (`Vec2.len`): the method's own name (`len`). Its first
    // parameter is `this`, of the type that declares it.
    pub method: Option<String>,
    // Span of `inout` before a method's return type (`--experimental value-semantics` only): the
    // method may change `this`, whose parameter then has `inout`.
    pub mutating: Option<Span>,
    // Written in the 2026 edition, until `numbers::lower` has made its operations explicit.
    pub modern: bool,
    // A top-level constant (src/lang/constants.rs): no parameters, and `return value;` as the body.
    pub constant: bool,
}

#[derive(Debug, Clone)]
pub struct Param {
    // Span of the `consume` keyword: the function takes ownership of the qubit(s) (with
    // `--experimental value-semantics`, of any value).
    pub consume: Option<Span>,
    // Span of the `inout` word (`--experimental value-semantics` only): the function may change
    // the caller's value.
    pub inout: Option<Span>,
    pub name: Ident,
    pub ty: Ty,
    pub ty_span: Span,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    // Span of the closing brace: where block-local qubits go out of scope.
    pub close: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Decl {
        is_final: bool,
        // `None` for `var`: inferred from the initializer (classical types only).
        ty: Option<Ty>,
        ty_span: Span,
        name: Ident,
        init: Expr,
    },
    Assign {
        name: Ident,
        value: Expr,
    },
    If(IfStmt),
    For {
        var: Ident,
        start: Expr,
        end: Expr,
        body: Block,
    },
    // `while cond { ... }`; `span` is the `while` keyword.
    While {
        cond: Expr,
        body: Block,
        span: Span,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    Return {
        value: Option<Expr>,
        span: Span,
    },
    // `p.x = v;` or `p.x op= v;` (`base` may be any expression of a struct type).
    SetField {
        base: Expr,
        name: Ident,
        op: Option<BinOp>,
        value: Expr,
        span: Span,
    },
    // `a[i] = v;` or `a[i] op= v;` (`base` may itself be an index, as in `m[i][j] = v`).
    SetIndex {
        base: Expr,
        index: Expr,
        op: Option<BinOp>,
        value: Expr,
        // With `op`: `value` may report an error, and that of a wrong index comes before it
        // (`compound::lower`).
        index_first: bool,
        span: Span,
    },
    // `match e { pattern => { ... } ... }`; `span` is the `match` keyword.
    Match {
        scrutinee: Expr,
        arms: Vec<Arm>,
        span: Span,
    },
    // `checked { ... }` of the 2026 edition: `int` and `long` arithmetic written in it reports
    // overflow (`numbers::lower`).
    Checked(Block),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pattern,
    pub body: Block,
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PatKind {
    // `_`
    Wild,
    Int(i64),
    // A `String` literal (the pieces of its text; a `{}` hole is an error).
    Str(Vec<FmtPiece>),
    Bool(bool),
    // `Circle(r, _)` or `Shape.Circle(r, _)`: `_` bindings are ignored.
    Variant {
        qual: Option<Ident>,
        name: Ident,
        binds: Vec<Ident>,
    },
    // `1 | 2` or `Red | Blue` of the 2026 edition: two or more patterns that name no values.
    Or(Vec<Pattern>),
}

impl Pattern {
    /// The patterns of `a | b`, or the pattern itself.
    pub fn choices(&self) -> &[Pattern] {
        match &self.kind {
            PatKind::Or(all) => all,
            _ => std::slice::from_ref(self),
        }
    }

    /// The name of a constant, where the matched value is no enum.
    pub fn as_name(&self) -> Option<&Ident> {
        match &self.kind {
            PatKind::Variant {
                qual: None,
                name,
                binds,
            } if binds.is_empty() => Some(name),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct IfStmt {
    pub cond: Expr,
    pub then: Block,
    pub els: Option<Else>,
}

#[derive(Debug, Clone)]
pub enum Else {
    Block(Block),
    If(Box<IfStmt>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FmtPiece {
    Lit(String),
    Hole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    // `~x` on `int`.
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    // `==` and `!=` of references and `null`: the same object? `nulls::lower` makes them.
    Same,
    NotSame,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    // Bitwise `&`, `|`, `^` and shifts `<<`, `>>` (arithmetic), `>>>` (logical) on `int`.
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    // An operation of the 2026 edition on numbers of a given width; the ones above are the first
    // edition's 64-bit rules. Only `numbers::lower` makes these.
    In(Num, Arith),
}

/// The numbers a `BinOp::In` computes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Num {
    // Wrap around.
    I64,
    I32,
    // `checked { }`: a result outside the type is `Q0401`.
    C32,
    C16,
    C8,
    // The result is rounded to an `f32`.
    F32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    UShr,
    // Only in `slot op= v` of a `checked` block, whose result may not fit the slot.
    And,
    Or,
    Xor,
}

impl BinOp {
    /// The operation without its number rules.
    pub fn arith(self) -> Option<Arith> {
        Some(match self {
            BinOp::Add => Arith::Add,
            BinOp::Sub => Arith::Sub,
            BinOp::Mul => Arith::Mul,
            BinOp::Div => Arith::Div,
            BinOp::Rem => Arith::Rem,
            BinOp::Shl => Arith::Shl,
            BinOp::Shr => Arith::Shr,
            BinOp::UShr => Arith::UShr,
            BinOp::In(_, a) => a,
            _ => return None,
        })
    }

    /// An operation on two `boolean` values that runs both sides.
    pub fn on_booleans(self) -> bool {
        use BinOp::*;
        matches!(self, Eq | Ne | BitAnd | BitOr | BitXor)
    }

    pub fn is_bitwise(self) -> bool {
        matches!(
            self,
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr | BinOp::UShr
        )
    }
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Double(f64),
    Bool(bool),
    Str(Vec<FmtPiece>),
    Var(String),
    Call {
        name: Ident,
        args: Vec<Expr>,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    // `r.asInt()` on a value, or `fs.readString(p)` on a module alias (rewritten to a `Call`
    // by the linker).
    Method {
        recv: Box<Expr>,
        name: Ident,
        args: Vec<Expr>,
    },
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Cast {
        ty: Ty,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    // `new Point(1.0, 2.0)`: the fields in declaration order.
    NewStruct {
        ty: Ty,
        args: Vec<Expr>,
    },
    // The value of `expr`, of type `ty`, for a second place: a copy of a value struct or, with
    // `elems`, the new array from `toArray`, `keys` or `values` with a copy of each element. Other
    // arrays are shared: their elements stay the same places. `mono` removes it.
    Copy {
        ty: Ty,
        elems: bool,
        expr: Box<Expr>,
    },
    // `x instanceof Player p`: whether the object is one. `p` is then the object, else `null`;
    // the parser declares it before the statement.
    Is {
        expr: Box<Expr>,
        ty: Ty,
        bind: Option<Ident>,
    },
    // `null`, and `x!`: the value of a `T?`, which must not be `null` (`Q0423`).
    Null,
    NonNull {
        expr: Box<Expr>,
    },
    // `(x, y) -> x * y` (`value`: the body is `return x * y;`) or `() -> { ... }` of the 2026
    // edition; `lambdas::lift` removes it after the check.
    Lambda {
        params: Vec<Ident>,
        body: Block,
        value: bool,
    },
    // `Shape.Circle(2.0)` or `Shape.Empty`: the payload in declaration order.
    Variant {
        ty: Ty,
        name: Ident,
        args: Vec<Expr>,
    },
    // `p.x`
    Field {
        recv: Box<Expr>,
        name: Ident,
    },
    // `e?` on a `Result` or `Option`: the `Ok`/`Some` payload, or an early return of the
    // `Err`/`None` from the enclosing function. `op` is the `?` token.
    Try {
        expr: Box<Expr>,
        op: Span,
    },
    // `new int[n]`, `new double[r][c]`, `new int[n][]`: `ty` is the resulting array type; one
    // length per given dimension, missing inner dimensions are empty arrays.
    NewArray {
        ty: Ty,
        dims: Vec<Expr>,
    },
    // `new int[]{1, 2}` (`ty` given) or the initializer `{1, 2}` of a declaration (`ty` is `None`
    // until the checker fills it in from the declared type).
    ArrayLit {
        ty: Option<Ty>,
        elems: Vec<Expr>,
    },
    // `inout x` as a call argument (`--experimental value-semantics` only): the argument of an
    // `inout` parameter. `values::lower` removes it before any engine runs.
    Inout {
        expr: Box<Expr>,
    },
}
