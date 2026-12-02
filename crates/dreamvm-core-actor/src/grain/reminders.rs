//! Arbiter-owned durable reminders and pending storage acknowledgements.

use std::collections::{BTreeSet, HashMap};

use super::storage::{GrainStorageAdapter, ReminderRecord, ReminderSchedule};
use super::types::{GrainEpoch, GrainError, GrainKey, ReminderId, RequestId};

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

/// Due reminder event produced by [`ReminderScheduler::poll_due`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueReminder {
    pub key: GrainKey,
    pub epoch: GrainEpoch,
    pub reminder: ReminderRecord,
    pub due_epoch_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryState {
    Scheduled,
    Dispatching,
    AckPending,
    Acknowledging,
}

#[derive(Debug)]
struct ScheduledEntry {
    key: GrainKey,
    epoch: GrainEpoch,
    record: ReminderRecord,
    delivery: DeliveryState,
}

/// Orders durable reminders by deadline and matches acknowledgements to local deliveries.
#[derive(Default)]
pub struct ReminderScheduler {
    deadlines: BTreeSet<(u64, ReminderId)>,
    entries: HashMap<ReminderId, ScheduledEntry>,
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
        self.deadlines.first().map(|&(due, _)| due)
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
            },
        );
    }

    /// Rearm the matching dispatch when it could not be delivered.
    pub fn retry_dispatch(&mut self, id: ReminderId, due_ms: u64) {
        if let Some(entry) = self.entries.get_mut(&id)
            && entry.delivery == DeliveryState::Dispatching
            && entry.record.schedule.next_due_epoch_ms() == due_ms
        {
            entry.delivery = DeliveryState::Scheduled;
            self.deadlines.insert((due_ms, id));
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
                DeliveryState::Dispatching | DeliveryState::Acknowledging => {
                    unreachable!("in-flight reminder queued")
                }
            };
            list.push(DueReminder {
                key: entry.key.clone(),
                epoch: entry.epoch,
                reminder: entry.record.clone(),
                due_epoch_ms: due_ms,
            });
        }
        (due_list, ack_list)
    }

    /// Acknowledge a delivered reminder turn after commit: deletes `OneShot` reminders or
    /// advances a repeating reminder in storage and locally. A repeating
    /// reminder with no representable next deadline is deleted after delivery.
    pub fn ack_delivery(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> Result<(), GrainError> {
        let Some(existing) = self.entries.get_mut(&reminder_id) else {
            return Err(GrainError::ReminderNotFound(reminder_id));
        };
        if &existing.key != key
            || !matches!(
                existing.delivery,
                DeliveryState::Dispatching | DeliveryState::Acknowledging
            )
        {
            return Err(GrainError::ReminderNotFound(reminder_id));
        }
        let due_ms = existing.record.schedule.next_due_epoch_ms();
        if epoch < existing.epoch {
            if existing.delivery == DeliveryState::Acknowledging {
                existing.delivery = DeliveryState::AckPending;
                self.deadlines.insert((due_ms, reminder_id));
            }
            return Err(super::types::StaleEpoch {
                attempted_epoch: epoch.as_u64(),
                current_epoch: existing.epoch.as_u64(),
            }
            .into());
        }
        let next_due = match existing.record.schedule {
            ReminderSchedule::OneShot { .. } => None,
            ReminderSchedule::Repeating {
                next_due_epoch_ms,
                interval_ms,
            } => next_due_epoch_ms.checked_add(interval_ms.max(1)),
        };

        match store.ack_or_advance_reminder(key, epoch.as_u64(), reminder_id, next_due) {
            Ok(true) => {}
            Ok(false) => {
                self.entries.remove(&reminder_id);
                return Err(GrainError::ReminderNotFound(reminder_id));
            }
            Err(err) => {
                if matches!(err, super::types::StorageError::StaleEpoch(_)) {
                    self.entries.remove(&reminder_id);
                } else {
                    existing.epoch = epoch;
                    existing.delivery = DeliveryState::AckPending;
                    self.deadlines.insert((due_ms, reminder_id));
                }
                return Err(err.into());
            }
        }

        if let Some(new_due) = next_due {
            if let ReminderSchedule::Repeating {
                next_due_epoch_ms, ..
            } = &mut existing.record.schedule
            {
                *next_due_epoch_ms = new_due;
            }
            existing.epoch = epoch;
            existing.delivery = DeliveryState::Scheduled;
            self.deadlines.insert((new_due, reminder_id));
        } else {
            self.entries.remove(&reminder_id);
        }
        Ok(())
    }

    /// Cancel an existing reminder in storage and remove any matching local delivery.
    pub fn cancel(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> Result<bool, GrainError> {
        let existed_in_store =
            store.ack_or_advance_reminder(key, epoch.as_u64(), reminder_id, None)?;
        if let Some(entry) = self.entries.get(&reminder_id)
            && &entry.key == key
            && entry.epoch <= epoch
        {
            self.deadlines
                .remove(&(entry.record.schedule.next_due_epoch_ms(), reminder_id));
            self.entries.remove(&reminder_id);
            return Ok(true);
        }
        Ok(existed_in_store)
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
