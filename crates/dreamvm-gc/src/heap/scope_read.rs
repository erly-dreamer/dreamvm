//! Term reads, projections, pins and provided stacktraces in a process scope.

use super::*;

impl ProcessTermScope<'_> {
    /// Convert the finalized inline writer at its original age and placement.
    ///
    /// # Errors
    /// Rejects a foreign, stale, non-inline or already finalized writer.
    #[doc(hidden)]
    pub fn finalize_fresh_inline_writer_in_place(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetTermProjectionRejection> {
        self.region
            .owner_mut()
            .finalize_fresh_inline_writer_in_place(writer)
    }

    /// Whether installed metadata may retain a literal-area-backed term.
    ///
    /// This is only a fast rejection before exact reachable-root detachment;
    /// metadata presence does not prove reachability or publication eligibility.
    #[doc(hidden)]
    #[must_use]
    pub fn has_persistent_literal_origins(&self) -> bool {
        self.region.owner().has_persistent_literal_origins()
    }

    /// Whether installed metadata may reference this exact literal area.
    ///
    /// This is only a fast negative for a caller without a complete root
    /// inventory. A positive does not prove reachability.
    #[doc(hidden)]
    #[must_use]
    pub fn may_reference_literal_area(&self, area: &dreamvm_term::ResidentLiteralArea) -> bool {
        self.region.owner().may_reference_literal_area(area)
    }

    /// Inspect OTP's ordered semantic spans for references to one retired
    /// literal area under this process's exact heap owner.
    ///
    /// The callback builds the existing complete root inventory through the
    /// narrow root-admission capability. This adapter does not make a second
    /// root list or mutate process or heap state. The scheduler services the
    /// release only outside an encode fence and after deferred message
    /// builders settle, so no partial heap write is in flight. DREAM has no
    /// process state matching OTP's temporary `F_DISABLE_GC` mode; the
    /// disabled-GC branch remains covered by the term scan helper but is not
    /// selected here.
    #[doc(hidden)]
    pub fn inspect_retired_literal_area_gc_need<'roots, RootSource, InventoryError>(
        &self,
        lease: &SchedulerTermLease,
        area: &dreamvm_term::ResidentLiteralArea,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<RootSource, InventoryError>,
    ) -> Result<
        dreamvm_term::RegionSetLiteralAreaGcNeed,
        ProcessRegionCollectionFailure<InventoryError>,
    >
    where
        RootSource: dreamvm_term::RegionSetLiteralAreaGcNeedRootSource + 'roots,
    {
        if self.policy.encode_fence.is_some() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        let result = self
            .region
            .owner()
            .inspect_retired_literal_area_gc_need(lease, &roots, area, false)
            .map_err(ProcessRegionCollectionFailure::Collection);
        drop(roots);
        result
    }
}

/// A source-rooted build of OTP's normalized provided stacktrace prefix.
///
/// Pins are transaction-local roles. The supplied trace remains in the
/// scheduler's complete root inventory until the build commits.
#[doc(hidden)]
#[must_use = "the prepared trace must build or retire"]
pub struct PreparedProvidedStacktraceNormalization {
    plan: PreparedTermBuildPlan,
    pins: Vec<RegionSetPinnedTerm>,
}

impl PreparedProvidedStacktraceNormalization {
    /// Consume the prepared trace into the existing pin-aware build terminal.
    pub fn into_parts(self) -> (PreparedTermBuildPlan, Vec<RegionSetPinnedTerm>) {
        (self.plan, self.pins)
    }
}

/// Failure before any owner or root publication while normalizing a trace.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessProvidedStacktraceNormalizationFailure {
    /// The supplied root no longer validates against this process owner.
    Source(RegionSetTermRefRejection),
    /// One child or list spine could not be read or pinned.
    Projection(RegionSetTermProjectionRejection),
    /// The source differs from the previously validated full trace shape.
    SourceChanged,
    /// A bounded semantic plan could not be allocated or sealed.
    Build(RegionSetTermBuildRejection),
}

pub(super) fn pin_provided_stacktrace_field(
    frame: &RegionSetTermRef<'_>,
    index: usize,
) -> Result<RegionSetPinnedTerm, ProcessProvidedStacktraceNormalizationFailure> {
    frame
        .with_tuple_element(index, |field| field.pin())
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Projection)?
        .ok_or(ProcessProvidedStacktraceNormalizationFailure::SourceChanged)?
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Projection)
}

