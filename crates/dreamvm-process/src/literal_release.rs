//! Shared retirement custody for borrowable immutable literal areas.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use dreamvm_term::{ResidentLiteralArea, ResidentLiteralAreaAdmission};

/// One exact PID and route-cell observation from the directory snapshot.
pub type LiteralReleaseTarget = crate::CapturedPidTarget;

/// One runtime owner for every retired module and persistent literal area.
///
/// Publishers reserve queue capacity before exposing an area. Their guard
/// closes admission and transfers the source into that reserved slot on drop.
/// The scheduler owns target fanout and final source retirement.
pub struct RuntimeLiteralReleaseQueue {
    has_pending_releases: AtomicBool,
    state: Mutex<RuntimeLiteralReleaseQueueState>,
}

struct RuntimeLiteralReleaseQueueState {
    pending: VecDeque<PendingLiteralAreaRelease>,
    reserved: usize,
    closed: bool,
}

struct PendingLiteralAreaRelease {
    area: ResidentLiteralArea,
    kind: RuntimeLiteralReleaseKind,
    targets: Option<Vec<PendingLiteralAreaTarget>>,
    next_target: usize,
}

struct PendingLiteralAreaTarget {
    captured: LiteralReleaseTarget,
    completion: Arc<AtomicBool>,
}

/// One exact published PID generation and its original route-cell observation.
///
/// The directory observation includes `Closing` generations. A route that
/// disappears after this snapshot is complete only when this captured cell
/// becomes `Dead`, never because the PID is absent or has been replaced.
/// A source-specific completion observation retained by the release queue.
#[derive(Clone)]
pub struct LiteralReleaseCompletion {
    completed: Arc<AtomicBool>,
}

impl LiteralReleaseCompletion {
    /// Whether the target finished copying or completed its exact heap close.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.completed.load(Ordering::Acquire)
    }
}

/// Move-only acknowledgement carried by one accepted target system task.
#[must_use = "an accepted literal release must finish its target operation"]
pub struct LiteralReleaseCompletionReceipt {
    completed: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for LiteralReleaseCompletionReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LiteralReleaseCompletionReceipt(..)")
    }
}

impl LiteralReleaseCompletionReceipt {
    pub(crate) fn new(completed: Arc<AtomicBool>) -> Self {
        Self {
            completed: Some(completed),
        }
    }

    /// Acknowledge after the target copied its references or its heap became Dead.
    ///
    /// # Panics
    /// Panics if this receipt's completion was already acknowledged.
    pub fn complete(mut self) {
        let cell = self
            .completed
            .take()
            .expect("one literal completion receipt completes once");
        assert!(
            !cell.swap(true, Ordering::AcqRel),
            "one captured target completes its literal release once"
        );
    }
}

/// One publication-time reservation for a literal area's eventual retirement.
#[must_use = "a literal release reservation must publish with its area or be canceled"]
pub struct RuntimeLiteralReleaseReservation {
    queue: Arc<RuntimeLiteralReleaseQueue>,
    active: bool,
}

/// The publisher's unique, pre-reserved custody of one borrowable area.
///
/// Readers retain only the area's immutable storage and short-lived admission
/// claims. They never keep this guard, so code text and detached source views
/// cannot delay withdrawal.
#[must_use = "a published literal area must remain under its runtime publisher"]
pub struct RuntimeLiteralPublisherGuard {
    area: Option<ResidentLiteralArea>,
    kind: RuntimeLiteralReleaseKind,
    reservation: Option<RuntimeLiteralReleaseReservation>,
    published: bool,
}

/// Semantic source that selected the shared retirement path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeLiteralReleaseKind {
    /// A module generation's immutable literal cohort.
    Module,
    /// One persistent-term binding's original key/value area.
    PersistentTerm,
}

/// One result of driving the queue's oldest captured target.
pub enum RuntimeLiteralReleaseFanout<R> {
    /// No release is waiting.
    Empty,
    /// A target attempt ran. Only its publication callback can advance it.
    Target(R),
    /// The captured target set completed and the source can be retired.
    Complete(ResidentLiteralArea),
    /// Accepted requests still own one or more unfinished target heaps.
    Waiting,
    /// The queue observed the exact captured cell become Dead.
    DeadTarget,
}

/// Result returned by a target publication attempt.
pub enum RuntimeLiteralReleaseAttempt<R> {
    /// The accepted system task now owns the move-only receipt.
    Accepted(R),
    /// The exact captured route cell is already Dead.
    Dead,
    /// Admission or delivery refused; retain the same target and source.
    Retry(R),
}

