//! Guard-test opcode handlers on the dispatcher.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    #[inline(always)]
    fn branch_guard_local(
        &mut self,
        module: &DreamModule,
        fail: &Label,
        passed: bool,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        if passed {
            *ip += 1;
        } else if *fail == Label::NO_FAIL {
            self.process.ip = *ip;
            return Err(DispatchStop::Error(InterpError::GuardFailedNoBranch));
        } else {
            *ip = match resolve_label(module, *fail) {
                Ok(target) => target,
                Err(err) => {
                    self.process.ip = *ip;
                    return Err(DispatchStop::Error(err));
                }
            };
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_eq_exact_local(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
        ip: &mut usize,
        _fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        let passed = self
            .selected_equality(
                a,
                b,
                *ip,
                _fcalls,
                PreparedLexicalSemanticPurpose::ExactEquality,
            )
            .map_err(DispatchStop::Error)?;

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_ne_exact_local(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
        ip: &mut usize,
        _fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        let passed = !self
            .selected_equality(
                a,
                b,
                *ip,
                _fcalls,
                PreparedLexicalSemanticPurpose::ExactEquality,
            )
            .map_err(DispatchStop::Error)?;

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_ge_local(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
        ip: &mut usize,
        _fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        let passed = self
            .selected_arithmetic_order(a, b, *ip, _fcalls)
            .map(|order| order != std::cmp::Ordering::Less)
            .map_err(DispatchStop::Error)?;

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_lt_local(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
        ip: &mut usize,
        _fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        let passed = self
            .selected_arithmetic_order(a, b, *ip, _fcalls)
            .map(|order| order == std::cmp::Ordering::Less)
            .map_err(DispatchStop::Error)?;

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_integer_local(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        let passed = match self.selected_operand_class(src) {
            Ok(class) => matches!(class, LexicalTermClass::Integer),
            Err(err) => {
                self.process.ip = *ip;
                return Err(DispatchStop::Error(err));
            }
        };

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_nil_local(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        let passed = match self.selected_operand_class(src) {
            Ok(class) => matches!(class, LexicalTermClass::Nil),
            Err(err) => {
                self.process.ip = *ip;
                return Err(DispatchStop::Error(err));
            }
        };

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn op_is_nonempty_list_local(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        let passed = match self.selected_operand_class(src) {
            Ok(class) => matches!(class, LexicalTermClass::ListCell),
            Err(err) => {
                self.process.ip = *ip;
                return Err(DispatchStop::Error(err));
            }
        };

        self.branch_guard_local(module, fail, passed, ip)?;
        Ok(())
    }

    /// is_ge {fail, a, b}
    /// Opcode helper for [`Instruction::IsGe`].
    pub(crate) fn op_is_ge(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let ip = self.process.ip;
            let mut fcalls = self.process.fcalls;
            let result = self.selected_arithmetic_order(a, b, ip, &mut fcalls);
            self.process.fcalls = fcalls;
            let passed = result? != std::cmp::Ordering::Less;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_lt {fail, a, b} -- branch to fail if a >= b.
    /// Opcode helper for [`Instruction::IsLt`].
    pub(crate) fn op_is_lt(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let ip = self.process.ip;
            let mut fcalls = self.process.fcalls;
            let result = self.selected_arithmetic_order(a, b, ip, &mut fcalls);
            self.process.fcalls = fcalls;
            let passed = result? == std::cmp::Ordering::Less;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_integer {fail, src}
    /// Opcode helper for [`Instruction::IsInteger`].
    pub(crate) fn op_is_integer(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Integer)
        })
    }

    /// is_atom {fail, src}
    /// Opcode helper for [`Instruction::IsAtom`].
    pub(crate) fn op_is_atom(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| matches!(class, LexicalTermClass::Atom))
    }

    /// is_tagged_tuple {fail, src, arity, tag}
    /// Opcode helper for [`Instruction::IsTaggedTuple`].
    pub(crate) fn op_is_tagged_tuple(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &u32,
        tag: &ModuleAtomIndex,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let tag = module.atom(*tag);
            let passed = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.is_tagged_tuple(*arity as usize, tag)
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_pid {fail, src}
    /// Opcode helper for [`Instruction::IsPid`].
    pub(crate) fn op_is_pid(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| matches!(class, LexicalTermClass::Pid))
    }

    /// is_list {fail, src}
    /// Opcode helper for [`Instruction::IsList`].
    pub(crate) fn op_is_list(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Nil | LexicalTermClass::ListCell)
        })
    }

    /// is_nil {fail, src}
    /// Opcode helper for [`Instruction::IsNil`].
    pub(crate) fn op_is_nil(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| matches!(class, LexicalTermClass::Nil))
    }

    /// is_map {fail, src} -- type-test guard.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_map/2.
    /// Opcode helper for [`Instruction::IsMap`].
    pub(crate) fn op_is_map(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Map { .. })
        })
    }

    /// is_tuple {fail, src} -- type-test guard.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_tuple/2.
    /// Opcode helper for [`Instruction::IsTuple`].
    pub(crate) fn op_is_tuple(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Tuple { .. })
        })
    }

    /// ==================================================================
    /// v0.4 A1b opcodes
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// is_nonempty_list {fail, src} -- type-test guard for cons cells.
    ///
    /// Branches to `fail` if src is not a cons cell. Unlike `is_list`
    /// (which accepts nil), this rejects nil and accepts only Cons.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_nonempty_list/2.
    /// Semantics: if (is_not_list($Src)) { $FAIL($Fail); }
    /// (`is_not_list` tests the list tag, rejecting nil.)
    /// Opcode helper for [`Instruction::IsNonemptyList`].
    pub(crate) fn op_is_nonempty_list(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::ListCell)
        })
    }

    /// ==================================================================
    /// v0.4 A1d -- test_arity guard + receive-marker no-ops + binary-match stubs
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// test_arity {fail, src, arity} -- tuple arity guard.
    ///
    /// Branches to `fail` if the tuple in `src` does not have exactly
    /// `arity` elements.  Always preceded by `is_tuple`; behaviour is
    /// undefined for non-tuples.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab test_arity/3.
    /// Semantics: if (*tuple_val($Src) != MakeArityVal($Arity)) FAIL.
    /// Opcode helper for [`Instruction::TestArity`].
    pub(crate) fn op_test_arity(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Tuple { arity: actual } if actual == *arity as usize)
        })
    }

    /// is_eq {fail, a, b} -- branch to fail if a /= b (structural ==).
    /// OTP opcode 41. Selected execution uses the bounded lexical semantic
    /// workspace and BEAM numeric coercion while retaining exact map keys.
    /// Opcode helper for [`Instruction::IsEq`].
    pub(crate) fn op_is_eq(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let ip = self.process.ip;
            let mut fcalls = self.process.fcalls;
            let result = self.selected_equality(
                a,
                b,
                ip,
                &mut fcalls,
                PreparedLexicalSemanticPurpose::EquivalentEquality,
            );
            self.process.fcalls = fcalls;
            let passed = result?;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_ne {fail, a, b} -- branch to fail if a == b (structural /=).
    /// OTP opcode 42.
    /// Opcode helper for [`Instruction::IsNe`].
    pub(crate) fn op_is_ne(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let ip = self.process.ip;
            let mut fcalls = self.process.fcalls;
            let result = self.selected_equality(
                a,
                b,
                ip,
                &mut fcalls,
                PreparedLexicalSemanticPurpose::EquivalentEquality,
            );
            self.process.fcalls = fcalls;
            let passed = !result?;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_float {fail, src} -- branch to fail if src is not a float.
    /// OTP opcode 46.
    /// Opcode helper for [`Instruction::IsFloat`].
    pub(crate) fn op_is_float(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| matches!(class, LexicalTermClass::Float))
    }

    /// is_number {fail, src} -- branch to fail if src is neither int nor float.
    /// OTP opcode 47.
    /// Opcode helper for [`Instruction::IsNumber`].
    pub(crate) fn op_is_number(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Integer | LexicalTermClass::Float)
        })
    }

    /// is_reference {fail, src} -- branch to fail if src is not a reference.
    /// OTP opcode 50.
    /// Opcode helper for [`Instruction::IsReference`].
    pub(crate) fn op_is_reference(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(
                class,
                LexicalTermClass::Reference | LexicalTermClass::Resource
            )
        })
    }

    /// is_port {fail, src} -- branch to fail if src is not a port.
    /// OTP opcode 51.
    /// Opcode helper for [`Instruction::IsPort`].
    pub(crate) fn op_is_port(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| matches!(class, LexicalTermClass::Port))
    }

    /// is_binary {fail, src} -- branch to fail if src is not a binary.
    /// OTP opcode 53.
    /// Opcode helper for [`Instruction::IsBinary`].
    pub(crate) fn op_is_binary(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Binary { bit_len } if bit_len.is_multiple_of(8))
        })
    }

    /// is_function {fail, src} -- branch to fail if src is not a fun.
    /// OTP opcode 77.
    /// Opcode helper for [`Instruction::IsFunction`].
    pub(crate) fn op_is_function(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let callable = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.callable_arity()
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?
            .is_some();
            if callable {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_function2 {fail, src, arity} -- fun test with arity check.
    /// OTP opcode 132.
    /// Opcode helper for [`Instruction::IsFunction2`].
    pub(crate) fn op_is_function2(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let requested = with_lexical_operand(
                arity,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.function_arity_argument()
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?;
            let callable = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    term.callable_arity()
                        .map_err(|_| InterpError::MalformedLexicalOperand)
                },
            )?;
            let passed = matches!(requested, LexicalFunctionArityArgument::Exact(arity)
                if callable == Some(arity));
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
        // Read-only default guard: both operands are inspected, never stored.
        // Borrow them rather than cloning (a boxed fun or bignum arity would clone).
    }

    /// is_boolean {fail, src} -- branch to fail if src is not true or false.
    /// OTP opcode 114.
    /// Opcode helper for [`Instruction::IsBoolean`].
    pub(crate) fn op_is_boolean(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let passed = with_lexical_operand(
                src,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| {
                    #[cfg(feature = "boolean-guard-short-circuit")]
                    let passed = {
                        term.atom_name_is("true")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                            || term
                                .atom_name_is("false")
                                .map_err(|_| InterpError::MalformedLexicalOperand)?
                    };
                    #[cfg(not(feature = "boolean-guard-short-circuit"))]
                    let passed = {
                        let is_true = term
                            .atom_name_is("true")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?;
                        let is_false = term
                            .atom_name_is("false")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?;
                        is_true || is_false
                    };
                    Ok(passed)
                },
            )?;
            if passed {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// is_bitstring {fail, src} -- bitstring test (treated as is_binary at v0.4).
    /// OTP opcode 122.
    /// Opcode helper for [`Instruction::IsBitstring`].
    pub(crate) fn op_is_bitstring(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::Binary { .. })
        })
    }
}
