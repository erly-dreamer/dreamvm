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

// OS EOF retains the already terminated driver here without closing it again.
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
            Self::Os(port) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))),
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
                    resource.close_with_reason(&normal_owned_down_reason())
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
    /// Incidents remain in this original result for independent retirement.
    /// OS descriptor work uses the runtime captured when that port opened;
    /// classic backing closes synchronously. No entered runtime is required.
    #[doc(hidden)]
    pub fn finish_close_callbacks(&mut self, reason: &OwnedTerm) -> bool {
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
                resource.close_with_reason(reason)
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
        let captured = closed.finish_close_callbacks(reason);
        (closed, captured)
    }

    /// Withdraw canonical membership and queue the admitted DOWN cohort only.
    /// The returned source must finish callbacks after registry guards end.
    #[doc(hidden)]
    pub fn commit_canonical(self, reason: &OwnedTerm) -> SelectedClosedPort {
        let Self {
            table,
            port,
            owner,
            links: _,
            deliver_closed,
            profile_activity,
            accept_sources,
        } = self;
        let mut closed = table.commit_prepared_port_close(port, owner, reason, accept_sources);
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
