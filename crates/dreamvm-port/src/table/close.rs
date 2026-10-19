//! Port close and retirement: prepared close, selected shutdown, driver retirement, and closed-delivery staging.

use super::*;

/// Allocation-complete authority for one destructive port close.
///
/// The table reserves every pending monitor-DOWN slot before this value is
/// returned. Its commit path removes the port and appends the exact monitor
/// cohort without further vector growth.
#[doc(hidden)]
#[must_use = "a prepared port close must commit or retire before table mutation"]
pub struct PreparedPortClose<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) links: Vec<DreamPid>,
    pub(super) deliver_closed: bool,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    pub(super) accept_sources: Vec<ClassicAsyncAcceptState>,
}

/// Committed selected close whose displaced opaque data remains owned.
#[doc(hidden)]
#[must_use = "the displaced port-data source must retire under containment"]
pub struct SelectedClosedPort {
    pub(super) driver_retirement: Option<SelectedPortDriverRetirement>,
    pub(super) live_close_observer: Option<crate::port_id::SelectedPortLiveRetirement>,
    pub(super) deferred_os_port: Option<Port>,
    pub(super) callbacks_pending: bool,
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) port_data: Option<OwnedTerm>,
    pub(super) classic_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    pub(super) close_incident: Option<Box<dyn std::any::Any + Send>>,
    pub(super) observer_incident: Option<Box<dyn std::any::Any + Send>>,
    pub(super) observer_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

/// Original sources retired after one canonical port operation.
/// This carrier has no execution coordinates or resumption authority.
#[doc(hidden)]
#[must_use = "displaced port sources must retire outside table and heap loans"]
pub struct SelectedPortRetirement {
    pub(super) driver_retirement: Option<SelectedPortDriverRetirement>,
    pub(super) closing_name_route: Option<crate::port_id::SelectedPortLiveRetirement>,
    pub(super) port_data: Option<OwnedTerm>,
    pub(super) classic_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    pub(super) close_incident: Option<Box<dyn std::any::Any + Send>>,
    pub(super) observer_incident: Option<Box<dyn std::any::Any + Send>>,
    pub(super) observer_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

// OS EOF retains the reader-terminated driver here; retirement still closes its
// command side so senders parked on a busy port are released.
// Keep the actual owner inline: withdrawal must not allocate a replacement
// box after canonical membership has already been removed.
#[allow(clippy::large_enum_variant)]
pub(super) enum SelectedPortDriverRetirement {
    ClassicAccepts(ClassicPortOperations, Vec<ClassicAsyncAcceptState>),
    ClassicAcceptPreparation(ClassicAcceptPreparation),
    Os(Port),
    Ram(RamFilePort),
    Inet(InetDriverPort, Option<inet_async::ClassicIoWait>),
    Ip(IpTracerPort, String),
    TracerCommandFrame(PreparedTracerFrame),
    RefusedCommandStart(crate::port::SelectedPortWriteStart),
    DormantCommand(crate::port::PreparedSelectedPortWrite),
    AcceptedCommand(SelectedTracePortCommitOutcome),
}

impl SelectedPortDriverRetirement {
    fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::ClassicAcceptPreparation(source) => source.retire(),
            Self::ClassicAccepts(accepts, sources) => {
                let mut first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(accepts.retired_io)
                }))
                .err();
                for operation in accepts.io {
                    PortTable::retain_first_incident(&mut first, operation.retire());
                }
                for source in sources {
                    PortTable::retain_first_incident(
                        &mut first,
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    );
                }
                for operation in accepts.operations {
                    PortTable::retain_first_incident(&mut first, operation.retire());
                }
                first.map_or(Ok(()), Err)
            }
            Self::RefusedCommandStart(source) => source.retire(),
            Self::DormantCommand(source) => source.retire(),
            Self::AcceptedCommand(source) => source.retire(),
            Self::TracerCommandFrame(frame) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(frame)))
            }
            Self::Os(mut port) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                port.close_on_admitting_runtime();
                drop(port);
            })),
            Self::Ram(port) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            }
            Self::Inet(port, future) => {
                let mut first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(future))).err();
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))),
                );
                first.map_or(Ok(()), Err)
            }
            Self::Ip(port, name) => {
                let mut first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))).err();
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(name))),
                );
                first.map_or(Ok(()), Err)
            }
        }
    }
}

