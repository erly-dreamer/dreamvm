//! Exact table predicates and version-qualified survivor publication.
use super::*;
use dreamvm_term::{OwnedTermExactCompareProgress, OwnedTermExactCompareWorkspace};

fn predicate_entry_mfa(ets: &ResidentEtsHolder) -> Option<(&'static str, u32)> {
    if let Some(request) = &ets.pagination_request {
        if !matches!(request.arity, 1 | 3)
            || !matches!(
                ets.operation,
                ResidentEtsOperation::Select | ResidentEtsOperation::SelectReverse
            )
        {
            return None;
        }
        let function = match request.pattern {
            ResidentEtsPagePattern::Match => "match",
            ResidentEtsPagePattern::Object => "match_object",
            ResidentEtsPagePattern::Select => {
                if ets.operation == ResidentEtsOperation::SelectReverse {
                    "select_reverse"
                } else {
                    "select"
                }
            }
        };
        return Some((function, request.arity));
    }
    Some(match ets.operation {
        ResidentEtsOperation::Select => ("select", 2),
        ResidentEtsOperation::SelectReverse => ("select_reverse", 2),
        ResidentEtsOperation::SelectCount => ("select_count", 2),
        ResidentEtsOperation::SelectReplace => ("select_replace", 2),
        ResidentEtsOperation::SelectDelete => ("internal_select_delete", 2),
        ResidentEtsOperation::RunMatchSpec => ("match_spec_run_r", 3),
        _ => return None,
    })
}

pub(super) struct Publication {
    pub(super) table: Arc<ResidentEtsTable>,
    matched: Vec<dreamvm_term::OwnedTerm>,
    replacing: bool,
    next: usize,
    total: u64,
    key: Option<dreamvm_term::OwnedTerm>,
    bucket: Option<Bucket>,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Query,
    Filter,
    Prepare,
    Commit,
    Finish,
    Badarg,
    SystemLimit,
}

enum Route {
    Hash(ResidentEtsHashTableSelectedRoute),
    Ordered(ResidentEtsOrderedTableQueryStep),
    Replace(ResidentEtsInsertRoute),
    Remove(ResidentEtsDeleteRoute),
}

enum Objects {
    Hash(dreamvm_term::ResidentEtsObjectCursor),
    Ordered(dreamvm_ets::ResidentEtsOrderedObjectCursor),
}

struct Bucket {
    route: Option<Route>,
    objects: Objects,
    remaining: usize,
    current: Option<dreamvm_term::OwnedTerm>,
    pair: Option<OwnedTermExactCompareWorkspace>,
    survivors: Vec<dreamvm_term::OwnedTerm>,
    removed: u64,
}

/// Immutable consumed route owners, withdrawn before a subsequent scan step.
pub(super) struct RetiredStep {
    key: Option<dreamvm_term::OwnedTerm>,
    bucket: Option<Bucket>,
}

fn retire_value<T>(value: T, incident: &mut Option<Box<dyn std::any::Any + Send>>) {
    if let Err(next) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        if incident.is_none() {
            *incident = Some(next);
        } else {
            contain_inline_owned_drop(next);
        }
    }
}

impl RetiredStep {
    pub(super) fn retire(mut self) -> std::thread::Result<()> {
        let mut incident = None;
        if let Some(mut bucket) = self.bucket.take() {
            retire_value(bucket.current.take(), &mut incident);
            retire_value(bucket.pair.take(), &mut incident);
            for owner in bucket.survivors.drain(..) {
                retire_value(owner, &mut incident);
            }
            retire_value(bucket.route.take(), &mut incident);
            retire_value(bucket.objects, &mut incident);
        }
        retire_value(self.key.take(), &mut incident);
        incident.map_or(Ok(()), Err)
    }
}

