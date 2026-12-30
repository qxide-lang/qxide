// Calls in native code: functions, methods found at run time, `std.math` and the helpers; and the
// steps, call depth and errors that go with them.

use super::*;

impl Gen<'_, '_> {
    // Continues in a fresh block when `cond` is zero; otherwise reports `d`.
    pub(super) fn fail_if(&mut self, cond: cl::Value, d: Diagnostic) {
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        self.fail_here(d);
        self.b.switch_to_block(cont);
    }

    // Reports `d` and returns status 1.
    pub(super) fn fail_here(&mut self, d: Diagnostic) {
        self.fails.push(d);
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.fails.len() - 1) as i64);
        self.b.ins().call(self.fail, &[self.ctx, site]);
        self.b.ins().jump(self.err, &[]);
    }

    // Reads `ctx.steps` into `self.steps` and the first count that is not below both the next
    // cancellation poll and `max_steps + 1` into `self.limit`: a charge whose sum stays below
    // `limit` is what `Machine::charge_all` adds at once.
    pub(super) fn load_budget(&mut self) {
        let flags = MemFlagsData::trusted();
        let ctx = self.ctx;
        let steps = self.b.ins().load(types::I64, flags, ctx, STEPS);
        let poll = self.b.ins().load(types::I64, flags, ctx, NEXT_POLL);
        let max = self.b.ins().load(types::I64, flags, ctx, MAX_STEPS);
        let next = self.b.ins().iadd_imm_s(max, 1);
        let wrapped = self.b.ins().icmp_imm_s(IntCC::Equal, next, 0);
        let all = self.b.ins().iconst(types::I64, -1);
        let next = self.b.ins().select(wrapped, all, next);
        let limit = self.b.ins().umin(poll, next);
        self.write_var(self.steps, steps);
        self.write_var(self.limit, limit);
    }

    // Writes `self.steps` back to `ctx.steps`.
    pub(super) fn store_budget(&mut self) {
        let steps = self.read_var(self.steps);
        self.b
            .ins()
            .store(MemFlagsData::trusted(), steps, self.ctx, STEPS);
    }

    // `self.steps + n` and whether it is below `self.limit` (no limit or poll in reach).
    pub(super) fn steps_after(&mut self, n: u64) -> (cl::Value, cl::Value) {
        let steps = self.read_var(self.steps);
        let limit = self.read_var(self.limit);
        let after = self.b.ins().iadd_imm_s(steps, n as i64);
        let fast = self.b.ins().icmp(IntCC::UnsignedLessThan, after, limit);
        (after, fast)
    }

    // `Machine::charge_all(total, parts)`: inline when no limit or poll is in reach.
    pub(super) fn charge(&mut self, total: u64, parts: Vec<(u64, Span)>) {
        if !self.budget {
            return;
        }
        self.charges.push(ChargeSite { total, parts });
        let site = (self.charges.len() - 1) as i64;
        let (after, fast) = self.steps_after(total);
        let (fast_bb, slow_bb, reload, cont) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(slow_bb);
        self.b.set_cold_block(reload);
        self.b.ins().brif(fast, fast_bb, &[], slow_bb, &[]);
        self.b.switch_to_block(fast_bb);
        self.write_var(self.steps, after);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(slow_bb);
        self.store_budget();
        let site = self.b.ins().iconst(types::I32, site);
        let call = self.b.ins().call(self.charge, &[self.ctx, site]);
        let st = self.b.inst_results(call)[0];
        self.b.ins().brif(st, self.err, &[], reload, &[]);
        self.b.switch_to_block(reload);
        self.load_budget();
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
    }

    // The IR interpreter's `Call`: aliasing is moot without qubits, then `Machine::enter_call`
    // (one step, then the depth limit), the call, `leave_call`.
    pub(super) fn call(
        &mut self,
        func: FuncId,
        dst: u32,
        args: &[u32],
        span: Span,
    ) -> Result<(), String> {
        let vals = self.enter_call(args, span)?;
        let callee = *self.callees.get(&func).ok_or("callee not declared")?;
        self.store_budget();
        let call = self.b.ins().call(callee, &vals);
        let st = self.b.inst_results(call)[0];
        self.leave_call(st, dst)
    }

    // The IR interpreter's `CallDyn`: the method of the receiver's run-time type (`qx_dyn`), then
    // a call like `call`, the receiver passed as that type's own word (`qx_unbox`).
    pub(super) fn dyn_call(
        &mut self,
        method: &str,
        dst: u32,
        args: &[u32],
        span: Span,
    ) -> Result<(), String> {
        let cands = dyn_candidates(self.ir, method);
        if self.traced {
            return self.object_call(&cands, dst, args, span);
        }
        self.dyns.push(DynSite {
            types: cands.iter().map(|(t, _)| *t).collect(),
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.dyns.len() - 1) as i64);
        let recv = self.get(args[0])?;
        let call = self.b.ins().call(self.dynf, &[self.ctx, site, recv]);
        let k = self.b.inst_results(call)[0];
        let missing = self.b.ins().icmp_imm_s(IntCC::Equal, k, -1);
        self.fail_if(missing, internal(span));
        // The receiver is replaced by its unboxed word below, so only the other arguments count.
        let mut vals = self.enter_call(&args[1..], span)?;
        self.store_budget();
        let merge = self.b.create_block();
        self.b.append_block_param(merge, types::I8);
        let branches: Vec<cl::Block> = cands.iter().map(|_| self.b.create_block()).collect();
        let mut switch = cranelift_frontend::Switch::new();
        for (i, blk) in branches.iter().enumerate() {
            switch.set_entry(i as u128, *blk);
        }
        // `k` is a valid index here, so the default is never taken.
        let last = *branches.last().ok_or("no candidates")?;
        switch.emit(&mut self.b, k, last);
        for ((_, func), blk) in cands.iter().zip(&branches) {
            self.b.switch_to_block(*blk);
            let kind = ref_kind(self.ir.funcs[*func as usize].params[0].ty).ok_or("receiver")?;
            let kv = self.b.ins().iconst(types::I32, i64::from(kind));
            let un = self.b.ins().call(self.unbox, &[recv, kv]);
            let r = self.b.inst_results(un)[0];
            vals.insert(1, r);
            let callee = *self.callees.get(func).ok_or("callee not declared")?;
            let c = self.b.ins().call(callee, &vals);
            vals.remove(1);
            let st = self.b.inst_results(c)[0];
            self.b.ins().jump(merge, &[cl::BlockArg::Value(st)]);
        }
        self.b.switch_to_block(merge);
        let st = self.b.block_params(merge)[0];
        self.leave_call(st, dst)
    }

    // The start of a call: one step at the call, the depth limit, one level deeper, and the
    // argument words (`ctx` first), each reference retained for the callee.
    pub(super) fn enter_call(
        &mut self,
        args: &[u32],
        span: Span,
    ) -> Result<Vec<cl::Value>, String> {
        self.go_deeper(span);
        let deeper = self
            .b
            .ins()
            .iadd_imm_s(self.depth, i64::from(self.level) + 1);
        self.b
            .ins()
            .store(MemFlagsData::trusted(), deeper, self.ctx, DEPTH);
        let mut vals = vec![self.ctx];
        for a in args {
            // The callee owns its reference arguments.
            vals.push(self.give(*a)?);
        }
        Ok(vals)
    }

    // The step and the depth limit of a call.
    pub(super) fn go_deeper(&mut self, span: Span) {
        self.charge(1, vec![(1, span)]);
        // Native code runs on the thread that made it.
        let max = stack::max_depth();
        let deep = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            self.depth,
            max as i64 - i64::from(self.level),
        );
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(deep, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        if self.large_frame() {
            let full = self.stack_full();
            let d = Diagnostic::new(Code::RecursionLimit, span, msg::stack_full());
            self.fail_if(full, d);
        }
        let text = msg::recursion_limit(max);
        self.fail_here(Diagnostic::new(Code::RecursionLimit, span, text));
        self.b.switch_to_block(cont);
    }

    // Whether so many frames of the function may not fit in what `stack` keeps for them.
    fn large_frame(&self) -> bool {
        let values = self.src.slots.len() + self.src.regs.len();
        values > stack::SMALL_FRAME || self.places.any || self.frame.is_some()
    }

    fn stack_full(&mut self) -> cl::Value {
        let sp = self.b.ins().get_stack_pointer(types::I64);
        let flags = MemFlagsData::trusted();
        let floor = self.b.ins().load(types::I64, flags, self.ctx, FLOOR);
        self.b.ins().icmp(IntCC::UnsignedLessThan, sp, floor)
    }

    // Where the function begins: if the stack is used up, no call is allowed, as at the limit.
    // One look is enough, since the frame does not grow.
    pub(super) fn look_at_stack(&mut self) {
        let calls = |i: &Inst| matches!(i, Inst::Call { .. } | Inst::CallDyn { .. });
        let mut insts = self.src.blocks.iter().flat_map(|b| &b.insts);
        if self.large_frame() && insts.any(calls) {
            let full = self.stack_full();
            let limit = self.b.ins().iconst(types::I64, i64::from(u32::MAX));
            self.depth = self.b.ins().select(full, limit, self.depth);
        }
    }

    // The end of a call with status `st`: back one level, then the error path or the result.
    pub(super) fn leave_call(&mut self, st: cl::Value, dst: u32) -> Result<(), String> {
        let flags = MemFlagsData::trusted();
        let ctx = self.ctx;
        self.b.ins().store(flags, self.depth, ctx, DEPTH);
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        self.load_budget();
        if let Some(t) = cl_ty(self.src.regs[dst as usize]) {
            let v = self.b.ins().load(t, flags, ctx, RET);
            self.set(dst, v)?;
        }
        Ok(())
    }

    // `std.math` through `qx_math`: like `Machine::std_call`, no steps of its own.
    pub(super) fn math(
        &mut self,
        name: &str,
        dst: u32,
        args: &[(u32, Span)],
        span: Span,
    ) -> Result<(), String> {
        let function = name.strip_prefix("std.math.").ok_or("not std.math")?;
        // Functions with one exact IEEE result and no errors run as one instruction, with the
        // `int` argument widened as `pure::math` does. Only `sqrt` and `abs`: Cranelift may turn
        // `floor`, `ceil` and `trunc` into library calls on x86-64 without SSE4.1.
        if let ([(r, _)], "sqrt" | "abs") = (args, function) {
            if self.src.regs[dst as usize] == IrTy::F64 {
                let x = self.get(*r)?;
                let x = match self.src.regs[*r as usize] {
                    IrTy::F64 => x,
                    IrTy::I64 => self.b.ins().fcvt_from_sint(types::F64, x),
                    _ => return Err("std.math argument".into()),
                };
                let v = if function == "sqrt" {
                    self.b.ins().sqrt(x)
                } else {
                    self.b.ins().fabs(x)
                };
                return self.set(dst, v);
            }
        }
        // Wrapping `int` arithmetic is the plain machine instruction.
        if let [(a, _), (b, _)] = args {
            let int = |r: u32| self.src.regs[r as usize] == IrTy::I64;
            if int(*a) && int(*b) && int(dst) && function.starts_with("wrapping") {
                let (x, y) = (self.get(*a)?, self.get(*b)?);
                let v = match function {
                    "wrappingAdd" => self.b.ins().iadd(x, y),
                    "wrappingSub" => self.b.ins().isub(x, y),
                    "wrappingMul" => self.b.ins().imul(x, y),
                    _ => return Err("std.math wrapping function".into()),
                };
                return self.set(dst, v);
            }
        }
        let mut words = Vec::with_capacity(MATH_ARGS);
        let mut tys = Vec::with_capacity(args.len());
        for (r, _) in args {
            let t = self.src.regs[*r as usize];
            let v = self.get(*r)?;
            words.push(match t {
                IrTy::F64 => self.b.ins().bitcast(types::I64, MemFlagsData::new(), v),
                IrTy::Bool => self.b.ins().uextend(types::I64, v),
                _ => v,
            });
            tys.push(t);
        }
        while words.len() < MATH_ARGS {
            words.push(self.b.ins().iconst(types::I64, 0));
        }
        self.maths.push(MathSite {
            function: function.to_string(),
            args: tys,
            span,
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.maths.len() - 1) as i64);
        let call = self
            .b
            .ins()
            .call(self.math, &[self.ctx, site, words[0], words[1]]);
        let st = self.b.inst_results(call)[0];
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        if let Some(t) = cl_ty(self.src.regs[dst as usize]) {
            let v = self.b.ins().load(t, MemFlagsData::trusted(), self.ctx, RET);
            self.set(dst, v)?;
        }
        Ok(())
    }

    // `new P(...)` or `E.V(...)` through `qx_new`, charged first like `Machine::charge_struct`.
    pub(super) fn new_value(&mut self, i: &Inst) -> Result<(), String> {
        let (regs, dst, span) = heap_operands(i).ok_or("new operands")?;
        let dst = dst.ok_or("new result")?;
        let steps = regs.len() as u64 * layout::VALUE_BYTES as u64 * STR_BYTE_STEPS;
        if steps > 0 {
            self.charge(steps, vec![(steps, span)]);
        }
        let (addr, tys) = self.operands(&regs)?;
        self.heaps.push(HeapSite {
            inst: i.clone(),
            regs: tys,
            dst: None,
            span,
            moved: regs.iter().map(|r| self.moved[*r as usize]).collect(),
            narrows: None,
            formats: Vec::new(),
        });
        let site = self.heaps.len() - 1;
        let site = self.b.ins().iconst(types::I32, site as i64);
        let call = self.b.ins().call(self.new, &[self.ctx, site, addr]);
        let v = self.b.inst_results(call)[0];
        let made = self.b.create_block();
        self.b.ins().brif(v, made, &[], self.err, &[]);
        self.b.switch_to_block(made);
        for r in regs {
            if self.moved[r as usize] {
                self.forget(r)?;
            }
        }
        self.set(dst, v)
    }

    // The words of `regs` in a new stack slot: its address, and the registers with their types.
    fn operands(&mut self, regs: &[Reg]) -> Result<(cl::Value, Vec<(Reg, IrTy)>), String> {
        let slot = stack_slot(&mut self.b, 8 * regs.len().max(1) as u32);
        let mut tys = Vec::with_capacity(regs.len());
        for (k, r) in regs.iter().enumerate() {
            let t = self.src.regs[*r as usize];
            let v = self.get(*r)?;
            let w = match t {
                IrTy::F64 => self.b.ins().bitcast(types::I64, MemFlagsData::new(), v),
                IrTy::Bool => self.b.ins().uextend(types::I64, v),
                _ => v,
            };
            let ptr = self.config.pointer_type();
            self.b.ins().stack_store(ptr, w, slot, 8 * k as i32);
            tys.push((*r, t));
        }
        let ptr = self.config.pointer_type();
        let addr = self.b.ins().stack_addr(ptr, slot, 0);
        Ok((addr, tys))
    }

    // Calls `qx_heap` for `i` and goes on where it succeeds, its result in `ctx.ret`.
    pub(super) fn heap_call(
        &mut self,
        i: &Inst,
        regs: &[Reg],
        dst: Option<Reg>,
        span: Span,
    ) -> Result<(), String> {
        let (addr, tys) = self.operands(regs)?;
        let dst = dst.map(|d| (d, self.src.regs[d as usize]));
        let narrows = match i {
            Inst::SetField { base, index, .. } => {
                self.declared(*base, Some(*index)).filter(|t| narrow(*t))
            }
            _ => None,
        };
        let mut inst = i.clone();
        let mut formats = Vec::new();
        if let Inst::Print { fmt, .. } = &mut inst {
            formats.push(self.src.formats[*fmt as usize].clone());
            *fmt = 0;
        }
        self.heaps.push(HeapSite {
            inst,
            regs: tys,
            dst,
            span,
            moved: Vec::new(),
            narrows,
            formats,
        });
        let site = self
            .b
            .ins()
            .iconst(types::I32, (self.heaps.len() - 1) as i64);
        self.store_budget();
        let call = self.b.ins().call(self.heap, &[self.ctx, site, addr]);
        let st = self.b.inst_results(call)[0];
        let cont = self.b.create_block();
        self.b.ins().brif(st, self.err, &[], cont, &[]);
        self.b.switch_to_block(cont);
        Ok(())
    }

    // An instruction on reference values through `qx_heap`: the operand words in a stack slot,
    // the defined register (owned) from `ctx.ret`.
    pub(super) fn heap(
        &mut self,
        i: &Inst,
        regs: Vec<Reg>,
        dst: Option<Reg>,
        span: Span,
    ) -> Result<(), String> {
        self.heap_call(i, &regs, dst, span)?;
        let dst = dst.map(|d| (d, self.src.regs[d as usize]));
        self.load_budget();
        if let Some((d, t)) = dst {
            if let Some(ct) = cl_ty(t) {
                let v = self
                    .b
                    .ins()
                    .load(ct, MemFlagsData::trusted(), self.ctx, RET);
                self.set(d, v)?;
            }
        }
        Ok(())
    }
}
