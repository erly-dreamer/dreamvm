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
