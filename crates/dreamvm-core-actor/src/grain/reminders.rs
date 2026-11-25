//! Arbiter-owned durable reminders (`ReminderId`) scheduled on [`crate::LocalTimerWheel`].

use core::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::storage::{GrainStorageAdapter, ReminderRecord, ReminderSchedule};
use super::types::{GrainEpoch, GrainError, GrainKey, ReminderId};
use crate::{LocalTimerWheel, RawWord, TimerToken};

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
    wheel_token: TimerToken,
    delivery: DeliveryState,
}

/// Manages durable `ReminderId`-keyed timers backed by [`crate::LocalTimerWheel`] and storage fencing.
pub struct ReminderScheduler {
    wheel: LocalTimerWheel,
    heap: BinaryHeap<Reverse<(u64, ReminderId)>>,
    entries: HashMap<ReminderId, ScheduledEntry>,
    next_slot_id: u64,
}

impl ReminderScheduler {
    /// Construct a scheduler anchored at `now_ms`.
    #[must_use]
    pub fn new(now_ms: u64) -> Self {
        Self {
            wheel: LocalTimerWheel::new(now_ms),
            heap: BinaryHeap::new(),
            entries: HashMap::new(),
            next_slot_id: 1,
        }
    }

    /// Number of tracked active reminders (including in-flight deliveries awaiting ack).
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.entries.len()
    }

    /// Next scheduled due timestamp across all non-in-flight reminders.
    #[must_use]
    pub fn peek_next_due_ms(&self) -> Option<u64> {
        self.heap
            .iter()
            .filter(|Reverse((due, id))| {
                self.entries.get(id).is_some_and(|entry| {
                    entry.record.schedule.next_due_epoch_ms() == *due
                        && matches!(
                            entry.delivery,
                            DeliveryState::Scheduled | DeliveryState::AckPending
                        )
                })
            })
            .map(|Reverse((due, _))| *due)
            .min()
    }

    /// Persist `reminder` under `epoch` fencing and arm it on [`LocalTimerWheel`].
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
            self.wheel.cancel(old.wheel_token);
        }
        let slot_id = self.next_slot_id;
        self.next_slot_id = self.next_slot_id.saturating_add(1);
        let wheel_token = self.wheel.schedule_at(due_ms, slot_id);
        self.heap.push(Reverse((due_ms, id)));
        self.entries.insert(
            id,
            ScheduledEntry {
                key,
                epoch,
                record: reminder,
                wheel_token,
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
            self.heap.push(Reverse((due_ms, id)));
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

    /// Advance the timer wheel to `now_ms`. Return due reminders for dispatch
    /// and committed deliveries whose storage acknowledgement needs a retry.
    pub fn poll_due(&mut self, now_ms: u64) -> (Vec<DueReminder>, Vec<DueReminder>) {
        let mut wheel_expired: Vec<RawWord> = Vec::new();
        self.wheel.advance_to(now_ms, &mut wheel_expired);

        let mut due_list = Vec::new();
        let mut ack_list = Vec::new();
        while let Some(Reverse((due_ms, id))) = self.heap.peek().copied() {
            if due_ms > now_ms {
                break;
            }
            self.heap.pop();
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            let current_due = entry.record.schedule.next_due_epoch_ms();
            if current_due != due_ms {
                continue;
            }
            let list = match entry.delivery {
                DeliveryState::Scheduled => {
                    self.wheel.cancel(entry.wheel_token);
                    entry.delivery = DeliveryState::Dispatching;
                    &mut due_list
                }
                DeliveryState::AckPending => {
                    entry.delivery = DeliveryState::Acknowledging;
                    &mut ack_list
                }
                DeliveryState::Dispatching | DeliveryState::Acknowledging => continue,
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
    /// advances `Repeating` reminders to `next_due_epoch_ms + interval_ms` in storage and locally.
    pub fn ack_delivery(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> Result<(), GrainError> {
        let Some(existing) = self
            .entries
            .get_mut(&reminder_id)
            .filter(|entry| &entry.key == key)
        else {
            return Err(GrainError::ReminderNotFound(reminder_id));
        };
        let due_ms = existing.record.schedule.next_due_epoch_ms();
        if epoch < existing.epoch {
            if existing.delivery == DeliveryState::Acknowledging {
                existing.delivery = DeliveryState::AckPending;
                self.heap.push(Reverse((due_ms, reminder_id)));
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
            } => Some(next_due_epoch_ms.saturating_add(interval_ms.max(1))),
        };

        match store.ack_or_advance_reminder(key, epoch.as_u64(), reminder_id, next_due) {
            Ok(_) => {}
            Err(err) => {
                if matches!(err, super::types::StorageError::StaleEpoch(_)) {
                    self.wheel.cancel(existing.wheel_token);
                    self.entries.remove(&reminder_id);
                } else {
                    existing.epoch = epoch;
                    if existing.delivery != DeliveryState::AckPending {
                        existing.delivery = DeliveryState::AckPending;
                        self.heap.push(Reverse((due_ms, reminder_id)));
                    }
                }
                return Err(err.into());
            }
        }

        self.wheel.cancel(existing.wheel_token);
        if let Some(new_due) = next_due {
            if let ReminderSchedule::Repeating {
                next_due_epoch_ms, ..
            } = &mut existing.record.schedule
            {
                *next_due_epoch_ms = new_due;
            }
            existing.epoch = epoch;
            existing.delivery = DeliveryState::Scheduled;
            let slot_id = self.next_slot_id;
            self.next_slot_id = self.next_slot_id.saturating_add(1);
            existing.wheel_token = self.wheel.schedule_at(new_due, slot_id);
            self.heap.push(Reverse((new_due, reminder_id)));
        } else {
            self.entries.remove(&reminder_id);
        }
        Ok(())
    }

    /// Cancel an existing reminder in storage and on the local wheel.
    pub fn cancel(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        reminder_id: ReminderId,
    ) -> Result<bool, GrainError> {
        let existed_in_store =
            store.ack_or_advance_reminder(key, epoch.as_u64(), reminder_id, None)?;
        if let Some(removed) = self.entries.remove(&reminder_id) {
            self.wheel.cancel(removed.wheel_token);
            return Ok(true);
        }
        Ok(existed_in_store)
    }
}
