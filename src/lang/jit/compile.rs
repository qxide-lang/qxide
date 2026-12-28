// `Jit`: compiles the functions of a module when they are called often enough, and runs them for
// the interpreter.

use super::*;

pub(super) type Entry = unsafe extern "C" fn(*mut Ctx, *const u64) -> u8;

// Calls after which a function without loops or direct recursion is compiled; until then the
// IR interpreter runs it (compiling costs more than running a short function a few times).
const HOT_CALLS: u32 = 16;

thread_local! {
    // Tests compile on the first call, so `dual` runs as much native code as possible.
    static HOT: std::cell::Cell<u32> = const {
        std::cell::Cell::new(if cfg!(test) { 1 } else { HOT_CALLS })
    };
}

/// Sets this thread's compile threshold (the benchmarks use the real one).
#[cfg(test)]
pub fn set_hot_calls(n: u32) {
    HOT.with(|h| h.set(n));
}

#[cfg(test)]
pub const DEFAULT_HOT_CALLS: u32 = HOT_CALLS;

// A loop (a branch back to an earlier block; lowering numbers blocks in source order) or a call
// of itself: likely to run long, so it is compiled on its first call.
fn eager(f: &Func, id: FuncId) -> bool {
    f.blocks.iter().enumerate().any(|(k, b)| {
        let back = |t: &u32| (*t as usize) <= k;
        let loops = match &b.term {
            Term::Jump(t) => back(t),
            Term::Br { then, els, .. } => back(then) || back(els),
            _ => false,
        };
        loops
            || b.insts
                .iter()
                .any(|i| matches!(i, Inst::Call { func, .. } if *func == id))
    })
}

/// Native code for one lowered module, compiled function by function on first call.
pub struct Jit<'m> {
    pub(super) ir: &'m Module,
    pub(super) cl: Option<JITModule>,
    pub(super) ok: Vec<bool>,
    // Cranelift ids of each compiled function's body and of its entry trampoline.
    pub(super) ids: Vec<Option<(ClId, ClId)>>,
    pub(super) entries: Vec<Option<Entry>>,
    pub(super) helpers: [ClId; 19],
    pub(super) charges: Vec<ChargeSite>,
    pub(super) fails: Vec<Diagnostic>,
    pub(super) maths: Vec<MathSite>,
    pub(super) heaps: Vec<HeapSite>,
    pub(super) dyns: Vec<DynSite>,
    pub(super) fctx: FunctionBuilderContext,
    pub(super) calls: Vec<u32>,
    pub(super) hot: u32,
    // `rc_counts_inline`.
    pub(super) inline_rc: bool,
    // Where native code reads struct and enum values itself (`None`: always through helpers).
    pub(super) layout: Option<layout::Layout>,
    // The objects of the traced heap, when values are on it (`traced`).
    pub(super) traced: Option<Traces>,
    // `Limits::step_budget`: without it, native code has no step checks at all.
    pub(super) budget: bool,
    // After a failed compilation nothing more runs natively (the module may hold declarations
    // without code).
    pub(super) broken: bool,
    // Tests: make the next compilation fail.
    #[cfg(test)]
    pub(super) inject_failure: bool,
}

impl Drop for Jit<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.cl.take() {
            // SAFETY: entry pointers die with `self`; no native call is running (calls borrow
            // `self` mutably).
            unsafe { m.free_memory() };
        }
    }
}

