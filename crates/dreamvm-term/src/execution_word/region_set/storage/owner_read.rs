//! Owner root admission, term-ref entry points, pins and projections.

#![forbid(unsafe_code)]

use super::*;

#[inline(always)]
pub(super) fn direct_live_words(
    core: &RegionSetCore,
    space: DirectSpace,
) -> Option<&[ObjectStorageWord]> {
    let live_len = match space {
        DirectSpace::Young => core.descriptor.young_len,
        DirectSpace::Old => core.descriptor.old_len,
    };
    core.direct(space).words.get(..live_len)
}

#[inline(always)]
pub(super) fn decode_and_validate_child_in_core(
    core: &RegionSetCore,
    word: ObjectStorageWord,
) -> Result<ExecutionWord, RegionSetTermProjectionRejection> {
    if let Some(imm) = word.try_decode_public_immediate() {
        return Ok(imm);
    }
    if let Some((exec, reference)) = word.try_decode_direct() {
        qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        return Ok(exec);
    }
    decode_and_validate_cold_child_in_core(core, word)
}

#[cold]
#[inline(never)]
fn decode_and_validate_cold_child_in_core(
    core: &RegionSetCore,
    word: ObjectStorageWord,
) -> Result<ExecutionWord, RegionSetTermProjectionRejection> {
    let (exec, decoded) = word
        .decode_execution_classified()
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    match decoded {
        DecodedExecutionWord::External(reference) => {
            validate_external_child_cold(core, reference)?;
            Ok(exec)
        }
        DecodedExecutionWord::NonValue => {
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        }
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::LocalPid { .. }
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => Ok(exec),
        DecodedExecutionWord::Direct(reference) => {
            qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(exec)
        }
    }
}

#[cold]
#[inline(never)]
fn validate_external_child_cold(
    core: &RegionSetCore,
    reference: ExternalReference,
) -> Result<(), RegionSetTermProjectionRejection> {
    LiveB5Source::from_qualified_core(core)
        .validate_external(reference, RelocationWordLocation::Root(0))
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
}

/// Read under an already-qualified immutable core. Literal children are
/// re-encoded only after checking their public starts in the sealed area.
#[inline]
pub(super) fn cons_fields_in_core(
    core: &RegionSetCore,
    word: ExecutionWord,
) -> Result<Option<(ExecutionWord, ExecutionWord)>, RegionSetTermProjectionRejection> {
    let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
    let location = RelocationWordLocation::Root(0);
    match word.decode().map_err(|_| malformed())? {
        DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Cons => {
            let (space, start, _) =
                qualified_direct_coord(core, reference, location).map_err(|_| malformed())?;
            let pair = direct_live_words(core, space)
                .and_then(|words| words.get(start..start + 2))
                .ok_or_else(malformed)?;
            Ok(Some((
                decode_and_validate_child_in_core(core, pair[0])?,
                decode_and_validate_child_in_core(core, pair[1])?,
            )))
        }
        DecodedExecutionWord::External(reference) if reference.kind() == ExternalKind::Cons => {
            LiteralAreaObjectView::in_core(core, reference, location)
                .and_then(|view| view.cons_fields(location))
                .map_err(|_| malformed())
        }
        DecodedExecutionWord::Direct(reference) => {
            qualified_direct_coord(core, reference, location).map_err(|_| malformed())?;
            Ok(None)
        }
        DecodedExecutionWord::External(reference) => {
            LiveB5Source::from_qualified_core(core)
                .validate_external(reference, location)
                .map_err(|_| malformed())?;
            Ok(None)
        }
        DecodedExecutionWord::NonValue => Err(malformed()),
        _ => Ok(None),
    }
}

impl RegionSetOwner {
    /// Shallow-validate one execution root against this exact B5 owner.
    ///
    /// Validation binds the scan identity to the live marker, then checks the
    /// exact direct object start or qualified cold descriptor root. It traces
    /// no child and grants no collection-completion or reuse authority.
    ///
    /// # Errors
    ///
    /// Returns the first identity, structural-word, direct-locus, cold-locus,
    /// or private-storage rejection.
    #[doc(hidden)]
    pub fn shallow_validate_root_word(
        &self,
        identity: &RegionRootScanIdentity,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        self.root_admission_view().admit(identity, word)
    }

