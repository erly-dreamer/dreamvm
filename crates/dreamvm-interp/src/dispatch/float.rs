//! Float opcode handlers on the dispatcher.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Commit a float-arithmetic result to `dst`, raising `badarith` if not finite.
    fn float_op_result(&mut self, dst: FReg, value: f64) -> Result<DispatchStep, InterpError> {
        if value.is_finite() {
            write_freg(self.process, dst, value);
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        } else {
            Err(self
                .process
                .request_error_atom_materialization("badarith")
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
        }
    }

    /// Float-arithmetic family (v0.5 A3).
    ///
    /// BEAM evaluates float expressions in a separate float-register
    /// bank (`self.process.fr_regs`). `fconv` coerces a term into a float
    /// register; `fmove` boxes/unboxes between the bank and the X/Y
    /// files; `fadd`/`fsub`/`fmul`/`fdiv`/`fnegate` operate FR-to-FR.
    ///
    /// The FP-exception model is per-operation: each arithmetic op
    /// checks the result with `is_finite()` and raises `error:badarith`
    /// (NOT an IEEE inf/NaN) on overflow or division-by-zero. This
    /// matches OTP's inline `erts_isfinite` check in `FLOAT_OP`
    /// (`float_instrs.tab`). The deprecated `fclearerror`/`fcheckerror`
    /// bracket is not emitted by the OTP 24+ compiler, so DREAM does
    /// not implement it.
    /// ------------------------------------------------------------------
    ///
    /// fconv {src, dst} -- term (int/float) -> float register; badarith
    /// on a non-number. OTP: `float_instrs.tab` `fconv`.
    /// Opcode helper for [`Instruction::Fconv`].
    pub(crate) fn op_fconv(
        &mut self,
        src: &Operand,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let converted = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.fconv_f64()
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?;
            match converted {
                LexicalFconvF64::Value(value) => {
                    write_freg(self.process, *dst, value);
                    self.process.ip += 1;
                    Ok(DispatchStep::Continue)
                }
                LexicalFconvF64::Badarith => Err(self
                    .process
                    .request_error_atom_materialization("badarith")
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),
            }
        }
    }

    /// fmove (fload direction) -- float literal / float-holding register
    /// -> float register. No coercion or error check (the compiler only
    /// emits this for known-float operands). OTP: `float_instrs.tab`
    /// `fload`.
    /// Opcode helper for [`Instruction::FmoveToFReg`].
    pub(crate) fn op_fmove_to_f_reg(
        &mut self,
        src: &Operand,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let value = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.exact_f64()
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?;
            match value {
                Some(value) => {
                    write_freg(self.process, *dst, value);
                    self.process.ip += 1;
                    Ok(DispatchStep::Continue)
                }
                None => Err(self
                    .process
                    .request_error_atom_materialization("badarith")
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),
            }
        }
    }

    /// fmove (fstore direction) -- float register -> X/Y register,
    /// boxing the double as a `Repr::Float` term. OTP: `float_instrs.tab`
    /// `fstore`.
    /// Opcode helper for [`Instruction::FmoveFromFReg`].
    pub(crate) fn op_fmove_from_f_reg(
        &mut self,
        src: &FReg,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let d = read_freg(self.process, *src);

        if self.process.gates.resident_stateless_bif().is_none()
            && d.is_finite()
            && let Some(context) = self.proc_ctx.as_deref()
            && let Some(terms) = context.term_context
            && self
                .cur_module
                .activated_module()
                .belongs_to_vm(context.services.identity_domain())
            && self.process.put_float_in_place(terms, d, *dst)?
        {
            return Ok(DispatchStep::Continue);
        }

        {
            self.process.prepare_resident_data_construction(
                *dst,
                self.cur_module.owner().dispatch_borrow(),
                core::iter::empty(),
                ResidentDataConstructionAnswer::Float { value: d },
                None,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// fadd / fsub / fmul / fdiv -- FR op FR -> FR, with the per-op
    /// finite check raising badarith. OTP: `float_instrs.tab`
    /// `i_fadd`/`i_fsub`/`i_fmul`/`i_fdiv` -> `FLOAT_OP`.
    /// Opcode helper for [`Instruction::Fadd`].
    pub(crate) fn op_fadd(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) + read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fsub`].
    pub(crate) fn op_fsub(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) - read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fmul`].
    pub(crate) fn op_fmul(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) * read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fdiv`].
    pub(crate) fn op_fdiv(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) / read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// fnegate -- FR -> FR. OTP does no finite check (negating a finite
    /// float is always finite); DREAM matches.
    /// OTP: `float_instrs.tab` `i_fnegate`.
    /// Opcode helper for [`Instruction::Fnegate`].
    pub(crate) fn op_fnegate(
        &mut self,
        src: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = -read_freg(self.process, *src);
        write_freg(self.process, *dst, r);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }
}
