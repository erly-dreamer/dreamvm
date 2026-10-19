//! Guarded front-of-queue views over port deliveries, busy suspends, and monitor downs.

use super::*;

/// Borrowing selected view of queued port-monitor DOWN sources.
///
/// Reading the front does not withdraw it. The scheduler first reserves the
/// observer route and destination recipe, then commits exactly that front.
/// Dropping the guard before commit leaves the full queue untouched.
#[doc(hidden)]
pub struct GuardedPortMonitorDowns<'table> {
    pub(super) pending: &'table mut VecDeque<PortMonitorDown>,
}

/// One selected host-owned port delivery awaiting destination publication.
#[doc(hidden)]
#[must_use = "a committed port-delivery source must retire under containment"]
#[allow(
    clippy::large_enum_variant,
    reason = "completed accept work enters its reserved FIFO without a later allocation"
)]
pub(super) enum SelectedPortDeliveryEntry {
    Driver(SelectedPortDelivery),
    AsyncAccept(PreparedClassicAsyncAcceptWork),
    AsyncIo(PendingClassicAsyncIo),
}

impl SelectedPortDeliveryEntry {
    pub(super) fn driver(&self) -> Option<&SelectedPortDelivery> {
        match self {
            Self::Driver(value) => Some(value),
            Self::AsyncAccept(_) | Self::AsyncIo(_) => None,
        }
    }
    pub(super) fn driver_mut(&mut self) -> Option<&mut SelectedPortDelivery> {
        match self {
            Self::Driver(value) => Some(value),
            Self::AsyncAccept(_) | Self::AsyncIo(_) => None,
        }
    }
}

/// One prepared driver message retained by the original Port delivery FIFO.
pub struct SelectedPortDelivery {
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) binary_mode: bool,
    pub(super) owner_linked: bool,
    pub(super) message: PortMessage,
}

impl SelectedPortDelivery {
    /// Borrow the exact destination and host payload before commit.
    #[must_use]
    pub fn parts(&self) -> (&DreamPort, &DreamPid, bool, bool, &PortMessage) {
        (
            &self.port,
            &self.owner,
            self.binary_mode,
            self.owner_linked,
            self.message.delivery_message(),
        )
    }

    /// Observe original read progress without withdrawing its FIFO source.
    #[doc(hidden)]
    pub fn is_read_episode(&self) -> bool {
        matches!(self.message, PortMessage::ReadEpisode(_))
    }

    /// Transfer the earlier original reader observer incident once.
    #[doc(hidden)]
    pub fn take_read_incident(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        match &mut self.message {
            PortMessage::ReadEpisode(episode) => episode.take_incident(),
            _ => None,
        }
    }

    /// Advance only after the current output's destination accepted it.
    #[doc(hidden)]
    pub fn advance_read_episode(&mut self) -> bool {
        if let PortMessage::ReadEpisode(episode) = &mut self.message {
            episode.advance()
        } else {
            false
        }
    }

    /// Retire completed callback sources offloan, then permit original rearm.
    #[doc(hidden)]
    pub fn retire_completed(self) -> std::thread::Result<()> {
        if let PortMessage::ReadEpisode(episode) = self.message {
            episode.retire(true)
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.message)))
        }
    }

    /// Consume the exact source after destination publication is prepared.
    pub fn into_parts(self) -> (DreamPort, DreamPid, bool, bool, PortMessage) {
        (
            self.port,
            self.owner,
            self.binary_mode,
            self.owner_linked,
            self.message,
        )
    }

    /// Retire one committed host delivery after destination publication.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if the retained host source panics
    /// during retirement.
    pub fn retire(self) -> std::thread::Result<()> {
        if let PortMessage::ReadEpisode(episode) = self.message {
            episode.retire(false)
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.message)))
        }
    }
}

/// Borrowing selected view of the table-owned host-delivery FIFO.
///
/// The table moves newly observed driver sources into this durable queue only
/// after reserving their exact capacity. Dropping the guard leaves every
/// uncommitted source in this same queue and order for the next scheduler
/// attempt; it does not try to push host messages back through their receiver.
#[doc(hidden)]
pub struct GuardedPortDeliveries<'table> {
    pub(super) table: &'table mut PortTable,
}

/// One selected busy-port FIFO entry with its immutable delivery set.
///
/// The scheduler freezes OTP-ordered recipients at the first attempt and
/// advances the front's cursor only after each recipient publication. Dropping
/// the guard leaves both source and progress installed for retry.
pub(super) struct SelectedBusyPortSuspend {
    pub(super) source: (DreamPid, DreamPort),
    pub(super) recipients: Option<Vec<DreamPid>>,
    pub(super) delivered: usize,
}