    pub(super) fn shallow_validate_root_word_with_open_source<'owner>(
        &'owner self,
        identity: &RegionRootScanIdentity,
        word: ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        self.validate_root_scan_identity(identity)?;
        self.shallow_validate_root_word_with_open_source_after_identity(identity, word, open_source)
    }

    #[inline]
    pub(super) fn shallow_validate_root_word_with_open_source_after_identity<'owner>(
        &'owner self,
        _identity: &RegionRootScanIdentity,
        word: ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        let decoded = word.decode().map_err(RegionRootValidationRejection::Word)?;
        match decoded {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(RegionRootLocus::Immediate),
            DecodedExecutionWord::Direct(reference) => {
                if open_source.is_none() {
                    *open_source = Some(
                        LiveB5Source::open_region_set_detach(self)
                            .map_err(map_root_storage_rejection)?,
                    );
                }
                open_source
                    .as_ref()
                    .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::Direct)
            }
            DecodedExecutionWord::External(reference) => {
                if open_source.is_none() {
                    *open_source = Some(
                        LiveB5Source::open_region_set_detach(self)
                            .map_err(map_root_storage_rejection)?,
                    );
                }
                open_source
                    .as_ref()
                    .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::External)
            }
        }
    }

    /// Borrow one lazy direct-layout view for an unchanged root admission.
    ///
    /// Every admitted word retains its exact identity and locus checks. The
    /// view cannot survive mutation of this owner and allocates no storage.
    #[doc(hidden)]
    pub fn root_admission_view(&self) -> RegionSetRootAdmissionView<'_> {
        RegionSetRootAdmissionView {
            owner: self,
            source: None,
        }
    }

    /// Lend one exact owner-joined term to a lexical read callback.
    ///
    /// The higher-ranked callback cannot retain the borrowed view. Compound
    /// children remain joined to this same owner and are available only
    /// through nested lexical callbacks.
    ///
    /// # Errors
    ///
    /// Returns a term-domain or exact root-validation rejection before the
    /// callback runs. The interpreter-private non-value sentinel is rejected
    /// as not being a BEAM term.
    #[doc(hidden)]
    pub fn with_term_ref<R>(
        &self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermRefRejection::TermDomain)?;
        self.shallow_validate_root_word(&identity, word)
            .map_err(RegionSetTermRefRejection::Root)?;
        if matches!(
            word.decode()
                .map_err(|error| RegionSetTermRefRejection::Root(
                    RegionRootValidationRejection::Word(error)
                ))?,
            DecodedExecutionWord::NonValue
        ) {
            return Err(RegionSetTermRefRejection::NonValue);
        }
        Ok(read(RegionSetTermRef {
            owner: self,
            word,
            source: None,
            _thread_bound: PhantomData,
        }))
    }

    /// Lend one term through an already joined exclusive owner scope.
    ///
    /// This is the ProcessHeap controller path. The outer scope already binds
    /// the exact scheduler term domain, so this method validates only the word
    /// against the live owner and grants no independent domain capability.
    #[doc(hidden)]
    pub fn with_owner_term_ref<R>(
        &self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.with_owner_term_ref_in(None, word, read)
    }

    pub(super) fn with_owner_term_ref_in<R>(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        self.with_owner_decoded_term_ref(qualified_core, word, decoded, read)
    }

    /// Classify one exact resident lexical operand without returning a term
    /// view to the caller.
    ///
    /// Immediate classes retain the same B5 directory, domain-liveness, and
    /// canonical scalar checks as `RegionSetTermRef::class`. Compound words
    /// retain the ordinary owner-root admission before their typed class is
    /// projected.
    #[doc(hidden)]
    pub fn owner_lexical_class(
        &self,
        word: ExecutionWord,
    ) -> Result<Result<LexicalTermClass, RegionSetTermProjectionRejection>, RegionSetTermRefRejection>
    {
        self.owner_lexical_class_in(None, word)
    }

    #[inline(always)]
    pub(super) fn owner_lexical_class_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
    ) -> Result<Result<LexicalTermClass, RegionSetTermProjectionRejection>, RegionSetTermRefRejection>
    {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        if let Some(core) = qualified_core {
            match decoded {
                DecodedExecutionWord::NonValue => return Err(RegionSetTermRefRejection::NonValue),
                DecodedExecutionWord::Small(value) => {
                    debug_assert!(CanonicalSmall::new(value).is_ok());
                    return Ok(Ok(LexicalTermClass::Integer));
                }
                DecodedExecutionWord::LocalPid { .. } => return Ok(Ok(LexicalTermClass::Pid)),
                DecodedExecutionWord::Atom(index) => {
                    debug_assert!(crate::atom_registry::resolve(index).is_some());
                    return Ok(Ok(LexicalTermClass::Atom));
                }
                DecodedExecutionWord::EmptyTuple => {
                    return Ok(Ok(LexicalTermClass::Tuple { arity: 0 }));
                }
                DecodedExecutionWord::Nil => return Ok(Ok(LexicalTermClass::Nil)),
                DecodedExecutionWord::Direct(reference) => {
                    let (space, start, kind) =
                        qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                            .map_err(map_root_storage_rejection)
                            .map_err(RegionSetTermRefRejection::Root)?;
                    if kind == DirectKind::Cons {
                        return Ok(Ok(LexicalTermClass::ListCell));
                    }
                    if let Some(live_words) = direct_live_words(core, space)
                        && let Some(ObjectStorageControl::Header(header)) =
                            live_words.get(start).and_then(|w| w.decode_control().ok())
                    {
                        match header.kind() {
                            ObjectKind::Tuple => {
                                return Ok(usize::try_from(header.payload_words())
                                    .map(|arity| LexicalTermClass::Tuple { arity })
                                    .map_err(|_| {
                                        map_live_semantic_rejection(
                                            PersistentMapRejection::CounterOverflow,
                                        )
                                    }));
                            }
                            ObjectKind::BigInt => {
                                let valid = LiveB5Source::from_qualified_core(core)
                                    .direct_bigint_view(space, start, header)
                                    .is_ok();
                                return Ok(if valid {
                                    Ok(LexicalTermClass::Integer)
                                } else {
                                    Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                                });
                            }
                            ObjectKind::Float => {
                                let valid = header.payload_words() == 1
                                    && start
                                        .checked_add(2)
                                        .is_some_and(|end| end <= live_words.len())
                                    && core
                                        .direct(space)
                                        .validate_interior_range(space, start + 1, start + 2)
                                        .is_ok()
                                    && f64::from_bits(live_words[start + 1].raw()).is_finite();
                                return Ok(if valid {
                                    Ok(LexicalTermClass::Float)
                                } else {
                                    Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                                });
                            }
                            ObjectKind::FlatMap => {
                                let pair_count = usize::try_from(header.payload_words())
                                    .ok()
                                    .and_then(|payload| payload.checked_sub(2));
                                let stored_ok = pair_count.is_some_and(|pairs| {
                                    live_words
                                        .get(start + 1)
                                        .is_some_and(|w| u64::try_from(pairs).ok() == Some(w.raw()))
                                });
                                return Ok(if let Some(pairs) = pair_count.filter(|_| stored_ok) {
                                    Ok(LexicalTermClass::Map { pairs })
                                } else {
                                    Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                                });
                            }
                            _ => {}
                        }
                    }
                }
                DecodedExecutionWord::External(_) => {}
            }
        }
        self.owner_lexical_class_slow(qualified_core, word, decoded)
    }

    #[inline(never)]
    fn owner_lexical_class_slow(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
        decoded: DecodedExecutionWord,
    ) -> Result<Result<LexicalTermClass, RegionSetTermProjectionRejection>, RegionSetTermRefRejection>
    {
        match decoded {
            DecodedExecutionWord::NonValue => Err(RegionSetTermRefRejection::NonValue),
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => {
                let source = qualified_core.map(LiveB5Source::from_qualified_core);
                Ok(
                    match qualified_decoded_immediate_term_class(self, decoded, source.as_ref()) {
                        Ok(Some(class)) => Ok(class),
                        Ok(None) => Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
                        Err(rejection) => Err(map_live_semantic_rejection(rejection)),
                    },
                )
            }
            DecodedExecutionWord::Direct(reference) => {
                let source = LiveB5Source::open_detach_in(self, qualified_core)
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?;
                // Preserve ordinary root admission before the inner class
                // projection's domain error. Under an immutable segment
                // source, direct headers for Tuple, Float, and FlatMap decide
                // class directly from the validated slice without reopening or
                // rebuilding a full semantic view.
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?;
                if qualified_core.is_none() && source.ensure_domain_live().is_err() {
                    return Ok(Err(map_live_semantic_rejection(
                        PersistentMapRejection::InvalidFragmentProjection,
                    )));
                }
                if kind == DirectKind::Cons {
                    return Ok(Ok(LexicalTermClass::ListCell));
                }
                if let Some(core) = qualified_core
                    && let Some(live_words) = direct_live_words(core, space)
                    && let Some(ObjectStorageControl::Header(header)) =
                        live_words.get(start).and_then(|w| w.decode_control().ok())
                {
                    match header.kind() {
                        ObjectKind::Tuple => {
                            return Ok(usize::try_from(header.payload_words())
                                .map(|arity| LexicalTermClass::Tuple { arity })
                                .map_err(|_| {
                                    map_live_semantic_rejection(
                                        PersistentMapRejection::CounterOverflow,
                                    )
                                }));
                        }
                        ObjectKind::Float => {
                            let valid = header.payload_words() == 1
                                && start
                                    .checked_add(2)
                                    .is_some_and(|end| end <= live_words.len())
                                && core
                                    .direct(space)
                                    .validate_interior_range(space, start + 1, start + 2)
                                    .is_ok()
                                && f64::from_bits(live_words[start + 1].raw()).is_finite();
                            return Ok(if valid {
                                Ok(LexicalTermClass::Float)
                            } else {
                                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                            });
                        }
                        ObjectKind::FlatMap => {
                            let pair_count = usize::try_from(header.payload_words())
                                .ok()
                                .and_then(|payload| payload.checked_sub(2));
                            let stored_ok = pair_count.is_some_and(|pairs| {
                                live_words
                                    .get(start + 1)
                                    .is_some_and(|w| u64::try_from(pairs).ok() == Some(w.raw()))
                            });
                            return Ok(if let Some(pairs) = pair_count.filter(|_| stored_ok) {
                                Ok(LexicalTermClass::Map { pairs })
                            } else {
                                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                            });
                        }
                        ObjectKind::HamtMap => {
                            let pairs = DirectMapAllocationView::at(&source, space, start)
                                .ok()
                                .flatten()
                                .and_then(|view| match view.kind() {
                                    DirectMapAllocationKind::HamtHead { map_size, .. }
                                        if !view.is_private() =>
                                    {
                                        Some(map_size)
                                    }
                                    _ => None,
                                });
                            return Ok(if let Some(pairs) = pairs {
                                Ok(LexicalTermClass::Map { pairs })
                            } else {
                                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                            });
                        }
                        ObjectKind::Binary | ObjectKind::BitBinary => {
                            return Ok(source
                                .validate_binary_window(space, start, header)
                                .map(|window| LexicalTermClass::Binary {
                                    bit_len: window.bit_len,
                                })
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                }));
                        }
                        _ => {}
                    }
                }
                self.with_owner_decoded_term_ref(qualified_core, word, decoded, |term| term.class())
            }
            DecodedExecutionWord::External(_) => {
                self.with_owner_decoded_term_ref(qualified_core, word, decoded, |term| term.class())
            }
        }
    }

    /// Project the existing Small-order guard result for one resident word.
    ///
    /// Compound words retain exact owner-root admission before returning
    /// `None`, matching the original lexical term read. The caller retains
    /// responsibility for the ordinary semantic-pair fallback.
    #[doc(hidden)]
    pub fn owner_lexical_small(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        self.owner_lexical_small_in(None, word)
    }

    pub(super) fn owner_lexical_small_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        match decoded {
            DecodedExecutionWord::NonValue => Err(RegionSetTermRefRejection::NonValue),
            DecodedExecutionWord::Small(value) => Ok(Some(value)),
            DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => Ok(None),
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => {
                let source = LiveB5Source::open_detach_in(self, qualified_core)
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?;
                self.validate_decoded_owner_term_in_source(decoded, Some(&source))?;
                Ok(None)
            }
        }
    }

    /// Complete the existing resident exact-equality scalar probe.
    ///
    /// Small, Atom, and Nil immediates return their typed identity directly.
    /// Compound words retain their ordinary root admission and class
    /// projection; no resident word or borrowed view escapes this operation.
    #[doc(hidden)]
    pub fn owner_lexical_exact_probe(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<RegionSetExactProbe, RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.owner_lexical_exact_probe_in(None, word)
    }

    pub(super) fn owner_lexical_exact_probe_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
    ) -> Result<
        Result<RegionSetExactProbe, RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        match decoded {
            DecodedExecutionWord::NonValue => Err(RegionSetTermRefRejection::NonValue),
            DecodedExecutionWord::Small(value) => Ok(Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Small(value),
            ))),
            DecodedExecutionWord::Atom(index) => Ok(crate::atom_registry::resolve(index)
                .map(|entry| {
                    RegionSetExactProbe::Immediate(RegionSetExactImmediate::Atom(
                        entry.atom_index().atom().clone(),
                    ))
                })
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)),
            DecodedExecutionWord::EmptyTuple => Ok(Ok(RegionSetExactProbe::OtherClass(
                LexicalTermClass::Tuple { arity: 0 },
            ))),
            DecodedExecutionWord::LocalPid { .. } => {
                Ok(Ok(RegionSetExactProbe::OtherClass(LexicalTermClass::Pid)))
            }
            DecodedExecutionWord::Nil => Ok(Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Nil,
            ))),
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => self
                .with_owner_decoded_term_ref(qualified_core, word, decoded, |term| {
                    term.class().map(RegionSetExactProbe::OtherClass)
                }),
        }
    }

    fn with_owner_decoded_term_ref<R>(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
        decoded: DecodedExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        // A segment's source is cheap to build and carries the domain pin, so
        // even an immediate is classified under it without opening anything.
        let source = if qualified_core.is_some()
            || matches!(
                decoded,
                DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)
            ) {
            Some(
                LiveB5Source::open_detach_in(self, qualified_core)
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?,
            )
        } else {
            None
        };
        // Immediate structure is already decoded above. Only owner-backed
        // coordinates need the published-source admission path.
        match decoded {
            DecodedExecutionWord::NonValue => return Err(RegionSetTermRefRejection::NonValue),
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => {
                self.validate_decoded_owner_term_in_source(decoded, source.as_ref())?;
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => {}
        }
        Ok(read(RegionSetTermRef {
            owner: self,
            word,
            source: source.as_ref(),
            _thread_bound: PhantomData,
        }))
    }

    /// Observe whether one owner-local control slot holds non-value.
    ///
    /// Every other word is validated as a BEAM value in this exact owner.
    /// This does not turn non-value into a projectable term or make it legal
    /// in a message, map, tuple, or durable holder.
    #[doc(hidden)]
    pub fn is_owner_non_value(
        &self,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermRefRejection> {
        self.is_owner_non_value_in(None, word)
    }

    pub(super) fn is_owner_non_value_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermRefRejection> {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        if matches!(decoded, DecodedExecutionWord::NonValue) {
            return Ok(true);
        }
        let source = match decoded {
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Some(
                LiveB5Source::open_detach_in(self, qualified_core)
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?,
            ),
            _ => None,
        };
        self.validate_decoded_owner_term_in_source(decoded, source.as_ref())?;
        Ok(false)
    }

    /// Lend two sibling words through one exact immutable owner borrow.
    ///
    /// This is the minimum complete authority for equality and ordering over
    /// two process holders. Neither word nor either borrowed view escapes the
    /// higher-ranked callback.
    #[doc(hidden)]
    pub fn with_owner_term_ref_pair<R>(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.with_owner_term_ref_pair_in(None, left, right, read)
    }

    pub(super) fn with_owner_term_ref_pair_in<R>(
        &self,
        qualified_core: Option<&RegionSetCore>,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let mut source = None;
        for word in [left, right] {
            let decoded = word.decode().map_err(|error| {
                RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
            })?;
            if source.is_none()
                && matches!(
                    decoded,
                    DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)
                )
            {
                source = Some(
                    LiveB5Source::open_detach_in(self, qualified_core)
                        .map_err(map_root_storage_rejection)
                        .map_err(RegionSetTermRefRejection::Root)?,
                );
            }
            match decoded {
                DecodedExecutionWord::NonValue => return Err(RegionSetTermRefRejection::NonValue),
                DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => {
                    self.validate_decoded_owner_term_in_source(decoded, source.as_ref())?;
                }
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::LocalPid { .. }
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::EmptyTuple
                | DecodedExecutionWord::Nil => {}
            }
        }
        Ok(read(
            RegionSetTermRef {
                owner: self,
                word: left,
                source: source.as_ref(),
                _thread_bound: PhantomData,
            },
            RegionSetTermRef {
                owner: self,
                word: right,
                source: source.as_ref(),
                _thread_bound: PhantomData,
            },
        ))
    }

    /// Lend one transaction pin beside one sibling owner word.
    ///
    /// The pin remains opaque and borrowed. Its publication receipt is joined
    /// to this exact owner before either term is exposed to the higher-ranked
    /// callback, so callers can compare a retained build role without
    /// extracting its execution word or consuming the later build authority.
    #[doc(hidden)]
    pub fn with_owner_pinned_term_ref_pair<R>(
        &self,
        pinned: &RegionSetPinnedTerm,
        sibling: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let marker = self.publication_marker().map_err(|_| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::OwnerStorageMalformed)
        })?;
        if !marker.same_domain(&pinned.stamp)
            || marker.generation() != pinned.stamp.generation()
            || marker.epoch() != pinned.stamp.epoch()
        {
            return Err(RegionSetTermRefRejection::Root(
                RegionRootValidationRejection::OwnerStorageMalformed,
            ));
        }
        self.with_owner_term_ref_pair(pinned.word, sibling, read)
    }

    // Validate captured pins against the current publication before extraction.
    pub(super) fn validate_pinned_terms<'pin>(
        &self,
        identity: &RegionRootScanIdentity,
        pins: impl Iterator<Item = &'pin RegionSetPinnedTerm>,
    ) -> Result<(), RegionSetPinnedTermBatchRejection> {
        let marker =
            self.publication_marker()
                .map_err(|_| RegionSetPinnedTermBatchRejection::Pin {
                    index: 0,
                    rejection: RegionSetPinnedTermRejection::StaleRoot(
                        RegionRootValidationRejection::OwnerStorageMalformed,
                    ),
                })?;
        let mut admission = self.root_admission_view();
        for (index, pin) in pins.enumerate() {
            let rejection = if !marker.same_domain(&pin.stamp) {
                Some(RegionSetPinnedTermRejection::ForeignDomain)
            } else if marker.generation() != pin.stamp.generation() {
                Some(RegionSetPinnedTermRejection::OwnerGenerationMismatch)
            } else if marker.epoch() != pin.stamp.epoch() {
                Some(RegionSetPinnedTermRejection::ScopeEpochMismatch)
            } else {
                admission
                    .admit(identity, pin.word)
                    .err()
                    .map(RegionSetPinnedTermRejection::StaleRoot)
            };
            if let Some(rejection) = rejection {
                return Err(RegionSetPinnedTermBatchRejection::Pin { index, rejection });
            }
        }
        Ok(())
    }

    /// Join transaction-local pins after one complete root inventory.
    ///
    /// The returned scratch is ordered as the complete inventory prefix
    /// followed by pins in caller order. It may only enter one qualified term
    /// build, source detach, or nonmoving append transaction. No pin exposes its captured
    /// execution word independently.
    ///
    /// # Errors
    ///
    /// Returns the first foreign, stale, or allocation rejection before heap
    /// mutation.
    #[doc(hidden)]
    pub fn combine_complete_roots_and_pins(
        &self,
        identity: &RegionRootScanIdentity,
        complete_root_count: usize,
        complete_roots: impl Iterator<Item = ExecutionWord>,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<Box<[ExecutionWord]>, RegionSetPinnedTermBatchRejection> {
        let (combined, combined_len) = self.prepare_complete_roots_and_pins::<Vec<ExecutionWord>>(
            identity,
            complete_root_count,
            complete_roots,
            &pins,
        )?;
        drop(pins);
        finish_exact_box(combined, combined_len)
            .map_err(|_| RegionSetPinnedTermBatchRejection::Allocation)
    }

    /// Consume one transaction-local pin after a complete root inventory.
    ///
    /// This has the same ordered scratch and validation contract as
    /// [`Self::combine_complete_roots_and_pins`], without a temporary pin vector.
    ///
    /// # Errors
    ///
    /// Returns the first foreign, stale, root-count or exact-capacity rejection
    /// before heap mutation.
    #[doc(hidden)]
    pub fn combine_complete_roots_and_pin(
        &self,
        identity: &RegionRootScanIdentity,
        complete_root_count: usize,
        complete_roots: impl Iterator<Item = ExecutionWord>,
        pin: RegionSetPinnedTerm,
    ) -> Result<Box<[ExecutionWord]>, RegionSetPinnedTermBatchRejection> {
        let (combined, combined_len) = self.prepare_complete_roots_and_pins::<Vec<ExecutionWord>>(
            identity,
            complete_root_count,
            complete_roots,
            &[pin],
        )?;
        finish_exact_box(combined, combined_len)
            .map_err(|_| RegionSetPinnedTermBatchRejection::Allocation)
    }

    /// Prepare a borrowed-on-fit local cohort whose backing retains its
    /// original allocator through a pending tail miss or refusal.
    ///
    /// # Errors
    ///
    /// Returns the same pin, root-count, or exact-capacity rejection as the
    /// complete-root sibling before any resident mutation.
    #[doc(hidden)]
    pub fn combine_complete_roots_and_pins_retained(
        &self,
        identity: &RegionRootScanIdentity,
        complete_root_count: usize,
        complete_roots: impl Iterator<Item = ExecutionWord>,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<RegionSetPinnedRootScratch, RegionSetPinnedTermBatchRejection> {
        let (combined, combined_len) = self
            .prepare_complete_roots_and_pins::<BuildVec<ExecutionWord>>(
                identity,
                complete_root_count,
                complete_roots,
                &pins,
            )?;
        drop(pins);
        finish_exact_build_box(combined, combined_len)
            .map(RegionSetPinnedRootScratch)
            .map_err(|_| RegionSetPinnedTermBatchRejection::Allocation)
    }

    fn prepare_complete_roots_and_pins<Buffer: PinnedRootScratchVec>(
        &self,
        identity: &RegionRootScanIdentity,
        complete_root_count: usize,
        complete_roots: impl Iterator<Item = ExecutionWord>,
        pins: &[RegionSetPinnedTerm],
    ) -> Result<(Buffer, usize), RegionSetPinnedTermBatchRejection> {
        self.validate_pinned_terms(identity, pins.iter())?;
        let combined_len = complete_root_count
            .checked_add(pins.len())
            .ok_or(RegionSetPinnedTermBatchRejection::Allocation)?;
        let mut combined = Buffer::empty();
        combined
            .reserve_exact(combined_len)
            .map_err(|_| RegionSetPinnedTermBatchRejection::Allocation)?;
        if !combined.has_exact_capacity(combined_len) {
            return Err(RegionSetPinnedTermBatchRejection::Allocation);
        }
        combined.extend(complete_roots);
        if combined.len() != complete_root_count {
            return Err(
                RegionSetPinnedTermBatchRejection::CompleteRootCountMismatch {
                    expected: complete_root_count,
                    observed: combined.len(),
                },
            );
        }
        combined.extend(pins.iter().map(|pin| pin.word));
        Ok((combined, combined_len))
    }

    /// Atomically advance one caller-owned list cursor into two resident slots.
    ///
    /// Both input slots already belong to this exact owner. The method projects
    /// all children before assigning either slot, so malformed storage leaves
    /// both caller values unchanged. No child execution word is returned.
    #[doc(hidden)]
    pub fn project_owner_list_cell_into(
        &self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        self.project_owner_list_cell_into_in(None, source_slot, head_slot)
    }

    #[inline(always)]
    pub(super) fn project_owner_list_cell_into_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        if let Some(core) = qualified_core {
            let decoded = source_slot
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            match decoded {
                DecodedExecutionWord::Nil => return Ok(RegionSetResidentListCell::Nil),
                DecodedExecutionWord::NonValue => {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::LocalPid { .. }
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::EmptyTuple => {
                    return Ok(RegionSetResidentListCell::Improper);
                }
                DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Cons => {
                    let (space, start, kind) =
                        qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if kind != DirectKind::Cons {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    }
                    let pair = direct_live_words(core, space)
                        .and_then(|live| live.get(start..start + 2))
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let head = decode_and_validate_child_in_core(core, pair[0])?;
                    let tail = decode_and_validate_child_in_core(core, pair[1])?;
                    *head_slot = head;
                    *source_slot = tail;
                    return Ok(RegionSetResidentListCell::Cons);
                }
                DecodedExecutionWord::Direct(reference) => {
                    qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    return Ok(RegionSetResidentListCell::Improper);
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Cons =>
                {
                    let (head, tail) = cons_fields_in_core(core, *source_slot)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    *head_slot = head;
                    *source_slot = tail;
                    return Ok(RegionSetResidentListCell::Cons);
                }
                DecodedExecutionWord::External(_) => {}
            }
        }
        self.project_owner_list_cell_into_slow(qualified_core, source_slot, head_slot)
    }

    #[inline]
    pub(super) fn drain_byte_list_prefix_into_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        source_slot: &mut ExecutionWord,
        buf: &mut [u8],
    ) -> Result<usize, RegionSetTermProjectionRejection> {
        let Some(core) = qualified_core else {
            return Ok(0);
        };
        if buf.is_empty() {
            return Ok(0);
        }
        let mut cur = *source_slot;
        let mut n = 0usize;
        while n < buf.len() {
            let Ok(DecodedExecutionWord::Direct(reference)) = cur.decode() else {
                break;
            };
            if reference.kind() != DirectKind::Cons {
                break;
            }
            let (space, start, kind) =
                qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind != DirectKind::Cons {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            let pair = direct_live_words(core, space)
                .and_then(|live| live.get(start..start + 2))
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let Some(DecodedExecutionWord::Small(byte)) = pair[0]
                .try_decode_public_immediate()
                .and_then(|imm| imm.decode().ok())
            else {
                break;
            };
            let Ok(byte) = u8::try_from(byte) else {
                break;
            };
            let tail = decode_and_validate_child_in_core(core, pair[1])?;
            buf[n] = byte;
            n += 1;
            cur = tail;
        }
        *source_slot = cur;
        Ok(n)
    }

    #[inline(never)]
    fn project_owner_list_cell_into_slow(
        &self,
        qualified_core: Option<&RegionSetCore>,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        let validate_child = |source: &LiveB5Source<'_>, word: ExecutionWord| match word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => Ok(()),
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            DecodedExecutionWord::Direct(reference) => source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map(|_| ())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
            DecodedExecutionWord::External(reference) => source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        if let Some(core) = qualified_core {
            let DecodedExecutionWord::External(reference) = source_slot
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                unreachable!("non-external qualified list cell cases return inline");
            };
            let source = LiveB5Source::from_qualified_core(core);
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if reference.kind() != ExternalKind::Cons {
                return Ok(RegionSetResidentListCell::Improper);
            }
            let term = RegionSetTermRef {
                owner: self,
                word: *source_slot,
                source: Some(&source),
                _thread_bound: PhantomData,
            };
            let (head, tail) = term
                .with_cons(|head, tail| (head.word, tail.word))?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            validate_child(&source, head)?;
            validate_child(&source, tail)?;
            *head_slot = head;
            *source_slot = tail;
            return Ok(RegionSetResidentListCell::Cons);
        }
        // Unqualified fallback without a segment pin: validate owner and open source.
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        validate_child(&source, *source_slot)?;
        match source_slot
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Nil => Ok(RegionSetResidentListCell::Nil),
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Cons => {
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if kind != DirectKind::Cons {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                let head = source
                    .word(space, start)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .decode_execution()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let tail = source
                    .word(space, start + 1)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .decode_execution()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                validate_child(&source, head)?;
                validate_child(&source, tail)?;
                *head_slot = head;
                *source_slot = tail;
                Ok(RegionSetResidentListCell::Cons)
            }
            DecodedExecutionWord::External(reference) if reference.kind() == ExternalKind::Cons => {
                let term = RegionSetTermRef {
                    owner: self,
                    word: *source_slot,
                    source: Some(&source),
                    _thread_bound: PhantomData,
                };
                let (head, tail) = term
                    .with_cons(|head, tail| (head.word, tail.word))?
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                validate_child(&source, head)?;
                validate_child(&source, tail)?;
                *head_slot = head;
                *source_slot = tail;
                Ok(RegionSetResidentListCell::Cons)
            }
            _ => Ok(RegionSetResidentListCell::Improper),
        }
    }

    /// Atomically copy one tuple element into an unpublished resident
    /// slot without exposing its word.
    #[doc(hidden)]
    pub fn project_owner_tuple_element_into(
        &self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.project_owner_tuple_element_into_in(None, tuple, index, output_slot)
    }

    #[inline(always)]
    pub(super) fn project_owner_tuple_element_into_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if let (Some(core), Some(reference)) = (qualified_core, tuple.try_direct_reference()) {
            let (space, start, kind) =
                qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind != DirectKind::Boxed {
                return Ok(false);
            }
            let words = direct_live_words(core, space)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let header = match words
                .get(start)
                .copied()
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .decode_control()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple => {
                    header
                }
                _ => return Ok(false),
            };
            let arity = usize::try_from(header.payload_words())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if index >= arity {
                return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                    index,
                    arity,
                });
            }
            let elem_index = start
                .checked_add(1)
                .and_then(|base| base.checked_add(index))
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let raw_elem = words
                .get(elem_index)
                .copied()
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let projected = decode_and_validate_child_in_core(core, raw_elem)?;
            *output_slot = projected;
            return Ok(true);
        }
        let decoded = tuple
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        match decoded {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => return Ok(false),
            DecodedExecutionWord::NonValue => {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => {}
        }
        self.project_owner_tuple_element_into_slow(
            qualified_core,
            tuple,
            decoded,
            index,
            output_slot,
        )
    }

    #[inline(never)]
    fn project_owner_tuple_element_into_slow(
        &self,
        qualified_core: Option<&RegionSetCore>,
        tuple: ExecutionWord,
        decoded: DecodedExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        // Reuse one immutable published source for the tuple and its child.
        let source = LiveB5Source::open_detach_in(self, qualified_core)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let validate_projected = |projected: ExecutionWord| match projected
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => Ok(()),
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            DecodedExecutionWord::Direct(reference) => source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map(|_| ())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
            DecodedExecutionWord::External(reference) => source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        let reference = match decoded {
            DecodedExecutionWord::Direct(reference) => reference,
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if let Some(view) =
                    crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                        self,
                        &source,
                        reference,
                        ExternalKind::Boxed,
                    )?
                {
                    if view.shape() != FragmentObjectShape::Tuple {
                        return Ok(false);
                    }
                    let arity = view
                        .physical_words()
                        .checked_sub(1)
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if index >= arity {
                        return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                            index,
                            arity,
                        });
                    }
                    let projected = view
                        .public_value_at(index + 1, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    validate_projected(projected)?;
                    *output_slot = projected;
                    return Ok(true);
                }
                return RegionSetTermRef {
                    owner: self,
                    word: tuple,
                    source: Some(&source),
                    _thread_bound: PhantomData,
                }
                .project_tuple_element_into(index, output_slot);
            }
            _ => unreachable!("immediate tuple projection returns before opening its source"),
        };
        let (space, start, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(false);
        }
        let words = direct_live_words(source.core, space)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let header = match words
            .get(start)
            .copied()
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple => header,
            _ => return Ok(false),
        };
        let arity = usize::try_from(header.payload_words())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if index >= arity {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index, arity });
        }
        let elem_index = start
            .checked_add(1)
            .and_then(|base| base.checked_add(index))
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let projected = words
            .get(elem_index)
            .copied()
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_execution()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        validate_projected(projected)?;
        *output_slot = projected;
        Ok(true)
    }

    /// Atomically copy one resident fun's environment into inventoried roots.
    ///
    /// The source and every child are validated before any output changes.
    /// A non-fun returns `Ok(false)` with the output untouched. The exact
    /// output length must match the callable metadata projection, so a caller
    /// cannot silently omit a captured root.
    #[doc(hidden)]
    pub fn project_owner_fun_environment_into(
        &self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        self.validate_owner_term_word_in_source(fun, Some(&source))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let term = RegionSetTermRef {
            owner: self,
            word: fun,
            source: Some(&source),
            _thread_bound: PhantomData,
        };
        let Some(metadata) = term.fun_metadata()? else {
            return Ok(false);
        };
        if metadata.environment_len() != output_slots.len() {
            return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
        }

        // The immutable source cannot change between these passes. Validate
        // every environment edge before writing any caller slot.
        for index in 0..output_slots.len() {
            let child = term
                .fun_environment_element(index)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.validate_owner_term_word_in_source(child, Some(&source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        }
        for (index, output) in output_slots.iter_mut().enumerate() {
            *output = term
                .fun_environment_element(index)
                .expect("the immutable fun source was validated")
                .expect("a validated fun environment field remains present");
        }
        Ok(true)
    }

    /// Atomically copy one selected child of a resident fun environment.
    ///
    /// The fun descriptor is qualified against this exact owner and the
    /// selected child is validated before `output_slot` changes. Other
    /// environment children are not inspected. A non-fun returns `Ok(false)`
    /// with the output untouched.
    ///
    /// # Errors
    ///
    /// Returns `IndexOutOfBounds` when `index` is outside the
    /// captured environment, or `OwnerStorageMalformed` when the fun or
    /// selected child is invalid for this owner. Rejection leaves
    /// `output_slot` unchanged.
    #[doc(hidden)]
    pub fn project_owner_fun_environment_element_into(
        &self,
        fun: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetFunEnvironmentProjectionRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)?;
        self.validate_owner_term_word_in_source(fun, Some(&source))
            .map_err(|_| RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)?;
        let term = RegionSetTermRef {
            owner: self,
            word: fun,
            source: Some(&source),
            _thread_bound: PhantomData,
        };
        let Some(metadata) = term
            .fun_metadata()
            .map_err(|_| RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(false);
        };
        if index >= metadata.environment_len() {
            return Err(
                RegionSetFunEnvironmentProjectionRejection::IndexOutOfBounds {
                    index,
                    environment_len: metadata.environment_len(),
                },
            );
        }
        let Some(child) = term
            .fun_environment_element(index)
            .map_err(|_| RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(false);
        };
        self.validate_owner_term_word_in_source(child, Some(&source))
            .map_err(|_| RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)?;
        *output_slot = child;
        Ok(true)
    }

    /// Atomically copy named native-record fields into unpublished slots.
    ///
    /// Every requested field and child word is validated before any output
    /// changes. A non-record or missing field returns `Ok(false)` and leaves
    /// the complete output slice unchanged. No child word is returned outside
    /// caller-owned slots already joined to this exact owner.
    #[doc(hidden)]
    pub fn project_owner_native_record_fields_into(
        &self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if fields.len() != output_slots.len() {
            return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
        }
        let decoded = record
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = match decoded {
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Some(
                LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
            ),
            _ => None,
        };
        self.validate_decoded_owner_term_in_source(decoded, source.as_ref())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let term = RegionSetTermRef {
            owner: self,
            word: record,
            source: source.as_ref(),
            _thread_bound: PhantomData,
        };
        let Some(projected) =
            term.with_native_record(|record| -> Result<bool, RegionSetTermProjectionRejection> {
                for field in fields {
                    if record.field_index(field.atom()).is_none() {
                        return Ok(false);
                    }
                }
                for field in fields {
                    let index = record
                        .field_index(field.atom())
                        .expect("every native-record field was prevalidated");
                    let value_index = record
                        .definition
                        .value_index(index)
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let value = record
                        .value_word(value_index)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    self.validate_owner_term_word_in_source(value, source.as_ref())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                }
                for (field, output) in fields.iter().zip(output_slots) {
                    let index = record
                        .field_index(field.atom())
                        .expect("every native-record field was prevalidated");
                    let value_index = record
                        .definition
                        .value_index(index)
                        .expect("the immutable native-record definition was prevalidated");
                    *output = record
                        .value_word(value_index)
                        .expect("the immutable native-record source was prevalidated")
                        .expect("the selected native-record value remains present");
                }
                Ok(true)
            })?
        else {
            return Ok(false);
        };
        projected
    }

    /// Copy one definition-order native-record occurrence into an unpublished slot.
    /// A non-record or out-of-range ordinal leaves the output unchanged.
    #[doc(hidden)]
    pub fn project_owner_native_record_value_into(
        &self,
        record: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let decoded = record
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = match decoded {
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Some(
                LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
            ),
            _ => None,
        };
        self.validate_decoded_owner_term_in_source(decoded, source.as_ref())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let term = RegionSetTermRef {
            owner: self,
            word: record,
            source: source.as_ref(),
            _thread_bound: PhantomData,
        };
        let Some(projected) = term.with_native_record(|record| {
            let Some(value_index) = record.definition.value_index(index) else {
                return Ok(false);
            };
            let Some(child) = record.value_word(value_index)? else {
                return Ok(false);
            };
            self.validate_owner_term_word_in_source(child, source.as_ref())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            *output_slot = child;
            Ok(true)
        })?
        else {
            return Ok(false);
        };
        projected
    }

    /// Atomically classify and copy one native-record field.
    ///
    /// Identity and field validation complete before the output changes. The
    /// returned failure metadata is rootless canonical atom identity, so no
    /// execution word escapes this owner.
    #[doc(hidden)]
    pub fn project_owner_native_record_field_into(
        &self,
        record: ExecutionWord,
        identity: &RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<RegionSetNativeRecordFieldProjection, RegionSetTermProjectionRejection> {
        let decoded = record
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = match decoded {
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Some(
                LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
            ),
            _ => None,
        };
        self.validate_decoded_owner_term_in_source(decoded, source.as_ref())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let term = RegionSetTermRef {
            owner: self,
            word: record,
            source: source.as_ref(),
            _thread_bound: PhantomData,
        };
        let Some(projected) = term.with_native_record(|record| {
            let identity_matches = match identity {
                RegionSetNativeRecordFieldIdentity::Any => true,
                RegionSetNativeRecordFieldIdentity::Local(name) => record.name() == name.atom(),
                RegionSetNativeRecordFieldIdentity::External { module, name } => {
                    record.module() == module.atom()
                        && record.name() == name.atom()
                        && record.is_exported()
                }
            };
            if !identity_matches {
                return Ok(RegionSetNativeRecordFieldProjection::BadRecord);
            }
            let Some(index) = record.field_index(field.atom()) else {
                return Ok(RegionSetNativeRecordFieldProjection::Missing {
                    module: record.definition.module().clone(),
                    name: record.definition.name().clone(),
                });
            };
            let value_index = record
                .definition
                .value_index(index)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let value = record
                .value_word(value_index)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.validate_owner_term_word_in_source(value, source.as_ref())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            *output_slot = value;
            Ok(RegionSetNativeRecordFieldProjection::Matched)
        })?
        else {
            return Ok(RegionSetNativeRecordFieldProjection::BadRecord);
        };
        projected
    }

    pub(super) fn validate_owner_term_word(
        &self,
        word: ExecutionWord,
    ) -> Result<(), RegionSetTermRefRejection> {
        self.validate_owner_term_word_in_source(word, None)
    }

    fn validate_owner_term_word_in_source(
        &self,
        word: ExecutionWord,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<(), RegionSetTermRefRejection> {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        self.validate_decoded_owner_term_in_source(decoded, source)
    }

    /// Qualify holder words entering a construction under `qualified_core`.
    ///
    /// A direct word needs its exact object start, an external word its slot,
    /// root offset, kind and typed record; an immediate is canonical by
    /// decode. A word this owner did not mint is refused before any write.
    pub(super) fn qualify_holders_in(
        &self,
        qualified_core: &RegionSetCore,
        words: &[ExecutionWord],
    ) -> Result<(), RegionSetTermBuildRejection> {
        let mut source = None;
        for &word in words {
            let decoded = word
                .decode()
                .map_err(|error| RegionSetTermBuildRejection::Root {
                    index: 0,
                    rejection: RegionRootValidationRejection::Word(error),
                })?;
            // Decode already proves the canonical immediate representation.
            // Keep this fast path throughout the cohort, including after its
            // first stored child has opened the shared source.
            if matches!(
                decoded,
                DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::LocalPid { .. }
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil
            ) {
                continue;
            }
            if matches!(
                decoded,
                DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)
            ) && source.is_none()
            {
                source = Some(LiveB5Source::from_qualified_core(qualified_core));
            }
            self.validate_decoded_owner_term_in_source(decoded, source.as_ref())
                .map_err(|rejection| match rejection {
                    RegionSetTermRefRejection::Root(rejection) => {
                        RegionSetTermBuildRejection::Root {
                            index: 0,
                            rejection,
                        }
                    }
                    _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
                })?;
        }
        Ok(())
    }

    pub(super) fn validate_decoded_owner_term_in_source(
        &self,
        decoded: DecodedExecutionWord,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<(), RegionSetTermRefRejection> {
        match decoded {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => {}
            DecodedExecutionWord::NonValue => return Err(RegionSetTermRefRejection::NonValue),
            DecodedExecutionWord::Direct(reference) => {
                // The owner was validated at publication. A borrowed child
                // needs its exact direct coordinate, not a fresh traversal
                // of every unrelated cold descriptor in the same B5.
                let opened;
                let source = match source {
                    Some(source) => source,
                    None => {
                        opened = LiveB5Source::open_region_set_detach(self)
                            .map_err(map_root_storage_rejection)
                            .map_err(RegionSetTermRefRejection::Root)?;
                        &opened
                    }
                };
                source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?;
            }
            DecodedExecutionWord::External(reference) => {
                let opened;
                let source = match source {
                    Some(source) => source,
                    None => {
                        opened = LiveB5Source::open_region_set_detach(self)
                            .map_err(map_root_storage_rejection)
                            .map_err(RegionSetTermRefRejection::Root)?;
                        &opened
                    }
                };
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)
                    .map_err(RegionSetTermRefRejection::Root)?;
            }
        }
        Ok(())
    }
}