pub(super) fn prepare_provided_stacktrace_from_ref(
    trace: RegionSetTermRef<'_>,
    prefix_len: usize,
) -> Result<PreparedProvidedStacktraceNormalization, ProcessProvidedStacktraceNormalizationFailure>
{
    use ProcessProvidedStacktraceNormalizationFailure as Failure;

    let mut frames = Vec::new();
    let mut pins = Vec::new();
    let mut frame_failure = None;
    let visit = trace
        .visit_list(prefix_len, |item| {
            let read = (|| {
                let RegionSetListItem::Element(frame) = item else {
                    return Err(Failure::SourceChanged);
                };
                frames.try_reserve(1).map_err(|_| {
                    Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                })?;
                let arity = frame
                    .tuple_arity()
                    .map_err(Failure::Projection)?
                    .ok_or(Failure::SourceChanged)?;
                let first_class = frame
                    .with_tuple_element(0, |field| field.class())
                    .map_err(Failure::Projection)?
                    .ok_or(Failure::SourceChanged)?
                    .map_err(Failure::Projection)?;
                let shape = match arity {
                    2 if first_class == LexicalTermClass::Function => {
                        pins.try_reserve(2).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let fields = [pins.len(), pins.len() + 1];
                        for index in 0..2 {
                            pins.push(pin_provided_stacktrace_field(&frame, index)?);
                        }
                        ProvidedStacktraceFrame::LegacyFun(fields)
                    }
                    3 if first_class == LexicalTermClass::Atom => {
                        pins.try_reserve(3).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let fields = [pins.len(), pins.len() + 1, pins.len() + 2];
                        for index in 0..3 {
                            pins.push(pin_provided_stacktrace_field(&frame, index)?);
                        }
                        ProvidedStacktraceFrame::LegacyMfa(fields)
                    }
                    3 if first_class == LexicalTermClass::Function => {
                        pins.try_reserve(1).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let index = pins.len();
                        pins.push(frame.pin().map_err(Failure::Projection)?);
                        ProvidedStacktraceFrame::Modern(index)
                    }
                    4 if first_class == LexicalTermClass::Atom => {
                        pins.try_reserve(1).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let index = pins.len();
                        pins.push(frame.pin().map_err(Failure::Projection)?);
                        ProvidedStacktraceFrame::Modern(index)
                    }
                    _ => return Err(Failure::SourceChanged),
                };
                frames.push(shape);
                Ok(())
            })();
            match read {
                Ok(()) => true,
                Err(failure) => {
                    frame_failure = Some(failure);
                    false
                }
            }
        })
        .map_err(Failure::Projection)?;
    if let Some(failure) = frame_failure {
        return Err(failure);
    }
    if frames.len() != prefix_len
        || !matches!(
            visit,
            RegionSetListVisit::Proper { .. } | RegionSetListVisit::Limit { .. }
        )
    {
        return Err(Failure::SourceChanged);
    }

    let plan = PreparedTermBuildPlan::build(pins.len(), |builder, roots| {
        let mut list = builder.nil()?;
        for frame in frames.iter().rev().copied() {
            let head = match frame {
                ProvidedStacktraceFrame::Modern(index) => builder.existing(
                    roots
                        .get(index)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                ProvidedStacktraceFrame::LegacyFun([fun, args]) => {
                    let fun = builder.existing(
                        roots
                            .get(fun)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let args = builder.existing(
                        roots
                            .get(args)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let location = builder.nil()?;
                    builder.tuple(&[fun, args, location])?
                }
                ProvidedStacktraceFrame::LegacyMfa([module, function, arity]) => {
                    let module = builder.existing(
                        roots
                            .get(module)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let function = builder.existing(
                        roots
                            .get(function)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let arity = builder.existing(
                        roots
                            .get(arity)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let location = builder.nil()?;
                    builder.tuple(&[module, function, arity, location])?
                }
            };
            list = builder.cons(head, list)?;
        }
        builder.select_result(list)
    })
    .map_err(Failure::Build)?;
    Ok(PreparedProvidedStacktraceNormalization { plan, pins })
}

impl ProcessTermScope<'_> {
    /// Lend one immutable process-owned source across several lexical reads.
    ///
    /// The loan lazily opens the source on the first owner-backed word and
    /// qualifies every word independently. It cannot outlive this callback,
    /// which must finish before mutation, collection, or resident handoff.
    #[doc(hidden)]
    pub fn with_term_read_loan<R>(
        &mut self,
        visit: impl for<'loan> FnOnce(&dreamvm_term::RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.region.with_term_read_loan(visit)
    }

    /// Construct the nil immediate in this process scope.
    #[inline]
    #[must_use]
    pub fn nil(&self) -> ExecutionWord {
        self.region.owner().nil_word()
    }

    /// Construct the empty-tuple immediate in this process scope.
    #[inline]
    #[must_use]
    pub fn empty_tuple(&self) -> ExecutionWord {
        self.region.owner().empty_tuple_word()
    }

    /// Construct the interpreter-private non-value sentinel in this process
    /// scope.
    ///
    /// The sentinel is for interpreter control slots such as X0 during catch
    /// transfer. It remains invalid as a BEAM term.
    #[must_use]
    pub fn non_value(&self) -> ExecutionWord {
        self.region.owner().non_value_word()
    }

    /// Observe whether one exact owner-local control slot holds non-value.
    ///
    /// Every non-sentinel input is validated as a BEAM value in this process
    /// owner before returning `false`.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed, stale, or foreign root rejection.
    pub fn is_non_value(&self, word: ExecutionWord) -> Result<bool, RegionSetTermRefRejection> {
        self.region.is_owner_non_value(word)
    }

    /// Construct one signed small immediate in this process scope.
    ///
    /// # Errors
    ///
    /// Rejects values outside the signed i60 immediate range.
    #[inline(always)]
    pub fn small(&self, value: i64) -> Result<ExecutionWord, ExecutionWordError> {
        self.region.owner().small_word(value)
    }

    /// Encode a borrowed Internal PID under this process owner's VM proof.
    ///
    /// # Errors
    /// Rejects a closed owner or a PID outside its exact Internal VM domain.
    #[doc(hidden)]
    pub fn local_pid(
        &self,
        value: &dreamvm_term::Pid,
    ) -> Result<ExecutionWord, dreamvm_term::RegionSetTermBuildRejection> {
        self.region.owner().local_pid_word(value)
    }

    /// The copy an earlier move of this activated literal left in this process,
    /// if it still stands.
    ///
    /// A pure read: nothing is bound, reserved or charged. The caller writes
    /// the word to a register before any collection can run.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn reused_module_literal_word(
        &self,
        selection: &dreamvm_term::ActivatedModuleLiteralSelection<'_>,
    ) -> Option<ExecutionWord> {
        self.region.owner().reused_module_literal_word(selection)
    }

    /// Return the cold descriptor slot already bound to `area`, if any.
    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn bound_literal_area_slot(&self, area: &dreamvm_term::ResidentLiteralArea) -> Option<u32> {
        self.region.bound_literal_area_slot(area)
    }

    /// Check whether `word` is a tuple of `arity >= 1` whose first element equals `tag_word`.
    ///
    /// # Errors
    /// Rejects non-values, foreign words, or malformed owner storage.
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_tagged_tuple_word(
        &self,
        word: ExecutionWord,
        arity: usize,
        tag_word: ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.region.is_tagged_tuple_word(word, arity, tag_word)
    }

    /// Look up one or more immediate keys in a resident FlatMap without
    /// modifying `values_out` on `Absent` or `Fallback`.
    ///
    /// # Errors
    /// Rejects malformed resident child values inside a matched FlatMap.
    #[doc(hidden)]
    #[inline]
    pub fn flat_map_lookup_immediates(
        &self,
        map_word: ExecutionWord,
        keys: &[ExecutionWord],
        values_out: Option<&mut [ExecutionWord]>,
    ) -> Result<dreamvm_term::FlatMapImmediateLookup, RegionSetTermProjectionRejection> {
        self.region
            .flat_map_lookup_immediates(map_word, keys, values_out)
    }

    /// Look up one bounded key (`Resident` or `UnboundLiteral`) in a resident
    /// `FlatMap` or `HamtMap` without creating `ColdSlot` literal-area admissions.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn exact_map_lookup_bounded(
        &self,
        map_word: ExecutionWord,
        key: dreamvm_term::DirectMapProbeKey<'_>,
        want_value: bool,
    ) -> dreamvm_term::DirectMapLookupOutcome {
        self.region
            .exact_map_lookup_bounded(map_word, key, want_value)
    }

    /// Compute 32-bit `make_hash2` (`erlang:phash2`) directly when `< 128`
    /// portable-hash events apply (`0` extra reductions).
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn try_phash2_direct(&self, word: ExecutionWord) -> Option<u32> {
        self.region.try_phash2_direct(word)
    }

    /// Construct one canonical atom immediate in this process scope.
    ///
    /// # Errors
    ///
    /// Rejects an atom index outside the execution-word payload.
    #[inline(always)]
    pub fn atom(&self, atom: &AtomIndex) -> Result<ExecutionWord, ExecutionWordError> {
        self.region.owner().atom_word(atom)
    }

    /// Lend one exact owner-joined term to a lexical read callback.
    ///
    /// Nested tuple and cons children remain inside this callback family. No
    /// borrowed view, raw word, owner, or storage projection is returned.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, owner-root, or non-value rejection
    /// before the callback runs.
    #[inline]
    pub fn with_term_ref<R>(
        &mut self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.region.with_term_ref(word, read)
    }

    /// Project the existing scalar lexical class decision without lending a
    /// general term view to the caller.
    #[doc(hidden)]
    #[inline(always)]
    pub fn owner_lexical_class(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.region.owner_lexical_class(word)
    }

    /// Single-pass classification and optional child projection for `is_nonempty_list`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn classify_nonempty_list(
        &mut self,
        word: ExecutionWord,
        domain_qualified: &mut bool,
    ) -> dreamvm_term::NonemptyListFastPath {
        self.region.classify_nonempty_list(word, domain_qualified)
    }

    /// Project the existing resident Small ordering guard result.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_small(
        &mut self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        self.region.owner_lexical_small(word)
    }

    /// Complete the existing resident exact-equality scalar probe.
    #[doc(hidden)]
    pub fn owner_lexical_exact_probe(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.region.owner_lexical_exact_probe(word)
    }

    /// Lend two sibling holder words through this exact heap scope.
    ///
    /// The pair is validated against one owner before the higher-ranked
    /// callback runs. Neither view nor either raw word is returned.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, owner-root, or non-value rejection
    /// before the callback runs.
    #[inline]
    pub fn with_term_ref_pair<R>(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.region.with_term_ref_pair(left, right, read)
    }

    /// Compare two resident operand words using BEAM `=:=` directly against
    /// this heap scope's qualified core without constructing `RegionSetTermRef`
    /// wrappers.
    ///
    /// # Errors
    ///
    /// Returns the exact owner-root or non-value rejection before comparing, or
    /// the exact projection rejection if storage is malformed or comparison
    /// scratch allocation is refused.
    #[doc(hidden)]
    #[inline(always)]
    pub fn exact_equal_words(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Result<Result<bool, RegionSetTermProjectionRejection>, RegionSetTermRefRejection> {
        self.region.exact_equal_words(left, right)
    }

    /// Lend one retained build pin beside one current-process word.
    ///
    /// The pin stays opaque and remains available for the eventual atomic
    /// build. This purpose-specific read is the process-info dictionary lookup
    /// seam for list-form and direct keys.
    ///
    /// # Errors
    ///
    /// Returns a rejection if either source does not belong to this owner or
    /// cannot be projected in its current state.
    pub fn with_pinned_term_ref_pair<R>(
        &mut self,
        pinned: &RegionSetPinnedTerm,
        sibling: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.region
            .owner()
            .with_owner_pinned_term_ref_pair(pinned, sibling, read)
    }

    /// Capture one lexical resident value for this call's terminal build.
    ///
    /// The returned pin is opaque, move-only, and accepted only by
    /// [`Self::prepare_term_build_with_pins`] or
    /// [`Self::build_detached_reply_with_pins`] against this exact owner state.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the joined owner's marker is
    /// unexpectedly unavailable.
    pub fn pin_term_ref(
        value: &RegionSetTermRef<'_>,
    ) -> Result<RegionSetPinnedTerm, RegionSetTermProjectionRejection> {
        value.pin()
    }

    /// Prepare OTP's supplied-stacktrace prefix after the lexical BIF has
    /// validated the complete proper list and every frame.
    ///
    /// A short trace containing only modern frames returns `None`, preserving
    /// the exact supplied root. Otherwise the result pins source frames or
    /// legacy fields and prepares one normalized list build. The caller keeps
    /// the supplied trace in the complete root inventory until that build
    /// commits, then publishes its opaque result into the provided-trace
    /// holder. This method does not mutate the heap or any root.
    ///
    /// OTP source: `erts/emulator/beam/bif.c::raise_3`.
    ///
    /// # Errors
    ///
    /// Returns a source, projection, shape, or plan rejection before heap
    /// mutation. A changed shape is an internal invariant failure because the
    /// caller has already validated the full trace under this process owner.
    pub fn prepare_provided_stacktrace_normalization(
        &mut self,
        trace: ExecutionWord,
        frame_count: usize,
        has_legacy_frames: bool,
        backtrace_depth: usize,
    ) -> Result<
        Option<PreparedProvidedStacktraceNormalization>,
        ProcessProvidedStacktraceNormalizationFailure,
    > {
        let prefix_len = frame_count.min(backtrace_depth.max(1));
        if !has_legacy_frames && frame_count <= prefix_len {
            return Ok(None);
        }
        self.with_term_ref(trace, |trace| {
            prepare_provided_stacktrace_from_ref(trace, prefix_len)
        })
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Source)?
        .map(Some)
    }

    /// Classify one resident list cursor and atomically advance a cons into the
    /// caller's pre-reserved head slot.
    ///
    /// The owner projects both children before either slot changes. Nil,
    /// improper values, and rejection leave both slots unchanged. No child
    /// execution word crosses this scope.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the source is malformed, stale, or
    /// not joined to this heap owner.
    #[inline(always)]
    pub fn project_list_cell_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        self.region.project_list_cell_into(source_slot, head_slot)
    }

    /// Read a cons pair under the original heap loan without retaining a root.
    /// Non-cons values return `None`.
    ///
    /// # Errors
    /// Rejects malformed or foreign storage before returning either child.
    #[doc(hidden)]
    #[inline]
    pub fn cons_fields(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, ExecutionWord)>, RegionSetTermProjectionRejection> {
        self.region.cons_fields(word)
    }

    /// Drain up to `buf.len()` consecutive `[Small(0..=255) | Tail]` direct cons
    /// cells from `source_slot`, updating `source_slot` to the first unconsumed tail.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when cell storage is malformed or not
    /// joined to this heap owner.
    #[inline]
    pub fn drain_byte_list_prefix_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        buf: &mut [u8],
    ) -> Result<usize, RegionSetTermProjectionRejection> {
        self.region.drain_byte_list_prefix_into(source_slot, buf)
    }

    /// Copy one resident tuple element into a pre-reserved output slot.
    ///
    /// Returns `Ok(false)` for a non-tuple. Rejection and a non-tuple leave the
    /// output slot unchanged. The child word never escapes this scope.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the tuple is malformed, stale, not
    /// joined to this owner, or `index` exceeds its arity.
    #[inline(always)]
    pub fn project_tuple_element_into(
        &mut self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.region
            .project_tuple_element_into(tuple, index, output_slot)
    }

    /// Copy a Flat map's original key tuple into a pre-reserved root slot.
    ///
    /// # Errors
    /// Returns a projection rejection without modifying the output slot.
    #[doc(hidden)]
    pub fn project_flat_map_keys_into(
        &mut self,
        map: ExecutionWord,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.with_term_ref(map, |term| term.project_flat_map_keys_into(output_slot))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Copy a resident Flat map of at most 32 pairs in exact key order.
    ///
    /// The returned count selects the paired output prefixes. Other values
    /// return `None`. Keep the words in this synchronous scope transaction.
    ///
    /// # Errors
    /// Returns a projection rejection for malformed storage. Discard outputs
    /// on rejection.
    #[doc(hidden)]
    pub fn project_flat_map_exact_entries_into(
        &mut self,
        map: ExecutionWord,
        keys_out: &mut [ExecutionWord; 32],
        values_out: &mut [ExecutionWord; 32],
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.with_term_ref(map, |term| {
            term.project_flat_map_exact_entries_into(keys_out, values_out)
        })
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Copy one resident fun's complete captured environment into pre-sized
    /// caller-owned roots.
    ///
    /// A non-fun returns `Ok(false)`. Rejection and non-fun classification
    /// leave every output slot unchanged.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or output geometry.
    pub fn project_fun_environment_into(
        &mut self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.region
            .owner()
            .project_owner_fun_environment_into(fun, output_slots)
    }

    /// Copy one selected resident fun environment child into an unpublished
    /// caller-owned slot.
    ///
    /// The owner and selected child are validated before the output changes;
    /// unrelated environment children are not inspected. A non-fun returns
    /// `Ok(false)` with the output untouched.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for a stale or malformed fun, an
    /// invalid selected child, or an out-of-range environment index.
    #[doc(hidden)]
    pub fn project_fun_environment_element_into(
        &mut self,
        fun: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetFunEnvironmentProjectionRejection> {
        self.region
            .owner()
            .project_owner_fun_environment_element_into(fun, index, output_slot)
    }

    /// Copy named resident native-record fields into pre-reserved outputs.
    ///
    /// The owner validates the complete field cohort before changing any
    /// output. A non-record or missing field returns `Ok(false)` with every
    /// slot untouched.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or output geometry.
    pub fn project_native_record_fields_into(
        &mut self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.region
            .owner()
            .project_owner_native_record_fields_into(record, fields, output_slots)
    }

    /// Copy one definition-order native-record value into a caller-owned root.
    /// Non-record and out-of-range sources leave the root unchanged.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or child.
    pub fn project_native_record_value_into(
        &mut self,
        record: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.region
            .owner()
            .project_owner_native_record_value_into(record, index, output_slot)
    }

    /// Classify and copy one resident native-record field atomically.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the source or field identity is invalid.
    pub fn project_native_record_field_into(
        &mut self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<dreamvm_term::RegionSetNativeRecordFieldProjection, RegionSetTermProjectionRejection>
    {
        self.region.owner().project_owner_native_record_field_into(
            record,
            identity,
            field,
            output_slot,
        )
    }

    /// Atomically unpack one newly built tuple into caller-owned unpublished
    /// output slots.
    ///
    /// The built root remains opaque. Every child first enters fixed stack
    /// scratch, so a shape, arity, or projection rejection leaves every
    /// output slot unchanged. Success copies the complete cohort without
    /// allocation. This is the lower publication partition used by a resident
    /// exception role transaction after its single RegionSet commit.
    ///
    /// # Errors
    ///
    /// Returns a typed source, shape, arity, or child-projection rejection.
    ///
    /// # Panics
    ///
    /// Panics if the tuple carries attached Fragment words or a Fragment span.
    /// Use the span-aware variant to return that custody with the outputs.
    pub fn unpack_built_tuple_into<const N: usize>(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord; N],
    ) -> Result<ProcessLiteralAreaAdmissionCustody, ProcessBuiltTupleProjectionRejection> {
        let (fragment_words, fragment_span, custody) =
            self.unpack_built_tuple_into_with_fragment_span(built, output_slots)?;
        assert_eq!(
            fragment_words, 0,
            "attached message words require a span-aware tuple consumer"
        );
        assert!(
            fragment_span.is_none(),
            "attached fragments require a span-aware tuple consumer"
        );
        Ok(custody)
    }

    /// Atomically unpack a built tuple and retain its incoming-message
    /// fragment custody for publication beside the selected payload.
    #[doc(hidden)]
    pub fn unpack_built_tuple_into_with_fragment_span<const N: usize>(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord; N],
    ) -> Result<
        (
            usize,
            Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
            ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessBuiltTupleProjectionRejection,
    > {
        let ProcessBuiltTerm {
            word,
            fragment_words,
            fragment_span,
            cohort_outputs,
            literal_area_admissions,
            _thread_bound: _,
        } = built;
        if cohort_outputs.is_some() {
            return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
        }
        let mut scratch = [self.nil(); N];
        self.region
            .with_term_ref(word, |term| {
                let arity = term
                    .tuple_arity()
                    .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
                if arity != N {
                    return Err(ProcessBuiltTupleProjectionRejection::Arity {
                        expected: N,
                        observed: arity,
                    });
                }
                for (index, slot) in scratch.iter_mut().enumerate() {
                    if !term
                        .project_tuple_element_into(index, slot)
                        .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    {
                        return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
                    }
                }
                Ok(())
            })
            .map_err(ProcessBuiltTupleProjectionRejection::Source)??;
        *output_slots = scratch;
        Ok((
            fragment_words,
            fragment_span,
            literal_area_admissions.map_or(
                ProcessLiteralAreaAdmissionCustody::Empty,
                ProcessLiteralAreaAdmissionCustody::Shared,
            ),
        ))
    }

    /// Split a newly built pair into opaque publication handles.
    ///
    /// Both children remain bound to this process owner. A rejected shape
    /// leaves no caller publication slot changed.
    ///
    /// # Errors
    ///
    /// Returns a typed source, shape, arity, or projection rejection.
    ///
    /// # Panics
    ///
    /// Panics if the pair carries attached Fragment words or a Fragment span,
    /// which this split result cannot carry.
    pub fn split_built_pair(
        &mut self,
        built: ProcessBuiltTerm,
    ) -> Result<[ProcessBuiltTerm; 2], ProcessBuiltTupleProjectionRejection> {
        let mut words = [self.nil(); 2];
        let (fragment_words, fragment_span, custody) =
            self.unpack_built_tuple_into_with_fragment_span(built, &mut words)?;
        assert_eq!(
            fragment_words, 0,
            "attached message words require a span-aware tuple consumer"
        );
        assert!(
            fragment_span.is_none(),
            "a tuple split without span outputs cannot discard attached Fragment custody"
        );
        let literal_area_admissions = custody.into_shared();
        Ok(words.map(|word| ProcessBuiltTerm {
            fragment_words: 0,
            fragment_span: None,
            cohort_outputs: None,
            literal_area_admissions: literal_area_admissions.clone(),
            word,
            _thread_bound: core::marker::PhantomData,
        }))
    }

    /// Unpack one newly built tuple into a dynamic unpublished root suffix.
    ///
    /// The caller must keep the output suffix private until this method
    /// succeeds. Shape and arity are validated before any slot changes. Once
    /// validated, every indexed child is guaranteed by the sealed tuple
    /// representation; a projection rejection is an invariant terminal, not
    /// an allocation retry.
    ///
    /// # Errors
    ///
    /// Returns a source, tuple-shape, arity, or child-projection rejection.
    ///
    /// # Panics
    ///
    /// Panics if the tuple carries attached Fragment words or a Fragment span.
    /// Use the span-aware variant to return that custody with the outputs.
    pub fn unpack_built_tuple_into_slice(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord],
    ) -> Result<ProcessLiteralAreaAdmissionCustody, ProcessBuiltTupleProjectionRejection> {
        let (fragment_words, fragment_span, custody) =
            self.unpack_built_tuple_into_slice_with_fragment_span(built, output_slots)?;
        assert_eq!(
            fragment_words, 0,
            "attached message words require a span-aware tuple consumer"
        );
        assert!(
            fragment_span.is_none(),
            "attached fragments require a span-aware tuple consumer"
        );
        Ok(custody)
    }

    /// Dynamic-slice form of [`Self::unpack_built_tuple_into_with_fragment_span`].
    #[doc(hidden)]
    pub fn unpack_built_tuple_into_slice_with_fragment_span(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        (
            usize,
            Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
            ProcessLiteralAreaAdmissionCustody,
        ),
        ProcessBuiltTupleProjectionRejection,
    > {
        let ProcessBuiltTerm {
            word,
            fragment_words,
            fragment_span,
            cohort_outputs,
            literal_area_admissions,
            _thread_bound: _,
        } = built;
        if cohort_outputs.is_some() {
            return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
        }
        self.region
            .with_term_ref(word, |term| {
                let arity = term
                    .tuple_arity()
                    .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
                if arity != output_slots.len() {
                    return Err(ProcessBuiltTupleProjectionRejection::Arity {
                        expected: output_slots.len(),
                        observed: arity,
                    });
                }
                for (index, slot) in output_slots.iter_mut().enumerate() {
                    if !term
                        .project_tuple_element_into(index, slot)
                        .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    {
                        return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
                    }
                }
                Ok(())
            })
            .map_err(ProcessBuiltTupleProjectionRejection::Source)??;
        Ok((
            fragment_words,
            fragment_span,
            literal_area_admissions.map_or(
                ProcessLiteralAreaAdmissionCustody::Empty,
                ProcessLiteralAreaAdmissionCustody::Shared,
            ),
        ))
    }

    /// Read the sole heap's cumulative committed construction quantity.
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.policy.committed_allocation_words()
    }

    /// Read the current young limit and contiguous occupied words for slot admission.
    ///
    /// Occupancy comes from the committed semantic stock. Fragment placement
    /// is excluded from contiguous admission, and the stock follows the term
    /// owner's current census coverage.
    ///
    /// # Panics
    ///
    /// Panics if the current heap's published physical header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn young_allocation_pressure_base(&self) -> (usize, usize) {
        (
            self.policy.max_heap_limits.young,
            self.region.heap_word_observation().contiguous_young_words(),
        )
    }

    /// Retain the original receiver's contiguous fit for one on-heap arrival.
    ///
    /// A message copy never requests collection. Off-heap queues retain their
    /// existing import policy; their fragment lifetime has a separate owner.
    #[doc(hidden)]
    #[must_use]
    pub fn incoming_message_allocation(
        &self,
        on_heap: bool,
        stack_words: usize,
    ) -> Option<dreamvm_term::RegionSetIncomingMessageAllocation> {
        on_heap.then(|| {
            let occupied = self.region.heap_word_observation().contiguous_young_words();
            let free = self.policy.max_heap_limits.young.saturating_sub(
                occupied
                    .saturating_add(stack_words)
                    .saturating_add(crate::MESSAGE_HEAP_REDZONE_WORDS),
            );
            dreamvm_term::RegionSetIncomingMessageAllocation::new(free)
        })
    }

    /// Snapshot heap-only scalar state without exposing its owner.
    ///
    /// # Panics
    /// Panics if the published B5 allocation header cannot be qualified.
    #[must_use]
    pub fn observation(&self) -> ProcessHeapObservation {
        self.policy.observation(
            self.region.owner(),
            self.region.heap_word_observation(),
            self.region.occupied_cold_record_words(),
        )
    }

    /// O(1) check whether the young binary virtual heap has exceeded its threshold.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn is_bin_vheap_full(&self) -> bool {
        self.policy.bin_vheap() > self.policy.bin_vheap_size()
    }

    /// Capture GC-info counters from the original committed occupancy stock.
    ///
    /// This reads the same O(1) stock as [`observation`](Self::observation),
    /// without building terms or changing the heap. The stock follows the term
    /// owner's current census coverage; other cold-family semantic quantities
    /// remain unqualified.
    ///
    /// # Panics
    /// Panics if the published owner geometry is invalid.
    #[doc(hidden)]
    #[must_use]
    pub fn gc_info_observation(&self) -> ProcessHeapObservation {
        self.observation()
    }

    /// Read the committed qualified semantic stock for policy and reporting.
    ///
    /// This selected-family stock is maintained by the term owner and retains
    /// no roots or source graph. Root-filtered reporting continues to use the
    /// exact reachability query.
    ///
    /// # Panics
    /// Panics if the published owner geometry is invalid.
    #[doc(hidden)]
    #[must_use]
    pub fn collection_heap_words(&self) -> dreamvm_term::RegionSetHeapWordObservation {
        self.region.heap_word_observation()
    }

    /// Replace the full-sweep threshold on this exact heap.
    pub fn set_max_minor_gcs(&mut self, value: u16) {
        self.policy.set_max_minor_gcs(value);
    }

    /// Replace the binary virtual-heap floor on this exact heap.
    ///
    /// Returns the prior process-owned floor.
    pub fn set_min_bin_vheap_size(&mut self, value: usize) -> usize {
        self.policy.set_min_bin_vheap_size(value)
    }

    /// Return the list of live refc binaries for `process_info(Pid, binary)`.
    #[doc(hidden)]
    #[must_use]
    pub fn collect_live_binary_process_info(&self) -> Vec<(usize, usize, usize)> {
        self.region.owner().collect_live_binary_process_info()
    }
}