impl RuntimeLiteralReleaseQueue {
    /// Create the one queue shared by a VM's module and persistent publishers.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            has_pending_releases: AtomicBool::new(false),
            state: Mutex::new(RuntimeLiteralReleaseQueueState {
                pending: VecDeque::new(),
                reserved: 0,
                closed: false,
            }),
        })
    }

    /// Reserve a queue slot before exposing this area to borrowed imports.
    ///
    /// # Errors
    /// Returns allocation refusal without publishing any area reference.
    pub fn reserve_publisher(
        self: &Arc<Self>,
        area: ResidentLiteralArea,
        kind: RuntimeLiteralReleaseKind,
    ) -> Result<RuntimeLiteralPublisherGuard, std::collections::TryReserveError> {
        let reservation = self.reserve_slot()?;
        Ok(RuntimeLiteralPublisherGuard {
            area: Some(area),
            kind,
            reservation: Some(reservation),
            published: false,
        })
    }

    /// Reserve an empty source slot while its area is still being prepared.
    ///
    /// # Errors
    /// Returns allocation refusal without reserving queue capacity.
    ///
    /// # Panics
    /// Panics if the queue is closed or its reservation count overflows.
    pub fn reserve_slot(
        self: &Arc<Self>,
    ) -> Result<RuntimeLiteralReleaseReservation, std::collections::TryReserveError> {
        let mut state = self.lock();
        assert!(!state.closed, "literal publishers close before queue drain");
        let required = state
            .pending
            .len()
            .checked_add(state.reserved)
            .and_then(|count| count.checked_add(1))
            .expect("literal release queue capacity does not overflow");
        if required > state.pending.capacity() {
            let additional = required - state.pending.len();
            state.pending.try_reserve(additional)?;
        }
        state.reserved += 1;
        Ok(RuntimeLiteralReleaseReservation {
            queue: Arc::clone(self),
            active: true,
        })
    }

    /// Whether any retired source or publication reservation remains.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        let state = self.lock();
        state.reserved != 0 || !state.pending.is_empty()
    }

    /// Whether a retired source needs scheduler fanout or target completion.
    #[must_use]
    pub fn has_releases(&self) -> bool {
        self.has_pending_releases.load(Ordering::Acquire)
    }

    /// Attempt one target in the oldest retired area's original snapshot.
    ///
    /// The queue lock protects only its source and cursor. The callback may
    /// route and publish the target but must not take a code-server or table
    /// loan. Its `accepted` callback advances the cursor in the exact ingress
    /// publication tail and releases the queue lock before follow-up effects.
    ///
    /// # Errors
    /// Returns allocation refusal while capturing or storing the target snapshot.
    ///
    /// # Panics
    /// Panics if the pending source or its installed target snapshot violates
    /// the queue's retained-frontier invariant.
    pub fn with_next_target<R>(
        &self,
        snapshot: impl FnOnce() -> Result<Vec<LiteralReleaseTarget>, std::collections::TryReserveError>,
        publish: impl FnOnce(
            &LiteralReleaseTarget,
            ResidentLiteralArea,
            RuntimeLiteralReleaseKind,
            LiteralReleaseCompletionReceipt,
            &mut dyn FnMut(),
        ) -> RuntimeLiteralReleaseAttempt<R>,
    ) -> Result<RuntimeLiteralReleaseFanout<R>, std::collections::TryReserveError> {
        let mut state = self.lock();
        let Some(release) = state.pending.front_mut() else {
            return Ok(RuntimeLiteralReleaseFanout::Empty);
        };
        if release.area.outstanding_admissions() != 0 {
            return Ok(RuntimeLiteralReleaseFanout::Waiting);
        }
        if release.targets.is_none() {
            let targets = snapshot()?;
            let mut prepared = Vec::new();
            prepared.try_reserve_exact(targets.len())?;
            prepared.extend(
                targets
                    .into_iter()
                    .map(|captured| PendingLiteralAreaTarget {
                        captured,
                        completion: Arc::new(AtomicBool::new(false)),
                    }),
            );
            release.targets = Some(prepared);
        }

        let targets = release.targets.as_mut().expect("snapshot is installed");
        if release.next_target == targets.len() {
            if targets.iter().all(|target| {
                target.completion.load(Ordering::Acquire) || target.captured.is_dead()
            }) {
                let release = state
                    .pending
                    .pop_front()
                    .expect("the completed source remains at the queue front");
                self.has_pending_releases
                    .store(!state.pending.is_empty(), Ordering::Release);
                return Ok(RuntimeLiteralReleaseFanout::Complete(release.area));
            }
            return Ok(RuntimeLiteralReleaseFanout::Waiting);
        }

        let target = &targets[release.next_target];
        if target.captured.is_dead() {
            target.completion.store(true, Ordering::Release);
            release.next_target += 1;
            return Ok(RuntimeLiteralReleaseFanout::DeadTarget);
        }

        let captured = target.captured.clone();
        let area = release.area.clone();
        let kind = release.kind;
        let completion = Arc::clone(&target.completion);
        let mut state = Some(state);
        let attempt = {
            let mut accept = || {
                let mut guard = state.take().expect("one literal target advances once");
                guard
                    .pending
                    .front_mut()
                    .expect("the release source remains at the queue front")
                    .next_target += 1;
                drop(guard);
            };
            publish(
                &captured,
                area,
                kind,
                LiteralReleaseCompletionReceipt::new(completion),
                &mut accept,
            )
        };
        let result = match attempt {
            RuntimeLiteralReleaseAttempt::Accepted(result) => {
                assert!(
                    state.is_none(),
                    "an accepted literal target advances in its publication tail"
                );
                result
            }
            RuntimeLiteralReleaseAttempt::Retry(result) => {
                assert!(
                    state.is_some(),
                    "a refused literal target does not publish ingress"
                );
                result
            }
            RuntimeLiteralReleaseAttempt::Dead => {
                assert!(captured.is_dead(), "the exact captured target is Dead");
                let mut guard = state
                    .take()
                    .expect("a dead target has not accepted delivery");
                let release = guard
                    .pending
                    .front_mut()
                    .expect("the original source remains first");
                release.targets.as_mut().unwrap()[release.next_target]
                    .completion
                    .store(true, Ordering::Release);
                release.next_target += 1;
                return Ok(RuntimeLiteralReleaseFanout::DeadTarget);
            }
        };
        drop(state);
        Ok(RuntimeLiteralReleaseFanout::Target(result))
    }

    /// Finish queue ownership after every scheduler heap and ingress is Dead.
    ///
    /// # Errors
    /// Returns `Err(())` if a captured target is still live or an admission
    /// claim has not reached its existing publication/rollback owner.
    pub fn finish_after_runtime_close(&self) -> std::thread::Result<()> {
        let releases = {
            let mut state = self.lock();
            state.closed = true;
            if state.reserved != 0
                || state.pending.iter().any(|release| {
                    release.area.outstanding_admissions() != 0
                        || release.targets.as_ref().is_some_and(|targets| {
                            targets.iter().any(|target| {
                                !target.completion.load(Ordering::Acquire)
                                    && !target.captured.is_dead()
                            })
                        })
                })
            {
                state.closed = false;
                return Err(Box::new(
                    "literal release still has admissions or a live target after runtime close",
                ));
            }
            let drained = std::mem::take(&mut state.pending);
            self.has_pending_releases.store(false, Ordering::Release);
            drained
        };
        let mut first = None;
        for release in releases {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(release.area)))
            {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(nested) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(nested);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    fn lock(&self) -> MutexGuard<'_, RuntimeLiteralReleaseQueueState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl RuntimeLiteralReleaseReservation {
    /// Bind the reserved queue slot to this immutable area.
    pub fn publish(
        self,
        area: ResidentLiteralArea,
        kind: RuntimeLiteralReleaseKind,
    ) -> RuntimeLiteralPublisherGuard {
        RuntimeLiteralPublisherGuard {
            area: Some(area),
            kind,
            reservation: Some(self),
            published: false,
        }
    }

    fn enqueue(mut self, area: ResidentLiteralArea, kind: RuntimeLiteralReleaseKind) {
        let mut state = self.queue.lock();
        assert!(!state.closed, "all publishers withdraw before queue drain");
        state.reserved -= 1;
        state.pending.push_back(PendingLiteralAreaRelease {
            area,
            kind,
            targets: None,
            next_target: 0,
        });
        self.queue
            .has_pending_releases
            .store(true, Ordering::Release);
        self.active = false;
    }
}