fn storage(rejection: dreamvm_term::ResidentEtsSetStoreRejection) -> ResidentEtsFailure {
    if rejection == dreamvm_term::ResidentEtsSetStoreRejection::Allocation {
        ResidentEtsFailure::Allocation
    } else {
        ResidentEtsFailure::Table
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(super) fn install_ets_delete_object_source(
        &mut self,
        request: &ResidentEtsRequest,
        object: dreamvm_term::OwnedTerm,
    ) -> Result<(), (ResidentEtsFailure, dreamvm_term::OwnedTerm)> {
        if let Err(failure) = self.validate_ets_request(request) {
            return Err((failure, object));
        }
        let holder = self.resident_ets.as_mut().expect("ETS holder");
        let ResidentEtsStage::DeleteObjectDetach { table } = &holder.stage else {
            return Err((ResidentEtsFailure::StaleRequest, object));
        };
        let mut matched = Vec::new();
        if matched.try_reserve_exact(1).is_err() {
            return Err((ResidentEtsFailure::Allocation, object));
        }
        matched.push(object);
        holder.select_delete = Some(Publication {
            table: Arc::clone(table),
            matched,
            replacing: false,
            next: 0,
            total: 0,
            key: None,
            bucket: None,
            phase: Phase::Query,
        });
        holder.stage = ResidentEtsStage::SelectDeleteDrive;
        Ok(())
    }

    pub(super) fn begin_ets_select_delete_publication(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if holder.operation == ResidentEtsOperation::SelectReplace {
            let table = holder
                .select_delete_table
                .as_ref()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            if !holder
                .match_program
                .as_ref()
                .is_some_and(|program| program.preserves_ets_replacement_key(table.keypos()))
                || holder.match_results.len() % 2 != 0
            {
                return Err(ResidentEtsFailure::StaleRequest);
            }
        }
        let table = holder
            .select_delete_table
            .take()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        holder.select_delete = Some(Publication {
            table,
            matched: core::mem::take(&mut holder.match_results),
            replacing: holder.operation == ResidentEtsOperation::SelectReplace,
            next: 0,
            total: 0,
            key: None,
            bucket: None,
            phase: Phase::Query,
        });
        holder.key_root = None;
        holder.candidate_root = None;
        holder.match_candidate = None;
        if holder.operation != ResidentEtsOperation::SelectReplace {
            holder.match_program = None;
        }
        holder.stage = ResidentEtsStage::SelectDeleteDrive;
        Ok(())
    }

    pub(super) fn install_ets_select_delete_bucket(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        // Acquire fallible cursor/survivor capacity before consuming the route.
        let (objects, remaining) = match &holder.stage {
            ResidentEtsStage::SelectedHash { selected, .. } => {
                let cursor = selected.objects().map_err(storage)?;
                let remaining = cursor.len();
                (Some(Objects::Hash(cursor)), remaining)
            }
            ResidentEtsStage::SelectedOrdered { selected, .. } => {
                let cursor = selected.objects().ok_or(ResidentEtsFailure::Table)?;
                let remaining = cursor.len();
                (Some(Objects::Ordered(cursor)), remaining)
            }
            ResidentEtsStage::Missing { .. } => (None, 0),
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        let mut survivors = Vec::new();
        survivors
            .try_reserve_exact(remaining)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let old = core::mem::replace(&mut holder.stage, ResidentEtsStage::SelectDeleteDrive);
        let publication = holder
            .select_delete
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let route = match old {
            ResidentEtsStage::SelectedHash { selected, .. } => Route::Hash(selected),
            ResidentEtsStage::SelectedOrdered { selected, .. } => Route::Ordered(selected),
            ResidentEtsStage::Missing { .. } => {
                publication.advance();
                holder.candidate_root = None;
                return Ok(());
            }
            _ => unreachable!("validated selected deletion route"),
        };
        publication.bucket = Some(Bucket {
            route: Some(route),
            objects: objects.ok_or(ResidentEtsFailure::Table)?,
            remaining,
            current: None,
            pair: None,
            survivors,
            removed: 0,
        });
        publication.phase = Phase::Filter;
        holder.candidate_root = None;
        Ok(())
    }

    /// Advance one retained deletion route without replaying a committed bucket.
    #[doc(hidden)]
    pub fn advance_ets_select_delete(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.pending_ets_clear_retirement.is_some() {
            return Err(ResidentEtsFailure::Retry);
        }
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !matches!(holder.stage, ResidentEtsStage::SelectDeleteDrive) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let publication = holder
            .select_delete
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        match publication.phase {
            Phase::Query => {
                if publication.next == publication.matched.len() {
                    publication.phase = Phase::Finish;
                    holder.stage = ResidentEtsStage::SelectDeleteCount;
                    return Ok(());
                }
                if publication.key.is_none() {
                    let source = publication.matched[publication.next].clone();
                    let path = dreamvm_term::OwnedTermRolePath::root()
                        .tuple_field(
                            publication
                                .table
                                .keypos()
                                .checked_sub(1)
                                .ok_or(ResidentEtsFailure::Table)?,
                        )
                        .map_err(|_| ResidentEtsFailure::Allocation)?;
                    let mut paths = Vec::new();
                    paths
                        .try_reserve_exact(1)
                        .map_err(|_| ResidentEtsFailure::Allocation)?;
                    paths.push(path);
                    let selected = source
                        .select_same_backing_roles(paths.into_boxed_slice())
                        .map_err(|failure| {
                            if failure.rejection
                                == dreamvm_term::OwnedTermRoleSelectionRejection::Storage
                            {
                                ResidentEtsFailure::Allocation
                            } else {
                                ResidentEtsFailure::Projection
                            }
                        })?;
                    publication.key = selected.into_roles().into_iter().next();
                    self.fcalls = self.fcalls.saturating_sub(1);
                    return Ok(());
                }
                let plan = Self::ets_existing_plan()?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                owned.push(
                    publication
                        .key
                        .as_ref()
                        .ok_or(ResidentEtsFailure::Projection)?
                        .clone(),
                );
                holder.candidate_root = None;
                holder.stage = ResidentEtsStage::CandidateImport {
                    continuation: Some(ResidentEtsCandidateContinuation::SelectDeleteKey),
                    owned: Some(owned),
                    plan: Some(plan),
                };
            }
            Phase::Filter => {
                let bucket = publication
                    .bucket
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                if bucket.current.is_none() {
                    if bucket.remaining == 0 {
                        publication.phase = Phase::Prepare;
                        return Ok(());
                    }
                    // Capacity covers every source object before this cursor advances.
                    let object = match &mut bucket.objects {
                        Objects::Hash(cursor) => cursor.next().map_err(storage)?,
                        Objects::Ordered(cursor) => cursor.next(),
                    }
                    .ok_or(ResidentEtsFailure::Table)?;
                    // Persistent bucket cursors retain the original row root.
                    // Equal values can have distinct binary carriers; replacing
                    // another occurrence would lose that observable backing.
                    if publication.replacing
                        && !object.has_same_retained_root(&publication.matched[publication.next])
                    {
                        bucket.survivors.push(object);
                        bucket.remaining -= 1;
                        self.fcalls = self.fcalls.saturating_sub(1);
                        return Ok(());
                    }
                    bucket.pair = Some(OwnedTermExactCompareWorkspace::new(
                        object.clone(),
                        publication.matched[publication.next].clone(),
                        Default::default(),
                        Default::default(),
                    ));
                    bucket.current = Some(object);
                    bucket.remaining -= 1;
                    self.fcalls = self.fcalls.saturating_sub(1);
                    return Ok(());
                }
                let progress = bucket
                    .pair
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .resume(budget);
                let charged = match &progress {
                    Ok(OwnedTermExactCompareProgress::Pending { work_charged })
                    | Ok(OwnedTermExactCompareProgress::Ready { work_charged, .. }) => {
                        *work_charged
                    }
                    Err(failure) => failure.work_charged,
                };
                self.fcalls = self
                    .fcalls
                    .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
                match progress {
                    Ok(OwnedTermExactCompareProgress::Pending { .. }) => {}
                    Ok(OwnedTermExactCompareProgress::Ready { ordering, .. }) => {
                        let object = bucket
                            .current
                            .take()
                            .ok_or(ResidentEtsFailure::StaleRequest)?;
                        bucket.pair = None;
                        if ordering == core::cmp::Ordering::Equal
                            && (!publication.replacing || bucket.removed == 0)
                        {
                            // A frozen duplicate-bag row represents one occurrence.
                            // Preserve other equal occurrences for their own cursor steps.
                            if publication.replacing {
                                bucket
                                    .survivors
                                    .push(publication.matched[publication.next + 1].clone());
                            }
                            bucket.removed = bucket
                                .removed
                                .checked_add(1)
                                .ok_or(ResidentEtsFailure::Allocation)?;
                        } else {
                            bucket.survivors.push(object);
                        }
                    }
                    Err(failure) => {
                        return Err(if failure.is_storage_refusal() {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Projection
                        });
                    }
                }
            }
            Phase::Prepare => {
                let bucket = publication
                    .bucket
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                if bucket.removed == 0 {
                    if publication.replacing {
                        let step = publication.take_retired_step(true);
                        self.pending_ets_clear_retirement =
                            Some(ResidentEtsClearRetirementOwner::fill(
                                &mut holder.retirement_token,
                                ResidentEtsClearRetirementState {
                                    cancellation: None,
                                    next: None,
                                    pagination: None,
                                    receipt: None,
                                    displaced: None,
                                    point: None,
                                    counter_source: None,
                                    select_step: Some(step),
                                    select_publication: None,
                                    owner_transfer: None,
                                    transfer_publisher: None,
                                },
                            ));
                    } else {
                        publication.advance();
                    }
                    self.fcalls = self.fcalls.saturating_sub(1);
                    return Ok(());
                }
                if let Err(failure) = publication.prepare() {
                    let exhausted =
                        publication.replacing
                            && publication
                                .bucket
                                .as_ref()
                                .and_then(|bucket| bucket.route.as_ref())
                                .is_some_and(|route| match route {
                                    Route::Replace(ResidentEtsInsertRoute::HashRetry {
                                        failure,
                                        ..
                                    }) => failure.rejection()
                                        == dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit,
                                    Route::Replace(ResidentEtsInsertRoute::OrderedRetry {
                                        failure,
                                        ..
                                    }) => {
                                        failure.rejection()
                                            == dreamvm_ets::ResidentEtsOrderedRejection::SystemLimit
                                    }
                                    _ => false,
                                });
                    if exhausted {
                        self.withdraw_ets_clear_receipt();
                        self.resident_ets.as_mut().expect("ETS holder").stage =
                            ResidentEtsStage::SystemLimit;
                        return Ok(());
                    }
                    return Err(failure);
                }
                holder.stage = ResidentEtsStage::SelectDeleteCount;
            }
            Phase::Commit => {
                if publication.replacing {
                    self.fcalls = self.fcalls.saturating_sub(1);
                    let committed = publication.commit_replacement(
                        &holder.registry,
                        &mut self.pending_ets_clear_retirement,
                        &mut holder.retirement_token,
                    )?;
                    holder.candidate_root = None;
                    let terminal = publication.phase;
                    if matches!(terminal, Phase::Badarg | Phase::SystemLimit) {
                        self.withdraw_ets_clear_receipt();
                        self.resident_ets.as_mut().expect("ETS holder").stage =
                            if terminal == Phase::Badarg {
                                ResidentEtsStage::Badarg
                            } else {
                                ResidentEtsStage::SystemLimit
                            };
                        return Ok(());
                    }
                    if !committed {
                        holder.result_root = None;
                        return Err(ResidentEtsFailure::Retry);
                    }
                    return Ok(());
                }
                let committed = publication.commit()?;
                if committed {
                    publication.advance();
                } else {
                    publication.bucket = None;
                    publication.phase = Phase::Query;
                    holder.candidate_root = None;
                    holder.result_root = None;
                    return Err(ResidentEtsFailure::Retry);
                }
            }
            Phase::Finish | Phase::Badarg | Phase::SystemLimit => {
                return Err(ResidentEtsFailure::StaleRequest);
            }
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    pub(super) fn ets_select_delete_pending_count(&self) -> Result<u64, ResidentEtsFailure> {
        let publication = self
            .resident_ets
            .as_ref()
            .and_then(|holder| holder.select_delete.as_ref())
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let additional = publication
            .bucket
            .as_ref()
            .map_or(0, |bucket| bucket.removed);
        publication
            .total
            .checked_add(additional)
            .ok_or(ResidentEtsFailure::Allocation)
    }

    pub(super) fn finish_ets_select_delete_count(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let publication = holder
            .select_delete
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if publication.phase == Phase::Finish {
            if publication.replacing {
                self.withdraw_ets_clear_receipt();
            }
            return self.finish_ets_result(request, result);
        }
        if publication.phase != Phase::Prepare {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        holder.result_root = Some(result);
        publication.phase = Phase::Commit;
        holder.stage = ResidentEtsStage::SelectDeleteDrive;
        Ok(())
    }
}

impl Publication {
    pub(super) fn for_retirement(
        table: Arc<ResidentEtsTable>,
        matched: Vec<dreamvm_term::OwnedTerm>,
    ) -> Self {
        Self {
            table,
            matched,
            replacing: true,
            next: 0,
            total: 0,
            key: None,
            bucket: None,
            phase: Phase::Finish,
        }
    }

    fn take_retired_step(&mut self, advance: bool) -> RetiredStep {
        let step = RetiredStep {
            key: self.key.take(),
            bucket: self.bucket.take(),
        };
        if advance {
            self.next += 2;
        }
        self.phase = Phase::Query;
        step
    }

    pub(super) fn retire(mut self) -> std::thread::Result<()> {
        let mut incident = self.take_retired_step(false).retire().err();
        for owner in self.matched.drain(..) {
            retire_value(owner, &mut incident);
        }
        retire_value(self.table, &mut incident);
        incident.map_or(Ok(()), Err)
    }

    fn commit_replacement(
        &mut self,
        registry: &dreamvm_ets::ResidentEtsRegistry,
        cleanup: &mut Option<ResidentEtsClearRetirementOwner>,
        token: &mut Option<ResidentEtsClearRetirementOwner>,
    ) -> Result<bool, ResidentEtsFailure> {
        if cleanup.is_some() {
            return Err(ResidentEtsFailure::Retry);
        }
        let bucket = self
            .bucket
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let total = self
            .total
            .checked_add(bucket.removed)
            .ok_or(ResidentEtsFailure::Allocation)?;
        if !matches!(
            bucket.route,
            Some(Route::Replace(
                ResidentEtsInsertRoute::HashPrepared { .. }
                    | ResidentEtsInsertRoute::OrderedPrepared { .. }
            ))
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let route = bucket.route.take().expect("qualified replacement route");
        let mut point = ResidentEtsPointRetirement {
            table: None,
            route: None,
            key: None,
            object: None,
        };
        let outcome = match route {
            Route::Replace(ResidentEtsInsertRoute::HashPrepared { table, mutation }) => {
                let outcome = registry.commit_hash_mutation(&table, mutation);
                point.table = Some(Arc::clone(&table));
                match outcome {
                    Ok((_, displaced)) => Ok(displaced),
                    Err((mutation, rejection)) => {
                        point.route =
                            Some(ResidentEtsInsertRoute::HashPrepared { table, mutation });
                        Err(rejection)
                    }
                }
            }
            Route::Replace(ResidentEtsInsertRoute::OrderedPrepared { table, mutation }) => {
                let outcome = registry.commit_ordered_mutation(&table, mutation);
                point.table = Some(Arc::clone(&table));
                match outcome {
                    Ok((_, displaced)) => Ok(displaced),
                    Err((mutation, rejection)) => {
                        point.route =
                            Some(ResidentEtsInsertRoute::OrderedPrepared { table, mutation });
                        Err(rejection)
                    }
                }
            }
            _ => unreachable!("replacement route was qualified"),
        };
        let committed = outcome.is_ok();
        if committed {
            self.total = total;
        }
        let step = self.take_retired_step(committed);
        let mut retirement = ResidentEtsClearRetirementOwner::fill(
            token,
            ResidentEtsClearRetirementState {
                cancellation: None,
                next: None,
                pagination: None,
                receipt: None,
                displaced: None,
                point: Some(point),
                counter_source: None,
                select_step: Some(step),
                select_publication: None,
                owner_transfer: None,
                transfer_publisher: None,
            },
        );
        let result = match outcome {
            Ok(displaced) => {
                retirement.displaced = Some(displaced);
                Ok(true)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::StalePublication) => Ok(false),
            Err(dreamvm_ets::ResidentEtsClearRejection::Missing) => {
                self.phase = Phase::Badarg;
                Ok(false)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::SystemLimit) => {
                self.phase = Phase::SystemLimit;
                Ok(false)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::Invariant) => {
                Err(ResidentEtsFailure::Table)
            }
        };
        *cleanup = Some(retirement);
        result
    }

    fn advance(&mut self) {
        self.next += if self.replacing { 2 } else { 1 };
        self.key = None;
        self.bucket = None;
        self.phase = Phase::Query;
    }

    fn prepare(&mut self) -> Result<(), ResidentEtsFailure> {
        let bucket = self
            .bucket
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let route = bucket
            .route
            .take()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let table = Arc::clone(&self.table);
        let prepared = match route {
            Route::Hash(selected) if bucket.survivors.is_empty() => match selected.prepare_remove()
            {
                Ok(mutation) => {
                    Route::Remove(ResidentEtsDeleteRoute::HashPrepared { table, mutation })
                }
                Err(failure) => {
                    let rejection = failure.rejection();
                    bucket.route = Some(Route::Remove(ResidentEtsDeleteRoute::HashRetry {
                        table,
                        failure,
                    }));
                    return Err(storage(rejection));
                }
            },
            Route::Hash(selected) => match selected.prepare_replace(
                self.key
                    .as_ref()
                    .ok_or(ResidentEtsFailure::Projection)?
                    .clone(),
                core::mem::take(&mut bucket.survivors),
            ) {
                Ok(mutation) => {
                    Route::Replace(ResidentEtsInsertRoute::HashPrepared { table, mutation })
                }
                Err(failure) => {
                    let rejection = failure.rejection();
                    bucket.route = Some(Route::Replace(ResidentEtsInsertRoute::HashRetry {
                        table,
                        failure,
                    }));
                    return Err(storage(rejection));
                }
            },
            Route::Ordered(selected) if self.replacing => {
                match selected.prepare_put(
                    self.key
                        .as_ref()
                        .ok_or(ResidentEtsFailure::Projection)?
                        .clone(),
                    core::mem::take(&mut bucket.survivors),
                ) {
                    Ok(mutation) => {
                        Route::Replace(ResidentEtsInsertRoute::OrderedPrepared { table, mutation })
                    }
                    Err(failure) => {
                        let allocation = failure.rejection()
                            == dreamvm_ets::ResidentEtsOrderedRejection::Allocation;
                        bucket.route = Some(Route::Replace(ResidentEtsInsertRoute::OrderedRetry {
                            table,
                            failure,
                        }));
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                }
            }
            Route::Ordered(selected) => {
                if !bucket.survivors.is_empty() {
                    return Err(ResidentEtsFailure::Table);
                }
                Route::Remove(ResidentEtsDeleteRoute::OrderedPrepared {
                    table,
                    mutation: selected.prepare_remove().ok_or(ResidentEtsFailure::Table)?,
                })
            }
            Route::Remove(ResidentEtsDeleteRoute::HashRetry { table, failure }) => {
                match failure.retry() {
                    Ok(mutation) => {
                        Route::Remove(ResidentEtsDeleteRoute::HashPrepared { table, mutation })
                    }
                    Err(failure) => {
                        let rejection = failure.rejection();
                        bucket.route = Some(Route::Remove(ResidentEtsDeleteRoute::HashRetry {
                            table,
                            failure,
                        }));
                        return Err(storage(rejection));
                    }
                }
            }
            Route::Replace(ResidentEtsInsertRoute::HashRetry { table, failure }) => {
                match failure.retry() {
                    Ok(mutation) => {
                        Route::Replace(ResidentEtsInsertRoute::HashPrepared { table, mutation })
                    }
                    Err(failure) => {
                        let rejection = failure.rejection();
                        bucket.route = Some(Route::Replace(ResidentEtsInsertRoute::HashRetry {
                            table,
                            failure,
                        }));
                        return Err(storage(rejection));
                    }
                }
            }
            Route::Replace(ResidentEtsInsertRoute::OrderedRetry { table, failure }) => {
                match failure.retry() {
                    Ok(mutation) => {
                        Route::Replace(ResidentEtsInsertRoute::OrderedPrepared { table, mutation })
                    }
                    Err(failure) => {
                        let allocation = failure.rejection()
                            == dreamvm_ets::ResidentEtsOrderedRejection::Allocation;
                        bucket.route = Some(Route::Replace(ResidentEtsInsertRoute::OrderedRetry {
                            table,
                            failure,
                        }));
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                }
            }
            route @ (Route::Replace(ResidentEtsInsertRoute::HashPrepared { .. })
            | Route::Replace(ResidentEtsInsertRoute::OrderedPrepared { .. })
            | Route::Remove(ResidentEtsDeleteRoute::HashPrepared { .. })
            | Route::Remove(ResidentEtsDeleteRoute::OrderedPrepared { .. })) => route,
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        bucket.route = Some(prepared);
        Ok(())
    }

    fn commit(&mut self) -> Result<bool, ResidentEtsFailure> {
        let bucket = self
            .bucket
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let next_total = self
            .total
            .checked_add(bucket.removed)
            .ok_or(ResidentEtsFailure::Allocation)?;
        let route = bucket
            .route
            .take()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let committed = match route {
            Route::Replace(ResidentEtsInsertRoute::HashPrepared { table, mutation })
            | Route::Remove(ResidentEtsDeleteRoute::HashPrepared { table, mutation }) => {
                match table
                    .hash()
                    .ok_or(ResidentEtsFailure::Table)?
                    .commit(mutation)
                {
                    Ok(_) => true,
                    Err(failure) => {
                        let (_, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsSetCommitRejection::StalePublication
                        {
                            return Err(ResidentEtsFailure::Table);
                        }
                        false
                    }
                }
            }
            Route::Remove(ResidentEtsDeleteRoute::OrderedPrepared { table, mutation }) => {
                match table
                    .ordered()
                    .ok_or(ResidentEtsFailure::Table)?
                    .commit(mutation)
                {
                    Ok(_) => true,
                    Err(failure) => {
                        let (_, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsOrderedRejection::StalePublication {
                            return Err(ResidentEtsFailure::Table);
                        }
                        false
                    }
                }
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        if committed {
            self.total = next_total;
        }
        Ok(committed)
    }
}

impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    // InterpError transports move-only terminal owners inline; error propagation
    // must not allocate or lose the exact refused/completed transaction.
    #[allow(clippy::result_large_err)]
    pub(super) fn selected_ets_predicate_entry_replay(
        &self,
        module: &str,
        function: &str,
        arity: u32,
        tail: bool,
    ) -> Result<bool, InterpError> {
        let Some(holder) = self.process.selected_call_trace.as_ref() else {
            return Ok(false);
        };
        let SelectedCallTracePurpose::EtsPredicate {
            ets_generation,
            owner,
        } = &holder.purpose
        else {
            return Ok(false);
        };
        let ets = self
            .process
            .resident_ets
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if module != "ets"
            || predicate_entry_mfa(ets) != Some((function, arity))
            || ets.generation != *ets_generation
            || ets.resume_ip != self.process.ip
            || holder.resume_ip != self.process.ip
            || ets.tail_call != tail
            || holder.tail_call != tail
            || !ets.owner.same_dispatch_owner(owner)
            || !owner.same_dispatch_owner(&self.cur_module.owner().dispatch_borrow())
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
        }
        Ok(true)
    }

    // Preserve move-only terminal owners in the existing error transport without
    // adding an allocation after predicate effects or during retry restoration.
    #[allow(clippy::result_large_err)]
    pub(super) fn advance_selected_ets_predicate(&mut self) -> Result<(), InterpError> {
        if self
            .process
            .prepare_ets_page_candidate()
            .map_err(InterpError::EtsSettlementFailed)?
        {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        let ets = self
            .process
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)
            .map_err(InterpError::EtsSettlementFailed)?;
        if !matches!(
            ets.operation,
            ResidentEtsOperation::Select
                | ResidentEtsOperation::SelectReverse
                | ResidentEtsOperation::SelectDelete
                | ResidentEtsOperation::SelectReplace
                | ResidentEtsOperation::SelectCount
                | ResidentEtsOperation::RunMatchSpec
        ) || !matches!(
            ets.stage,
            ResidentEtsStage::FoldCallback { .. } | ResidentEtsStage::RunCallback
        ) {
            return Err(InterpError::EtsSettlementFailed(
                ResidentEtsFailure::StaleRequest,
            ));
        }
        if self.process.selected_call_trace.is_none() {
            // The ordinary entry holder is consumed before ETS body admission.
            // Table recipes cannot call higher-order functions, so no parent
            // continuation is installed into this sole yielding slab.
            if self.process.yielding_bif.is_some() {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
            if ets.operation != ResidentEtsOperation::SelectCount {
                ets.match_results
                    .try_reserve(if ets.operation == ResidentEtsOperation::SelectReplace {
                        2
                    } else {
                        1
                    })
                    .map_err(|_| InterpError::SelectedTraceSemanticService {
                        resume_ip: ets.resume_ip,
                        allocation_retry: true,
                    })?;
            }
            let slot = SelectedCallTraceEvaluationOwner::reserve(ets.resume_ip)?;
            let source = ets
                .match_candidate
                .as_ref()
                .ok_or(ResidentEtsFailure::StaleRequest)
                .map_err(InterpError::EtsSettlementFailed)?
                .clone();
            let program = ets
                .match_program
                .as_ref()
                .ok_or(ResidentEtsFailure::StaleRequest)
                .map_err(InterpError::EtsSettlementFailed)?
                .clone();
            if !program.is_ets_match_spec() {
                return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
            }
            let (function, arity) =
                predicate_entry_mfa(ets).ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            let generation = self
                .process
                .next_selected_call_trace_generation
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            self.process.next_selected_call_trace_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            self.process.selected_call_trace = Some(SelectedCallTraceEvaluationOwner::publish(
                slot,
                SelectedCallTraceEvaluationHolder {
                    purpose: SelectedCallTracePurpose::EtsPredicate {
                        ets_generation: ets.generation,
                        owner: ets.owner.shared_dispatch_borrow(),
                    },
                    generation,
                    resume_ip: ets.resume_ip,
                    provider_generation: 0,
                    tracee: self.process.pid.clone(),
                    module: Atom::known("ets"),
                    function: Atom::known(function),
                    arity,
                    routes: Vec::new(),
                    supports_exception_trace: false,
                    include_global: false,
                    tail_call: ets.tail_call,
                    caller_mfa: None,
                    process_dump: Vec::new(),
                    caller_line: None,
                    stack_frames: Vec::new(),
                    next_route: 0,
                    workspace: Some(
                        if matches!(
                            ets.operation,
                            ResidentEtsOperation::Select
                                | ResidentEtsOperation::SelectReverse
                                | ResidentEtsOperation::SelectReplace
                                | ResidentEtsOperation::RunMatchSpec
                        ) {
                            SelectedTraceMatchEvaluationWorkspace::new_ets_select(program)
                        } else {
                            SelectedTraceMatchEvaluationWorkspace::new(program)
                        },
                    ),
                    pending_emission: None,
                    meta_callback: None,
                    meta_probe_accepted: false,
                    armed_return_trace: None,
                    arguments_source: Some(SelectedCallTraceSource::Ready(source)),
                    exact_inputs: None,
                    source_cache: Default::default(),
                    expression_result: None,
                    primitive: None,
                },
            ));
        }
        let (matched, return_trace, exception_trace) =
            self.advance_selected_match_program(false)?;
        if return_trace || exception_trace {
            return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
        }
        let request = self
            .process
            .ets_request()
            .map_err(InterpError::EtsSettlementFailed)?;
        let holder = self
            .process
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if !matches!(&holder.purpose, SelectedCallTracePurpose::EtsPredicate { ets_generation, owner }
            if *ets_generation == request.generation && owner.same_dispatch_owner(&request.owner))
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
        }
        let selecting = self.process.resident_ets.as_ref().is_some_and(|ets| {
            matches!(
                ets.operation,
                ResidentEtsOperation::Select
                    | ResidentEtsOperation::SelectReverse
                    | ResidentEtsOperation::SelectReplace
                    | ResidentEtsOperation::RunMatchSpec
            )
        });
        if selecting {
            self.process
                .validate_ets_request_geometry(
                    &request,
                    request
                        .owner
                        .same_dispatch_owner(&self.cur_module.owner().dispatch_borrow()),
                )
                .map_err(InterpError::EtsSettlementFailed)?;
            let ets = self
                .process
                .resident_ets
                .as_ref()
                .expect("validated ETS holder");
            if !ets
                .owner
                .same_dispatch_owner(&self.cur_module.owner().dispatch_borrow())
                || !matches!(
                    ets.stage,
                    ResidentEtsStage::FoldCallback { .. } | ResidentEtsStage::RunCallback
                )
                || ets.match_candidate.is_none()
                || ets.match_retirement.is_some()
            {
                return Err(InterpError::EtsSettlementFailed(
                    ResidentEtsFailure::StaleRequest,
                ));
            }
            if matched
                && ets.match_results.len().saturating_add(
                    if ets.operation == ResidentEtsOperation::SelectReplace {
                        2
                    } else {
                        1
                    },
                ) > ets.match_results.capacity()
            {
                return Err(InterpError::EtsSettlementFailed(
                    ResidentEtsFailure::Allocation,
                ));
            }
            if matched {
                let result = self
                    .process
                    .selected_call_trace
                    .as_mut()
                    .and_then(|holder| holder.expression_result.take())
                    .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
                let ets = self
                    .process
                    .resident_ets
                    .as_mut()
                    .expect("validated ETS holder");
                // The original row remains owned until postlease retirement.
                ets.match_retirement = ets.match_candidate.replace(result);
            } else {
                let ets = self
                    .process
                    .resident_ets
                    .as_mut()
                    .expect("validated ETS holder");
                ets.match_retirement = ets.match_candidate.clone();
            }
        }
        self.process
            .finish_ets_match_candidate_in_dispatch(
                &request,
                &self.cur_module.owner().dispatch_borrow(),
                matched,
            )
            .map_err(InterpError::EtsSettlementFailed)?;
        self.process.clear_selected_call_trace();
        if selecting
            || self
                .process
                .resident_ets
                .as_ref()
                .is_some_and(|ets| ets.operation == ResidentEtsOperation::SelectCount)
        {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        Ok(())
    }
}