/// Borrowing selected view of rootless busy-port suspend events.
#[doc(hidden)]
pub struct GuardedBusyPortSuspends<'table> {
    pub(super) pending: &'table mut VecDeque<SelectedBusyPortSuspend>,
}

impl GuardedBusyPortSuspends<'_> {
    /// Inspect the exact FIFO front without withdrawing either identity.
    #[must_use]
    pub fn front(&self) -> Option<&(DreamPid, DreamPort)> {
        self.pending.front().map(|front| &front.source)
    }

    /// Whether the front has an immutable recipient snapshot.
    #[must_use]
    pub fn front_recipients_frozen(&self) -> bool {
        self.pending
            .front()
            .is_some_and(|front| front.recipients.is_some())
    }

    /// Freeze the complete ordered recipient set before the first send.
    ///
    /// The caller reserves and fills `recipients` before this mutation. A
    /// retry keeps the same set even if monitor configuration changes later.
    ///
    /// # Panics
    ///
    /// Panics if no FIFO front exists or its recipient set was already frozen.
    pub fn freeze_front_recipients(&mut self, recipients: Vec<DreamPid>) {
        let front = self.pending.front_mut().expect("a busy-port front exists");
        assert!(
            front.recipients.is_none(),
            "busy-port recipients freeze once"
        );
        front.recipients = Some(recipients);
    }

    /// Next recipient whose publication has not completed.
    #[must_use]
    pub fn next_front_recipient(&self) -> Option<&DreamPid> {
        let front = self.pending.front()?;
        front.recipients.as_ref()?.get(front.delivered)
    }

    /// Advance exactly once after the next recipient's publication settles.
    ///
    /// # Panics
    ///
    /// Panics if the front is absent, recipients are not frozen, or every
    /// frozen recipient was already marked delivered.
    pub fn mark_front_recipient_delivered(&mut self) {
        let front = self.pending.front_mut().expect("a busy-port front exists");
        let count = front
            .recipients
            .as_ref()
            .expect("busy-port recipients are frozen")
            .len();
        assert!(front.delivered < count, "a busy-port recipient is pending");
        front.delivered += 1;
    }

    /// Whether every frozen recipient has settled.
    #[must_use]
    pub fn front_complete(&self) -> bool {
        self.pending.front().is_some_and(|front| {
            front
                .recipients
                .as_ref()
                .is_some_and(|recipients| front.delivered == recipients.len())
        })
    }

    /// Commit one front only after every frozen recipient has settled.
    #[must_use]
    pub fn commit_front(&mut self) -> Option<(DreamPid, DreamPort)> {
        if !self.front_complete() {
            return None;
        }
        self.pending.pop_front().map(|front| front.source)
    }

    /// Whether no selected busy-port event remains installed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

impl GuardedPortDeliveries<'_> {
    /// Inspect the exact FIFO front without withdrawing its bytes or identity.
    #[must_use]
    pub fn front(&self) -> Option<&SelectedPortDelivery> {
        self.table
            .pending_port_deliveries
            .front()
            .and_then(SelectedPortDeliveryEntry::driver)
    }

    /// Commit the exact front after its destination publication is prepared.
    #[must_use = "the committed source must retire under containment"]
    pub fn commit_front(&mut self) -> Option<SelectedPortDelivery> {
        self.table.take_selected_port_delivery_front()
    }

    /// Commit one natural-exit front and remove its terminated port.
    ///
    /// Monitor-DOWN capacity is reserved while the exact exit marker remains
    /// installed. The retained table borrow then makes the front pop and port
    /// removal one allocation-free commit.
    ///
    /// # Errors
    ///
    /// Rejects a foreign port identity or refused monitor-DOWN capacity,
    /// leaving the exit front installed for retry.
    ///
    /// # Panics
    ///
    /// Panics if the checked exit front disappears despite the retained
    /// exclusive table borrow, violating the queue invariant.
    pub fn commit_natural_exit_front(
        &mut self,
    ) -> Result<Option<(SelectedPortDelivery, SelectedPortRemoval)>, PortIdentityError> {
        let Some(front) = self.table.selected_port_delivery_front() else {
            return Ok(None);
        };
        if !matches!(
            front.message,
            PortMessage::Exit | PortMessage::DriverExit(_)
        ) {
            return Ok(None);
        }
        let port = front.port.clone();
        let reason = match front.message {
            PortMessage::DriverExit(reason) => {
                OwnedTerm::portable_atom(erly_symbols::Atom::known(reason))
            }
            _ => normal_owned_down_reason(),
        };
        let removal = self.table.remove_port_with_reason(&port, &reason)?;
        let delivery = self
            .table
            .take_selected_port_delivery_front()
            .expect("one prepared natural-exit front remains installed");
        Ok(Some((delivery, removal)))
    }

    /// Whether no staged host-owned delivery remains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.table.pending_port_deliveries.is_empty()
    }
}

