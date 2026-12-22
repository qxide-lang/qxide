//! Makes a failing program smaller while it still fails in the same way.

use crate::model::*;

/// The smallest program found from `p` for which `fails` holds, after at most `tries` runs.
pub fn shrink(p: Program, mut fails: impl FnMut(&Program) -> bool, mut tries: usize) -> Program {
    let mut best = p;
    let mut at = 0;
    let mut quiet = 0;
    // One round over all edits without a success ends it.
    while tries > 0 {
        let Some(next) = edit(&best, at) else {
            if quiet == 0 || at == 0 {
                break;
            }
            (at, quiet) = (0, 0);
            continue;
        };
        // By text: a program with a NaN is not equal to itself.
        if next.source() == best.source() {
            at += 1;
            continue;
        }
        tries -= 1;
        if fails(&next) {
            best = next;
            quiet += 1;
        } else {
            at += 1;
        }
    }
    best
}

struct Edit {
    left: usize,
    done: bool,
}

impl Edit {
    // Whether this is the place to change.
    fn here(&mut self) -> bool {
        if self.done {
            return false;
        }
        self.done = self.left == 0;
        self.left = self.left.saturating_sub(1);
        self.done
    }

    fn block(&mut self, b: &mut Vec<Stmt>) {
        for i in 0..b.len() {
            if self.done {
                return;
            }
            if self.here() {
                b.remove(i);
                return;
            }
            let inner = match &b[i] {
                Stmt::If(_, t, e) => vec![t.clone(), e.clone()],
                Stmt::For(_, _, t) | Stmt::Each(_, _, t) | Stmt::Checked(t) => vec![t.clone()],
                _ => Vec::new(),
            };
            for t in inner {
                if self.here() {
                    b.splice(i..=i, t);
                    return;
                }
            }
            match &mut b[i] {
                Stmt::Decl(_, e, _) | Stmt::Expr(e) | Stmt::Return(e) => self.expr(e, true),
                Stmt::Set(p, op, e) => {
                    if op.is_some() && self.here() {
                        *op = None;
                    }
                    self.expr(p, false);
                    self.expr(e, true);
                }
                Stmt::If(c, t, e) => {
                    self.expr(c, true);
                    self.block(t);
                    self.block(e);
                }
                Stmt::For(_, n, t) | Stmt::Each(_, n, t) => {
                    self.expr(n, true);
                    self.block(t);
                }
                Stmt::Checked(t) => self.block(t),
                Stmt::Break | Stmt::Continue => {}
            }
        }
    }

    // `whole`: `e` is a value, which another of its type can replace.
    fn expr(&mut self, e: &mut Expr, whole: bool) {
        if self.done {
            return;
        }
        if whole {
            for c in children(e)
                .into_iter()
                .map(|c| c.clone())
                .collect::<Vec<_>>()
            {
                if c.ty == e.ty && self.here() {
                    *e = c;
                    return;
                }
            }
            let done = matches!(e.kind, Kind::Int(0 | 1) | Kind::Bool(_))
                || matches!(e.kind, Kind::Float(x) if x == 1.0);
            if let Some(kind) = simple(&e.ty).filter(|_| !done && self.here()) {
                e.kind = kind;
                return;
            }
        }
        let place = matches!(e.kind, Kind::Field(..) | Kind::Index(..));
        for (i, c) in children(e).into_iter().enumerate() {
            self.expr(c, !(place && i == 0));
        }
    }
}

// The literal a value of type `t` becomes.
fn simple(t: &Ty) -> Option<Kind> {
    match t {
        Ty::Bool => Some(Kind::Bool(false)),
        Ty::F32 | Ty::F64 => Some(Kind::Float(1.0)),
        Ty::Rec(_) | Ty::Arr(_) => None,
        _ => Some(Kind::Int(1)),
    }
}