impl<'m> Jit<'m> {
    /// `None` when Cranelift does not support this machine; the interpreter runs everything.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(ir: &'m Module) -> Option<Self> {
        Self::with_budget(ir, true)
    }

    /// `new`, with step checks in the code only when `budget` is on (`Limits::step_budget`).
    pub fn with_budget(ir: &'m Module, budget: bool) -> Option<Self> {
        // Arguments and return values are 64-bit words whose low byte holds a `boolean`.
        if cfg!(target_endian = "big") {
            return None;
        }
        let traces = match features::heap() {
            HeapMode::Off => None,
            _ if !traced::SUPPORTED => return None,
            mode => Some(Traces::of(ir, mode)?),
        };
        let traced = traces.is_some();
        cranelift_native::builder().ok()?;
        // Inline stack probes touch every page of a large frame (Windows grows the stack only
        // through its guard page).
        let flags = [
            ("opt_level", "speed"),
            ("enable_probestack", "true"),
            ("probestack_strategy", "inline"),
        ];
        let mut b = JITBuilder::with_flags(&flags, default_libcall_names()).ok()?;
        b.symbol("qx_charge", qx_charge as *const u8);
        b.symbol("qx_fail", qx_fail as *const u8);
        b.symbol("qx_fmod", qx_fmod as *const u8);
        b.symbol("qx_math", qx_math as *const u8);
        let heap = if traced { traced::qx_object } else { qx_heap };
        b.symbol("qx_heap", heap as *const u8);
        b.symbol("qx_retain", qx_retain as *const u8);
        b.symbol("qx_release", qx_release as *const u8);
        b.symbol("qx_upcast", qx_upcast as *const u8);
        b.symbol("qx_unbox", qx_unbox as *const u8);
        b.symbol("qx_dyn", qx_dyn as *const u8);
        b.symbol("qx_elem", qx_elem as *const u8);
        b.symbol("qx_field", qx_field as *const u8);
        b.symbol("qx_span", qx_span as *const u8);
        b.symbol("qx_elem_ref", qx_elem_ref as *const u8);
        b.symbol("qx_fields", qx_fields as *const u8);
        b.symbol("qx_elem_field", qx_elem_field as *const u8);
        let new = if traced {
            traced::qx_object_new
        } else {
            qx_new
        };
        b.symbol("qx_new", new as *const u8);
        b.symbol("qx_barrier", traced::qx_barrier as *const u8);
        b.symbol("qx_map_find", traced::qx_map_find as *const u8);
        let mut cl = JITModule::new(b);
        let ptr = cl.target_config().pointer_type();
        let mut sig = cl.make_signature();
        sig.params = vec![AbiParam::new(ptr), AbiParam::new(types::I32)];
        sig.returns = vec![AbiParam::new(types::I8)];
        let charge = cl
            .declare_function("qx_charge", Linkage::Import, &sig)
            .ok()?;
        let fail = cl.declare_function("qx_fail", Linkage::Import, &sig).ok()?;
        let mut fsig = cl.make_signature();
        fsig.params = vec![AbiParam::new(types::F64), AbiParam::new(types::F64)];
        fsig.returns = vec![AbiParam::new(types::F64)];
        let fmod = cl
            .declare_function("qx_fmod", Linkage::Import, &fsig)
            .ok()?;
        let mut msig = cl.make_signature();
        msig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        msig.returns = vec![AbiParam::new(types::I8)];
        let math = cl
            .declare_function("qx_math", Linkage::Import, &msig)
            .ok()?;
        let mut hsig = cl.make_signature();
        hsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(ptr),
        ];
        hsig.returns = vec![AbiParam::new(types::I8)];
        let heap = cl
            .declare_function("qx_heap", Linkage::Import, &hsig)
            .ok()?;
        let mut rsig = cl.make_signature();
        // A full 32-bit kind: Cranelift does not extend narrow arguments for Rust callees.
        rsig.params = vec![AbiParam::new(types::I64), AbiParam::new(types::I32)];
        let retain = cl
            .declare_function("qx_retain", Linkage::Import, &rsig)
            .ok()?;
        let release = cl
            .declare_function("qx_release", Linkage::Import, &rsig)
            .ok()?;
        let mut usig = cl.make_signature();
        usig.params = vec![AbiParam::new(types::I64), AbiParam::new(types::I32)];
        usig.returns = vec![AbiParam::new(types::I64)];
        let upcast = cl
            .declare_function("qx_upcast", Linkage::Import, &usig)
            .ok()?;
        let unbox = cl
            .declare_function("qx_unbox", Linkage::Import, &usig)
            .ok()?;
        let mut dsig = cl.make_signature();
        dsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(types::I64),
        ];
        dsig.returns = vec![AbiParam::new(types::I32)];
        let dynf = cl.declare_function("qx_dyn", Linkage::Import, &dsig).ok()?;
        let mut esig = cl.make_signature();
        esig.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
            AbiParam::new(types::I32),
        ];
        esig.returns = vec![AbiParam::new(types::I64)];
        let elem = cl
            .declare_function("qx_elem", Linkage::Import, &esig)
            .ok()?;
        let field = cl
            .declare_function("qx_field", Linkage::Import, &esig)
            .ok()?;
        let mut ssig = cl.make_signature();
        ssig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I64),
            AbiParam::new(types::I32),
        ];
        ssig.returns = vec![AbiParam::new(types::I64)];
        let span = cl
            .declare_function("qx_span", Linkage::Import, &ssig)
            .ok()?;
        let elem_ref = cl
            .declare_function("qx_elem_ref", Linkage::Import, &esig)
            .ok()?;
        let mut fsig2 = cl.make_signature();
        fsig2.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
        ];
        let fields = cl
            .declare_function("qx_fields", Linkage::Import, &fsig2)
            .ok()?;
        let mut efsig = cl.make_signature();
        efsig.params = vec![
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        efsig.returns = vec![AbiParam::new(types::I64)];
        let elem_field = cl
            .declare_function("qx_elem_field", Linkage::Import, &efsig)
            .ok()?;
        let mut nsig = cl.make_signature();
        nsig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I32),
            AbiParam::new(ptr),
        ];
        nsig.returns = vec![AbiParam::new(types::I64)];
        let new = cl.declare_function("qx_new", Linkage::Import, &nsig).ok()?;
        let mut bsig = cl.make_signature();
        bsig.params = vec![AbiParam::new(ptr), AbiParam::new(types::I64)];
        let barrier = cl
            .declare_function("qx_barrier", Linkage::Import, &bsig)
            .ok()?;
        let mut msig = cl.make_signature();
        msig.params = vec![
            AbiParam::new(ptr),
            AbiParam::new(types::I64),
            AbiParam::new(types::I64),
        ];
        msig.returns = vec![AbiParam::new(types::I64)];
        let map_find = cl
            .declare_function("qx_map_find", Linkage::Import, &msig)
            .ok()?;
        Some(Jit {
            ir,
            cl: Some(cl),
            ok: jitable(ir),
            ids: vec![None; ir.funcs.len()],
            entries: vec![None; ir.funcs.len()],
            helpers: [
                charge, fail, fmod, math, heap, retain, release, upcast, unbox, dynf, elem, field,
                span, elem_ref, fields, elem_field, new, barrier, map_find,
            ],
            charges: Vec::new(),
            fails: Vec::new(),
            maths: Vec::new(),
            heaps: Vec::new(),
            dyns: Vec::new(),
            fctx: FunctionBuilderContext::new(),
            calls: vec![0; ir.funcs.len()],
            hot: HOT.with(std::cell::Cell::get),
            inline_rc: rc_counts_inline(),
            layout: layout::Layout::probe().filter(|_| rc_counts_inline() && !traced),
            traced: traces,
            budget,
            broken: false,
            #[cfg(test)]
            inject_failure: false,
        })
    }

    /// Whether function `id` is native code once called.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn compiles(&self, id: FuncId) -> bool {
        self.ok[id as usize]
    }

    // What a native call shares with the runtime; `ctx.rt` is still to be set.
    pub(super) fn context(&self, m: &mut Machine) -> (Rt, Ctx) {
        let (steps, next_poll, max_steps) = m.budget();
        let rt = Rt {
            machine: (m as *mut Machine<'_>).cast::<Machine<'static>>(),
            charges: &self.charges,
            fails: &self.fails,
            maths: &self.maths,
            heaps: &self.heaps,
            dyns: &self.dyns,
            err: None,
            objects: std::ptr::null_mut(),
            frames: &[],
            top: 0,
        };
        let ctx = Ctx {
            steps,
            next_poll,
            max_steps,
            depth: m.depth() as u64,
            ret: 0,
            rt: std::ptr::null_mut(),
            marking: std::ptr::null(),
            sizes: std::ptr::null_mut(),
            floor: m.floor() as u64,
        };
        (rt, ctx)
    }

    // `id` and the functions it calls that are not compiled yet.
    fn closure(&self, id: FuncId) -> Vec<(FuncId, Cow<'m, Func>)> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(f) = stack.pop() {
            if !seen.insert(f) || self.ids[f as usize].is_some() {
                continue;
            }
            // A function with every call of it copied (`inline`) needs no code of its own here.
            let func = inline::expand(self.ir, f, self.traced.is_none())
                .map_or(Cow::Borrowed(&self.ir.funcs[f as usize]), Cow::Owned);
            for i in func.blocks.iter().flat_map(|b| &b.insts) {
                stack.extend(callees_of(self.ir, i));
            }
            out.push((f, func));
        }
        out
    }

    fn compile(&mut self, id: FuncId) -> Result<(), String> {
        #[cfg(test)]
        if std::mem::take(&mut self.inject_failure) {
            return Err("injected failure".into());
        }
        let batch = self.closure(id);
        if batch.iter().any(|(f, _)| !self.ok[*f as usize]) {
            return Err("calls a function that is not compiled".into());
        }
        let mut cl = self.cl.take().ok_or("no module")?;
        let r = self.compile_batch(&mut cl, &batch);
        self.cl = Some(cl);
        r
    }

    fn compile_batch(
        &mut self,
        cl: &mut JITModule,
        batch: &[(FuncId, Cow<'m, Func>)],
    ) -> Result<(), String> {
        let ptr = cl.target_config().pointer_type();
        for &(f, _) in batch {
            let func = &self.ir.funcs[f as usize];
            let mut sig = cl.make_signature();
            sig.params.push(AbiParam::new(ptr));
            for p in &func.params {
                sig.params
                    .push(AbiParam::new(cl_ty(p.ty).ok_or("param type")?));
            }
            sig.returns.push(AbiParam::new(types::I8));
            let body = cl
                .declare_function(&format!("f{f}"), Linkage::Local, &sig)
                .map_err(|e| e.to_string())?;
            let mut tsig = cl.make_signature();
            tsig.params = vec![AbiParam::new(ptr), AbiParam::new(ptr)];
            tsig.returns = vec![AbiParam::new(types::I8)];
            let entry = cl
                .declare_function(&format!("t{f}"), Linkage::Local, &tsig)
                .map_err(|e| e.to_string())?;
            self.ids[f as usize] = Some((body, entry));
        }
        let mut ctx = cl.make_context();
        for (f, src) in batch {
            let f = *f;
            let (body, entry) = self.ids[f as usize].ok_or("undeclared")?;
            ctx.func.signature = cl.declarations().get_function_decl(body).signature.clone();
            let split = self.traced.as_ref().and_then(|_| ranges::split(src));
            let (src, loops) = match &split {
                Some((f, loops)) => (f, Some(loops)),
                None => (&**src, None),
            };
            self.body(cl, &mut ctx.func, src, loops)?;
            cl.define_function(body, &mut ctx)
                .map_err(|e| format!("fn {}: {e:?}", self.ir.funcs[f as usize].name))?;
            cl.clear_context(&mut ctx);
            ctx.func.signature = cl.declarations().get_function_decl(entry).signature.clone();
            self.trampoline(cl, &mut ctx.func, f, body);
            cl.define_function(entry, &mut ctx)
                .map_err(|e| format!("entry {f}: {e:?}"))?;
            cl.clear_context(&mut ctx);
        }
        cl.finalize_definitions().map_err(|e| e.to_string())?;
        for &(f, _) in batch {
            let (_, entry) = self.ids[f as usize].ok_or("undeclared")?;
            let p = cl.get_finalized_function(entry);
            // SAFETY: `t{f}` was defined with the `Entry` signature in the default call
            // convention, which is `extern "C"` on this target.
            self.entries[f as usize] = Some(unsafe { std::mem::transmute::<*const u8, Entry>(p) });
        }
        Ok(())
    }

    // `t{f}(ctx, args)`: loads the arguments from the array and calls the body.
    fn trampoline(&mut self, cl: &mut JITModule, func: &mut cl::Function, f: FuncId, body: ClId) {
        let fref = cl.declare_func_in_func(body, func);
        let mut b = FunctionBuilder::new(func, &mut self.fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (ctx, args) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let mut vals = vec![ctx];
        for (i, p) in self.ir.funcs[f as usize].params.iter().enumerate() {
            let t = cl_ty(p.ty).expect("checked by `supported`");
            vals.push(b.ins().load(t, MemFlagsData::trusted(), args, 8 * i as i32));
        }
        let call = b.ins().call(fref, &vals);
        let st = b.inst_results(call)[0];
        b.ins().return_(&[st]);
        b.seal_all_blocks();
        b.finalize(cl.target_config());
    }

    pub(super) fn body(
        &mut self,
        cl: &mut JITModule,
        func: &mut cl::Function,
        src: &Func,
        loops: Option<&ranges::Checked>,
    ) -> Result<(), String> {
        let ir = self.ir;
        let mut callees = std::collections::HashMap::new();
        for inst in src.blocks.iter().flat_map(|b| &b.insts) {
            for callee in callees_of(ir, inst) {
                if let (Some((body, _)), false) =
                    (self.ids[callee as usize], callees.contains_key(&callee))
                {
                    callees.insert(callee, cl.declare_func_in_func(body, func));
                }
            }
        }
        let helpers = self.helpers.map(|h| cl.declare_func_in_func(h, func));
        let layout = self.layout;
        let traced = self.traced.is_some();
        let mut borrowed = match traced {
            true => vec![false; src.regs.len()],
            false => borrowed_loads(src),
        };
        // Without a layout these reads go to helpers, which return counted values.
        let parts = match layout {
            Some(_) => borrowed_parts(src, &mut borrowed),
            None => vec![false; src.regs.len()],
        };
        let g = Gen {
            config: cl.target_config(),
            b: FunctionBuilder::new(func, &mut self.fctx),
            ir,
            src,
            callees,
            charge: helpers[0],
            fail: helpers[1],
            fmod: helpers[2],
            math: helpers[3],
            heap: helpers[4],
            retain: helpers[5],
            release: helpers[6],
            upcast: helpers[7],
            unbox: helpers[8],
            dynf: helpers[9],
            elem: helpers[10],
            field: helpers[11],
            span: helpers[12],
            elem_ref: helpers[13],
            fields: helpers[14],
            elem_field: helpers[15],
            new: helpers[16],
            barrier: helpers[17],
            map_find: helpers[18],
            charges: &mut self.charges,
            fails: &mut self.fails,
            maths: &mut self.maths,
            heaps: &mut self.heaps,
            dyns: &mut self.dyns,
            ctx: cl::Value::from_u32(0),
            depth: cl::Value::from_u32(0),
            level: 0,
            err: cl::Block::from_u32(0),
            slots: Vec::new(),
            regs: Vec::new(),
            owned: Vec::new(),
            frame: None,
            in_frame: std::collections::HashMap::new(),
            moved: match traced {
                true => vec![false; src.regs.len()],
                false => moved_regs(ir, src, &borrowed),
            },
            borrowed,
            parts,
            cache: std::collections::HashMap::new(),
            uses: use_counts(src),
            pending_sets: std::collections::HashMap::new(),
            floats: std::collections::HashMap::new(),
            live: std::collections::HashSet::new(),
            reg_slot: Vec::new(),
            inline_rc: self.inline_rc,
            layout: self.layout,
            traced,
            traces: self.traced.as_ref(),
            known: std::collections::HashSet::new(),
            places: flat::Places::default(),
            held: flat::Held::default(),
            now: flat::Now::default(),
            lens: std::collections::HashMap::new(),
            loops,
            sure: false,
            budget: self.budget,
            steps: Variable::from_u32(0),
            limit: Variable::from_u32(0),
        };
        g.function()
    }
}

impl Native for Jit<'_> {
    fn has(&mut self, id: FuncId) -> bool {
        if self.broken || !self.ok[id as usize] {
            return false;
        }
        if self.entries[id as usize].is_some() {
            return true;
        }
        let calls = &mut self.calls[id as usize];
        *calls = calls.saturating_add(1);
        if *calls < self.hot && !eager(&self.ir.funcs[id as usize], id) {
            return false;
        }
        if let Err(e) = self.compile(id) {
            // A Cranelift failure is a bug: tests and debug builds stop; release builds interpret
            // everything from here on.
            #[cfg(test)]
            let injected = e == "injected failure";
            #[cfg(not(test))]
            let injected = false;
            debug_assert!(injected, "JIT of {}: {e}", self.ir.funcs[id as usize].name);
            self.broken = true;
            return false;
        }
        self.entries[id as usize].is_some()
    }

    fn call(
        &mut self,
        id: FuncId,
        args: Vec<Value>,
        m: &mut Machine,
        heap: Option<Traced>,
    ) -> R<Value> {
        debug_assert!(self.traced.is_some() == heap.is_some());
        if let Some(heap) = heap {
            return self.call_traced(id, args, m, heap);
        }
        let f = &self.ir.funcs[id as usize];
        let entry = self.entries[id as usize].ok_or_else(|| internal(f.span))?;
        if args.len() != f.params.len() {
            return Err(internal(f.span));
        }
        // The callee owns the reference words it receives.
        let mut raw: Vec<u64> = Vec::with_capacity(args.len());
        for ((v, ty), p) in args.into_iter().zip(&f.param_tys).zip(&f.params) {
            match to_word(coerce(v, *ty), p.ty) {
                Some(w) => raw.push(w),
                None => {
                    for (w, p) in raw.iter().zip(&f.params) {
                        if let Some(kind) = ref_kind(p.ty) {
                            qx_release(*w, u32::from(kind));
                        }
                    }
                    return Err(internal(f.span));
                }
            }
        }
        let (mut rt, mut ctx) = self.context(m);
        ctx.rt = &mut rt;
        // SAFETY: `entry` is finalized code of this module with the `Entry` signature; `raw`
        // holds one word per parameter; `m` is only used through `rt` until the call returns.
        let status = unsafe { entry(&mut ctx, raw.as_ptr()) };
        m.set_budget(ctx.steps, ctx.next_poll);
        m.set_depth(ctx.depth as usize);
        if status != 0 {
            return Err(rt.err.take().unwrap_or_else(|| internal(f.span)));
        }
        Ok(match f.ret {
            IrTy::I64 => Value::Int(ctx.ret as i64),
            IrTy::F64 => Value::Double(f64::from_bits(ctx.ret)),
            IrTy::Bool => Value::Bool(ctx.ret & 0xff != 0),
            // SAFETY: a nonzero reference result is an owned word the callee handed over.
            t if is_ref(t) && ctx.ret != 0 => {
                unsafe { take_word(ctx.ret, t) }.ok_or_else(|| internal(f.span))?
            }
            t if is_ref(t) && !nullable(t) => return Err(internal(f.span)),
            _ => Value::Unit,
        })
    }
}