impl GuardedPortMonitorDowns<'_> {
    /// Borrow the FIFO front only after its original process death is published.
    #[must_use]
    pub fn publishable_front(&self) -> Option<&PortMonitorDown> {
        self.front().filter(|down| {
            down.owner_exit_receipt
                .as_ref()
                .is_none_or(PortOwnerExitReceipt::downs_released)
        })
    }

    /// Inspect the exact FIFO front without withdrawing its owned reason.
    #[must_use]
    pub fn front(&self) -> Option<&PortMonitorDown> {
        self.pending.front()
    }

    /// Commit the exact front after its destination publication is prepared.
    #[must_use = "the committed source must retire under containment"]
    pub fn commit_front(&mut self) -> Option<PortMonitorDown> {
        self.pending.pop_front()
    }

    /// Whether no pending monitor notification remains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

impl PortTable {
    /// Bind the selected source clock before any port worker is admitted.
    /// The callback returns `None` when runnable-port profiling is disabled.
    #[doc(hidden)]
    pub fn bind_selected_port_profile_timestamp(
        &self,
        source: Arc<
            dyn Fn() -> Option<(u64, dreamvm_trace::message::TraceTimestampSnapshot)> + Send + Sync,
        >,
        cancel: Arc<dyn Fn(u64) + Send + Sync>,
    ) {
        self.profile_activity.bind_timestamp(source);
        self.profile_activity.bind_cancel(cancel);
    }

    /// Borrow the oldest selected OS-port activity edge without withdrawing it.
    #[doc(hidden)]
    pub fn selected_port_profile_front(&self) -> Option<crate::PortProfileEdge> {
        self.profile_activity.front()
    }

    /// Commit delivery of the current selected OS-port activity edge.
    #[doc(hidden)]
    pub fn selected_port_profile_pop(&self) {
        self.profile_activity.pop();
    }