impl Drop for RuntimeLiteralReleaseReservation {
    fn drop(&mut self) {
        if self.active {
            let mut state = self.queue.lock();
            state.reserved -= 1;
            self.active = false;
        }
    }
}

impl RuntimeLiteralPublisherGuard {
    /// Borrow the immutable area retained by this publisher.
    ///
    /// # Panics
    /// Panics if the publisher no longer retains its source area.
    #[must_use]
    pub fn area(&self) -> &ResidentLiteralArea {
        self.area
            .as_ref()
            .expect("a live publisher retains its area")
    }

    /// Acquire a source-specific admission claim while the area is Live.
    ///
    /// # Errors
    /// Returns the area's admission refusal if withdrawal has begun or the
    /// source cannot accept another reader.
    pub fn try_admit(
        &self,
    ) -> Result<ResidentLiteralAreaAdmission, dreamvm_term::ResidentLiteralAreaAdmissionRejection>
    {
        self.area().try_admit()
    }

    /// Mark the reserved source borrowable at its actual publication point.
    ///
    /// # Panics
    /// Panics if this publisher is published twice or its source is no longer
    /// in the prepared state.
    pub fn publish(&mut self) {
        assert!(!self.published, "a literal publisher publishes once");
        self.area()
            .enable_admission()
            .expect("a reserved literal source is still prepared at publication");
        self.published = true;
    }