impl SelectedPortRetirement {
    pub(super) fn accepted_command(source: SelectedTracePortCommitOutcome) -> Self {
        Self {
            driver_retirement: Some(SelectedPortDriverRetirement::AcceptedCommand(source)),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    pub(super) fn classic_accept_preparation(source: ClassicAcceptPreparation) -> Self {
        Self {
            driver_retirement: Some(SelectedPortDriverRetirement::ClassicAcceptPreparation(
                source,
            )),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    pub(crate) fn write_sources(
        refused: Option<crate::port::SelectedPortWriteStart>,
        activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
        activation: Option<Box<dyn std::any::Any + Send>>,
        wake: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self {
            driver_retirement: refused.map(SelectedPortDriverRetirement::RefusedCommandStart),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: wake,
            observer_incident: activation,
            observer_activity: activity,
        }
    }

    pub(super) fn callback_sources(
        frame: Option<PreparedTracerFrame>,
        activity: Arc<crate::profile_activity::PortActivityToken>,
        activation: Option<Box<dyn std::any::Any + Send>>,
        callback: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self {
            driver_retirement: frame.map(SelectedPortDriverRetirement::TracerCommandFrame),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: callback,
            observer_incident: activation,
            observer_activity: Some(activity),
        }
    }

    /// Borrow the old opaque port-data source for inspection.
    #[must_use]
    pub fn as_ref(&self) -> Option<&OwnedTerm> {
        self.port_data.as_ref()
    }
    /// Whether this carrier owns no displaced source.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.driver_retirement.is_none()
            && self.closing_name_route.is_none()
            && self.port_data.is_none()
            && self.classic_resource.is_none()
            && self.close_incident.is_none()
            && self.observer_incident.is_none()
            && self.observer_activity.is_none()
    }
    /// Whether this carrier owns a displaced source.
    #[must_use]
    pub fn is_some(&self) -> bool {
        !self.is_none()
    }
    /// Retire each source independently after restoring lexical authority.
    ///
    /// # Errors
    /// Returns the first incident after attempting both source retirements.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            driver_retirement,
            closing_name_route,
            port_data,
            classic_resource,
            close_incident,
            observer_incident,
            observer_activity,
        } = self;
        let mut first = observer_incident;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        };
        if let Some(incident) = close_incident {
            retain(Err(incident));
        }
        if let Some(driver) = driver_retirement {
            retain(driver.retire());
        }
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(port_data),
        )));
        if let Some(resource) = classic_resource.as_ref() {
            retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || {
                    resource.finish_output_flush();
                },
            )));
        }
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(classic_resource),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(observer_activity),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(closing_name_route),
        )));
        match first {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

/// Original physical shutdown sources, withdrawn after the trace fence admits.
#[doc(hidden)]
#[must_use = "physical shutdown callbacks and sources must retire after guards"]
pub struct SelectedPortShutdown {
    pub(super) callbacks_pending: bool,
    pub(super) live_close_observer: Option<crate::port_id::SelectedPortLiveRetirement>,
    pub(super) port: DreamPort,
    pub(super) os_port: Option<Port>,
    pub(super) sources: SelectedPortRetirement,
}

impl SelectedPortShutdown {
    /// Finish the original descriptor through its admitting runtime, then
    /// retire every displaced source independently outside registry guards.
    ///
    /// # Errors
    /// Returns the first callback or source retirement incident.
    pub fn finish(mut self) -> std::thread::Result<()> {
        let mut first = self.finish_callbacks().err();
        if let Err(incident) = self.retire() {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Attempt physical callbacks once, retaining every displaced owner.
    ///
    /// # Errors
    /// Returns the first callback incident after attempting every callback.
    pub fn finish_callbacks(&mut self) -> std::thread::Result<()> {
        if !std::mem::take(&mut self.callbacks_pending) {
            return Ok(());
        }
        if let Some(mut observer) = self.live_close_observer.take() {
            self.sources.observer_incident = observer.notify_observer().err();
            self.sources.closing_name_route = Some(observer);
        }
        if let Some(resource) = &self.sources.classic_resource {
            self.sources.close_incident =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let normal = normal_owned_down_reason();
                    resource.close_with_reason(&normal, &normal)
                }))
                .and_then(|result| result)
                .err();
        }
        if let Some(mut port) = self.os_port.take() {
            self.sources.close_incident =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    port.close_on_admitting_runtime()
                }))
                .err();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            {
                if self.sources.close_incident.is_none() {
                    self.sources.close_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        let mut first = self.sources.observer_incident.take();
        if let Some(incident) = self.sources.close_incident.take() {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Retire each original source after physical callbacks and service removal.
    ///
    /// # Errors
    /// Returns the first source retirement incident.
    ///
    /// # Panics
    /// Panics if the original callbacks have not completed.
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            !self.callbacks_pending && self.os_port.is_none() && self.live_close_observer.is_none(),
            "physical shutdown callbacks precede retirement"
        );
        self.sources.retire()
    }

    /// Exact full Port retained from the original table seat.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Whether the original opaque port data remains retained.
    #[must_use]
    pub fn has_port_data(&self) -> bool {
        self.sources.port_data.is_some()
    }
}