    /// Stage a bounded selected host-delivery cohort and borrow its FIFO.
    ///
    /// Exact destination-queue capacity is reserved while every source still
    /// resides in its port receiver or ram-file reply queue. The method then
    /// withdraws no more than the censused cohort and appends it without
    /// further growth. A concurrent reader arrival remains in its receiver for
    /// the next call. Every withdrawn source then lives in the table's durable
    /// FIFO; dropping the returned guard leaves its uncommitted suffix there in
    /// exact order for retry.
    ///
    /// # Errors
    ///
    /// Returns [`PortIdentityError::Storage`] before withdrawing any new
    /// source when exact stable-FIFO capacity cannot be reserved.
    #[doc(hidden)]
    pub fn guard_port_deliveries(
        &mut self,
    ) -> Result<GuardedPortDeliveries<'_>, PortIdentityError> {
        let os_count = self.ports.values().try_fold(0_usize, |count, port| {
            count.checked_add(port.pending_message_count())
        });
        let ram_count = self
            .ram_files
            .values()
            .try_fold(0_usize, |count, (ram, _, _)| {
                count.checked_add(ram.pending_len())
            });
        let additional = os_count
            .and_then(|count| ram_count.and_then(|ram| count.checked_add(ram)))
            .ok_or(PortIdentityError::Storage)?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_delivery_reservation) {
            return Err(PortIdentityError::Storage);
        }
        self.reserve_pending_port_delivery_capacity(additional)?;

        for (port_id, port) in &mut self.ports {
            let census = port.pending_message_count();
            let mut staged = 0_usize;
            for _ in 0..census {
                let Ok(mut message) = port.messages.try_recv() else {
                    break;
                };
                if let PortMessage::ReadEpisode(episode) = &mut message {
                    episode.bind_accounting(
                        Arc::clone(&port.bytes_in),
                        Arc::clone(&self.io_accounting),
                    );
                }
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.id.clone(),
                        owner: port.owner_pid.clone(),
                        binary_mode: port.binary_mode,
                        owner_linked: self
                            .id_gen
                            .selected_port_linked_to(*port_id, &port.owner_pid),
                        message,
                    }));
                staged += 1;
            }
            subtract_pending_messages(&self.pending_messages, staged);
        }
        for (port_id, (ram, port, owner)) in &mut self.ram_files {
            let mut reply_count = 0;
            let binary_mode = ram.binary_mode;
            for reply in ram.drain_pending() {
                reply_count += 1;
                let bytes = reply.head.len() + reply.binary_tail.as_ref().map_or(0, Vec::len);
                self.io_accounting.record_input(bytes);
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.clone(),
                        owner: owner.clone(),
                        binary_mode,
                        owner_linked: self.id_gen.selected_port_linked_to(*port_id, owner),
                        message: PortMessage::RamReply(reply),
                    }));
            }
            subtract_pending_messages(&self.pending_messages, reply_count);
        }
        Ok(GuardedPortDeliveries { table: self })
    }

    /// Prepare one callback step while its exact raw-read source stays owned.
    ///
    /// Storage refusal leaves both original framing and raw input unchanged.
    /// A missing local seat leaves the source untouched for cancellation.
    #[doc(hidden)]
    pub fn prepare_selected_read_episode(
        &mut self,
        source: &mut SelectedPortDelivery,
    ) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(&source.port)?;
        let Some(port) = self.ports.get_mut(&id) else {
            return Ok(false);
        };
        if port.id != source.port {
            return Ok(false);
        }
        if let PortMessage::ReadEpisode(episode) = &mut source.message {
            episode
                .prepare(&mut port.read_framing)
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(true)
    }

    /// Prepare the original FIFO front without withdrawing it on refusal.
    #[doc(hidden)]
    pub fn prepare_selected_read_episode_front(&mut self) -> Result<bool, PortIdentityError> {
        let Some(front) = self.selected_port_delivery_front() else {
            return Ok(false);
        };
        let id = self.require_local_port(&front.port)?;
        let front = self
            .pending_port_deliveries
            .front_mut()
            .and_then(SelectedPortDeliveryEntry::driver_mut)
            .expect("same original read front");
        let Some(port) = self.ports.get_mut(&id) else {
            return Ok(false);
        };
        if port.id != front.port {
            return Ok(false);
        }
        if let PortMessage::ReadEpisode(episode) = &mut front.message {
            episode
                .prepare(&mut port.read_framing)
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(true)
    }

    /// Stage the existing source census into its canonical FIFO without lending it.
    ///
    /// # Errors
    /// Returns source-preserving capacity refusal before withdrawal.
    #[doc(hidden)]
    pub fn stage_selected_port_deliveries(&mut self) -> Result<(), PortIdentityError> {
        self.guard_port_deliveries().map(|_| ())
    }

    /// Borrow the original FIFO front only for source preparation.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_delivery_front(&self) -> Option<&SelectedPortDelivery> {
        self.pending_port_deliveries
            .front()
            .and_then(SelectedPortDeliveryEntry::driver)
    }

    /// Borrow only the original callback source for admitted progress.
    #[doc(hidden)]
    pub fn selected_port_delivery_front_mut(&mut self) -> Option<&mut SelectedPortDelivery> {
        self.pending_port_deliveries
            .front_mut()
            .and_then(SelectedPortDeliveryEntry::driver_mut)
    }

    /// Withdraw the same front after its destination publication is accepted.
    #[doc(hidden)]
    #[must_use]
    pub fn take_selected_port_delivery_front(&mut self) -> Option<SelectedPortDelivery> {
        self.selected_port_delivery_front()?;
        match self.pending_port_deliveries.pop_front()? {
            SelectedPortDeliveryEntry::Driver(value) => Some(value),
            _ => unreachable!(),
        }
    }

    /// Canonically remove the exact installed natural-exit front.
    /// The result retains all displaced owners and callbacks for offloan finish.
    ///
    /// # Errors
    /// Returns the original identity or capacity refusal without withdrawal.
    ///
    /// # Panics
    /// Panics if a checked original front disappears under the exclusive table.
    #[doc(hidden)]
    pub fn commit_selected_natural_exit_front(
        &mut self,
    ) -> Result<Option<(SelectedPortDelivery, SelectedPortRemoval)>, PortIdentityError> {
        GuardedPortDeliveries { table: self }.commit_natural_exit_front()
    }
}
