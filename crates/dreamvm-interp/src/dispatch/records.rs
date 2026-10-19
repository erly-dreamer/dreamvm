//! Record opcode handlers on the dispatcher.

use crate::*;

#[cfg(feature = "native-record-final-admission-buffers")]
fn reserve_exact_native_record_buffer<T>(
    count: usize,
) -> Result<Vec<T>, PutRecordMaterializationFailure> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(count)
        .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
    if buffer.capacity() != count {
        return Err(PutRecordMaterializationFailure::HolderAllocation);
    }
    Ok(buffer)
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    /// is_any_native_record {fail, src} -- OTP-29 native-record type test
    /// (opcode 186). Branches to `fail` unless `src` is a native record.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `is_any_native_record`.
    /// See [`dreamvm_ir::Instruction::IsAnyNativeRecord`].
    pub(crate) fn op_is_any_native_record(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_class_guard(fail, src, |class| {
            matches!(class, LexicalTermClass::NativeRecord { .. })
        })
    }

    /// is_native_record {fail, rec, module, name} -- OTP-29 named native-record
    /// type-test guard (opcode 187). Branches to `fail` unless `rec` is a native
    /// record whose defining module and name equal the `module` / `name` atoms.
    ///
    /// OTP source: `erl_record.c` `erl_is_native_record`; genop opcode 187.
    pub(crate) fn op_is_native_record(
        &mut self,
        fail: &Label,
        rec: &Operand,
        rec_module: &Operand,
        name: &Operand,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let (Operand::Literal(rec_module), Operand::Literal(name)) = (rec_module, name) else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            let (ModuleValue::Atom(rec_module), ModuleValue::Atom(name)) =
                (rec_module.as_ref(), name.as_ref())
            else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            let want_module = module.atom(*rec_module);
            let want_name = module.atom(*name);
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let is_match = with_lexical_operand(
                rec,
                self.process,
                module.activated_module(),
                terms,
                |term| match term {
                    LexicalOperandRef::Resident(term) => term
                        .with_native_record(|record| {
                            record.module() == want_module.atom()
                                && record.name() == want_name.atom()
                        })
                        .map(|matched| matched.unwrap_or(false))
                        .map_err(|_| InterpError::MalformedLexicalOperand),
                    LexicalOperandRef::Activated(_) => Ok(false),
                },
            )?;
            if is_match {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// get_record_elements {fail, rec, [field, dst, ...]} -- OTP-29 native-record
    /// multi-field extraction (opcode 188). Extracts each named field into its
    /// destination register; branches to `fail` if any field is absent (or `rec`
    /// is not a record), writing nothing in that case.
    ///
    /// OTP source: `erl_record.c` `erl_get_record_elements`; genop opcode 188.
    pub(crate) fn op_get_record_elements(
        &mut self,
        fail: &Label,
        rec: &Operand,
        elements: &[(Operand, Register)],
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            self.process
                .selected_native_record_elements(terms, module, *fail, rec, elements)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// is_record_accessible {fail, rec, scope} -- OTP-29 native-record
    /// visibility guard (opcode 190). For `scope == external`, branches to
    /// `fail` unless `rec` is a native record that is exported; for a wildcard
    /// scope (an atom other than `external`, the module name), also accepts a
    /// same-module record.
    ///
    /// OTP source: `erl_record.c` `erl_is_record_accessible` /
    /// `erl_is_wildcard_record_accessible`; genop opcode 190.
    pub(crate) fn op_is_record_accessible(
        &mut self,
        fail: &Label,
        rec: &Operand,
        scope: &Operand,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let Operand::Literal(scope) = scope else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            let ModuleValue::Atom(scope) = scope.as_ref() else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            let external = module.atom(*scope).atom().as_str() == "external";
            let executing_module = module.atom(module.name).atom();
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let accessible = with_lexical_operand(
                rec,
                self.process,
                module.activated_module(),
                terms,
                |term| match term {
                    LexicalOperandRef::Resident(term) => term
                        .with_native_record(|record| {
                            record.is_exported()
                                || (!external && record.module() == executing_module)
                        })
                        .map(|accessible| accessible.unwrap_or(false))
                        .map_err(|_| InterpError::MalformedLexicalOperand),
                    LexicalOperandRef::Activated(_) => Ok(false),
                },
            )?;
            if accessible {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            } else {
                self.record_guard_fail(fail)
            }
        }
    }

    /// get_record_field {fail, rec, id, field, dst} -- OTP-29 single-field
    /// native-record read (opcode 191).
    ///
    /// `id` is a local record-name atom, a `{Module, Name}` tuple (external
    /// access -- also requires the record be exported), or `'_'` (wildcard).
    /// On a record/name mismatch: `error:{badrecord, Rec}`; on a missing field:
    /// `error:{badfield, {{Module, Name}, Field}}`. When `fail` is not
    /// `NO_FAIL` (a guard context) a failure branches instead of raising.
    ///
    /// OTP source: `erl_record.c` `erl_get_local_record_field` /
    /// `erl_get_record_field`; genop opcode 191.
    pub(crate) fn op_get_record_field(
        &mut self,
        fail: &Label,
        rec: &Operand,
        id: &Operand,
        field: &Operand,
        dst: &Register,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let context = self
                .proc_ctx
                .as_ref()
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let terms = context
                .term_context
                .ok_or(InterpError::MissingLexicalTermLender)?;
            self.process.selected_native_record_field(
                terms,
                context.atom_table,
                module,
                *fail,
                rec,
                id,
                field,
                *dst,
            )?;
            Ok(DispatchStep::Continue)
        }
    }

    /// put_record {lbl, id, src, dst, live, updates} -- OTP-29 native-record
    /// construction (`src == nil`) or update (`src` is a register holding an
    /// existing record) (opcode 189).
    ///
    /// Creation consults the record definition (this module for a local atom
    /// id, or the id's module for an external `{Module, Name}` id) for the full
    /// field set, defaults, export flag, and mandatory-field (`novalue`)
    /// semantics. Update copies the self-describing source instance and applies
    /// the field updates. Errors: `{badrecord, _}`, `{badfield, _}`,
    /// `{novalue, _}` (badfield takes priority over novalue on creation).
    ///
    /// OTP source: `erl_record.c` `erl_create_local_native_record` /
    /// `erl_create_native_record` / `erl_update_native_record`; genop opcode 189.
    pub(crate) fn op_put_record(
        &mut self,
        id: &Operand,
        src: &Operand,
        dst: &Register,
        updates: &[(Operand, Operand)],
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            if self
                .process
                .finish_ready_put_record(*dst, module)
                .map_err(InterpError::from)?
            {
                return Ok(DispatchStep::Continue);
            }
            if matches!(src, Operand::Literal(value) if matches!(value.as_ref(), ModuleValue::Nil))
            {
                return self.put_record_create_resident(id, *dst, updates, module);
            }
            self.put_record_update_resident(src, *dst, updates, module)
        }
    }

    fn put_record_update_resident(
        &mut self,
        source: &Operand,
        destination: Register,
        updates: &[(Operand, Operand)],
        execution_owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        enum Observation {
            NotRecord,
            Missing {
                module: Atom,
                name: Atom,
                field: Atom,
            },
            Ready {
                module: Atom,
                name: Atom,
                is_exported: bool,
                field_count: usize,
            },
        }

        let source_word = match source {
            Operand::Register(Register::X(index)) => {
                let index_usize = usize::from(*index);
                if let Some(word) = self.process.x_regs.get(index_usize) {
                    *word
                } else if index_usize < X_REG_COUNT {
                    self.process.nil_word
                } else {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::X(*index),
                    });
                }
            }
            Operand::Register(Register::Y(index)) => {
                let index_usize = usize::from(*index);
                if index_usize >= self.process.y_top {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::Y(*index),
                    });
                }
                self.process.y_stack[self.process.y_top - 1 - index_usize]
            }
            Operand::Literal(_) => {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            }
        };

        let mut fields = Vec::new();
        let mut sources = Vec::new();
        fields
            .try_reserve_exact(updates.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        sources
            .try_reserve_exact(updates.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        if fields.capacity() != updates.len() || sources.capacity() != updates.len() {
            return Err(PutRecordMaterializationFailure::HolderAllocation.into());
        }
        #[cfg(feature = "native-record-final-admission-buffers")]
        let mut existing_update_count = 0usize;
        #[cfg(feature = "native-record-final-admission-buffers")]
        let mut activated_count = 0usize;
        for (field, value) in updates {
            let Operand::Literal(field) = field else {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            };
            let ModuleValue::Atom(field) = field.as_ref() else {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            };
            fields.push(execution_owner.atom(*field).atom().clone());
            let source = match value {
                Operand::Register(Register::X(index)) => {
                    let index_usize = usize::from(*index);
                    let word = if let Some(word) = self.process.x_regs.get(index_usize) {
                        *word
                    } else if index_usize < X_REG_COUNT {
                        self.process.nil_word
                    } else {
                        return Err(InterpError::RegisterOutOfBounds {
                            reg: Register::X(*index),
                        });
                    };
                    ResidentRecordFieldSource::Existing(word)
                }
                Operand::Register(Register::Y(index)) => {
                    let index_usize = usize::from(*index);
                    if index_usize >= self.process.y_top {
                        return Err(InterpError::RegisterOutOfBounds {
                            reg: Register::Y(*index),
                        });
                    }
                    ResidentRecordFieldSource::Existing(
                        self.process.y_stack[self.process.y_top - 1 - index_usize],
                    )
                }
                Operand::Literal(value) => ResidentRecordFieldSource::Activated {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: **value,
                },
            };
            #[cfg(feature = "native-record-final-admission-buffers")]
            match &source {
                ResidentRecordFieldSource::Existing(_) => {
                    existing_update_count = existing_update_count
                        .checked_add(1)
                        .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                }
                ResidentRecordFieldSource::Activated { .. } => {
                    activated_count = activated_count
                        .checked_add(1)
                        .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                }
            }
            sources.push(source);
        }

        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let existing_update_count = sources
            .iter()
            .filter(|source| matches!(source, ResidentRecordFieldSource::Existing(_)))
            .count();
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let activated_count = sources.len() - existing_update_count;
        let existing_count = existing_update_count
            .checked_add(1)
            .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let mut existing = Vec::new();
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let mut activated = Vec::new();
        let mut recipe_updates = Vec::new();
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        existing
            .try_reserve_exact(existing_count)
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        activated
            .try_reserve_exact(activated_count)
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        recipe_updates
            .try_reserve_exact(updates.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        if recipe_updates.capacity() != updates.len() {
            return Err(PutRecordMaterializationFailure::HolderAllocation.into());
        }
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        if existing.capacity() != existing_count || activated.capacity() != activated_count {
            return Err(PutRecordMaterializationFailure::HolderAllocation.into());
        }
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        existing.push(source_word);
        let mut existing_ordinal = 1usize;
        let mut activated_ordinal = 0usize;
        for source in &sources {
            let ordinal = match source {
                ResidentRecordFieldSource::Existing(_word) => {
                    #[cfg(not(feature = "native-record-final-admission-buffers"))]
                    existing.push(*_word);
                    let ordinal = existing_ordinal;
                    existing_ordinal += 1;
                    ordinal
                }
                ResidentRecordFieldSource::Activated {
                    owner: _owner,
                    value: _value,
                } => {
                    #[cfg(not(feature = "native-record-final-admission-buffers"))]
                    activated.push(ResidentActivatedOperandCoordinate {
                        owner: *_owner,
                        value: *_value,
                    });
                    let ordinal = existing_count + activated_ordinal;
                    activated_ordinal += 1;
                    ordinal
                }
            };
            recipe_updates.push((usize::MAX, ordinal));
        }

        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let observation = with_lexical_operand(
            source,
            self.process,
            self.cur_module.activated_module(),
            terms,
            |term| match term {
                LexicalOperandRef::Resident(term) => term
                    .with_native_record(|record| {
                        for (position, field) in fields.iter().enumerate() {
                            let Some(index) = record.field_index(field) else {
                                return Observation::Missing {
                                    module: record.module().clone(),
                                    name: record.name().clone(),
                                    field: field.clone(),
                                };
                            };
                            recipe_updates[position].0 = index;
                        }
                        Observation::Ready {
                            module: record.module().clone(),
                            name: record.name().clone(),
                            is_exported: record.is_exported(),
                            field_count: record.field_count(),
                        }
                    })
                    .map(|record| record.unwrap_or(Observation::NotRecord))
                    .map_err(|_| InterpError::MalformedLexicalOperand),
                LexicalOperandRef::Activated(_) => Ok(Observation::NotRecord),
            },
        )?;

        match observation {
            Observation::NotRecord => {
                #[cfg(not(feature = "native-record-final-admission-buffers"))]
                {
                    existing.truncate(1);
                    self.process.request_put_record_materialization(
                        destination,
                        execution_owner.shared(),
                        None,
                        PutRecordMaterializationKind::Exception,
                        existing,
                        Vec::new(),
                        PutRecordBuildRecipe::BadRecord,
                    )
                }
                #[cfg(feature = "native-record-final-admission-buffers")]
                {
                    let mut existing = reserve_exact_native_record_buffer(2)?;
                    existing.push(source_word);
                    existing.push(self.process.nil_word);
                    self.process.request_put_record_materialization(
                        destination,
                        execution_owner.shared(),
                        None,
                        PutRecordMaterializationKind::Exception,
                        existing,
                        Vec::new(),
                        PutRecordBuildRecipe::BadRecord,
                    )
                }
            }
            Observation::Missing {
                module,
                name,
                field,
            } => self.request_resident_record_field_exception(
                "badfield",
                &module,
                &name,
                &field,
                destination,
                execution_owner.shared(),
                None,
            ),
            Observation::Ready {
                module,
                name,
                is_exported,
                field_count,
            } => {
                #[cfg(not(feature = "native-record-final-admission-buffers"))]
                let (existing, activated) = (existing, activated);
                #[cfg(feature = "native-record-final-admission-buffers")]
                let (existing, activated) = {
                    let value_count = existing_count
                        .checked_add(1)
                        .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                    let mut existing = reserve_exact_native_record_buffer(value_count)?;
                    let mut activated = reserve_exact_native_record_buffer(activated_count)?;
                    existing.push(source_word);
                    for source in &sources {
                        match source {
                            ResidentRecordFieldSource::Existing(word) => existing.push(*word),
                            ResidentRecordFieldSource::Activated { owner, value } => {
                                activated.push(ResidentActivatedOperandCoordinate {
                                    owner: *owner,
                                    value: *value,
                                });
                            }
                        }
                    }
                    existing.push(self.process.nil_word);
                    (existing, activated)
                };
                self.process.request_put_record_materialization(
                    destination,
                    execution_owner.shared(),
                    None,
                    PutRecordMaterializationKind::Record,
                    existing,
                    activated,
                    PutRecordBuildRecipe::RecordUpdate {
                        module,
                        name,
                        is_exported,
                        field_count,
                        updates: recipe_updates.into_boxed_slice(),
                        local_root_count: sources.len() + 1,
                    },
                )
            }
        }
    }

    fn put_record_create_resident(
        &mut self,
        id: &Operand,
        destination: Register,
        updates: &[(Operand, Operand)],
        execution_owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let badrecord = |process: &mut ProcessImpl<P>,
                         id_value: ModuleValue,
                         owner: ExecutionModuleDispatchBorrow|
         -> Result<DispatchStep, InterpError> {
            #[cfg(not(feature = "native-record-final-admission-buffers"))]
            let (existing, activated) = (
                Vec::new(),
                vec![ResidentActivatedOperandCoordinate {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: id_value,
                }],
            );
            #[cfg(feature = "native-record-final-admission-buffers")]
            let (existing, activated) = {
                let mut existing = reserve_exact_native_record_buffer(1)?;
                existing.push(process.nil_word);
                let mut activated = reserve_exact_native_record_buffer(1)?;
                activated.push(ResidentActivatedOperandCoordinate {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: id_value,
                });
                (existing, activated)
            };
            process.request_put_record_materialization(
                destination,
                owner,
                None,
                PutRecordMaterializationKind::Exception,
                existing,
                activated,
                PutRecordBuildRecipe::BadRecord,
            )
        };

        let id_value = match id {
            Operand::Literal(value) => value.as_ref(),
            Operand::Register(_) => {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            }
        };
        let executing_module = execution_owner.atom(execution_owner.name).atom().clone();
        let id_shape = match id_value {
            ModuleValue::Atom(name) => Some((
                executing_module.clone(),
                execution_owner.atom(*name).atom().clone(),
                false,
            )),
            ModuleValue::Image(index) => match execution_owner.module().literal_image.get(*index) {
                Some(PortableModuleTermRef::Etf(erly_etf::Term::Tuple(pair)))
                    if pair.len() == 2 =>
                {
                    match (&pair[0], &pair[1]) {
                        (erly_etf::Term::Atom(module), erly_etf::Term::Atom(name)) => {
                            Some((module.clone(), name.clone(), true))
                        }
                        _ => None,
                    }
                }
                _ => None,
            },
            ModuleValue::Small(_) | ModuleValue::Nil => None,
        };
        let Some((record_module, record_name, external)) = id_shape else {
            return badrecord(self.process, *id_value, execution_owner.shared());
        };

        let definition_owner = if external && record_module != executing_module {
            let Some(module_index) = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.atom_table.by_name(record_module.as_str()))
            else {
                return badrecord(self.process, *id_value, execution_owner.shared());
            };
            let Some(module) = self.resolve_loaded_module(&module_index) else {
                return badrecord(self.process, *id_value, execution_owner.shared());
            };
            ExecutionModuleOwner::activated(module).dispatch_borrow()
        } else {
            execution_owner.shared()
        };
        let Some(definition) = definition_owner.module().records.iter().find(|definition| {
            definition_owner
                .activated_module()
                .atom(definition.name)
                .is_some_and(|name| name.atom() == &record_name)
        }) else {
            return badrecord(self.process, *id_value, execution_owner.shared());
        };
        let is_exported = definition.is_exported;
        if external && !is_exported {
            return badrecord(self.process, *id_value, execution_owner.shared());
        }

        let mut supplied = Vec::new();
        supplied
            .try_reserve_exact(updates.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        for (field, value) in updates {
            let Operand::Literal(field) = field else {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            };
            let ModuleValue::Atom(field) = field.as_ref() else {
                return Err(PutRecordMaterializationFailure::InvalidRecordId.into());
            };
            supplied.push((execution_owner.atom(*field).atom().clone(), value));
        }

        let unknown = supplied.iter().find(|(field, _)| {
            !definition.fields.iter().any(|definition| {
                definition_owner
                    .activated_module()
                    .atom(definition.name)
                    .is_some_and(|name| name.atom() == field)
            })
        });
        let mut missing = None;
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(definition.fields.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        #[cfg(feature = "native-record-final-admission-buffers")]
        let mut existing_count = 0usize;
        #[cfg(feature = "native-record-final-admission-buffers")]
        let mut activated_count = 0usize;
        for field in &definition.fields {
            let field_name = definition_owner
                .activated_module()
                .atom(field.name)
                .ok_or(PutRecordMaterializationFailure::ForeignLocus)?
                .atom();
            if let Some((_, value)) = supplied.iter().find(|(name, _)| name == field_name) {
                let source = match value {
                    Operand::Register(Register::X(index)) => {
                        let word = self
                            .process
                            .x_regs
                            .get(usize::from(*index))
                            .copied()
                            .ok_or(InterpError::RegisterOutOfBounds {
                                reg: Register::X(*index),
                            })?;
                        ResidentRecordFieldSource::Existing(word)
                    }
                    Operand::Register(Register::Y(index)) => {
                        let index_usize = usize::from(*index);
                        if index_usize >= self.process.y_top {
                            return Err(InterpError::RegisterOutOfBounds {
                                reg: Register::Y(*index),
                            });
                        }
                        ResidentRecordFieldSource::Existing(
                            self.process.y_stack[self.process.y_top - 1 - index_usize],
                        )
                    }
                    Operand::Literal(value) => ResidentRecordFieldSource::Activated {
                        owner: ResidentActivatedOperandOwner::Execution,
                        value: **value,
                    },
                };
                #[cfg(feature = "native-record-final-admission-buffers")]
                match &source {
                    ResidentRecordFieldSource::Existing(_) => {
                        existing_count = existing_count
                            .checked_add(1)
                            .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                    }
                    ResidentRecordFieldSource::Activated { .. } => {
                        activated_count = activated_count
                            .checked_add(1)
                            .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                    }
                }
                sources.push(source);
            } else if let Some(default) = field.default.as_ref() {
                #[cfg(feature = "native-record-final-admission-buffers")]
                {
                    activated_count = activated_count
                        .checked_add(1)
                        .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
                }
                sources.push(ResidentRecordFieldSource::Activated {
                    owner: ResidentActivatedOperandOwner::Definition,
                    value: *default,
                });
            } else {
                missing.get_or_insert_with(|| field_name.clone());
            }
        }

        if let Some((field, _)) = unknown {
            return self.request_resident_record_field_exception(
                "badfield",
                &record_module,
                &record_name,
                field,
                destination,
                execution_owner.shared(),
                Some(definition_owner),
            );
        }
        if let Some(field) = missing {
            return self.request_resident_record_field_exception(
                "novalue",
                &record_module,
                &record_name,
                &field,
                destination,
                execution_owner.shared(),
                Some(definition_owner),
            );
        }

        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let (existing, activated) = {
            let mut existing = Vec::new();
            let mut activated = Vec::new();
            for source in &sources {
                match source {
                    ResidentRecordFieldSource::Existing(word) => existing.push(*word),
                    ResidentRecordFieldSource::Activated { owner, value } => {
                        activated.push(ResidentActivatedOperandCoordinate {
                            owner: *owner,
                            value: *value,
                        });
                    }
                }
            }
            (existing, activated)
        };
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let existing_count = existing.len();
        #[cfg(feature = "native-record-final-admission-buffers")]
        let (existing, activated) = {
            let value_count = existing_count
                .checked_add(1)
                .ok_or(PutRecordMaterializationFailure::HolderAllocation)?;
            let mut existing = reserve_exact_native_record_buffer(value_count)?;
            let mut activated = reserve_exact_native_record_buffer(activated_count)?;
            for source in &sources {
                match source {
                    ResidentRecordFieldSource::Existing(word) => existing.push(*word),
                    ResidentRecordFieldSource::Activated { owner, value } => {
                        activated.push(ResidentActivatedOperandCoordinate {
                            owner: *owner,
                            value: *value,
                        });
                    }
                }
            }
            existing.push(self.process.nil_word);
            (existing, activated)
        };
        let mut recipe_fields = Vec::new();
        recipe_fields
            .try_reserve_exact(definition.fields.len())
            .map_err(|_| PutRecordMaterializationFailure::HolderAllocation)?;
        if recipe_fields.capacity() != definition.fields.len() {
            return Err(PutRecordMaterializationFailure::HolderAllocation.into());
        }
        let mut existing_ordinal = 0usize;
        let mut activated_ordinal = 0usize;
        for (definition, source) in definition.fields.iter().zip(sources.iter()) {
            let field_name = definition_owner
                .activated_module()
                .atom(definition.name)
                .ok_or(PutRecordMaterializationFailure::ForeignLocus)?
                .atom()
                .clone();
            let ordinal = match source {
                ResidentRecordFieldSource::Existing(_) => {
                    let ordinal = existing_ordinal;
                    existing_ordinal += 1;
                    ordinal
                }
                ResidentRecordFieldSource::Activated { .. } => {
                    let ordinal = existing_count + activated_ordinal;
                    activated_ordinal += 1;
                    ordinal
                }
            };
            recipe_fields.push((field_name, ordinal));
        }
        self.process.request_put_record_materialization(
            destination,
            execution_owner.shared(),
            Some(definition_owner),
            PutRecordMaterializationKind::Record,
            existing,
            activated,
            PutRecordBuildRecipe::Record {
                module: record_module,
                name: record_name,
                is_exported,
                fields: recipe_fields.into_boxed_slice(),
                local_root_count: sources.len(),
            },
        )
    }

    // Keep record identity, destination and both generation owners together
    // at the one exception admission boundary.
    #[allow(clippy::too_many_arguments)]
    fn request_resident_record_field_exception(
        &mut self,
        tag: &'static str,
        record_module: &Atom,
        record_name: &Atom,
        field: &Atom,
        destination: Register,
        execution_owner: ExecutionModuleDispatchBorrow,
        definition_owner: Option<ExecutionModuleDispatchBorrow>,
    ) -> Result<DispatchStep, InterpError> {
        #[cfg(not(feature = "native-record-final-admission-buffers"))]
        let existing = Vec::new();
        #[cfg(feature = "native-record-final-admission-buffers")]
        let existing = {
            let mut values = reserve_exact_native_record_buffer(1)?;
            values.push(self.process.nil_word);
            values
        };
        self.process.request_put_record_materialization(
            destination,
            execution_owner,
            definition_owner,
            PutRecordMaterializationKind::Exception,
            existing,
            Vec::new(),
            PutRecordBuildRecipe::FieldException {
                tag: Atom::known(tag),
                module: record_module.clone(),
                name: record_name.clone(),
                field: field.clone(),
            },
        )
    }

    /// Branch to `fail` for a native-record guard/test that did not match.
    /// A `NO_FAIL` label is a compiler invariant violation for these guards.
    pub(crate) fn record_guard_fail(&mut self, fail: &Label) -> Result<DispatchStep, InterpError> {
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// update_record {size, src, dst, updates} -- copy-update tuple.
    ///
    /// Copies the tuple src (of `size` fields) and overwrites selected
    /// fields at 1-based offsets. The hint (copy/reuse) is ignored at
    /// v0.4; DREAM always produces a fresh copy.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_update_record_copy/5.
    /// Semantics: sys_memcpy(HTOP, tuple_val(Src), size+1); HTOP[offset] = Element;
    ///            Dst = make_tuple(HTOP); HTOP += size+1;
    /// Opcode helper for [`Instruction::UpdateRecord`].
    pub(crate) fn op_update_record(
        &mut self,
        size: &u32,
        src: &Operand,
        dst: &Register,
        updates: &[(u32, Operand)],
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = self.cur_module.owner().dispatch_borrow();
            self.process.selected_update_record_materialization(
                terms,
                owner,
                *size as usize,
                src,
                *dst,
                updates,
            )?;
            Ok(DispatchStep::Continue)
        }
    }

    /// badrecord {src} -- raise error:{badrecord, Src}.
    ///
    /// Emitted after a failed is_tagged_tuple guard when the value was
    /// a tuple but not the expected record shape.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab badrecord/1.
    /// Semantics: c_p->fvalue = $Src; c_p->freason = EXC_BADRECORD;
    ///            goto find_func_info;
    /// Opcode helper for [`Instruction::BadRecord`].
    pub(crate) fn op_bad_record(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        Err(self
            .process
            .request_tagged_operand_error_materialization(
                src,
                self.cur_module.owner().dispatch_borrow(),
                "badrecord",
            )
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
    }
}