    /// Withdraw this publisher explicitly at its owning publication boundary.
    pub fn withdraw(self) {}

    /// Cancel an unpublished candidate without creating runtime release work.
    ///
    /// # Panics
    /// Panics if the candidate was already published.
    pub fn cancel_unpublished(mut self) {
        assert!(!self.published, "a published literal area must withdraw");
        if let Some(area) = self.area.take() {
            area.close_admission();
        }
        drop(self.reservation.take());
    }
}

impl Drop for RuntimeLiteralPublisherGuard {
    fn drop(&mut self) {
        let (Some(area), Some(reservation)) = (self.area.take(), self.reservation.take()) else {
            return;
        };
        area.close_admission();
        if self.published {
            reservation.enqueue(area, self.kind);
        }
    }
}

impl std::fmt::Debug for RuntimeLiteralPublisherGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeLiteralPublisherGuard")
            .field("kind", &self.kind)
            .field("published", &self.published)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProcessTable, SpawnOpts};
    use dreamvm_atom_table::AtomTable;
    use dreamvm_gc::Rootset;
    use dreamvm_term::{
        AtomIndex, OwnedTerm, PreparedTermBuildPlan, ResidentPersistentTermStoreVersion,
        TermBuildRootMap,
    };
    use std::convert::Infallible;

    fn prepared_area(table: &ProcessTable) -> ResidentLiteralArea {
        let lease = table.term_domain_lease();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
        let mut detach_retirement = None;
        let detached = heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let field = builder.small(7)?;
                let value = builder.tuple(&[field])?;
                builder.select_result(value)
            })
            .unwrap();
            let root_map =
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap();
            let mut root = scope.nil();
            let built = scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| -> Result<AtomIndex, Infallible> {
                        unreachable!("the fixture has no atoms: {atom}")
                    },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0;
            built.publish_into(&mut root);
            scope.detach_owned_term(lease, root, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("literal-release fixture cancellation retires after heap scope");
        }
        let value = detached.result.unwrap();
        let mutation = ResidentPersistentTermStoreVersion::new(lease.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap();
        mutation
            .candidate_literal_area()
            .expect("the Fragment-backed binding has one prepared publication area")
            .clone()
    }

    fn publish_area(queue: &Arc<RuntimeLiteralReleaseQueue>, area: ResidentLiteralArea) {
        let mut publisher = queue
            .reserve_publisher(area, RuntimeLiteralReleaseKind::PersistentTerm)
            .unwrap();
        assert!(publisher.try_admit().is_err());
        publisher.publish();
        drop(publisher.try_admit().unwrap());
        drop(publisher);
    }

    #[test]
    fn retry_keeps_captured_target_and_acceptance_unlocks_before_followup() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let first = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let second = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let targets = table.try_snapshot_literal_release_targets().unwrap();
        let expected = targets
            .iter()
            .map(|target| target.pid().clone())
            .collect::<Vec<_>>();
        assert_eq!(expected, vec![first, second]);

        let queue = RuntimeLiteralReleaseQueue::new();
        let original = prepared_area(&table);
        publish_area(&queue, original.clone());
        let mut accepted_receipt = None;

        let retry = queue
            .with_next_target(
                || Ok(targets),
                |captured, _, _, _, _| {
                    assert_eq!(captured.pid(), &expected[0]);
                    RuntimeLiteralReleaseAttempt::Retry(expected[0].clone())
                },
            )
            .unwrap();
        assert!(matches!(retry, RuntimeLiteralReleaseFanout::Target(pid) if pid == expected[0]));

        let accepted = queue
            .with_next_target(
                || Ok(Vec::new()),
                |captured, _, _, receipt, accept| {
                    assert_eq!(captured.pid(), &expected[0]);
                    accept();
                    assert!(
                        queue.state.try_lock().is_ok(),
                        "the accepted callback releases queue custody before followup"
                    );
                    accepted_receipt = Some(receipt);
                    RuntimeLiteralReleaseAttempt::Accepted(())
                },
            )
            .unwrap();
        assert!(matches!(accepted, RuntimeLiteralReleaseFanout::Target(())));

        let later = queue
            .with_next_target(
                || Ok(Vec::new()),
                |captured, _, _, _, _| {
                    assert_eq!(captured.pid(), &expected[1]);
                    RuntimeLiteralReleaseAttempt::Retry(())
                },
            )
            .unwrap();
        assert!(matches!(later, RuntimeLiteralReleaseFanout::Target(())));
        table.remove_process_halted(&expected[1]);
        assert!(matches!(
            queue
                .with_next_target::<()>(
                    || Ok(Vec::new()),
                    |_, _, _, _, _| panic!("a dead captured target is not republished"),
                )
                .unwrap(),
            RuntimeLiteralReleaseFanout::DeadTarget
        ));
        assert!(matches!(
            queue
                .with_next_target::<()>(
                    || Ok(Vec::new()),
                    |_, _, _, _, _| panic!("an incomplete accepted receipt is not retried"),
                )
                .unwrap(),
            RuntimeLiteralReleaseFanout::Waiting
        ));
        accepted_receipt.take().unwrap().complete();
        let completed = queue
            .with_next_target::<()>(
                || Ok(Vec::new()),
                |_, _, _, _, _| panic!("a completed source has no target attempt"),
            )
            .unwrap();
        let RuntimeLiteralReleaseFanout::Complete(area) = completed else {
            panic!("all exact target operations completed")
        };
        assert!(area.same_source(&original));
        drop(area);
        table.remove_process_halted(&expected[0]);
        queue.finish_after_runtime_close().unwrap();
    }

    #[test]
    fn dropping_accepted_receipt_does_not_ack_a_live_target() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let target = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let targets = table.try_snapshot_literal_release_targets().unwrap();
        let queue = RuntimeLiteralReleaseQueue::new();
        publish_area(&queue, prepared_area(&table));

        let accepted = queue
            .with_next_target(
                || Ok(targets),
                |captured, _, _, receipt, accept| {
                    assert_eq!(captured.pid(), &target);
                    accept();
                    drop(receipt);
                    RuntimeLiteralReleaseAttempt::Accepted(())
                },
            )
            .unwrap();
        assert!(matches!(accepted, RuntimeLiteralReleaseFanout::Target(())));
        assert!(matches!(
            queue
                .with_next_target::<()>(
                    || Ok(Vec::new()),
                    |_, _, _, _, _| panic!("an accepted target is not invoked twice"),
                )
                .unwrap(),
            RuntimeLiteralReleaseFanout::Waiting
        ));

        table.remove_process_halted(&target);
        let completed = queue
            .with_next_target::<()>(
                || Ok(Vec::new()),
                |_, _, _, _, _| panic!("the exact dead route completes without delivery"),
            )
            .unwrap();
        assert!(matches!(
            completed,
            RuntimeLiteralReleaseFanout::Complete(_)
        ));
        queue.finish_after_runtime_close().unwrap();
    }

    #[test]
    fn an_exact_captured_dead_route_advances_without_delivery() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let target = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let targets = table.try_snapshot_literal_release_targets().unwrap();
        table.remove_process_halted(&target);
        let queue = RuntimeLiteralReleaseQueue::new();
        publish_area(&queue, prepared_area(&table));

        assert!(matches!(
            queue
                .with_next_target::<()>(
                    || Ok(targets),
                    |_, _, _, _, _| panic!("the captured dead cell is not delivered"),
                )
                .unwrap(),
            RuntimeLiteralReleaseFanout::DeadTarget
        ));
        assert!(matches!(
            queue
                .with_next_target::<()>(
                    || Ok(Vec::new()),
                    |_, _, _, _, _| panic!("a dead target is not attempted again"),
                )
                .unwrap(),
            RuntimeLiteralReleaseFanout::Complete(_)
        ));
        queue.finish_after_runtime_close().unwrap();
    }
}
