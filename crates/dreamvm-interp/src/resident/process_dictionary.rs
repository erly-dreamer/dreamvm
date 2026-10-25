//! Resident process-dictionary operations.

use crate::*;

#[derive(Clone, Copy)]
struct DictionaryNextEntry {
    bucket: usize,
    order: usize,
    tuple_pin: Option<usize>,
}

enum DictionaryResultRecipe {
    Undefined,
    Existing(usize),
    Pairs(Vec<(usize, usize)>),
    Tuples(Vec<usize>),
    Keys(Vec<usize>),
}

#[derive(Clone, Copy)]
enum DictionaryBucketShortcut {
    Insert {
        bucket: usize,
        old_root: Option<usize>,
        old_count: usize,
    },
    Replace {
        bucket: usize,
        tail: Option<usize>,
    },
    Erase {
        bucket: usize,
        root: Option<usize>,
    },
}

impl DictionaryBucketShortcut {
    fn bucket(self) -> usize {
        match self {
            Self::Insert { bucket, .. }
            | Self::Replace { bucket, .. }
            | Self::Erase { bucket, .. } => bucket,
        }
    }
}

fn pin_dictionary_word(
    terms: &dreamvm_process::ProcessTermContext<'_>,
    pins: &mut Vec<RegionSetPinnedTerm>,
    word: ExecutionWord,
) -> Result<usize, ResidentStatelessBifFailure> {
    pins.try_reserve(1)
        .map_err(|_| ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation)?;
    let pin = terms
        .with_current_scope(|scope| scope.with_term_ref(word, |term| term.pin()))
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    let index = pins.len();
    pins.push(pin);
    Ok(index)
}

fn mark_dictionary_bucket(
    changed: &mut Vec<usize>,
    bucket: usize,
) -> Result<(), ResidentStatelessBifFailure> {
    changed
        .try_reserve(1)
        .map_err(|_| ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation)?;
    changed.push(bucket);
    Ok(())
}

fn dictionary_existing<'build>(
    builder: &mut TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
    index: usize,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.existing(
        roots
            .get(index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    )
}

