//! Arbiter-owned durable reminders and pending storage acknowledgements.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::storage::{GrainStorageAdapter, ReminderRecord, ReminderSchedule};
use super::types::{GrainEpoch, GrainError, GrainKey, ReminderId, RequestId, StorageError};

/// Derive the unique 128-bit deduplication key for one firing occurrence of a durable reminder.
///
/// Repeating reminders reuse the same [`ReminderId`] across firings, so combining
/// `(reminder_id, due_epoch_ms)` ensures redelivering a committed occurrence short-circuits
/// while the next scheduled firing still executes.
#[must_use]
pub fn reminder_occurrence_id(reminder_id: ReminderId, due_epoch_ms: u64) -> RequestId {
    let id = reminder_id.as_u128();
    let seed_a = (id >> 64) as u64;
    let seed_b = id as u64;
    let mut h1 = seed_a ^ 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(due_epoch_ms.wrapping_add(1));
    h1 = (h1 ^ (h1 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 31;
    let mut h2 =
        seed_b ^ 0x94d0_49bb_1331_11eb_u64.wrapping_mul(due_epoch_ms.wrapping_add(0x517c_c1b7));
    h2 = (h2 ^ (h2 >> 27)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h2 ^= h2 >> 31;
    RequestId(((u128::from(h1) << 64) | u128::from(h2)).max(1))
}

/// Names one dispatch of one reminder occurrence. Only the holder of the latest lease can
/// acknowledge or retry the delivery, so a late one cannot consume the next occurrence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReminderLeaseToken {
    /// Activation epoch the reminder was scheduled under when it was dispatched.
    pub scheduled_epoch: GrainEpoch,
    /// Deadline of the dispatched occurrence.
    pub due_epoch_ms: u64,
    /// Number the scheduler gave this dispatch; it never repeats within a scheduler, and
    /// `0` names no dispatch.
    pub dispatch_gen: u64,
}

/// Due reminder event produced by [`ReminderScheduler::poll_due`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueReminder {
    pub key: GrainKey,
    pub reminder: ReminderRecord,
    pub lease: ReminderLeaseToken,
}

/// Claims dropped before [`ReminderScheduler::commit_ack`], which the scheduler picks up at
/// its next poll.
type AbandonedAcks = Arc<Mutex<Vec<AbandonedAck>>>;

#[derive(Debug)]
struct AbandonedAck {
    reminder_id: ReminderId,
    lease: ReminderLeaseToken,
    epoch: GrainEpoch,
}

fn lock_abandoned(acks: &AbandonedAcks) -> MutexGuard<'_, Vec<AbandonedAck>> {
    acks.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A delivery claimed by [`ReminderScheduler::prepare_ack`]. Write it to storage, then settle
/// it with [`ReminderScheduler::commit_ack`]. Dropping it instead, as when the write unwinds,
/// leaves the result unknown: [`ReminderScheduler::poll_due`] hands the acknowledgement out
/// again, and the handler does not rerun.
#[derive(Debug)]
#[must_use = "a dropped acknowledgement has to be written again"]
pub struct PreparedReminderAck {
    key: GrainKey,
    epoch: GrainEpoch,
    reminder_id: ReminderId,
    lease: ReminderLeaseToken,
    next_due_ms: Option<u64>,
    /// Where an unsettled claim goes when dropped; taken once it is settled.
    abandoned: Option<AbandonedAcks>,
}

impl Drop for PreparedReminderAck {
    fn drop(&mut self) {
        if let Some(abandoned) = self.abandoned.take() {
            lock_abandoned(&abandoned).push(AbandonedAck {
                reminder_id: self.reminder_id,
                lease: self.lease,
                epoch: self.epoch,
            });
        }
    }
}

impl PreparedReminderAck {
    /// Acknowledge the claimed occurrence in `store`. Returns `false` when the stored
    /// reminder is gone or at some other occurrence.
    ///
    /// # Errors
    ///
    /// Returns the adapter's error.
    pub fn write(&self, store: &dyn GrainStorageAdapter) -> Result<bool, StorageError> {
        let ack = |expected_due_ms| {
            store.ack_or_advance_reminder(
                &self.key,
                self.epoch.as_u64(),
                self.reminder_id,
                expected_due_ms,
                self.next_due_ms,
            )
        };
        if ack(self.lease.due_epoch_ms)? {
            return Ok(true);
        }
        // An earlier attempt whose result was lost may have advanced the reminder already.
        self.next_due_ms.map_or(Ok(false), ack)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryState {
    Scheduled,
    Dispatching,
    /// The turn committed, and its storage acknowledgement waits for a retry.
    AckPending,
    /// [`ReminderScheduler::poll_due`] handed the acknowledgement out for a retry.
    Acknowledging,
    /// Claimed by [`ReminderScheduler::prepare_ack`] until the claim is settled or dropped.
    AckCommitInFlight,
}

#[derive(Debug)]
struct ScheduledEntry {
    key: GrainKey,
    epoch: GrainEpoch,
    record: ReminderRecord,
    delivery: DeliveryState,
    /// The latest dispatch; `delivery` says whether it is still in flight.
    lease: ReminderLeaseToken,
}

impl ScheduledEntry {
    /// Whether the claim of the dispatch `lease` names is still unsettled.
    fn is_claimed(&self, lease: ReminderLeaseToken) -> bool {
        self.lease == lease && self.delivery == DeliveryState::AckCommitInFlight
    }
}

/// Orders durable reminders by deadline and matches acknowledgements to local deliveries.
#[derive(Default)]
pub struct ReminderScheduler {
    deadlines: BTreeSet<(u64, ReminderId)>,
    entries: HashMap<ReminderId, ScheduledEntry>,
    last_dispatch_gen: u64,
    abandoned: AbandonedAcks,
}

impl ReminderScheduler {
    /// Construct an empty scheduler. Each poll supplies the current time.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of tracked active reminders (including in-flight deliveries awaiting ack).
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.entries.len()
    }

    /// Next dispatch or storage retry deadline.
    #[must_use]
    pub fn peek_next_due_ms(&self) -> Option<u64> {
        let queued = self.deadlines.first().map(|&(due, _)| due);
        let abandoned = lock_abandoned(&self.abandoned)
            .iter()
            .filter(|ack| {
                self.entries
                    .get(&ack.reminder_id)
                    .is_some_and(|entry| entry.is_claimed(ack.lease))
            })
            .map(|ack| ack.lease.due_epoch_ms)
            .min();
        queued.into_iter().chain(abandoned).min()
    }

    /// Queue every abandoned claim for an acknowledgement retry, unless its reminder was
    /// cancelled or replaced since.
    fn requeue_abandoned_acks(&mut self) {
        for ack in lock_abandoned(&self.abandoned).drain(..) {
            if let Some(entry) = self
                .entries
                .get_mut(&ack.reminder_id)
                .filter(|entry| entry.is_claimed(ack.lease))
            {
                entry.epoch = entry.epoch.max(ack.epoch);
                entry.delivery = DeliveryState::AckPending;
                self.deadlines
                    .insert((ack.lease.due_epoch_ms, ack.reminder_id));
            }
        }
    }

    /// Persist `reminder` under `epoch` fencing and schedule it locally.
    pub fn register_and_persist(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: GrainKey,
        epoch: GrainEpoch,
        reminder: ReminderRecord,
    ) -> Result<(), GrainError> {
        store.put_reminder(&key, epoch.as_u64(), &reminder)?;
        self.schedule_local(key, epoch, reminder);
        Ok(())
    }

    /// Schedule a persisted reminder locally, preserving matching in-flight deliveries.
    pub fn schedule_local(&mut self, key: GrainKey, epoch: GrainEpoch, reminder: ReminderRecord) {
        let id = reminder.reminder_id;
        let due_ms = reminder.schedule.next_due_epoch_ms();
        if let Some(entry) = self.entries.get_mut(&id) {
            if entry.key == key && entry.record == reminder {
                entry.epoch = entry.epoch.max(epoch);
                return;
            }
            if epoch < entry.epoch {
                return;
            }
        }
        if let Some(old) = self.entries.remove(&id) {
            self.deadlines
                .remove(&(old.record.schedule.next_due_epoch_ms(), id));
        }
        self.deadlines.insert((due_ms, id));
        self.entries.insert(
            id,
            ScheduledEntry {
                key,
                epoch,
                record: reminder,
                delivery: DeliveryState::Scheduled,
                lease: ReminderLeaseToken::default(),
            },
        );
    }

    /// Rearm the dispatch `lease` names when it could not be delivered, and retire that
    /// lease. An acknowledgement already claimed or waiting for a storage retry stays.
    pub fn retry_dispatch(&mut self, id: ReminderId, lease: ReminderLeaseToken) {
        if let Some(entry) = self.entries.get_mut(&id)
            && entry.delivery == DeliveryState::Dispatching
            && entry.lease == lease
        {
            self.last_dispatch_gen += 1;
            entry.lease.dispatch_gen = self.last_dispatch_gen;
            entry.delivery = DeliveryState::Scheduled;
            self.deadlines.insert((lease.due_epoch_ms, id));
        }
    }

    /// Rehydrate all persisted reminders belonging to shard `shard_idx` after arbiter failover.
    pub fn rehydrate_shard<F>(
        &mut self,
        store: &dyn GrainStorageAdapter,
        shard_idx: usize,
        shard_count: usize,
        mut epoch_for: F,
    ) -> Result<usize, GrainError>
    where
        F: FnMut(&GrainKey) -> GrainEpoch,
    {
        let items = store.list_shard_reminders(shard_idx, shard_count)?;
        let count = items.len();
        for (key, reminder) in items {
            let epoch = epoch_for(&key);
            self.schedule_local(key, epoch, reminder);
        }
        Ok(count)
    }

    /// Return reminders due for dispatch and committed deliveries whose storage
    /// acknowledgement needs a retry.
    pub fn poll_due(&mut self, now_ms: u64) -> (Vec<DueReminder>, Vec<DueReminder>) {
        self.requeue_abandoned_acks();
        let mut due_list = Vec::new();
        let mut ack_list = Vec::new();
        while let Some(&(due_ms, id)) = self.deadlines.first() {
            if due_ms > now_ms {
                break;
            }
            self.deadlines.pop_first();
            let entry = self.entries.get_mut(&id).expect("scheduled reminder");
            debug_assert_eq!(entry.record.schedule.next_due_epoch_ms(), due_ms);
            let list = match entry.delivery {
                DeliveryState::Scheduled => {
                    entry.delivery = DeliveryState::Dispatching;
                    &mut due_list
                }
                DeliveryState::AckPending => {
                    entry.delivery = DeliveryState::Acknowledging;
                    &mut ack_list
                }
                DeliveryState::Dispatching
                | DeliveryState::Acknowledging
                | DeliveryState::AckCommitInFlight => {
                    unreachable!("in-flight reminder queued")
                }
            };
            self.last_dispatch_gen += 1;
            entry.lease = ReminderLeaseToken {
                scheduled_epoch: entry.epoch,
                due_epoch_ms: due_ms,
                dispatch_gen: self.last_dispatch_gen,
            };
            list.push(DueReminder {
                key: entry.key.clone(),
                reminder: entry.record.clone(),
                lease: entry.lease,
            });
        }
        (due_list, ack_list)
    }

    /// Acknowledge a delivered reminder turn after commit: deletes `OneShot` reminders or
    /// advances a repeating reminder in storage and locally. A repeating
    /// reminder with no representable next deadline is deleted after delivery.
    ///
    /// This runs [`Self::prepare_ack`], [`PreparedReminderAck::write`] and
    /// [`Self::commit_ack`] in one step. A caller that must not hold the scheduler during
    /// storage I/O runs them itself.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::ReminderNotFound`] when `lease` is not the reminder's delivery
    /// in flight or the stored occurrence is gone, and the storage error otherwise.
    pub fn ack_delivery(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
        lease: ReminderLeaseToken,
    ) -> Result<(), GrainError> {
        let prepared = self.prepare_ack(key, epoch, reminder_id, lease)?;
        let written = prepared.write(store);
        self.commit_ack(prepared, written)
    }

    /// Claim the delivery `lease` names for a storage acknowledgement under `epoch`. Until
    /// [`Self::commit_ack`] settles the claim, [`Self::retry_dispatch`] leaves it alone.
    /// Dropping the claim unsettled queues an acknowledgement retry.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::ReminderNotFound`] when `lease` is not the reminder's delivery
    /// in flight, and [`GrainError::StaleEpoch`] when a newer activation scheduled it.
    pub fn prepare_ack(
        &mut self,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
        lease: ReminderLeaseToken,
    ) -> Result<PreparedReminderAck, GrainError> {
        let entry = self
            .entries
            .get_mut(&reminder_id)
            .filter(|entry| {
                &entry.key == key
                    && entry.lease == lease
                    && matches!(
                        entry.delivery,
                        DeliveryState::Dispatching | DeliveryState::Acknowledging
                    )
            })
            .ok_or(GrainError::ReminderNotFound(reminder_id))?;
        if epoch < entry.epoch {
            if entry.delivery == DeliveryState::Acknowledging {
                entry.delivery = DeliveryState::AckPending;
                self.deadlines.insert((lease.due_epoch_ms, reminder_id));
            }
            return Err(super::types::StaleEpoch {
                attempted_epoch: epoch.as_u64(),
                current_epoch: entry.epoch.as_u64(),
            }
            .into());
        }
        entry.delivery = DeliveryState::AckCommitInFlight;
        Ok(PreparedReminderAck {
            key: key.clone(),
            epoch,
            reminder_id,
            lease,
            next_due_ms: match entry.record.schedule {
                ReminderSchedule::OneShot { .. } => None,
                ReminderSchedule::Repeating {
                    next_due_epoch_ms,
                    interval_ms,
                } => next_due_epoch_ms.checked_add(interval_ms.max(1)),
            },
            abandoned: Some(Arc::clone(&self.abandoned)),
        })
    }

    /// Settle a claim from [`Self::prepare_ack`] with the result of its storage write. A
    /// reminder cancelled or replaced since then keeps its new local state.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::ReminderNotFound`] when storage no longer held the occurrence,
    /// and the storage error when the write failed. A failed write that is not a fence is
    /// retried from [`Self::poll_due`].
    pub fn commit_ack(
        &mut self,
        mut prepared: PreparedReminderAck,
        written: Result<bool, StorageError>,
    ) -> Result<(), GrainError> {
        prepared.abandoned = None;
        let PreparedReminderAck {
            epoch,
            reminder_id,
            lease,
            next_due_ms,
            ..
        } = prepared;
        let entry = self
            .entries
            .get_mut(&reminder_id)
            .filter(|entry| entry.is_claimed(lease));
        let (rearm, result) = match written {
            Ok(true) => (
                next_due_ms.map(|due| (due, DeliveryState::Scheduled)),
                Ok(()),
            ),
            Ok(false) => (None, Err(GrainError::ReminderNotFound(reminder_id))),
            Err(err @ StorageError::StaleEpoch(_)) => {
                // A newer activation that scheduled the reminder meanwhile still needs it.
                let superseded = entry.as_ref().is_some_and(|entry| entry.epoch > epoch);
                let redeliver = (lease.due_epoch_ms, DeliveryState::Scheduled);
                (superseded.then_some(redeliver), Err(err.into()))
            }
            Err(err) => (
                Some((lease.due_epoch_ms, DeliveryState::AckPending)),
                Err(err.into()),
            ),
        };
        match (entry, rearm) {
            (Some(entry), Some((due_ms, delivery))) => {
                if let ReminderSchedule::Repeating {
                    next_due_epoch_ms, ..
                } = &mut entry.record.schedule
                {
                    *next_due_epoch_ms = due_ms;
                }
                entry.epoch = entry.epoch.max(epoch);
                entry.delivery = delivery;
                self.deadlines.insert((due_ms, reminder_id));
            }
            (Some(_), None) => {
                self.entries.remove(&reminder_id);
            }
            (None, _) => {}
        }
        result
    }

    /// Cancel an existing reminder in storage and remove any matching local delivery.
    pub fn cancel(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> Result<bool, GrainError> {
        let existed_in_store = store.cancel_reminder(key, epoch.as_u64(), reminder_id, None)?;
        Ok(self.commit_cancel(key, epoch, reminder_id) || existed_in_store)
    }

    /// Whether [`Self::commit_cancel`] would find the reminder.
    #[must_use]
    pub fn tracks(&self, key: &GrainKey, epoch: GrainEpoch, reminder_id: ReminderId) -> bool {
        self.entries
            .get(&reminder_id)
            .is_some_and(|entry| &entry.key == key && entry.epoch <= epoch)
    }

    /// Remove the local state of a reminder already cancelled in storage under `epoch`.
    /// Returns whether one was tracked.
    pub fn commit_cancel(
        &mut self,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> bool {
        if !self.tracks(key, epoch, reminder_id) {
            return false;
        }
        if let Some(entry) = self.entries.remove(&reminder_id) {
            self.deadlines
                .remove(&(entry.record.schedule.next_due_epoch_ms(), reminder_id));
        }
        true
    }

    /// Remove the local state of a reminder that an earlier activation cancelled in storage
    /// without hearing that it had. The activation at `epoch` scheduled every stored
    /// reminder again under its own epoch, so one still below that is not stored.
    pub fn forget_cancelled(&mut self, key: &GrainKey, epoch: GrainEpoch, id: ReminderId) {
        if self
            .entries
            .get(&id)
            .is_some_and(|entry| entry.epoch < epoch)
        {
            self.commit_cancel(key, epoch, id);
        }
    }

    /// Snapshot all locally tracked reminder records belonging to `key` (for live handoff transfer).
    #[must_use]
    pub fn reminders_for_key(&self, key: &GrainKey) -> Vec<ReminderRecord> {
        self.entries
            .values()
            .filter(|e| &e.key == key)
            .map(|e| e.record.clone())
            .collect()
    }

    /// Retain only locally scheduled reminders whose key satisfies `keep`, returning how many
    /// were dropped.
    pub fn retain_keys(&mut self, mut keep: impl FnMut(&GrainKey) -> bool) -> usize {
        let to_remove: Vec<(u64, ReminderId)> = self
            .entries
            .iter()
            .filter(|(_, e)| !keep(&e.key))
            .map(|(&id, e)| (e.record.schedule.next_due_epoch_ms(), id))
            .collect();
        let count = to_remove.len();
        for (due, id) in to_remove {
            self.deadlines.remove(&(due, id));
            self.entries.remove(&id);
        }
        count
    }

    /// Remove all locally scheduled reminders belonging to `key` (used when purging a grain).
    pub fn clear_for_key(&mut self, key: &GrainKey) -> usize {
        let to_remove: Vec<(u64, ReminderId)> = self
            .entries
            .iter()
            .filter(|(_, e)| &e.key == key)
            .map(|(&id, e)| (e.record.schedule.next_due_epoch_ms(), id))
            .collect();
        let count = to_remove.len();
        for (due, id) in to_remove {
            self.deadlines.remove(&(due, id));
            self.entries.remove(&id);
        }
        count
    }
}
