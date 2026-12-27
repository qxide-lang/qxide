//! Makes a random program from a seed. Everything it makes should pass the checker; what the
//! engines reject is reported too (`rejected`), since the model accepts it.

use crate::model::*;

/// xorshift64*, as in tests/smoke_random.rs: the same programs on every machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        // Neighbouring seeds give unrelated programs (splitmix64).
        let z = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        Rng((z ^ (z >> 27)) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// True `n` times in a hundred.
    fn chance(&mut self, n: usize) -> bool {
        self.below(100) < n
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const NUMS: [Ty; 6] = [Ty::I8, Ty::I16, Ty::I32, Ty::I64, Ty::F32, Ty::F64];
const PRIMS: [Ty; 7] = [
    Ty::I32,
    Ty::I64,
    Ty::F64,
    Ty::F32,
    Ty::I8,
    Ty::I16,
    Ty::Bool,
];

const INTS: [i64; 14] = [
    0,
    1,
    -1,
    2,
    3,
    7,
    10,
    31,
    33,
    100,
    -128,
    i32::MAX as i64,
    i32::MIN as i64,
    1_000_000_007,
];
const LONGS: [i64; 6] = [
    i64::MAX,
    i64::MIN,
    1 << 32,
    -(1 << 31) - 1,
    9_007_199_791_611_905,
    0x5DEE_CE66D,
];
const FLOATS: [f64; 16] = [
    0.0,
    -0.0,
    1.0,
    -1.5,
    0.1,
    3.0,
    1e10,
    -1e20,
    1e300,
    5e-324,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    2147483648.0,
    16777217.0,
    0.5,
];

struct Local {
    name: String,
    ty: Ty,
    // It, or fields of its value struct, can be stored to.
    mutable: bool,
}

struct Gen {
    rng: Rng,
    p: Program,
    vars: Vec<Local>,
    names: usize,
    // Functions below this index can be called.
    limit: usize,
    no_call: bool,
    /// The function sums what it stored in `si` (integers) and `sf`, and gives that back.
    sums: bool,
    /// The statement that adds the last store to a sum.
    after: Option<Stmt>,
    in_loop: bool,
    ret: Ty,
}

fn e(ty: Ty, kind: Kind) -> Expr {
    Expr { ty, kind }
}

fn int(n: i64) -> Expr {
    e(Ty::I32, Kind::Int(n))
}

fn starts_new(x: &Expr, p: &Program) -> bool {
    match &x.kind {
        Kind::New(_) => true,
        Kind::Call(k, xs) if p.funs[*k].owner.is_some() => starts_new(&xs[0], p),
        Kind::Field(x, _) | Kind::Index(x, _) => starts_new(x, p),
        _ => false,
    }
}

fn rank(t: &Ty) -> Option<usize> {
    NUMS.iter().position(|x| x == t)
}

pub fn program(seed: u64) -> Program {
    let mut g = Gen {
        rng: Rng::new(seed),
        p: Program {
            recs: Vec::new(),
            funs: Vec::new(),
            main: Vec::new(),
            rounds: 18,
        },
        vars: Vec::new(),
        names: 0,
        limit: 0,
        no_call: false,
        sums: false,
        after: None,
        in_loop: false,
        ret: Ty::I32,
    };
    g.records();
    g.functions();
    g.p
}

impl Gen {
    fn name(&mut self, p: &str) -> String {
        self.names += 1;
        format!("{p}{}", self.names)
    }

    fn prim(&mut self) -> Ty {
        self.rng.pick(&PRIMS).clone()
    }

    fn records(&mut self) {
        let rec = |name: &str, class, parent| Rec {
            name: name.into(),
            class,
            parent,
            fields: Vec::new(),
        };
        self.p.recs = vec![
            rec("V", false, None),
            rec("W", false, None),
            rec("C", true, None),
            rec("D", true, Some(2)),
            rec("H", true, None),
        ];
        for r in 0..5 {
            let mut fields = match r {
                3 => self.p.recs[2].fields.clone(),
                _ => Vec::new(),
            };
            for _ in 0..1 + self.rng.below(3) {
                let t = self.prim();
                fields.push((self.name("f"), t));
            }
            let more = match r {
                1 => vec![Ty::Rec(0), Ty::Arr(Box::new(self.prim()))],
                2 => vec![Ty::Rec(0), Ty::Arr(Box::new(self.prim()))],
                4 => vec![Ty::Rec(2), Ty::Rec(1), Ty::Arr(Box::new(Ty::Rec(0)))],
                _ => Vec::new(),
            };
            for t in more {
                if self.rng.chance(75) {
                    fields.push((self.name("f"), t));
                }
            }
            self.p.recs[r].fields = fields;
        }
    }

    fn functions(&mut self) {
        // Methods: V.a, C.m, C.k, D.m (replaces C.m, so it may not call what calls it), H.q.
        let m = vec![self.prim(), self.prim()];
        let (mr, kr, ar, qr) = (self.prim(), self.prim(), self.prim(), self.prim());
        let (a, k, q) = (
            vec![self.prim()],
            vec![self.prim(), Ty::Rec(0)],
            vec![Ty::Rec(1)],
        );
        self.fun("a", Some(0), a, ar, 0);
        self.fun("m", Some(2), m.clone(), mr.clone(), 1);
        self.fun("k", Some(2), k, kr, 2);
        self.fun("m", Some(3), m, mr, 1);
        self.fun("q", Some(4), q, qr, 4);
        // Helpers that take and give references, then the ones `main` prints.
        let n = 2 + self.rng.below(3);
        for i in 0..n {
            let ps = (0..1 + self.rng.below(3)).map(|_| self.any()).collect();
            let ret = if self.rng.chance(40) {
                self.any()
            } else {
                self.prim()
            };
            let limit = self.p.funs.len();
            self.fun(&format!("g{i}"), None, ps, ret, limit);
        }
        let first = self.p.funs.len();
        for i in 0..1 + self.rng.below(3) {
            let ps = (0..1 + self.rng.below(3)).map(|_| self.prim()).collect();
            // The wide types show a value that was not cut to its own type.
            let ret = match self.rng.below(10) {
                0..=2 => Ty::I64,
                3..=6 => Ty::F64,
                _ => self.prim(),
            };
            self.fun(&format!("t{i}"), None, ps, ret, first + i);
        }
        self.vars = vec![Local {
            name: "r".into(),
            ty: Ty::I32,
            mutable: false,
        }];
        self.no_call = true;
        for k in first..self.p.funs.len() {
            let f = &self.p.funs[k];
            let (ps, ret) = (f.params.clone(), f.ret.clone());
            let args = ps.iter().map(|(_, t)| self.expr(t, 1)).collect();
            self.p.main.push(e(ret, Kind::Call(k, args)));
        }
    }

    // Any type a variable can have.
    fn any(&mut self) -> Ty {
        match self.rng.below(10) {
            0..=3 => self.prim(),
            4..=6 => Ty::Rec(self.rng.below(5)),
            7 => Ty::Arr(Box::new(Ty::Rec(self.rng.below(3)))),
            _ => Ty::Arr(Box::new(self.prim())),
        }
    }

    fn fun(&mut self, name: &str, owner: Option<usize>, ps: Vec<Ty>, ret: Ty, limit: usize) {
        self.vars.clear();
        self.limit = limit;
        self.ret = ret.clone();
        let mut params = Vec::new();
        if let Some(o) = owner {
            params.push(("this".to_string(), Ty::Rec(o)));
        }
        for t in ps {
            params.push((self.name("p"), t));
        }
        for (n, t) in &params {
            self.vars.push(Local {
                name: n.clone(),
                ty: t.clone(),
                mutable: true,
            });
        }
        let n = 2 + self.rng.below(5);
        let sums = [
            ("si", Ty::I64, Kind::Int(0)),
            ("sf", Ty::F64, Kind::Float(0.0)),
        ];
        self.sums = matches!(ret, Ty::I64 | Ty::F64) && self.rng.chance(80);
        let mut body = Vec::new();
        if self.sums {
            for (n, t, zero) in &sums {
                let x = e(t.clone(), zero.clone());
                body.push(Stmt::Decl(n.to_string(), x, t.clone()));
            }
        }
        body.extend(self.stmts(n, 2));
        let mut last = self.wide(&ret, 3);
        if std::mem::take(&mut self.sums) {
            for (n, t, _) in &sums[..if ret == Ty::F64 { 2 } else { 1 }] {
                let sum = e(t.clone(), Kind::Var(n.to_string()));
                let both = promote(&last.ty, t);
                last = e(both, Kind::Bin(Op::Add, Box::new(last), Box::new(sum)));
            }
        }
        body.push(Stmt::Return(last));
        self.p.funs.push(Fun {
            name: name.into(),
            owner,
            params,
            ret,
            body,
        });
    }

    fn is_class(&self, t: &Ty) -> bool {
        matches!(t, Ty::Rec(r) if self.p.recs[*r].class)
    }

    fn is_value(&self, t: &Ty) -> bool {
        matches!(t, Ty::Rec(r) if !self.p.recs[*r].class)
    }

    // ---- statements ----

    // The caller forgets the variables they declare, or not: a function's result can use them.
    fn stmts(&mut self, n: usize, depth: usize) -> Vec<Stmt> {
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(self.stmt(depth));
            out.extend(self.after.take());
        }
        out
    }

    fn block(&mut self, depth: usize) -> Vec<Stmt> {
        let kept = self.vars.len();
        let n = 1 + self.rng.below(3);
        let b = self.stmts(n, depth);
        self.vars.truncate(kept);
        b
    }

    fn body(&mut self, v: &str, ty: Ty, depth: usize) -> Vec<Stmt> {
        let mutable = self.is_class(&ty);
        let name = v.to_string();
        self.vars.push(Local { name, ty, mutable });
        let outer = std::mem::replace(&mut self.in_loop, true);
        let b = self.block(depth);
        self.in_loop = outer;
        self.vars.pop();
        b
    }

    fn stmt(&mut self, depth: usize) -> Stmt {
        match self.rng.below(if depth == 0 { 62 } else { 100 }) {
            0..=19 => self.decl(),
            20..=56 => match self.store() {
                Some(s) => s,
                None => self.decl(),
            },
            57..=61 => {
                let t = self.any();
                match self.call(&t, 2) {
                    // A statement cannot start with `new`.
                    Some(c) if !starts_new(&c, &self.p) => Stmt::Expr(c),
                    Some(c) => Stmt::Decl(self.name("u"), c, t),
                    None => self.decl(),
                }
            }
            62..=77 => {
                let c = self.expr(&Ty::Bool, 2);
                let mut t = self.block(depth - 1);
                if self.rng.chance(20) {
                    t.push(match self.in_loop {
                        true if self.rng.chance(40) => Stmt::Break,
                        true if self.rng.chance(60) => Stmt::Continue,
                        _ => {
                            let ret = self.ret.clone();
                            Stmt::Return(self.wide(&ret, 1))
                        }
                    });
                }
                let e = if self.rng.chance(40) {
                    self.block(depth - 1)
                } else {
                    Vec::new()
                };
                Stmt::If(c, t, e)
            }
            78..=88 => {
                let n = if self.rng.chance(60) {
                    int(1 + self.rng.below(9) as i64)
                } else {
                    self.masked(7)
                };
                let v = self.name("i");
                let t = promote(&n.ty, &n.ty);
                let b = self.body(&v, t, depth - 1);
                Stmt::For(v, n, b)
            }
            89..=92 => {
                for _ in 0..8 {
                    let path = self.walk(false);
                    if let Some(xs @ Expr { ty: Ty::Arr(_), .. }) = path {
                        let Ty::Arr(t) = xs.ty.clone() else { break };
                        let v = self.name("x");
                        let b = self.body(&v, *t, depth - 1);
                        return Stmt::Each(v, xs, b);
                    }
                }
                self.decl()
            }
            93..=97 => Stmt::Checked(self.block(depth - 1)),
            _ => self.decl(),
        }
    }

    fn decl(&mut self) -> Stmt {
        let ty = self.any();
        let init = match &ty {
            Ty::Arr(t) if self.rng.chance(60) => {
                let n = 4 + self.rng.below(2);
                let xs = (0..n).map(|_| self.wide(t, 1)).collect();
                e(ty.clone(), Kind::ArrLit(xs))
            }
            _ => self.wide(&ty, 3),
        };
        let name = self.name("v");
        self.vars.push(Local {
            name: name.clone(),
            ty: ty.clone(),
            mutable: true,
        });
        Stmt::Decl(name, init, ty)
    }

    fn store(&mut self) -> Option<Stmt> {
        let mut place = None;
        for _ in 0..6 {
            place = self
                .walk(true)
                .filter(|p| !matches!(&p.kind, Kind::Var(n) if n == "this"));
            // Numbers in fields and elements are the interesting ones.
            if place.as_ref().is_some_and(|p| p.ty.is_num()) {
                break;
            }
        }
        let place = place?;
        // A store into a value struct whose own place the right side replaces is a known
        // mistake (docs in README.md): it would hide others.
        let through = matches!(&place.kind, Kind::Field(x, _) if self.is_value(&x.ty));
        let outer = self.no_call;
        self.no_call |= through;
        let t = place.ty.clone();
        let out = if t.is_num() && self.rng.chance(65) {
            let v = self.rng.below(10);
            let op = match v {
                0..=5 => *self.rng.pick(&Op::ARITH),
                6..=7 if t.is_int() => *self.rng.pick(&Op::SHIFTS),
                8..=9 if t.is_int() => *self.rng.pick(&Op::BITS),
                _ => Op::Add,
            };
            // An integer does not take a real number.
            let vt = match (&t, op) {
                (t, _) if t.is_int() => self.rng.pick(&NUMS[..4]).clone(),
                (Ty::F64, _) => self.rng.pick(&NUMS).clone(),
                _ => self.rng.pick(&NUMS).clone(),
            };
            let r = if matches!(op, Op::Div | Op::Rem) && vt.is_int() {
                self.divisor(&vt)
            } else {
                self.expr(&vt, 2)
            };
            Stmt::Set(place, Some(op), r)
        } else {
            let r = self.wide(&t, 2);
            Stmt::Set(place, None, r)
        };
        self.no_call = outer;
        if let (true, Stmt::Set(p, ..)) = (self.sums && t.is_num(), &out) {
            let (n, st) = if t.is_int() {
                ("si", Ty::I64)
            } else {
                ("sf", Ty::F64)
            };
            let sum = e(st, Kind::Var(n.into()));
            self.after = Some(Stmt::Set(sum, Some(Op::Add), p.clone()));
        }
        Some(out)
    }

    // ---- expressions ----

    // A variable, or a field or element in it. With `store`, one that can be stored to.
    fn walk(&mut self, store: bool) -> Option<Expr> {
        if self.vars.is_empty() {
            return None;
        }
        let at = self.rng.below(self.vars.len());
        let v = &self.vars[at];
        let mut mutable = v.mutable;
        let mut x = e(v.ty.clone(), Kind::Var(v.name.clone()));
        for _ in 0..4 {
            if self.rng.chance(15) {
                break;
            }
            match x.ty.clone() {
                Ty::Rec(r) => {
                    let fields = &self.p.recs[r].fields;
                    let (n, t) = fields[self.rng.below(fields.len())].clone();
                    mutable |= self.p.recs[r].class;
                    x = e(t, Kind::Field(Box::new(x), n));
                }
                Ty::Arr(t) => {
                    let i = if self.rng.below(400) == 0 {
                        int(*self.rng.pick(&[-1, 4, 5, 6, 100]))
                    } else {
                        self.near()
                    };
                    mutable = true;
                    x = e(*t, Kind::Index(Box::new(x), Box::new(i)));
                }
                _ => break,
            }
        }
        (mutable || !store).then_some(x)
    }

    fn path(&mut self, t: &Ty) -> Option<Expr> {
        (0..10).find_map(|_| self.walk(false).filter(|x| x.ty == *t))
    }

    // An index from 0 to 3. It looks for no path itself: `walk` makes one for every array.
    fn near(&mut self) -> Expr {
        let ints: Vec<&Local> = self.vars.iter().filter(|v| v.ty.is_int()).collect();
        if ints.is_empty() || self.rng.chance(40) {
            return int(self.rng.below(4) as i64);
        }
        let v = ints[self.rng.below(ints.len())];
        let x = e(v.ty.clone(), Kind::Var(v.name.clone()));
        let ty = promote(&v.ty, &v.ty);
        e(ty, Kind::Bin(Op::And, Box::new(x), Box::new(int(3))))
    }

    // An integer from 0 to `mask`.
    fn masked(&mut self, mask: i64) -> Expr {
        let t = self
            .rng
            .pick(&[Ty::I32, Ty::I32, Ty::I32, Ty::I8, Ty::I16, Ty::I64]);
        let t = t.clone();
        let x = self.expr(&t, 1);
        let ty = promote(&t, &t);
        e(ty, Kind::Bin(Op::And, Box::new(x), Box::new(int(mask))))
    }

    // Mostly not zero.
    fn divisor(&mut self, t: &Ty) -> Expr {
        if self.rng.chance(1) {
            return self.expr(t, 1);
        }
        if self.rng.chance(50) || promote(t, t) != *t {
            let n = *self.rng.pick(&[1, -1, 2, 3, -7, 10, 100]);
            return e(t.clone(), Kind::Int(n));
        }
        let x = self.expr(t, 1);
        e(t.clone(), Kind::Bin(Op::Or, Box::new(x), Box::new(int(1))))
    }

    // A value that a `t` takes without a cast.
    fn wide(&mut self, t: &Ty, depth: usize) -> Expr {
        match rank(t) {
            Some(r) if r > 0 && self.rng.chance(35) => {
                let from = NUMS[self.rng.below(r)].clone();
                self.expr(&from, depth)
            }
            _ if *t == Ty::Rec(2) && self.rng.chance(40) => self.expr(&Ty::Rec(3), depth),
            _ => self.expr(t, depth),
        }
    }

    fn call(&mut self, t: &Ty, depth: usize) -> Option<Expr> {
        if self.no_call || depth == 0 {
            return None;
        }
        let limit = self.limit.min(self.p.funs.len());
        let fits: Vec<usize> = (0..limit).filter(|k| self.p.funs[*k].ret == *t).collect();
        if fits.is_empty() {
            return None;
        }
        let k = *self.rng.pick(&fits);
        let f = &self.p.funs[k];
        let (ps, owner) = (f.params.clone(), f.owner);
        let mut args = Vec::new();
        for (i, (_, t)) in ps.iter().enumerate() {
            let this = i == 0 && owner.is_some();
            let outer = self.no_call;
            // As in `store`: the arguments must not replace the value struct a method runs on.
            self.no_call |= owner.is_some_and(|o| !self.p.recs[o].class);
            let x = match this {
                true => self.expr(t, 0),
                false => self.wide(t, depth - 1),
            };
            self.no_call = outer;
            args.push(x);
        }
        Some(e(t.clone(), Kind::Call(k, args)))
    }

    fn literal(&mut self, t: &Ty) -> Expr {
        let kind = match t {
            Ty::Bool => Kind::Bool(self.rng.chance(50)),
            Ty::F32 => Kind::Float(f64::from(*self.rng.pick(&FLOATS) as f32)),
            Ty::F64 => Kind::Float(*self.rng.pick(&FLOATS)),
            Ty::I64 if self.rng.chance(40) => Kind::Int(*self.rng.pick(&LONGS)),
            _ => {
                let n = *self.rng.pick(&INTS);
                Kind::Int(match t {
                    Ty::I8 => i64::from(n as i8),
                    Ty::I16 => i64::from(n as i16),
                    _ => n,
                })
            }
        };
        e(t.clone(), kind)
    }

    // A new value of the record or array type `t`.
    fn fresh(&mut self, t: &Ty, depth: usize) -> Expr {
        match t {
            Ty::Rec(r) => {
                let fields = self.p.recs[*r].fields.clone();
                let args = fields.iter().map(|(_, t)| self.wide(t, depth.min(1)));
                let args = args.collect();
                e(t.clone(), Kind::New(args))
            }
            Ty::Arr(x) if self.is_class(x) || **x == Ty::Rec(1) => {
                // No default, or one with an empty array.
                let vars = std::mem::take(&mut self.vars);
                let outer = std::mem::replace(&mut self.no_call, true);
                let x = self.fresh(x, 0);
                self.no_call = outer;
                self.vars = vars;
                let n = 4 + self.rng.below(2);
                e(t.clone(), Kind::Fill(n, Box::new(x)))
            }
            _ => {
                let n = 4 + self.rng.below(3);
                e(t.clone(), Kind::NewArr(n))
            }
        }
    }

    fn expr(&mut self, t: &Ty, depth: usize) -> Expr {
        if self.rng.chance(if depth == 0 { 80 } else { 30 }) {
            if let Some(x) = self.path(t) {
                return x;
            }
        }
        if self.rng.chance(18) {
            if let Some(x) = self.call(t, depth) {
                return x;
            }
        }
        if matches!(t, Ty::Rec(_) | Ty::Arr(_)) {
            return self.fresh(t, depth);
        }
        if depth == 0 || self.rng.chance(12) {
            return self.literal(t);
        }
        let d = depth - 1;
        let b = Box::new;
        if *t == Ty::Bool {
            return match self.rng.below(8) {
                0 => {
                    let x = self.expr(t, d);
                    e(Ty::Bool, Kind::Not(b(x)))
                }
                1..=2 => {
                    let (x, y) = (self.expr(t, d), self.expr(t, d));
                    let op = *self.rng.pick(&[Op::AndAnd, Op::OrOr]);
                    e(Ty::Bool, Kind::Bin(op, b(x), b(y)))
                }
                3 if self.rng.chance(20) => {
                    let (x, y) = (self.expr(&Ty::Rec(2), 0), self.expr(&Ty::Rec(2), 0));
                    let op = *self.rng.pick(&[Op::Eq, Op::Ne]);
                    e(Ty::Bool, Kind::Bin(op, b(x), b(y)))
                }
                _ => {
                    let (l, r) = (self.rng.pick(&NUMS).clone(), self.rng.pick(&NUMS).clone());
                    let (x, y) = (self.expr(&l, d), self.expr(&r, d));
                    let op = *self.rng.pick(&Op::COMPARE);
                    e(Ty::Bool, Kind::Bin(op, b(x), b(y)))
                }
            };
        }
        let small = matches!(t, Ty::I8 | Ty::I16);
        match self.rng.below(12) {
            0..=1 => {
                let from = self.rng.pick(&NUMS).clone();
                let x = self.expr(&from, d);
                e(t.clone(), Kind::Cast(b(x)))
            }
            _ if small => {
                let x = self.expr(&Ty::I32, d);
                e(t.clone(), Kind::Cast(b(x)))
            }
            2 => {
                let from = self.under(t);
                let x = self.expr(&from, d);
                // `-5` is a literal of its own.
                let bits = t.is_int() && self.rng.chance(50);
                let kind = if bits {
                    Kind::BitNot(b(x))
                } else {
                    Kind::Neg(b(x))
                };
                e(t.clone(), kind)
            }
            3..=4 if t.is_int() => {
                let from = self.under(t);
                let by = self.rng.pick(&NUMS[..4]).clone();
                let (x, y) = (self.expr(&from, d), self.expr(&by, d));
                let op = *self.rng.pick(&Op::SHIFTS);
                e(t.clone(), Kind::Bin(op, b(x), b(y)))
            }
            5 if t.is_int() => self.two(t, &Op::BITS, d),
            3..=4 if *t == Ty::F64 => {
                let f = *self.rng.pick(&["min", "max", "abs", "sqrt"]);
                let n = if f == "min" || f == "max" { 2 } else { 1 };
                let args = (0..n).map(|_| self.expr(t, d)).collect();
                e(Ty::F64, Kind::Math(f, args))
            }
            6 if *t == Ty::I64 => {
                let f = *self
                    .rng
                    .pick(&["wrappingAdd", "wrappingSub", "wrappingMul"]);
                let args = vec![self.wide(t, d), self.wide(t, d)];
                e(Ty::I64, Kind::Math(f, args))
            }
            6 if *t == Ty::I32 => {
                for _ in 0..8 {
                    if let Some(x @ Expr { ty: Ty::Arr(_), .. }) = self.walk(false) {
                        return e(Ty::I32, Kind::Len(b(x)));
                    }
                }
                self.two(t, &Op::ARITH, d)
            }
            _ => self.two(t, &Op::ARITH, d),
        }
    }

    // A type that `-`, `~` and shifts promote to `t`.
    fn under(&mut self, t: &Ty) -> Ty {
        match t {
            Ty::I32 => self.rng.pick(&NUMS[..3]).clone(),
            _ => t.clone(),
        }
    }

    // `x op y` of type `t`: one operand has it, or both are narrower `int`s.
    fn two(&mut self, t: &Ty, ops: &[Op], d: usize) -> Expr {
        let op = *self.rng.pick(ops);
        let top = rank(t).unwrap_or(0) + 1;
        let other = NUMS[self.rng.below(top)].clone();
        let mut ts = [t.clone(), other];
        if self.rng.chance(50) {
            ts.swap(0, 1);
        }
        if *t == Ty::I32 && self.rng.chance(20) {
            ts = [self.under(t), self.under(t)];
        }
        let x = self.expr(&ts[0], d);
        let y = if matches!(op, Op::Div | Op::Rem) && ts[1].is_int() && t.is_int() {
            self.divisor(&ts[1])
        } else {
            self.expr(&ts[1], d)
        };
        e(t.clone(), Kind::Bin(op, Box::new(x), Box::new(y)))
    }
}
