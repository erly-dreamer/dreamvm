//! Bounded list admission and atomic immutable ETS successor publication.
use super::*;

pub(super) enum Snapshot {
    Hash(dreamvm_ets::ResidentEtsHashTableSnapshot),
    Ordered(dreamvm_ets::ResidentEtsOrderedTableSnapshot),
}

pub(super) struct Batch {
    table: Arc<ResidentEtsTable>,
    pub(super) cursor: Option<ProcessWord>,
    pub(super) list_tail: bool,
    pub(super) roots: Vec<[ProcessWord; 2]>,
    pub(super) next: usize,
    pub(super) inserting: bool,
    snapshot: Snapshot,
    final_mutation: Option<ResidentEtsInsertRoute>,
}

// Only immutable table/version/mutation owners survive cancellation.
pub(super) struct CancellationSources {
    table: Arc<ResidentEtsTable>,
    snapshot: Snapshot,
    final_mutation: Option<ResidentEtsInsertRoute>,
}

impl CancellationSources {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let Self {
            table,
            snapshot,
            final_mutation,
        } = self;
        let mut incident = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(final_mutation))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(snapshot))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table))),
        ] {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else {
                    contain_inline_owned_drop(error);
                }
            }
        }
        incident.map_or(Ok(()), Err)
    }
}

impl Batch {
    pub(super) fn into_cancellation(self) -> CancellationSources {
        let Self {
            table,
            cursor: _,
            list_tail: _,
            roots: _,
            next: _,
            inserting: _,
            snapshot,
            final_mutation,
        } = self;
        CancellationSources {
            table,
            snapshot,
            final_mutation,
        }
    }