impl SelectedClosedPort {
    /// Attempt each accepted close callback once, after registry guards end.
    /// The original cause governs driver flushing while `reason` is the
    /// already selected publication reason. They differ for rewritten kill.
    /// Incidents remain in this original result for independent retirement.
    /// OS descriptor work uses the runtime captured when that port opened;
    /// classic backing closes synchronously. No entered runtime is required.
    #[doc(hidden)]
    pub fn finish_close_callbacks(
        &mut self,
        reason: &OwnedTerm,
        original_reason: &OwnedTerm,
    ) -> bool {
        if !std::mem::take(&mut self.callbacks_pending) {
            return self
                .observer_activity
                .as_ref()
                .is_some_and(|activity| activity.captured_activation());
        }
        let captured = if let Some(activity) = &self.observer_activity {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| activity.activate())) {
                Ok(captured) => captured,
                Err(incident) => {
                    self.observer_incident = Some(incident);
                    activity.captured_activation()
                }
            }
        } else {
            false
        };
        if let Some(observer) = self.live_close_observer.as_mut()
            && let Err(incident) = observer.notify_observer()
        {
            if self.observer_incident.is_none() {
                self.observer_incident = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        if let Some(resource) = &self.classic_resource {
            self.close_incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resource.close_with_reason(reason, original_reason)
            }))
            .and_then(|result| result)
            .err();
        }
        if let Some(mut port) = self.deferred_os_port.take() {
            self.close_incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                port.close_on_admitting_runtime()
            }))
            .err();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            {
                if self.close_incident.is_none() {
                    self.close_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        captured
    }

    /// Transfer the exact Closing route to the original accepted Home header.
    /// The caller must finish exact name cleanup before retiring this token.
    ///
    /// # Panics
    /// Panics if the original accepted close callbacks have not finished.
    #[doc(hidden)]
    pub fn take_closing_name_route(
        &mut self,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        assert!(
            !self.callbacks_pending,
            "original callbacks finish before source handoff"
        );
        self.live_close_observer.take()
    }

    /// Cancel accepted output when this committed close is abandoned.
    /// Normal completion hands the same source back to its original table.
    #[doc(hidden)]
    pub fn stop_classic_flush(&self) {
        if let Some(resource) = &self.classic_resource {
            resource.stop_output_flush();
        }
    }

    /// Return a still-flushing original classic driver to its same table.
    /// The graph is already withdrawn; this seat serves only queries until
    /// the actual accepted output becomes empty. No command authority returns.
    #[doc(hidden)]
    pub fn retain_classic_flush(&mut self, table: &mut PortTable) -> bool {
        assert!(
            !self.callbacks_pending,
            "close callbacks precede flush handoff"
        );
        let Some(resource) = self.classic_resource.as_ref() else {
            return false;
        };
        if !resource.retain_output_flush(&table.data_notify) {
            return false;
        }
        let id = self
            .port
            .local_parts(&table.identity_domain)
            .expect("the closed Port retains its original identity");
        assert!(!table.classic_ports.contains_key(&id));
        table.classic_ports.insert(
            id,
            ClassicPortSeat::Closing {
                port: self.port.clone(),
                resource: self
                    .classic_resource
                    .take()
                    .expect("one original classic source"),
                retirement: self
                    .live_close_observer
                    .take()
                    .expect("the original flush retains its sole Closing token"),
            },
        );
        true
    }

    /// Split committed identities from all sources awaiting retirement.
    ///
    /// # Panics
    /// Panics if the accepted close callbacks have not finished.
    pub fn into_parts(self) -> (DreamPort, DreamPid, SelectedPortRetirement) {
        assert!(
            !self.callbacks_pending && self.deferred_os_port.is_none(),
            "accepted close callbacks finish before source retirement"
        );
        (
            self.port,
            self.owner,
            SelectedPortRetirement {
                driver_retirement: self.driver_retirement,
                closing_name_route: self.live_close_observer,
                port_data: self.port_data,
                classic_resource: self.classic_resource,
                close_incident: self.close_incident,
                observer_incident: self.observer_incident,
                observer_activity: self.observer_activity,
            },
        )
    }

    /// Retire displaced sources outside port-table and process-heap loans.
    ///
    /// # Errors
    /// Returns the first contained source-drop incident after retiring all sources.
    pub fn retire_port_data(self) -> std::thread::Result<()> {
        self.into_parts().2.retire()
    }
}