fn children(e: &mut Expr) -> Vec<&mut Expr> {
    match &mut e.kind {
        Kind::Neg(x) | Kind::BitNot(x) | Kind::Not(x) | Kind::Cast(x) => vec![x],
        Kind::Field(x, _) | Kind::Len(x) | Kind::Fill(_, x) => vec![x],
        Kind::Bin(_, a, b) | Kind::Index(a, b) => vec![a, b],
        Kind::Call(_, xs) | Kind::New(xs) | Kind::ArrLit(xs) | Kind::Math(_, xs) => {
            xs.iter_mut().collect()
        }
        _ => Vec::new(),
    }
}

fn walk(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    f(e);
    for c in children(e) {
        walk(c, f);
    }
}

fn walk_block(b: &mut [Stmt], f: &mut dyn FnMut(&mut Expr)) {
    for s in b {
        match s {
            Stmt::Decl(_, e, _) | Stmt::Expr(e) | Stmt::Return(e) => walk(e, f),
            Stmt::Set(p, _, e) => {
                walk(p, f);
                walk(e, f);
            }
            Stmt::If(c, t, e) => {
                walk(c, f);
                walk_block(t, f);
                walk_block(e, f);
            }
            Stmt::For(_, n, t) | Stmt::Each(_, n, t) => {
                walk(n, f);
                walk_block(t, f);
            }
            Stmt::Checked(t) => walk_block(t, f),
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

fn walk_all(p: &mut Program, f: &mut dyn FnMut(&mut Expr)) {
    for g in &mut p.funs {
        walk_block(&mut g.body, f);
    }
    for e in &mut p.main {
        walk(e, f);
    }
}

// `p` with its `k`-th possible change made; `None` after the last one.
fn edit(whole: &Program, k: usize) -> Option<Program> {
    let mut p = whole.clone();
    let mut ed = Edit {
        left: k,
        done: false,
    };
    for i in 0..p.main.len() {
        if p.main.len() > 1 && ed.here() {
            p.main.remove(i);
            return Some(p);
        }
    }
    for n in [1, p.rounds - 1] {
        if n >= 1 && n < p.rounds && ed.here() {
            p.rounds = n;
            return Some(p);
        }
    }
    // Whole bodies first: most of a program has nothing to do with the failure.
    for f in &mut p.funs {
        if let Some(kind) = simple(&f.ret).filter(|_| ed.here()) {
            let ty = f.ret.clone();
            f.body = vec![Stmt::Return(Expr { ty, kind })];
            return Some(p);
        }
        if ed.here() {
            f.body.drain(..f.body.len() - 1);
            return Some(p);
        }
    }
    // Functions nothing calls.
    for i in (0..p.funs.len()).rev() {
        let mut used = false;
        walk_all(&mut p, &mut |e| {
            used |= matches!(e.kind, Kind::Call(j, _) if j == i)
        });
        if !used && ed.here() {
            p.funs.remove(i);
            walk_all(&mut p, &mut |e| match &mut e.kind {
                Kind::Call(j, _) if *j > i => *j -= 1,
                _ => {}
            });
            return Some(p);
        }
    }
    for r in 0..p.recs.len() {
        let above = p.recs[r].parent.map_or(0, |q| p.recs[q].fields.len());
        for i in above..p.recs[r].fields.len() {
            if ed.here() {
                for q in 0..p.recs.len() {
                    if q == r || p.recs[q].parent == Some(r) {
                        p.recs[q].fields.remove(i);
                    }
                }
                let recs = p.recs.clone();
                walk_all(&mut p, &mut |e| match (&e.ty, &mut e.kind) {
                    (Ty::Rec(q), Kind::New(xs))
                        if (*q == r || recs[*q].parent == Some(r)) && i < xs.len() =>
                    {
                        xs.remove(i);
                    }
                    _ => {}
                });
                return Some(p);
            }
        }
    }
    for f in &mut p.funs {
        ed.block(&mut f.body);
    }
    for e in &mut p.main {
        // The printed call stays a call, its arguments shrink.
        for c in children(e) {
            ed.expr(c, true);
        }
    }
    // A function still has to give its result.
    let ends = |f: &Fun| matches!(f.body.last(), Some(Stmt::Return(_)));
    if ed.done && !p.funs.iter().all(ends) {
        return Some(whole.clone());
    }
    ed.done.then_some(p)
}
