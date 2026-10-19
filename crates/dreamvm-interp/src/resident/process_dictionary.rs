//! Resident process-dictionary operations.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    // -----------------------------------------------------------------------
    // Process-dictionary operations
    // -----------------------------------------------------------------------

    /// Borrow dictionary roles while the caller holds this interpreter's heap.
    #[doc(hidden)]
    pub fn process_dictionary_for_home(&self) -> &[(ExecutionWord, ExecutionWord)] {
        &self.pdict
    }

    /// Move this process's dictionary into its original native home.
    ///
    /// The caller keeps every key and value in the complete root inventory of
    /// this same heap while the dictionary is detached. The vector transfers
    /// custody directly; it creates no copied values or independent term owner.
    #[doc(hidden)]
    pub fn take_process_dictionary_for_home(&mut self) -> Vec<(ExecutionWord, ExecutionWord)> {
        core::mem::take(&mut self.pdict)
    }

    /// Install the dictionary retained by this process's original native home.
    ///
    /// Every word must still belong to this same original heap, including any
    /// relocation applied by collection while the native home holds its roots.
    /// The caller moves the complete vector under that heap's exclusive lease.
    ///
    /// # Panics
    ///
    /// Panics if this interpreter already owns a dictionary.
    #[doc(hidden)]
    pub fn install_process_dictionary_for_home(
        &mut self,
        dictionary: Vec<(ExecutionWord, ExecutionWord)>,
    ) {
        assert!(
            self.pdict.is_empty(),
            "a home handoff installs into an empty dictionary"
        );
        self.pdict = dictionary;
    }

    fn process_dictionary_exact_equal(
        terms: &dreamvm_process::ProcessTermContext<'_>,
        left: ProcessWord,
        right: ProcessWord,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let mut result = None;
        terms
            .with_term_ref_pair(left, right, &mut |left, right| {
                result = Some(left.exact_equal(&right));
            })
            .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
        result
            .ok_or(ResidentStatelessBifFailure::ForeignOperand)?
            .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)
    }

    /// Charge the exact registered row retained by one dictionary holder.
    ///
    /// The scheduler calls this after every retryable result-build step and
    /// immediately before the allocation-free dictionary commit, so neither
    /// capacity refusal nor root admission can charge the body twice.
    #[doc(hidden)]
    pub fn charge_resident_process_dictionary_bif(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let raw_cost = {
            let holder = self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let ResidentBifTarget::ProcessDictionary { bif, .. } = holder.target else {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            };
            if holder.generation != target.generation || holder.terminal.is_some() {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            let term_backend = ResidentStatelessBifTermBackend {
                arguments: &holder.arguments,
                scope: std::cell::RefCell::new(scope),
            };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &term_backend));
            table
                .reduction_cost(bif, args)
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
        };
        self.charge_resident_stateless_bif_cost(raw_cost);
        Ok(())
    }

    /// Prepare one process-dictionary result from the exact resident holder.
    ///
    /// Exact matching precedes the only capacity reservation. Replacing an
    /// existing `put/2` key therefore cannot fail because unused dictionary
    /// capacity was unavailable. No semantic mutation occurs here.
    #[doc(hidden)]
    pub fn prepare_resident_process_dictionary(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        terms: &dreamvm_process::ProcessTermContext<'_>,
    ) -> Result<PreparedResidentProcessDictionary, ResidentStatelessBifFailure> {
        let (bif, operation, argument0) = {
            let holder = self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let ResidentBifTarget::ProcessDictionary { bif, operation } = holder.target else {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            };
            if holder.generation != target.generation
                || holder.terminal.is_some()
                || holder.arguments.len() != operation.arity()
            {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            (bif, operation, holder.arguments.first().copied())
        };
        let mut matched = None;
        let mut roots = Vec::new();
        let shape = match operation {
            ProcessDictionaryOperation::GetAll | ProcessDictionaryOperation::EraseAll => {
                let root_count = self
                    .pdict
                    .len()
                    .checked_mul(2)
                    .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
                roots
                    .try_reserve_exact(root_count)
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                if roots.capacity() != root_count {
                    return Err(ResidentStatelessBifFailure::HolderAllocation);
                }
                for index in 0..self.pdict.len() {
                    roots.push(ProcessDictionaryBuildRoot::Key(index));
                    roots.push(ProcessDictionaryBuildRoot::Value(index));
                }
                ProcessDictionaryResultShape::Pairs(self.pdict.len())
            }
            ProcessDictionaryOperation::Get
            | ProcessDictionaryOperation::Put
            | ProcessDictionaryOperation::Erase => {
                let sought = argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                for (index, (key, _)) in self.pdict.iter().enumerate() {
                    if Self::process_dictionary_exact_equal(terms, *key, sought)? {
                        matched = Some(index);
                        break;
                    }
                }
                match matched {
                    Some(index) => {
                        roots
                            .try_reserve_exact(1)
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        if roots.capacity() != 1 {
                            return Err(ResidentStatelessBifFailure::HolderAllocation);
                        }
                        roots.push(ProcessDictionaryBuildRoot::Value(index));
                        ProcessDictionaryResultShape::Existing
                    }
                    None => {
                        if operation == ProcessDictionaryOperation::Put {
                            self.pdict
                                .try_reserve(1)
                                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        }
                        ProcessDictionaryResultShape::Undefined
                    }
                }
            }
            ProcessDictionaryOperation::GetKeys => {
                roots
                    .try_reserve_exact(self.pdict.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                if roots.capacity() != self.pdict.len() {
                    return Err(ResidentStatelessBifFailure::HolderAllocation);
                }
                roots.extend((0..self.pdict.len()).map(ProcessDictionaryBuildRoot::Key));
                ProcessDictionaryResultShape::Keys(self.pdict.len())
            }
            ProcessDictionaryOperation::GetKeysForValue => {
                let sought = argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                roots
                    .try_reserve_exact(self.pdict.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                if roots.capacity() != self.pdict.len() {
                    return Err(ResidentStatelessBifFailure::HolderAllocation);
                }
                for (index, (_, value)) in self.pdict.iter().enumerate() {
                    if Self::process_dictionary_exact_equal(terms, *value, sought)? {
                        roots.push(ProcessDictionaryBuildRoot::Key(index));
                    }
                }
                ProcessDictionaryResultShape::Keys(roots.len())
            }
        };
        let plan = shape.prepare_plan(roots.len())?;
        Ok(PreparedResidentProcessDictionary {
            target: PreparedResidentProcessDictionaryTarget {
                generation: target.generation,
                bif,
                operation,
                matched,
                _thread_bound: core::marker::PhantomData,
            },
            plan,
            roots: roots.into_boxed_slice(),
        })
    }

    /// Pin a nonmoving dictionary result under its exact pending call.
    #[doc(hidden)]
    pub fn pin_resident_process_dictionary_result(
        &self,
        target: PreparedResidentStatelessBifTarget,
        prepared: &PreparedResidentProcessDictionary,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<Option<Vec<RegionSetPinnedTerm>>, ResidentStatelessBifFailure> {
        let credit = &prepared.target;
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || credit.generation != target.generation
            || holder.target
                != (ResidentBifTarget::ProcessDictionary {
                    bif: credit.bif,
                    operation: credit.operation,
                })
            || holder.terminal.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        if !matches!(
            credit.operation,
            ProcessDictionaryOperation::Get
                | ProcessDictionaryOperation::Put
                | ProcessDictionaryOperation::Erase
        ) {
            return Ok(None);
        }
        let mut pins = Vec::new();
        if let Some(index) = credit.matched {
            if prepared.roots.as_ref() != [ProcessDictionaryBuildRoot::Value(index)] {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            let word = self
                .pdict
                .get(index)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                .1;
            pins.try_reserve_exact(1)
                .map_err(|_| ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation)?;
            let pin = scope
                .with_term_ref(word, |value| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            pins.push(pin);
        } else if !prepared.roots.is_empty() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(Some(pins))
    }

    /// Commit one prepared dictionary mutation and arm the generic terminal.
    ///
    /// The scheduler qualifies the result and charges the retained BIF row
    /// before this call. Validation completes before the first dictionary write.
    #[doc(hidden)]
    pub fn finish_resident_process_dictionary(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        prepared: PreparedResidentProcessDictionaryTarget,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let Self { pdict, gates, .. } = self;
        let holder = gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || prepared.generation != target.generation
            || holder.target
                != (ResidentBifTarget::ProcessDictionary {
                    bif: prepared.bif,
                    operation: prepared.operation,
                })
            || holder.terminal.is_some()
            || prepared.matched.is_some_and(|index| index >= pdict.len())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let key = holder.arguments.first().copied();
        let value = holder.arguments.get(1).copied();
        if prepared.operation == ProcessDictionaryOperation::Put
            && (key.is_none() || value.is_none())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        if prepared.operation == ProcessDictionaryOperation::Put
            && prepared.matched.is_none()
            && pdict.len() >= pdict.capacity()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        match prepared.operation {
            ProcessDictionaryOperation::Put => {
                let key = key.expect("validated put key");
                let value = value.expect("validated put value");
                match prepared.matched {
                    Some(index) => pdict[index].1 = value,
                    None => pdict.push((key, value)),
                }
            }
            ProcessDictionaryOperation::Erase => {
                if let Some(index) = prepared.matched {
                    pdict.remove(index);
                }
            }
            ProcessDictionaryOperation::EraseAll => pdict.clear(),
            ProcessDictionaryOperation::GetAll
            | ProcessDictionaryOperation::Get
            | ProcessDictionaryOperation::GetKeys
            | ProcessDictionaryOperation::GetKeysForValue => {}
        }
        result.publish_into(&mut holder.result);
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        Ok(())
    }
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    /// Whether `(erlang, func_name, arity)` is one of the process-dictionary
    /// intercepts dispatched directly against the live `Process`'s pdict.
    pub(crate) fn is_pdict_intercept(func_name: &str, arity: u32) -> bool {
        matches!(
            (func_name, arity),
            ("get", 0 | 1) | ("put", 2) | ("erase", 0 | 1) | ("get_keys", 0 | 1)
        )
    }

    fn selected_pdict_operation(func_name: &str, arity: u32) -> Option<ProcessDictionaryOperation> {
        Some(match (func_name, arity) {
            ("get", 0) => ProcessDictionaryOperation::GetAll,
            ("get", 1) => ProcessDictionaryOperation::Get,
            ("put", 2) => ProcessDictionaryOperation::Put,
            ("erase", 0) => ProcessDictionaryOperation::EraseAll,
            ("erase", 1) => ProcessDictionaryOperation::Erase,
            ("get_keys", 0) => ProcessDictionaryOperation::GetKeys,
            ("get_keys", 1) => ProcessDictionaryOperation::GetKeysForValue,
            _ => return None,
        })
    }

    pub(crate) fn selected_pdict_target(
        &self,
        bif: BifRef,
    ) -> Result<Option<ProcessDictionaryOperation>, ResidentStatelessBifFailure> {
        if !self.bif_table.is_pdict_bif(bif) {
            return Ok(None);
        }
        let entry = self
            .bif_table
            .entry_view(bif)
            .ok_or(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute)?;
        if entry.module != "erlang" {
            return Err(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute);
        }
        Self::selected_pdict_operation(entry.function, entry.arity)
            .map(Some)
            .ok_or(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute)
    }

    pub(crate) fn dispatch_selected_pdict_intercept(
        &mut self,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        let bif = self
            .bif_table
            .lookup("erlang", func_name, arity)
            .filter(|bif| self.bif_table.is_pdict_bif(*bif))
            .ok_or(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute)?;
        let operation = Self::selected_pdict_operation(func_name, arity)
            .ok_or(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute)?;
        let owner = self.cur_module.owner().dispatch_borrow();
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        self.process.prepare_resident_process_dictionary_x_prefix(
            bif,
            operation,
            site,
            Register::X(0),
            Label::NO_FAIL,
            is_tail,
            owner,
            arity as usize,
        )?;
        self.finish_resident_stateless_bif_replay()
    }
}