    pub(super) fn new(
        table: &Arc<ResidentEtsTable>,
        cursor: ProcessWord,
        operation: ResidentEtsOperation,
    ) -> Self {
        Self {
            table: Arc::clone(table),
            cursor: Some(cursor),
            list_tail: false,
            roots: Vec::new(),
            next: 0,
            inserting: operation != ResidentEtsOperation::InsertNew,
            snapshot: snapshot(table),
            final_mutation: None,
        }
    }
    pub(super) fn has_pending_mutation(&self) -> bool {
        self.final_mutation.is_some()
    }
    pub(super) fn root_count(&self) -> usize {
        self.roots.len() * 2 + usize::from(self.cursor.is_some())
    }
    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ProcessWord),
    ) {
        if let Some(cursor) = &mut self.cursor {
            visit(cursor);
        }
        for pair in &mut self.roots {
            for root in pair {
                visit(root);
            }
        }
    }
    pub(super) fn hash_query(
        &self,
        hash: u64,
    ) -> Result<ResidentEtsHashTableQueryRoute, dreamvm_term::ResidentEtsSetStoreRejection> {
        let Snapshot::Hash(snapshot) = &self.snapshot else {
            return Err(dreamvm_term::ResidentEtsSetStoreRejection::Invariant);
        };
        snapshot.query(hash)
    }
}
fn snapshot(table: &ResidentEtsTable) -> Snapshot {
    if let Some(ordered) = table.ordered() {
        Snapshot::Ordered(ordered.snapshot())
    } else {
        Snapshot::Hash(table.hash().expect("hash table kind").snapshot())
    }
}
fn route(holder: &mut ResidentEtsHolder) -> Result<(), ResidentEtsFailure> {
    let batch = holder
        .insert_batch
        .as_ref()
        .ok_or(ResidentEtsFailure::StaleRequest)?;
    let Some(pair) = batch.roots.get(batch.next) else {
        holder.key_root = None;
        holder.stage = ResidentEtsStage::InsertNoop;
        return Ok(());
    };
    holder.key_root = Some(pair[1]);
    holder.candidate_root = None;
    holder.stage = match &batch.snapshot {
        Snapshot::Hash(_) => ResidentEtsStage::Hash {
            table: Arc::clone(&batch.table),
        },
        Snapshot::Ordered(snapshot) => ResidentEtsStage::OrderedCandidates {
            table: Arc::clone(&batch.table),
            step: snapshot.mutation_query(),
        },
    };
    Ok(())
}
pub(super) fn advance_validation(
    holder: &mut ResidentEtsHolder,
) -> Result<bool, ResidentEtsFailure> {
    if !holder
        .insert_batch
        .as_ref()
        .is_some_and(|batch| !batch.inserting && batch.cursor.is_none())
    {
        return Ok(false);
    }
    if !matches!(
        holder.stage,
        ResidentEtsStage::MissingHashInsert { .. } | ResidentEtsStage::MissingOrderedInsert { .. }
    ) {
        return Ok(false);
    }
    let batch = holder.insert_batch.as_mut().expect("checked batch");
    batch.next += 1;
    if batch.next == batch.roots.len() {
        batch.next = 0;
        batch.inserting = true;
    }
    route(holder)?;
    Ok(true)
}
pub(super) fn advance_noop(holder: &mut ResidentEtsHolder) -> Result<(), ResidentEtsFailure> {
    holder
        .insert_batch
        .as_mut()
        .ok_or(ResidentEtsFailure::StaleRequest)?
        .next += 1;
    route(holder)
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Reserve the next admitted list member before projecting any words.
    ///
    /// # Errors
    /// Returns a stale-request refusal for a mismatched request, stage, or missing
    /// insert batch, or an allocation refusal without advancing the batch.
    ///
    /// # Panics
    /// Panics if successful request validation leaves no resident ETS holder.
    pub fn reserve_ets_insert_member(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(holder.stage, ResidentEtsStage::ProjectInsertKey { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        holder
            .insert_batch
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .roots
            .try_reserve(1)
            .map_err(|_| ResidentEtsFailure::Allocation)
    }
    pub(super) fn finish_ets_insert_member(
        &mut self,
        request: &ResidentEtsRequest,
        projection: Option<(ProcessWord, ProcessWord)>,
        tail: Option<ProcessWord>,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(holder.stage, ResidentEtsStage::ProjectInsertKey { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let batch = holder
            .insert_batch
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        match projection {
            Some((object, key)) => {
                if batch.roots.len() == batch.roots.capacity() {
                    return Err(ResidentEtsFailure::Allocation);
                }
                batch.roots.push([object, key]);
                batch.cursor = tail;
                batch.list_tail |= tail.is_some();
                if tail.is_none() {
                    route(holder)?;
                }
            }
            None if tail.is_none() => {
                batch.cursor = None;
                route(holder)?;
            }
            None => {
                holder.stage = ResidentEtsStage::Badarg;
            }
        }
        Ok(())
    }
}

pub(super) fn commit(holder: &mut ResidentEtsHolder) -> Result<bool, ResidentEtsFailure> {
    let old = core::mem::replace(&mut holder.stage, ResidentEtsStage::Badarg);
    let batch = holder
        .insert_batch
        .as_mut()
        .ok_or(ResidentEtsFailure::StaleRequest)?;
    let noop = matches!(old, ResidentEtsStage::InsertNoop);
    if let ResidentEtsStage::InsertSources {
        route: Some(receipt),
        key: Some(_),
        object: Some(_),
    } = old
    {
        match (&mut batch.snapshot, &receipt) {
            (Snapshot::Hash(snapshot), ResidentEtsInsertRoute::HashPrepared { mutation, .. }) => {
                snapshot
                    .stage_mutation(mutation)
                    .map_err(|_| ResidentEtsFailure::Table)?;
            }
            (
                Snapshot::Ordered(snapshot),
                ResidentEtsInsertRoute::OrderedPrepared { mutation, .. },
            ) => {
                snapshot
                    .stage_mutation(mutation)
                    .map_err(|_| ResidentEtsFailure::Table)?;
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        }
        batch.final_mutation = Some(receipt);
        batch.next += 1;
        if batch.next < batch.roots.len() {
            route(holder)?;
            return Ok(false);
        }
    } else if !noop {
        return Err(ResidentEtsFailure::StaleRequest);
    }
    let Some(receipt) = batch.final_mutation.take() else {
        holder.stage = ResidentEtsStage::InsertNoop;
        return Ok(true);
    };
    let stale = match receipt {
        ResidentEtsInsertRoute::HashPrepared { table, mutation } => match table
            .hash()
            .ok_or(ResidentEtsFailure::Table)?
            .commit(mutation)
        {
            Ok(_) => return Ok(true),
            Err(failure) => {
                failure.into_parts().1
                    == dreamvm_ets::ResidentEtsSetCommitRejection::StalePublication
            }
        },
        ResidentEtsInsertRoute::OrderedPrepared { table, mutation } => match table
            .ordered()
            .ok_or(ResidentEtsFailure::Table)?
            .commit(mutation)
        {
            Ok(_) => return Ok(true),
            Err(failure) => {
                failure.into_parts().1 == dreamvm_ets::ResidentEtsOrderedRejection::StalePublication
            }
        },
        _ => return Err(ResidentEtsFailure::StaleRequest),
    };
    if !stale {
        return Err(ResidentEtsFailure::Table);
    }
    batch.snapshot = snapshot(&batch.table);
    batch.next = 0;
    batch.inserting = holder.operation != ResidentEtsOperation::InsertNew;
    route(holder)?;
    Err(ResidentEtsFailure::Retry)
}