/// Selected natural-removal result with exact displaced opaque data.
#[doc(hidden)]
#[must_use = "the displaced port-data source must retire under containment"]
pub struct SelectedPortRemoval {
    pub(super) removed: bool,
    pub(super) callbacks_pending: bool,
    pub(super) sources: SelectedPortRetirement,
}

impl SelectedPortRemoval {
    /// Attempt the original observer only after table and registry loans end.
    #[doc(hidden)]
    pub fn finish_callbacks(&mut self) {
        if std::mem::take(&mut self.callbacks_pending)
            && let Some(observer) = self.sources.closing_name_route.as_mut()
            && let Err(incident) = observer.notify_observer()
        {
            self.sources.observer_incident = Some(incident);
        }
    }

    /// Transfer the already observed first incident into the original upper header.
    #[doc(hidden)]
    pub fn take_observer_incident(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.sources.observer_incident.take()
    }

    /// Move the original Closing route after its observer callback is attempted.
    ///
    /// # Panics
    /// Panics if the original callback is still pending.
    #[doc(hidden)]
    pub fn take_closing_name_route(
        &mut self,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        assert!(
            !self.callbacks_pending,
            "natural observer finishes before route handoff"
        );
        self.sources.closing_name_route.take()
    }

    /// Split the verdict from the exact displaced driver and data sources.
    ///
    /// # Panics
    /// Panics if the original observer callback is still pending.
    pub fn into_parts(self) -> (bool, SelectedPortRetirement) {
        assert!(
            !self.callbacks_pending,
            "natural observer finishes before source retirement"
        );
        (self.removed, self.sources)
    }

    /// Finish the observer and retire each original source outside table loans.
    ///
    /// # Errors
    /// Returns the first contained source or observer incident.
    pub fn retire_port_data(mut self) -> std::thread::Result<()> {
        self.finish_callbacks();
        self.sources.retire()
    }
}

/// The original bang-close acknowledgement and its existing FIFO credit.
#[doc(hidden)]
pub struct PreparedPortClosedDelivery {
    delivery: SelectedPortDelivery,
    credit: PendingPortDeliveryCredit,
}

impl PreparedPortClosedDelivery {
    /// Publish this exact retained acknowledgement without queue growth.
    #[doc(hidden)]
    pub fn commit(self, table: &mut PortTable) {
        self.credit.consume(table);
        assert!(table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity());
        table
            .pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::Driver(self.delivery));
    }

    /// Retire the original delivery outside table and trace loans.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let result = self.delivery.retire();
        drop(self.credit);
        result
    }
}