fn dictionary_build_plan(
    pin_count: usize,
    changed_buckets: Vec<usize>,
    mut next_entries: Vec<DictionaryNextEntry>,
    new_key_value: Option<(usize, usize)>,
    shortcut: Option<DictionaryBucketShortcut>,
    result: DictionaryResultRecipe,
) -> Result<PreparedTermBuildPlan, ResidentStatelessBifFailure> {
    next_entries.sort_unstable_by_key(|entry| (entry.bucket, entry.order));
    PreparedTermBuildCohortPlan::build(pin_count, move |builder, roots| {
        let new_tuple = if let Some((key, value)) = new_key_value {
            let key = dictionary_existing(builder, roots, key)?;
            let value = dictionary_existing(builder, roots, value)?;
            Some(builder.tuple(&[key, value])?)
        } else {
            None
        };
        let mut outputs = Vec::new();
        outputs
            .try_reserve_exact(changed_buckets.len() + 1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut next_index = 0;
        for &bucket in &changed_buckets {
            let first = next_index;
            while next_entries
                .get(next_index)
                .is_some_and(|entry| entry.bucket == bucket)
            {
                next_index += 1;
            }
            let bucket_entries = &next_entries[first..next_index];
            if let Some(shortcut) = shortcut
                && shortcut.bucket() == bucket
            {
                let root = match shortcut {
                    DictionaryBucketShortcut::Insert {
                        old_root: None,
                        old_count: 0,
                        ..
                    }
                    | DictionaryBucketShortcut::Replace { tail: None, .. } => {
                        new_tuple.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    }
                    DictionaryBucketShortcut::Insert {
                        old_root: Some(pin),
                        old_count: 1,
                        ..
                    } => {
                        let tuple =
                            new_tuple.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let old = dictionary_existing(builder, roots, pin)?;
                        let nil = builder.nil()?;
                        let tail = builder.cons(old, nil)?;
                        builder.cons(tuple, tail)?
                    }
                    DictionaryBucketShortcut::Insert {
                        old_root: Some(pin),
                        old_count,
                        ..
                    } if old_count > 1 => {
                        let tuple =
                            new_tuple.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let old = dictionary_existing(builder, roots, pin)?;
                        builder.cons(tuple, old)?
                    }
                    DictionaryBucketShortcut::Replace {
                        tail: Some(pin), ..
                    } => {
                        let tuple =
                            new_tuple.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let tail = dictionary_existing(builder, roots, pin)?;
                        builder.cons(tuple, tail)?
                    }
                    DictionaryBucketShortcut::Erase {
                        root: Some(pin), ..
                    } => dictionary_existing(builder, roots, pin)?,
                    DictionaryBucketShortcut::Erase { root: None, .. } => builder.nil()?,
                    _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                };
                outputs.push(root);
                continue;
            }
            let mut root = builder.nil()?;
            for entry in bucket_entries.iter().rev() {
                let tuple = match entry.tuple_pin {
                    Some(index) => dictionary_existing(builder, roots, index)?,
                    None => new_tuple.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                };
                root = if bucket_entries.len() == 1 {
                    tuple
                } else {
                    builder.cons(tuple, root)?
                };
            }
            outputs.push(root);
        }
        if next_index != next_entries.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let result = match result {
            DictionaryResultRecipe::Undefined => builder.atom(Atom::known("undefined"))?,
            DictionaryResultRecipe::Existing(index) => dictionary_existing(builder, roots, index)?,
            DictionaryResultRecipe::Pairs(pairs) => {
                let mut list = builder.nil()?;
                for (key, value) in pairs.into_iter().rev() {
                    let key = dictionary_existing(builder, roots, key)?;
                    let value = dictionary_existing(builder, roots, value)?;
                    let tuple = builder.tuple(&[key, value])?;
                    list = builder.cons(tuple, list)?;
                }
                list
            }
            DictionaryResultRecipe::Tuples(tuples) => {
                let mut list = builder.nil()?;
                for tuple in tuples.into_iter().rev() {
                    let tuple = dictionary_existing(builder, roots, tuple)?;
                    list = builder.cons(tuple, list)?;
                }
                list
            }
            DictionaryResultRecipe::Keys(keys) => {
                let mut list = builder.nil()?;
                for key in keys.into_iter().rev() {
                    let key = dictionary_existing(builder, roots, key)?;
                    list = builder.cons(key, list)?;
                }
                list
            }
        };
        outputs.push(result);
        builder.select_cohort_results(&outputs)
    })
    .map(PreparedTermBuildCohortPlan::into_transaction_plan)
    .map_err(|rejection| match rejection {
        RegionSetTermBuildRejection::Allocation => {
            ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation
        }
        _ => ResidentStatelessBifFailure::TerminalInstall,
    })
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    // -----------------------------------------------------------------------
    // Process-dictionary operations
    // -----------------------------------------------------------------------

    /// Borrow the original dictionary owner while the caller holds this heap.
    #[doc(hidden)]
    pub fn process_dictionary_for_home(&self) -> &ResidentProcessDictionary {
        &self.pdict
    }

    /// Move this process's dictionary into its original native home.
    ///
    /// The caller visits its actual bucket roots in this same heap while the
    /// owner is detached. Custody moves without copying private tuples or
    /// collision cells.
    #[doc(hidden)]
    pub fn take_process_dictionary_for_home(&mut self) -> ResidentProcessDictionary {
        core::mem::take(&mut self.pdict)
    }

    /// Install the dictionary retained by this process's original native home.
    ///
    /// Every bucket root must still belong to this original heap, including
    /// relocation applied while the native home holds its roots.
    ///
    /// # Panics
    ///
    /// Panics if this interpreter already owns a dictionary.
    #[doc(hidden)]
    pub fn install_process_dictionary_for_home(&mut self, dictionary: ResidentProcessDictionary) {
        assert!(
            self.pdict.used_slots() == 0,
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
        let (bif, operation, argument0, argument1) = {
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
            (
                bif,
                operation,
                holder.arguments.first().copied(),
                holder.arguments.get(1).copied(),
            )
        };

        let point_operation = matches!(
            operation,
            ProcessDictionaryOperation::Get
                | ProcessDictionaryOperation::Put
                | ProcessDictionaryOperation::Erase
        );
        let argument_hash = if point_operation
            && (self.pdict.used_slots() != 0 || operation == ProcessDictionaryOperation::Put)
        {
            let sought = argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            Some(
                terms
                    .with_current_scope(|scope| scope.process_dictionary_key_hash(sought))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            )
        } else {
            None
        };
        let selected_bucket = argument_hash.and_then(|hash| self.pdict.bucket_index(hash));
        let mut entries = Vec::new();
        if point_operation {
            if let Some(bucket) = selected_bucket {
                terms
                    .with_current_scope(|scope| {
                        scope.visit_process_dictionary_bucket_entries(
                            &self.pdict,
                            bucket,
                            |entry| {
                                entries
                                    .try_reserve(1)
                                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                                entries.push(entry);
                                Ok(())
                            },
                        )
                    })
                    .map_err(|error| match error {
                        dreamvm_term::ResidentProcessDictionaryReadError::Malformed => {
                            ResidentStatelessBifFailure::TerminalInstall
                        }
                        dreamvm_term::ResidentProcessDictionaryReadError::Visit(error) => error,
                    })?;
            }
        } else {
            entries
                .try_reserve_exact(self.pdict.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            terms
                .with_current_scope(|scope| {
                    scope.visit_process_dictionary_entries(&self.pdict, |entry| {
                        entries.push(entry);
                        Ok::<(), core::convert::Infallible>(())
                    })
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }

        let mut matched = if point_operation {
            let sought = argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let mut found = None;
            for (index, entry) in entries.iter().enumerate() {
                if Self::process_dictionary_exact_equal(terms, entry.key, sought)? {
                    found = Some(index);
                    break;
                }
            }
            found
        } else {
            None
        };

        let mut pins = Vec::new();
        let result = match operation {
            ProcessDictionaryOperation::GetAll => {
                let mut pairs = Vec::new();
                pairs
                    .try_reserve_exact(entries.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for entry in &entries {
                    let key = pin_dictionary_word(terms, &mut pins, entry.key)?;
                    let value = pin_dictionary_word(terms, &mut pins, entry.value)?;
                    pairs.push((key, value));
                }
                DictionaryResultRecipe::Pairs(pairs)
            }
            ProcessDictionaryOperation::EraseAll => {
                let mut tuples = Vec::new();
                tuples
                    .try_reserve_exact(entries.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for entry in &entries {
                    tuples.push(pin_dictionary_word(terms, &mut pins, entry.tuple)?);
                }
                DictionaryResultRecipe::Tuples(tuples)
            }
            ProcessDictionaryOperation::GetKeys => {
                let mut keys = Vec::new();
                keys.try_reserve_exact(entries.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for entry in &entries {
                    keys.push(pin_dictionary_word(terms, &mut pins, entry.key)?);
                }
                DictionaryResultRecipe::Keys(keys)
            }
            ProcessDictionaryOperation::GetKeysForValue => {
                let sought = argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                let mut keys = Vec::new();
                keys.try_reserve_exact(entries.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for entry in &entries {
                    if Self::process_dictionary_exact_equal(terms, entry.value, sought)? {
                        keys.push(pin_dictionary_word(terms, &mut pins, entry.key)?);
                    }
                }
                DictionaryResultRecipe::Keys(keys)
            }
            ProcessDictionaryOperation::Get
            | ProcessDictionaryOperation::Put
            | ProcessDictionaryOperation::Erase => match matched {
                Some(index) => DictionaryResultRecipe::Existing(pin_dictionary_word(
                    terms,
                    &mut pins,
                    entries
                        .get(index)
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                        .value,
                )?),
                None => DictionaryResultRecipe::Undefined,
            },
        };

        let mut candidate = None;
        let mut changed_buckets = Vec::new();
        let mut next_entries = Vec::new();
        let mut new_key_value = None;
        let mut shortcut = None;
        let mut unlink_position = None;
        let mut immediate_replace = false;
        let mut new_route = None;
        if operation == ProcessDictionaryOperation::EraseAll {
            if self.pdict.used_slots() != 0 {
                let nil = terms.with_current_scope(|scope| scope.nil());
                candidate = Some(
                    self.pdict
                        .prepare_candidate(nil, 0, 0, &[])
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
                );
            }
        } else if matches!(
            operation,
            ProcessDictionaryOperation::Put | ProcessDictionaryOperation::Erase
        ) {
            let old_slots = self.pdict.used_slots();
            let put_value = if operation == ProcessDictionaryOperation::Put {
                Some(argument1.ok_or(ResidentStatelessBifFailure::StaleRequest)?)
            } else {
                None
            };
            immediate_replace = matched.is_some()
                && put_value.is_some_and(|word| {
                    matches!(
                        dreamvm_term::execution_word_proof().classify_public(word),
                        Ok(DecodedExecutionWord::Small(_)
                            | DecodedExecutionWord::Atom(_)
                            | DecodedExecutionWord::EmptyTuple
                            | DecodedExecutionWord::Nil)
                    )
                });
            let changes_graph = operation == ProcessDictionaryOperation::Put && !immediate_replace
                || operation == ProcessDictionaryOperation::Erase && matched.is_some();
            if changes_graph {
                let next_count = match operation {
                    ProcessDictionaryOperation::Put if matched.is_none() => self
                        .pdict
                        .len()
                        .checked_add(1)
                        .ok_or(ResidentStatelessBifFailure::HolderAllocation)?,
                    ProcessDictionaryOperation::Erase => self.pdict.len() - 1,
                    _ => self.pdict.len(),
                };
                let next_slots = match operation {
                    ProcessDictionaryOperation::Put if old_slots == 0 => 8,
                    ProcessDictionaryOperation::Put
                        if matched.is_none() && next_count >= old_slots =>
                    {
                        let steps = ((old_slots / 4) & 15).max(1);
                        if ResidentProcessDictionary::MAX_USED_SLOTS.saturating_sub(steps)
                            <= old_slots
                        {
                            old_slots
                        } else {
                            old_slots
                                .checked_add(steps)
                                .ok_or(ResidentStatelessBifFailure::HolderAllocation)?
                        }
                    }
                    ProcessDictionaryOperation::Erase
                        if old_slots > 8 && old_slots / 2 > next_count =>
                    {
                        old_slots - ((old_slots * 3) / 10).min(old_slots - 8)
                    }
                    _ => old_slots,
                };
                if next_slots != old_slots {
                    let selected = matched.map(|index| {
                        let entry = entries[index];
                        (entry.bucket, entry.position)
                    });
                    entries.clear();
                    entries
                        .try_reserve_exact(self.pdict.len())
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    terms
                        .with_current_scope(|scope| {
                            scope.visit_process_dictionary_entries(&self.pdict, |entry| {
                                entries.push(entry);
                                Ok::<(), core::convert::Infallible>(())
                            })
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    matched = selected.and_then(|(bucket, position)| {
                        entries
                            .iter()
                            .position(|entry| entry.bucket == bucket && entry.position == position)
                    });
                    if selected.is_some() && matched.is_none() {
                        return Err(ResidentStatelessBifFailure::StaleRequest);
                    }
                }
                let mut hashes = Vec::new();
                if next_slots != old_slots {
                    hashes
                        .try_reserve_exact(entries.len())
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    for entry in &entries {
                        let hash = terms
                            .with_current_scope(|scope| {
                                scope.process_dictionary_key_hash(entry.key)
                            })
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        if self.pdict.bucket_index(hash) != Some(entry.bucket) {
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        hashes.push(hash);
                    }
                }
                let new_hash = if operation == ProcessDictionaryOperation::Put {
                    Some(argument_hash.ok_or(ResidentStatelessBifFailure::StaleRequest)?)
                } else {
                    None
                };
                if let Some(index) = matched {
                    let old_bucket = entries[index].bucket;
                    if old_bucket < next_slots {
                        mark_dictionary_bucket(&mut changed_buckets, old_bucket)?;
                    }
                }
                for (index, entry) in entries.iter().enumerate() {
                    if matched == Some(index) {
                        continue;
                    }
                    let target_bucket = if next_slots == old_slots {
                        entry.bucket
                    } else {
                        ResidentProcessDictionary::index_for_slots(next_slots, hashes[index])
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?
                    };
                    if entry.bucket != target_bucket {
                        if entry.bucket < next_slots {
                            mark_dictionary_bucket(&mut changed_buckets, entry.bucket)?;
                        }
                        mark_dictionary_bucket(&mut changed_buckets, target_bucket)?;
                    }
                }
                if let Some(hash) = new_hash {
                    let target_bucket =
                        ResidentProcessDictionary::index_for_slots(next_slots, hash)
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                    new_route = Some((next_slots, target_bucket));
                    if let Some(index) = matched
                        && target_bucket != entries[index].bucket
                    {
                        return Err(ResidentStatelessBifFailure::TerminalInstall);
                    }
                    mark_dictionary_bucket(&mut changed_buckets, target_bucket)?;
                    if matched.is_none() && next_slots == old_slots {
                        let old_count = entries
                            .iter()
                            .filter(|entry| entry.bucket == target_bucket)
                            .count();
                        let old_root = if old_count == 0 {
                            None
                        } else {
                            Some(pin_dictionary_word(
                                terms,
                                &mut pins,
                                self.pdict
                                    .bucket_root(target_bucket)
                                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                            )?)
                        };
                        shortcut = Some(DictionaryBucketShortcut::Insert {
                            bucket: target_bucket,
                            old_root,
                            old_count,
                        });
                    }
                    let key = pin_dictionary_word(
                        terms,
                        &mut pins,
                        argument0.ok_or(ResidentStatelessBifFailure::StaleRequest)?,
                    )?;
                    let value = pin_dictionary_word(
                        terms,
                        &mut pins,
                        put_value.ok_or(ResidentStatelessBifFailure::StaleRequest)?,
                    )?;
                    new_key_value = Some((key, value));
                    next_entries
                        .try_reserve(1)
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    next_entries.push(DictionaryNextEntry {
                        bucket: target_bucket,
                        order: 0,
                        tuple_pin: None,
                    });
                }
                if next_slots == old_slots
                    && let Some(index) = matched
                {
                    let selected = entries[index];
                    let old_count = entries
                        .iter()
                        .filter(|entry| entry.bucket == selected.bucket)
                        .count();
                    let head = selected.position == 0;
                    shortcut = Some(match operation {
                        ProcessDictionaryOperation::Put if selected.cell.is_none() => {
                            DictionaryBucketShortcut::Replace {
                                bucket: selected.bucket,
                                tail: None,
                            }
                        }
                        ProcessDictionaryOperation::Put => {
                            let tail = if head {
                                selected.tail
                            } else {
                                unlink_position = Some(selected.position);
                                self.pdict.bucket_root(selected.bucket)
                            }
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                            let tail = pin_dictionary_word(terms, &mut pins, tail)?;
                            DictionaryBucketShortcut::Replace {
                                bucket: selected.bucket,
                                tail: Some(tail),
                            }
                        }
                        ProcessDictionaryOperation::Erase => {
                            let remaining = old_count - 1;
                            let root = if remaining == 0 {
                                None
                            } else if remaining == 1 {
                                Some(
                                    entries
                                        .iter()
                                        .find(|entry| {
                                            entry.bucket == selected.bucket
                                                && entry.position != selected.position
                                        })
                                        .ok_or(ResidentStatelessBifFailure::TerminalInstall)?
                                        .tuple,
                                )
                            } else if head {
                                selected.tail
                            } else {
                                unlink_position = Some(selected.position);
                                self.pdict.bucket_root(selected.bucket)
                            };
                            let root = root
                                .map(|word| pin_dictionary_word(terms, &mut pins, word))
                                .transpose()?;
                            DictionaryBucketShortcut::Erase {
                                bucket: selected.bucket,
                                root,
                            }
                        }
                        _ => return Err(ResidentStatelessBifFailure::TerminalInstall),
                    });
                }
                changed_buckets.sort_unstable();
                changed_buckets.dedup();
                for (index, entry) in entries.iter().enumerate() {
                    if matched == Some(index) {
                        continue;
                    }
                    let target_bucket = if next_slots == old_slots {
                        entry.bucket
                    } else {
                        ResidentProcessDictionary::index_for_slots(next_slots, hashes[index])
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?
                    };
                    if changed_buckets.binary_search(&target_bucket).is_ok()
                        && shortcut.is_none_or(|shortcut| shortcut.bucket() != target_bucket)
                    {
                        let tuple_pin = pin_dictionary_word(terms, &mut pins, entry.tuple)?;
                        next_entries
                            .try_reserve(1)
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        next_entries.push(DictionaryNextEntry {
                            bucket: target_bucket,
                            order: index + 1,
                            tuple_pin: Some(tuple_pin),
                        });
                    }
                }
                let nil = terms.with_current_scope(|scope| scope.nil());
                candidate = Some(
                    self.pdict
                        .prepare_candidate(nil, next_slots, next_count, &changed_buckets)
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
                );
            }
        }

        let plan = dictionary_build_plan(
            pins.len(),
            changed_buckets,
            next_entries,
            new_key_value,
            shortcut,
            result,
        )?;
        Ok(PreparedResidentProcessDictionary {
            target: PreparedResidentProcessDictionaryTarget {
                generation: target.generation,
                bif,
                operation,
                matched: matched.map(|index| (entries[index].bucket, entries[index].position)),
                candidate,
                immediate_replace,
                unlink_position,
                new_route,
                _thread_bound: core::marker::PhantomData,
            },
            plan,
            pins,
        })
    }

    /// Commit one prepared dictionary mutation and arm the generic terminal.
    ///
    /// The scheduler qualifies the result and charges the retained BIF row
    /// before this call. Validation completes before the first dictionary write.
    #[doc(hidden)]
    pub fn finish_resident_process_dictionary(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        mut prepared: PreparedResidentProcessDictionaryTarget,
        result: dreamvm_gc::ProcessBuiltTerm,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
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
            || prepared
                .matched
                .is_some_and(|(bucket, _)| bucket >= pdict.used_slots())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let expected_outputs = prepared
            .candidate
            .as_ref()
            .map_or(1, |candidate| candidate.changed_bucket_count() + 1);
        if result.cohort_len() != Some(expected_outputs) {
            return Err(ResidentStatelessBifFailure::TerminalInstall);
        }
        let key = holder.arguments.first().copied();
        let value = holder.arguments.get(1).copied();
        if prepared.operation == ProcessDictionaryOperation::Put
            && (key.is_none() || value.is_none())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        if let Some((slots, bucket)) = prepared.new_route {
            let hash = scope
                .process_dictionary_key_hash(key.expect("validated put key"))
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            if ResidentProcessDictionary::index_for_slots(slots, hash) != Some(bucket) {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
        }
        if matches!(
            prepared.operation,
            ProcessDictionaryOperation::Put | ProcessDictionaryOperation::Erase
        ) && let Some((bucket, position)) = prepared.matched
        {
            let key = key.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let hash = scope
                .process_dictionary_key_hash(key)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            if pdict.bucket_index(hash) != Some(bucket) {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            let mut selected_key = None;
            scope
                .visit_process_dictionary_bucket_entries(pdict, bucket, |entry| {
                    if entry.position == position {
                        selected_key = Some(entry.key);
                    }
                    Ok::<(), core::convert::Infallible>(())
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let selected_key = selected_key.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let equal = scope
                .with_term_ref_pair(key, selected_key, |left, right| left.exact_equal(&right))
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            if !equal {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
        }
        let cohort = result
            .into_cohort()
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let mut outputs = cohort.into_values();
        if prepared.immediate_replace {
            let mut public = outputs
                .next()
                .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
            if outputs.next().is_some() {
                return Err(ResidentStatelessBifFailure::TerminalInstall);
            }
            let (bucket, position) = prepared
                .matched
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            scope
                .replace_process_dictionary_immediate(
                    pdict,
                    bucket,
                    position,
                    value.expect("validated put value"),
                )
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let literal_area_admissions = public.take_literal_area_admission_custody();
            public.publish_into(&mut holder.result);
            holder.terminal = Some(ResidentStatelessBifTerminal::Return);
            drop(literal_area_admissions);
            return Ok(());
        }
        if let Some(candidate) = prepared.candidate.as_mut() {
            for ordinal in 0..candidate.changed_bucket_count() {
                let mut root = scope.nil();
                let mut output = outputs
                    .next()
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                let _literal_area_admissions = output.take_literal_area_admission_custody();
                output.publish_into(&mut root);
                candidate
                    .publish_changed_root(ordinal, root)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            }
        }
        let mut public = outputs
            .next()
            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
        if outputs.next().is_some() {
            return Err(ResidentStatelessBifFailure::TerminalInstall);
        }
        if let Some(candidate) = prepared.candidate.as_ref() {
            candidate
                .ready_for(pdict)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
        if let Some(position) = prepared.unlink_position {
            let (bucket, selected_position) = prepared
                .matched
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            if position != selected_position {
                return Err(ResidentStatelessBifFailure::StaleRequest);
            }
            scope
                .unlink_process_dictionary_cell(pdict, bucket, position)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
        if let Some(candidate) = prepared.candidate {
            candidate
                .commit(pdict)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
        let literal_area_admissions = public.take_literal_area_admission_custody();
        public.publish_into(&mut holder.result);
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        drop(literal_area_admissions);
        Ok(())
    }
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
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