impl PreparedPortClose<'_> {
    /// Borrow the retained table for non-lifecycle trace publication before
    /// this exact close commits. The caller must leave this port live.
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Retain the already admitted bang acknowledgement through a trace callback.
    #[doc(hidden)]
    pub fn defer_closed_delivery(&mut self) -> PreparedPortClosedDelivery {
        assert!(
            self.deliver_closed,
            "only the original bang close owns this acknowledgement"
        );
        let reserved = self
            .table
            .pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        assert!(
            self.table.pending_port_deliveries.len() + reserved
                < self.table.pending_port_deliveries.capacity()
        );
        self.deliver_closed = false;
        PreparedPortClosedDelivery {
            delivery: SelectedPortDelivery {
                port: self.port.clone(),
                owner: self.owner.clone(),
                binary_mode: false,
                owner_linked: false,
                message: PortMessage::Closed,
            },
            credit: PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.table.pending_port_delivery_credits),
                armed: true,
            },
        }
    }

    /// Exact live port selected by this close.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Borrow the complete original link cohort captured before close.
    #[must_use]
    pub fn links(&self) -> &[DreamPid] {
        &self.links
    }

    /// Keep only surviving recipients while the original graph remains
    /// untouched until the complete upper fanout preparation succeeds.
    pub(crate) fn exclude_broken_link(&mut self, subject: &DreamPid) {
        self.links.retain(|pid| pid != subject);
    }

    /// Commit the prequalified broken endpoint immediately before close.
    pub(crate) fn commit_broken_link(&mut self, subject: &DreamPid) {
        let id = self
            .port
            .local_parts(&self.table.identity_domain)
            .expect("a prepared close retains its original Port domain");
        self.table.id_gen.unlink_selected_port(id, subject);
    }

    /// Consume this exact table borrow and close the prepared live port.
    ///
    /// The guard retains the sole mutable table authority between preparation
    /// and commit. No caller can remove the port, add a monitor, or consume the
    /// reserved pending-DOWN capacity while it prepares the owner route.
    #[doc(hidden)]
    pub fn commit(self, reason: &OwnedTerm) -> (SelectedClosedPort, bool) {
        let mut closed = self.commit_canonical(reason);
        let captured = closed.finish_close_callbacks(reason, reason);
        (closed, captured)
    }

    /// Atomically fence selected owner grants before accepting driver exit.
    /// A stale owner or link cohort leaves this preparation unchanged.
    pub(crate) fn commit_driver(
        self,
        reason: &OwnedTerm,
        connected: &DreamPid,
    ) -> Result<SelectedClosedPort, Self> {
        let id = self
            .port
            .local_parts(&self.table.identity_domain)
            .expect("prepared driver close has a local Port");
        if &self.owner != connected
            || !matches!(
                self.table.classic_ports.get(&id),
                Some(ClassicPortSeat::Live { .. })
            )
        {
            return Err(self);
        }
        let generator = self.table.id_gen.clone();
        let Some(retirement) =
            generator.withdraw_driver_port(id, &self.port, &self.links, connected, || {
                self.table
                    .owner_snapshot(&self.port)
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(connected)
            })
        else {
            return Err(self);
        };
        Ok(self.commit_with_retirement(reason, Some(retirement)))
    }

    /// Withdraw canonical membership and queue the admitted DOWN cohort only.
    /// The returned source must finish callbacks after registry guards end.
    #[doc(hidden)]
    pub fn commit_canonical(self, reason: &OwnedTerm) -> SelectedClosedPort {
        self.commit_with_retirement(reason, None)
    }

    fn commit_with_retirement(
        self,
        reason: &OwnedTerm,
        retirement: Option<crate::port_id::SelectedPortLiveRetirement>,
    ) -> SelectedClosedPort {
        let Self {
            table,
            port,
            owner,
            links: _,
            deliver_closed,
            profile_activity,
            accept_sources,
        } = self;
        let mut closed =
            table.commit_prepared_port_close(port, owner, reason, accept_sources, retirement);
        closed.observer_activity = Some(profile_activity);
        closed.callbacks_pending = true;
        if deliver_closed {
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port: closed.port.clone(),
                    owner: closed.owner.clone(),
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Closed,
                }));
        }
        closed
    }
}

impl PortTable {
    /// Panic after the next prepared OS port arms descriptor closure.
    #[cfg(test)]
    pub(super) fn fail_next_shutdown_port_close_for_test(&mut self) {
        self.fail_next_shutdown_port_close = true;
    }

    /// Withdraw one actually drained Closing source for off-loan retirement.
    /// Every final debit or clear wakes this same original Home; unrelated
    /// operations remain eligible while another driver's output is pending.
    #[doc(hidden)]
    pub fn take_completed_classic_flush(&mut self) -> Option<SelectedPortRetirement> {
        let id = self
            .classic_ports
            .iter()
            .find_map(|(id, seat)| match seat {
                ClassicPortSeat::Closing { resource, .. } if !resource.output_flush_pending() => {
                    Some(*id)
                }
                _ => None,
            })?;
        let Some(ClassicPortSeat::Closing {
            resource,
            retirement,
            ..
        }) = self.classic_ports.remove(&id)
        else {
            unreachable!("the completed flush retains its original seat");
        };
        Some(SelectedPortRetirement {
            driver_retirement: None,
            closing_name_route: Some(retirement),
            port_data: None,
            classic_resource: Some(resource),
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        })
    }

    /// Validate one selected live port and reserve its complete monitor-DOWN
    /// cohort before any destructive close mutation.
    ///
    /// A dead local port returns `Ok(None)`. Reservation failure leaves the
    /// live port, owner link, monitor set, and pending-DOWN queue unchanged.
    #[doc(hidden)]
    pub fn prepare_port_close(
        &mut self,
        port: &DreamPort,
    ) -> Result<Option<PreparedPortClose<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        let owner = if let Some(port) = self.ports.get(&id) {
            port.owner_pid.clone()
        } else if let Some((_ram, _port, owner)) = self.ram_files.get(&id) {
            owner.clone()
        } else if let Some((_driver, _port, owner, ..)) = self.inet_drivers.get(&id) {
            owner.clone()
        } else if let Some((_tracer, _port, owner, _name)) = self.ip_tracers.get(&id) {
            owner.clone()
        } else if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) {
            let Some(owner) = resource.owner() else {
                return Ok(None);
            };
            owner
        } else {
            return Ok(None);
        };
        let accept_sources = self.prepare_classic_accept_close_sources(id)?;
        let links = self.id_gen.selected_port_links(id)?;
        let down_count = self.monitored_by.get(&id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), self.selected_profile_workers_for_port(id))
            .map_err(|()| PortIdentityError::Storage)?;
        Ok(Some(PreparedPortClose {
            table: self,
            port: port.clone(),
            owner,
            links,
            deliver_closed: false,
            profile_activity,
            accept_sources,
        }))
    }

    /// Prepare a bang-op close and its owner acknowledgement before removal.
    #[doc(hidden)]
    pub fn prepare_port_bang_close(
        &mut self,
        port: &DreamPort,
        connected: &DreamPid,
    ) -> Result<Option<PreparedPortClose<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        self.require_local_pid(connected)?;
        let Some(owner) = self.owner_snapshot(port)? else {
            return Ok(None);
        };
        if &owner != connected {
            return Ok(None);
        }
        let accept_sources = self.prepare_classic_accept_close_sources(id)?;
        let links = self.id_gen.selected_port_links(id)?;
        let down_count = self.monitored_by.get(&id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        self.reserve_pending_port_delivery_capacity(1)?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), self.selected_profile_workers_for_port(id))
            .map_err(|()| PortIdentityError::Storage)?;
        Ok(Some(PreparedPortClose {
            table: self,
            port: port.clone(),
            owner,
            links,
            deliver_closed: true,
            profile_activity,
            accept_sources,
        }))
    }

    /// Close one selected port while preserving its displaced data source.
    ///
    /// The caller retires `SelectedClosedPort::into_parts().2` only after the
    /// port-table borrow and every destination publication authority have been
    /// restored. OS descriptor work uses its original admitting runtime, which
    /// must remain alive through scheduler teardown; no runtime enter guard is
    /// required on this thread.
    #[doc(hidden)]
    pub fn close_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<Option<SelectedClosedPort>, PortIdentityError> {
        self.close_port_with_owned_reason(port, &normal_owned_down_reason())
    }

    /// Close a selected port while retaining one immutable monitor reason.
    ///
    /// Every monitor receives a clone of the same immutable owner. No term is
    /// rebuilt or detached after the exiting process retires.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn close_port_with_owned_reason(
        &mut self,
        port: &DreamPort,
        reason: &OwnedTerm,
    ) -> Result<Option<SelectedClosedPort>, PortIdentityError> {
        let Some(prepared) = self.prepare_port_close(port)? else {
            return Ok(None);
        };
        Ok(Some(prepared.commit(reason).0))
    }

    /// Consume one selected allocation-complete close authority.
    ///
    /// The selected preparation and commit run synchronously under the sole
    /// mutable port table. The live entry therefore cannot change between
    /// them, and every monitor-DOWN append fits the capacity reserved by the
    /// preparation.
    #[doc(hidden)]
    fn commit_prepared_port_close(
        &mut self,
        port_identity: DreamPort,
        prepared_owner: DreamPid,
        reason: &OwnedTerm,
        mut accept_sources: Vec<ClassicAsyncAcceptState>,
        retirement: Option<crate::port_id::SelectedPortLiveRetirement>,
    ) -> SelectedClosedPort {
        let port_id = self
            .require_local_port(&port_identity)
            .expect("a prepared selected close retains one local port");
        let port_data = self.port_data.remove(&port_id);
        if matches!(
            self.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Live { .. })
        ) {
            let Some(ClassicPortSeat::Live {
                port,
                resource,
                accepts,
            }) = self.classic_ports.remove(&port_id)
            else {
                unreachable!("selected classic close retains a live seat");
            };
            let driver_retirement = accepts.map(|mut accepts| {
                self.installed_classic_accepts -= accepts.operations.len();
                self.close_classic_accept_operations(&port, &mut accepts, &mut accept_sources);
                SelectedPortDriverRetirement::ClassicAccepts(accepts, accept_sources)
            });
            let live_close_observer = if let Some(retirement) = retirement {
                self.drain_monitors_with_retirement(port_id, &port, reason, Some(retirement))
            } else {
                self.drain_monitors_to_downs_canonical(port_id, &port, reason)
            };
            let close_incident = None;
            return SelectedClosedPort {
                driver_retirement,
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port,
                owner: prepared_owner,
                port_data,
                classic_resource: Some(resource),
                close_incident,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((ram, id, owner)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Ram(ram)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((driver, id, owner, operation)) = self.inet_drivers.remove(&port_id) {
            let retired_future = self.close_linked_async_io(operation);
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Inet(driver, retired_future)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((tracer, id, owner, name)) = self.ip_tracers.remove(&port_id) {
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Ip(tracer, name)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        let port = self
            .ports
            .remove(&port_id)
            .expect("a prepared selected close retains one live port");
        subtract_pending_messages(&self.pending_messages, port.pending_message_count());
        let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &port.id, reason);
        debug_assert_eq!(port.owner_pid, prepared_owner);
        SelectedClosedPort {
            driver_retirement: None,
            live_close_observer,
            port: port.id.clone(),
            owner: port.owner_pid.clone(),
            deferred_os_port: Some(port),
            callbacks_pending: false,
            port_data,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    /// Exercise physical component shutdown without a result or DOWN cohort.
    /// Production callers preadmit trace retirement around each original seat.
    #[cfg(test)]
    pub(super) fn shutdown_close_ports_for_owner(
        &mut self,
        owner: &DreamPid,
        mut retire: impl FnMut(SelectedPortShutdown),
    ) -> Result<Option<Box<dyn std::any::Any + Send>>, PortIdentityError> {
        self.require_local_pid(owner)?;
        let mut incident = None;
        while let Some(port) = self.shutdown_next_port(Some(owner))? {
            let closed = self.shutdown_take_port(&port)?;
            #[cfg(any(test, feature = "fault-inject"))]
            if std::mem::take(&mut self.fail_next_shutdown_port_close) {
                Self::retain_first_incident(
                    &mut incident,
                    std::panic::catch_unwind(|| {
                        panic!("injected selected shutdown post-close failure")
                    }),
                );
            }
            Self::retain_first_incident(
                &mut incident,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| retire(closed))),
            );
        }
        Ok(incident)
    }

    /// Borrow the next actual shutdown seat without changing it or opening a
    /// resource locator. None selects the complete original local table.
    ///
    /// # Errors
    /// Returns a foreign owner refusal before observing any seat.
    #[doc(hidden)]
    pub fn shutdown_next_port(
        &self,
        owner: Option<&DreamPid>,
    ) -> Result<Option<DreamPort>, PortIdentityError> {
        if let Some(owner) = owner {
            self.require_local_pid(owner)?;
        }
        let matches = |actual: &DreamPid| owner.is_none_or(|owner| owner == actual);
        if let Some(port) = self.ports.values().find(|port| matches(&port.owner_pid)) {
            return Ok(Some(port.id.clone()));
        }
        if let Some((_, port, ..)) = self
            .ram_files
            .values()
            .find(|(_, _, actual, ..)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        if let Some((_, port, ..)) = self
            .inet_drivers
            .values()
            .find(|(_, _, actual, ..)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        if let Some((_, port, _, _)) = self
            .ip_tracers
            .values()
            .find(|(_, _, actual, _)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        Ok(self.classic_ports.values().find_map(|seat| match seat {
            ClassicPortSeat::Live { port, resource, .. }
                if owner.is_none_or(|owner| resource.owner().as_ref() == Some(owner)) =>
            {
                Some(port.clone())
            }
            _ => None,
        }))
    }

    /// Withdraw the exact original shutdown seat and its Live row without
    /// observer callbacks, resource closure or DOWN publication. Pending accept
    /// source retirement storage is admitted before canonical withdrawal.
    /// The caller retains its trace guard from preadmission through withdrawal.
    ///
    /// # Errors
    /// Returns identity refusal before removal.
    ///
    /// # Panics
    /// Panics if the caller did not retain the same actual table seat.
    #[doc(hidden)]
    pub fn shutdown_take_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<SelectedPortShutdown, PortIdentityError> {
        let key = self.require_local_port(port)?;
        let mut accept_sources = self.prepare_classic_accept_close_sources(key)?;
        let mut closed = SelectedPortShutdown {
            callbacks_pending: true,
            live_close_observer: None,
            port: port.clone(),
            os_port: None,
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            },
        };
        if let Some(actual) = self.ports.get(&key) {
            assert_eq!(&actual.id, port, "shutdown retains the exact full Port");
            let actual = self.ports.remove(&key).expect("same original OS seat");
            subtract_pending_messages(&self.pending_messages, actual.pending_message_count());
            closed.os_port = Some(actual);
        } else if let Some((_, actual, _)) = self.ram_files.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (ram, _, _) = self.ram_files.remove(&key).expect("same original RAM seat");
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            closed.sources.driver_retirement = Some(SelectedPortDriverRetirement::Ram(ram));
        } else if let Some((_, actual, ..)) = self.inet_drivers.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (driver, _, _, operation) = self
                .inet_drivers
                .remove(&key)
                .expect("same original inet seat");
            let retired_future = self.close_linked_async_io(operation);
            closed.sources.driver_retirement =
                Some(SelectedPortDriverRetirement::Inet(driver, retired_future));
        } else if let Some((_, actual, _, _)) = self.ip_tracers.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (tracer, _, _, name) = self.ip_tracers.remove(&key).expect("same original IP seat");
            closed.sources.driver_retirement = Some(SelectedPortDriverRetirement::Ip(tracer, name));
        } else {
            let Some(ClassicPortSeat::Live { port: actual, .. }) = self.classic_ports.get(&key)
            else {
                panic!("shutdown retains the same original Live seat");
            };
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let Some(ClassicPortSeat::Live {
                resource, accepts, ..
            }) = self.classic_ports.remove(&key)
            else {
                unreachable!("same original classic seat");
            };
            closed.sources.driver_retirement = accepts.map(|mut accepts| {
                self.installed_classic_accepts -= accepts.operations.len();
                self.close_classic_accept_operations(port, &mut accepts, &mut accept_sources);
                SelectedPortDriverRetirement::ClassicAccepts(accepts, accept_sources)
            });
            closed.sources.classic_resource = Some(resource);
        }
        closed.sources.port_data = self.port_data.remove(&key);
        self.monitored_by.remove(&key);
        closed.live_close_observer = self.id_gen.withdraw_selected_port(key);
        Ok(closed)
    }

    /// Remove one naturally terminated selected port without dropping its
    /// opaque data source under table authority.
    ///
    /// Monitor-DOWN capacity is reserved before any mutation. The caller must
    /// retire the returned data owner under containment after restoring every
    /// scheduler publication authority.
    #[doc(hidden)]
    pub fn remove_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<SelectedPortRemoval, PortIdentityError> {
        self.remove_port_with_reason(port, &normal_owned_down_reason())
    }

    pub(super) fn remove_port_with_reason(
        &mut self,
        port: &DreamPort,
        reason: &OwnedTerm,
    ) -> Result<SelectedPortRemoval, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        let mut removal = SelectedPortRemoval {
            removed: false,
            callbacks_pending: false,
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            },
        };
        if matches!(
            self.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Pending { .. })
        ) {
            return Ok(removal);
        }
        let down_count = self.monitored_by.get(&port_id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        removal.sources.port_data = self.port_data.remove(&port_id);
        let driver = if let Some(port) = self.ports.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, port.pending_message_count());
            Some(SelectedPortDriverRetirement::Os(port))
        } else if let Some((ram, _, _)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            Some(SelectedPortDriverRetirement::Ram(ram))
        } else if let Some((driver, _, _, operation)) = self.inet_drivers.remove(&port_id) {
            let retired_future = self.close_linked_async_io(operation);
            Some(SelectedPortDriverRetirement::Inet(driver, retired_future))
        } else if let Some((tracer, _, _, name)) = self.ip_tracers.remove(&port_id) {
            Some(SelectedPortDriverRetirement::Ip(tracer, name))
        } else {
            None
        };
        if let Some(driver) = driver {
            removal.sources.driver_retirement = Some(driver);
            removal.sources.closing_name_route =
                self.drain_monitors_to_downs_canonical(port_id, port, reason);
            removal.callbacks_pending = true;
            removal.removed = true;
        }
        Ok(removal)
    }
}
