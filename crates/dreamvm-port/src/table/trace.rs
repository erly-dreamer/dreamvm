//! Selected IP trace reservation and batched trace-port commits staged against a live `PortTable`.

use super::*;

/// One selected encoded trace reserved against a live IP tracer.
#[doc(hidden)]
#[must_use = "a prepared IP trace must commit or retire"]
pub struct PreparedSelectedIpTrace<'table> {
    pub(super) tracer: &'table mut IpTracerPort,
    pub(super) frame: crate::ip_tracer::PreparedEncodedIpTrace,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedSelectedIpTrace<'_> {
    /// Publish the complete ETF frame or OTP drop notice without allocation.
    pub fn commit(self) -> bool {
        let _ = self.profile_activity.activate();
        self.frame.commit(self.tracer)
    }
}

/// One fully admitted ordered IP trace fanout. It retains no port-table borrow,
/// so the caller can prepare a send payload before committing the frozen trace
/// batch under that same scheduler owner. No queue changes until commit.
#[doc(hidden)]
#[must_use = "a prepared IP trace batch must commit or retire"]
pub struct PreparedSelectedIpTraceBatch {
    // Built in reverse by popping input; commit restores source order.
    pub(super) entries: Vec<PreparedSelectedIpTraceBatchEntry>,
}

/// The only port-table capability lent while a prepared command is pending.
/// It publishes admitted trace batches without exposing driver replacement,
/// file mutation, or new command preparation.
#[doc(hidden)]
pub struct SelectedTracePortCommit<'table> {
    pub(super) table: &'table mut PortTable,
}

/// One completely admitted ordered trace fanout to local OS, RAM, and IP ports.
/// It owns each ETF source until commit and holds no port-table borrow.
#[doc(hidden)]
#[must_use = "a prepared trace port batch must commit or retire"]
pub struct PreparedSelectedTracePortBatch {
    // Built in reverse by popping input; commit restores source order.
    pub(super) entries: Vec<PreparedSelectedTracePortBatchEntry>,
}

pub(crate) enum PreparedSelectedTracePortBatchEntry {
    Skipped(DreamPort, Vec<u8>),
    InetUnconnected(DreamPort, u64, Vec<u8>),
    Ip(
        DreamPort,
        u64,
        crate::ip_tracer::PreparedEncodedIpTrace,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
    Ram(
        DreamPort,
        u64,
        Vec<u8>,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
    Os(DreamPort, u64, crate::port::PreparedSelectedTraceOsWrite),
    File(
        DreamPort,
        u64,
        Vec<u8>,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
}

impl PreparedSelectedTracePortBatchEntry {
    fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Os(_, _, write) => write.retire(),
            Self::Ip(_, _, frame, activity) => {
                drop(frame);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            }
            Self::Ram(_, _, payload, activity) | Self::File(_, _, payload, activity) => {
                drop(payload);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            }
            Self::Skipped(_, payload) | Self::InetUnconnected(_, _, payload) => {
                drop(payload);
                Ok(())
            }
        }
    }

    pub(super) fn into_source(self) -> (DreamPort, Vec<u8>) {
        match self {
            Self::Skipped(port, payload) | Self::InetUnconnected(port, _, payload) => {
                (port, payload)
            }
            Self::Ram(port, _, payload, _) | Self::File(port, _, payload, _) => (port, payload),
            Self::Ip(port, _, frame, _) => (port, frame.into_payload()),
            Self::Os(port, _, write) => (port, write.into_payload()),
        }
    }
}

/// Refusal before any destination has seen a selected trace Port event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedTracePortBatchError {
    Identity(PortIdentityError),
    InvalidPayload,
    Storage,
}

/// Actual trace driver publication and independently retained observer incidents.
/// The caller retires the original refused OS write and incidents after its loan.
#[doc(hidden)]
pub struct SelectedTracePortCommitOutcome {
    pub delivered: bool,
    pub incidents: [Option<Box<dyn core::any::Any + Send>>; 2],
    pub(crate) refused: Option<(crate::port::SelectedPortWriteTurn, Vec<u8>)>,
    pub(crate) activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
    pub(crate) uncommitted: Option<PreparedSelectedTracePortBatchEntry>,
}

impl SelectedTracePortCommitOutcome {
    fn complete(delivered: bool, incident: Option<Box<dyn core::any::Any + Send>>) -> Self {
        Self {
            delivered,
            incidents: [incident, None],
            refused: None,
            activity: None,
            uncommitted: None,
        }
    }

    fn uncommitted(entry: PreparedSelectedTracePortBatchEntry) -> Self {
        let mut outcome = Self::complete(false, None);
        outcome.uncommitted = Some(entry);
        outcome
    }

    /// Retire the exact refused driver source and both incidents independently.
    /// Returns the first original incident after every source has retired.
    ///
    /// # Errors
    /// Returns the first observer, queue wake, or source retirement incident.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.incidents[0]
            .take()
            .or_else(|| self.incidents[1].take());
        let refused = self.refused.take().and_then(|(turn, payload)| {
            let first = turn.retire().err();
            drop(payload);
            first
        });
        let uncommitted = self
            .uncommitted
            .take()
            .and_then(|entry| entry.retire().err());
        let activity =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.activity.take())))
                .err();
        for incident in [self.incidents[1].take(), refused, activity, uncommitted]
            .into_iter()
            .flatten()
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl PreparedSelectedTracePortBatch {
    /// Withdraw the original next route after the built-in tracer discards it.
    /// Its unused credit and payload must retire outside the table loan.
    ///
    /// # Panics
    /// Panics when no original route remains.
    pub fn discard_next_trace(&mut self) -> SelectedTracePortCommitOutcome {
        SelectedTracePortCommitOutcome::uncommitted(
            self.entries
                .pop()
                .expect("one original trace route remains"),
        )
    }

    /// Complete the original frame's clock using capacity admitted before the effect.
    /// A packet-limit refusal returns that same unused route for offloan retirement.
    ///
    /// # Errors
    /// Returns the original route when its actual generated timestamp exceeds its packet limit.
    ///
    /// # Panics
    /// Panics if no original route remains, or its clock capacity was not admitted.
    #[allow(
        clippy::result_large_err,
        reason = "clock refusal retains the original admitted driver token for offloan retirement"
    )]
    pub fn complete_next_trace_suffix(
        &mut self,
        original_len: usize,
        suffix: &[u8],
    ) -> Result<(), SelectedTracePortCommitOutcome> {
        let entry = self
            .entries
            .last_mut()
            .expect("one original trace route remains");
        let completed = match entry {
            PreparedSelectedTracePortBatchEntry::Os(_, _, write) => {
                write.complete_trace_suffix(original_len, suffix)
            }
            PreparedSelectedTracePortBatchEntry::Ip(_, _, frame, _) => {
                frame.complete_trace_suffix(original_len, suffix)
            }
            PreparedSelectedTracePortBatchEntry::Ram(_, _, payload, _)
            | PreparedSelectedTracePortBatchEntry::File(_, _, payload, _)
            | PreparedSelectedTracePortBatchEntry::Skipped(_, payload)
            | PreparedSelectedTracePortBatchEntry::InetUnconnected(_, _, payload) => {
                let prefix = payload.len() - original_len;
                assert!(
                    prefix + suffix.len() <= payload.capacity(),
                    "clock capacity precedes the effect"
                );
                payload.truncate(prefix);
                payload.extend_from_slice(suffix);
                true
            }
        };
        if completed {
            Ok(())
        } else {
            Err(SelectedTracePortCommitOutcome::uncommitted(
                self.entries.pop().expect("original route"),
            ))
        }
    }

    /// Whether every original frame has consumed its admitted queue seat.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Independently retire each unused original frame after its table loan.
    ///
    /// # Errors
    /// Returns the first original source-retirement incident.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        for entry in self.entries.drain(..) {
            if let Err(incident) = entry.retire() {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Commit one route in the frozen session order. `false` means its local
    /// Port closed, belongs to another VM, or the IP driver dropped the frame.
    pub fn commit_next(&mut self, table: &mut PortTable) -> Option<bool> {
        self.commit_next_in(&mut SelectedTracePortCommit { table })
    }

    /// Publish one admitted route through the command's restricted capability.
    ///
    /// # Panics
    ///
    /// Panics if an unconnected inet route now requires a prepared connected
    /// driver effect, violating the retained admission invariant.
    pub fn commit_next_in(&mut self, authority: &mut SelectedTracePortCommit<'_>) -> Option<bool> {
        let outcome = self.commit_next_contained_in(authority)?;
        let delivered = outcome.delivered;
        if let Err(incident) = outcome.retire() {
            std::panic::resume_unwind(incident);
        }
        Some(delivered)
    }

    /// Commit one route while retaining actual publication and observer incidents.
    pub fn commit_next_contained(
        &mut self,
        table: &mut PortTable,
    ) -> Option<SelectedTracePortCommitOutcome> {
        self.commit_next_contained_in(&mut SelectedTracePortCommit { table })
    }

    /// Commit through the original restricted driver capability without replay.
    ///
    /// # Panics
    /// Panics if an admitted unconnected inet route now requires a connected
    /// driver effect, violating the retained admission invariant.
    pub fn commit_next_contained_in(
        &mut self,
        authority: &mut SelectedTracePortCommit<'_>,
    ) -> Option<SelectedTracePortCommitOutcome> {
        let table = &mut *authority.table;
        let entry = self.entries.pop()?;
        let port = match &entry {
            PreparedSelectedTracePortBatchEntry::Skipped(port, _)
            | PreparedSelectedTracePortBatchEntry::InetUnconnected(port, _, _)
            | PreparedSelectedTracePortBatchEntry::Ip(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::Ram(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::File(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::Os(port, _, _) => port,
        };
        if table.require_local_port(port).is_err() {
            return Some(SelectedTracePortCommitOutcome::uncommitted(entry));
        }
        match entry {
            entry @ PreparedSelectedTracePortBatchEntry::Skipped(_, _) => {
                Some(SelectedTracePortCommitOutcome::uncommitted(entry))
            }
            entry @ PreparedSelectedTracePortBatchEntry::InetUnconnected(_, id, _) => {
                if let Some((driver, ..)) = table.inet_drivers.get(&id) {
                    assert!(
                        driver.selected_profile_output_is_unconnected(),
                        "connected inet profile output needs a prepared driver effect"
                    );
                }
                Some(SelectedTracePortCommitOutcome::uncommitted(entry))
            }
            PreparedSelectedTracePortBatchEntry::Ip(port, id, frame, activity) => {
                let Some((tracer, _, _, _)) = table.ip_tracers.get_mut(&id) else {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Ip(port, id, frame, activity),
                    ));
                };
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                let mut outcome =
                    SelectedTracePortCommitOutcome::complete(frame.commit(tracer), incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::Ram(port, id, payload, activity) => {
                if !table.ram_files.contains_key(&id) {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Ram(port, id, payload, activity),
                    ));
                }
                // ETF starts with 131, which has no ram_file_drv command arm.
                // OTP accepts this output signal but sends no reply.
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                table.io_accounting.record_output(payload.len());
                let mut outcome = SelectedTracePortCommitOutcome::complete(true, incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::File(port, id, payload, activity) => {
                let Some(file) = table.ports.get_mut(&id).filter(|p| p.file_tracer_is_live())
                else {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::File(port, id, payload, activity),
                    ));
                };
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                file.write_file_trace(&payload);
                let mut outcome = SelectedTracePortCommitOutcome::complete(true, incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::Os(port, id, write) => {
                if table.ports.get(&id).is_none_or(|port| port.closed) {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Os(port, id, write),
                    ));
                }
                Some(write.commit_contained())
            }
        }
    }

    /// Publish every route in frozen order without another allocation point.
    pub fn commit(mut self, table: &mut PortTable) {
        while self.commit_next(table).is_some() {}
    }
}

pub(super) enum PreparedSelectedIpTraceBatchEntry {
    Skipped(DreamPort, Vec<u8>),
    Ready(
        DreamPort,
        u64,
        crate::ip_tracer::PreparedEncodedIpTrace,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
}

impl PreparedSelectedIpTraceBatch {
    /// Commit the next port route in the frozen fanout order.
    pub fn commit_next(&mut self, table: &mut PortTable) -> Option<bool> {
        let (port, id, frame, activity) = match self.entries.pop()? {
            PreparedSelectedIpTraceBatchEntry::Skipped(_port, _payload) => return Some(false),
            PreparedSelectedIpTraceBatchEntry::Ready(port, id, frame, activity) => {
                (port, id, frame, activity)
            }
        };
        if table.require_local_port(&port).is_err() {
            return Some(false);
        }
        let Some((tracer, _, _, _)) = table.ip_tracers.get_mut(&id) else {
            return Some(false);
        };
        let _ = activity.activate();
        Some(frame.commit(tracer))
    }

    /// Publish each frozen frame or drop notice in source order without growth.
    pub fn commit(mut self, table: &mut PortTable) {
        while self.commit_next(table).is_some() {}
    }
}

impl PortTable {
    /// storage refusal returns the exact original bytes for retry.
    #[doc(hidden)]
    pub fn prepare_selected_encoded_ip_trace(
        &mut self,
        port: &DreamPort,
        payload: Vec<u8>,
    ) -> Result<Option<PreparedSelectedIpTrace<'_>>, (PortIdentityError, Vec<u8>)> {
        let id = match self.require_local_port(port) {
            Ok(id) => id,
            Err(error) => return Err((error, payload)),
        };
        let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) else {
            return Ok(None);
        };
        let frame = tracer
            .prepare_encoded(payload)
            .map_err(|payload| (PortIdentityError::Storage, payload))?;
        let profile_activity = match self
            .profile_activity
            .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
        {
            Ok(activity) => activity,
            Err(()) => return Err((PortIdentityError::Storage, frame.into_payload())),
        };
        Ok(Some(PreparedSelectedIpTrace {
            tracer,
            frame,
            profile_activity,
        }))
    }

    /// Admit a complete ordered selected IP trace fanout before any queue
    /// mutation. A refusal returns every exact versioned payload in source
    /// order, including frames already prepared during this attempt.
    // The rejection carries the exact ordered source cohort alongside its
    // reason; keep that ownership contract visible in the existing signature.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn prepare_selected_encoded_ip_trace_batch(
        &mut self,
        mut payloads: Vec<(DreamPort, Vec<u8>)>,
    ) -> Result<PreparedSelectedIpTraceBatch, (PortIdentityError, Vec<(DreamPort, Vec<u8>)>)> {
        let mut counts = HashMap::<u64, usize>::new();
        if counts.try_reserve(payloads.len()).is_err() {
            return Err((PortIdentityError::Storage, payloads));
        }
        for (port, _) in &payloads {
            let id = match self.require_local_port(port) {
                Ok(id) => id,
                Err(error) => return Err((error, payloads)),
            };
            if !self.ip_tracers.contains_key(&id) {
                continue;
            }
            let count = counts.entry(id).or_default();
            let Some(next) = count.checked_add(1) else {
                return Err((PortIdentityError::Storage, payloads));
            };
            *count = next;
        }
        for (id, count) in counts {
            let (tracer, _, _, _) = self
                .ip_tracers
                .get_mut(&id)
                .expect("a preflighted tracer remains in the borrowed table");
            if tracer.reserve_encoded_batch(count).is_err() {
                return Err((PortIdentityError::Storage, payloads));
            }
        }
        let mut entries = Vec::new();
        if entries.try_reserve_exact(payloads.len()).is_err() {
            return Err((PortIdentityError::Storage, payloads));
        }
        while let Some((port, payload)) = payloads.pop() {
            let id = self
                .require_local_port(&port)
                .expect("one preflighted port keeps its local identity");
            let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) else {
                // A closed tracer consumes its event without queue publication.
                entries.push(PreparedSelectedIpTraceBatchEntry::Skipped(port, payload));
                continue;
            };
            let prepared = match tracer.prepare_encoded(payload) {
                Ok(frame) => match self
                    .profile_activity
                    .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                {
                    Ok(activity) => Ok(PreparedSelectedIpTraceBatchEntry::Ready(
                        port.clone(),
                        id,
                        frame,
                        activity,
                    )),
                    Err(()) => Err(frame.into_payload()),
                },
                Err(payload) => Err(payload),
            };
            match prepared {
                Ok(entry) => entries.push(entry),
                Err(payload) => {
                    payloads.push((port, payload));
                    while let Some(entry) = entries.pop() {
                        match entry {
                            PreparedSelectedIpTraceBatchEntry::Skipped(port, payload) => {
                                payloads.push((port, payload));
                            }
                            PreparedSelectedIpTraceBatchEntry::Ready(port, _, frame, _) => {
                                payloads.push((port, frame.into_payload()));
                            }
                        }
                    }
                    return Err((PortIdentityError::Storage, payloads));
                }
            }
        }
        Ok(PreparedSelectedIpTraceBatch { entries })
    }

    /// Admit a complete mixed fanout of versioned ETF trace commands before
    /// any OS descriptor, RAM driver, or IP queue observes an event. Every
    /// refusal restores the exact input bytes and source order. A local Port
    /// that has already closed is an ordinary skipped route.
    // Every rejected route returns its original bytes and identity in order.
    // Keep that source-conservation contract explicit in this signature.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn prepare_selected_trace_port_batch(
        &mut self,
        mut payloads: Vec<(DreamPort, Vec<u8>)>,
    ) -> Result<
        PreparedSelectedTracePortBatch,
        (SelectedTracePortBatchError, Vec<(DreamPort, Vec<u8>)>),
    > {
        let mut ip_counts = HashMap::<u64, usize>::new();
        if ip_counts.try_reserve(payloads.len()).is_err() {
            return Err((SelectedTracePortBatchError::Storage, payloads));
        }
        for (port, payload) in &payloads {
            if payload.first() != Some(&131) {
                return Err((SelectedTracePortBatchError::InvalidPayload, payloads));
            }
            let id = match self.require_local_port(port) {
                Ok(id) => id,
                Err(error) => {
                    return Err((SelectedTracePortBatchError::Identity(error), payloads));
                }
            };
            if self.ip_tracers.contains_key(&id) {
                let count = ip_counts.entry(id).or_default();
                let Some(next) = count.checked_add(1) else {
                    return Err((SelectedTracePortBatchError::Storage, payloads));
                };
                *count = next;
            }
        }
        for (id, count) in ip_counts {
            let (tracer, _, _, _) = self
                .ip_tracers
                .get_mut(&id)
                .expect("one preflighted IP tracer remains under the table borrow");
            if tracer.reserve_encoded_batch(count).is_err() {
                return Err((SelectedTracePortBatchError::Storage, payloads));
            }
        }
        let mut entries = Vec::new();
        if entries.try_reserve_exact(payloads.len()).is_err() {
            return Err((SelectedTracePortBatchError::Storage, payloads));
        }
        while let Some((port, payload)) = payloads.pop() {
            let id = self
                .require_local_port(&port)
                .expect("one preflighted local Port retains its identity");
            let prepared = if let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) {
                match tracer.prepare_encoded(payload) {
                    Ok(frame) => match self
                        .profile_activity
                        .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                    {
                        Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::Ip(
                            port.clone(),
                            id,
                            frame,
                            activity,
                        )),
                        Err(()) => {
                            Err((SelectedTracePortBatchError::Storage, frame.into_payload()))
                        }
                    },
                    Err(payload) => Err((SelectedTracePortBatchError::Storage, payload)),
                }
            } else if let Some((file, _, _)) = self.ram_files.get(&id) {
                match self
                    .profile_activity
                    .reserve(port.clone(), Arc::clone(&file.profile_active_workers))
                {
                    Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::Ram(
                        port.clone(),
                        id,
                        payload,
                        activity,
                    )),
                    Err(()) => Err((SelectedTracePortBatchError::Storage, payload)),
                }
            } else if let Some((driver, ..)) = self.inet_drivers.get(&id) {
                assert!(
                    driver.selected_profile_output_is_unconnected(),
                    "connected inet profile output needs a prepared driver effect"
                );
                Ok(PreparedSelectedTracePortBatchEntry::InetUnconnected(
                    port.clone(),
                    id,
                    payload,
                ))
            } else if let Some(file) = self.ports.get(&id).filter(|p| p.is_file_tracer()) {
                if !file.file_tracer_is_live() {
                    Ok(PreparedSelectedTracePortBatchEntry::Skipped(
                        port.clone(),
                        payload,
                    ))
                } else if u32::try_from(payload.len()).is_err() {
                    Err((SelectedTracePortBatchError::InvalidPayload, payload))
                } else {
                    match self
                        .profile_activity
                        .reserve(port.clone(), file.profile_active_workers())
                    {
                        Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::File(
                            port.clone(),
                            id,
                            payload,
                            activity,
                        )),
                        Err(()) => Err((SelectedTracePortBatchError::Storage, payload)),
                    }
                }
            } else if let Some(os_port) = self.ports.get(&id).filter(|port| !port.closed) {
                os_port
                    .prepare_selected_trace_write(payload)
                    .map(|write| PreparedSelectedTracePortBatchEntry::Os(port.clone(), id, write))
                    .map_err(|(error, payload)| {
                        let reason = match error {
                            crate::SelectedPortWriteError::Badarg => {
                                SelectedTracePortBatchError::InvalidPayload
                            }
                            crate::SelectedPortWriteError::SystemLimit => {
                                SelectedTracePortBatchError::Storage
                            }
                        };
                        (reason, payload)
                    })
            } else {
                Ok(PreparedSelectedTracePortBatchEntry::Skipped(
                    port.clone(),
                    payload,
                ))
            };
            match prepared {
                Ok(entry) => entries.push(entry),
                Err((reason, payload)) => {
                    payloads.push((port, payload));
                    while let Some(entry) = entries.pop() {
                        payloads.push(entry.into_source());
                    }
                    return Err((reason, payloads));
                }
            }
        }
        Ok(PreparedSelectedTracePortBatch { entries })
    }

    /// `true` if the VM-owned identifier names a registered IP-tracer port.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_ip_tracer(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self
            .ip_tracers
            .contains_key(&self.require_local_port(port)?))
    }

    /// `true` if any IP-tracer port is registered in this table.
    pub fn has_ip_tracers(&self) -> bool {
        !self.ip_tracers.is_empty()
    }

    /// The TCP port an IP-tracer is listening on (or connected through), if the
    /// numeric ID names a registered IP tracer.
    ///
    /// For the ephemeral (`open_port({spawn, "trace_ip_drv 0 ..."})`) case this
    /// is the OS-assigned port the remote `dbg:trace_client(ip, Host, PortNo)`
    /// must connect to (the OTP `$p` get-listen-port control message).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn ip_tracer_local_port(&self, port: &DreamPort) -> Result<Option<u16>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self
            .ip_tracers
            .get(&port_id)
            .and_then(|(tracer, _, _, _)| tracer.local_port().ok()))
    }

    /// Prepare an IP `$p` or file `$f` callback without publishing profile edges.
    ///
    /// `Ok(None)` means this Port belongs to a different driver. Each linked
    /// tracer rejects operations outside its own callback with `badarg`.
    #[doc(hidden)]
    pub fn prepare_tracer_control(
        &mut self,
        port: &DreamPort,
        operation: u32,
    ) -> Result<Option<PreparedTracerPortControl<'_>>, crate::ResidentPortControlError> {
        let id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        let (reply, reply_len, binary_reply, workers) =
            if let Some((tracer, _, _, _)) = self.ip_tracers.get(&id) {
                if operation != u32::from(b'p') {
                    return Err(crate::ResidentPortControlError::Badarg);
                }
                let port = tracer
                    .local_port()
                    .map_err(|_| crate::ResidentPortControlError::Badarg)?;
                let [high, low] = port.to_be_bytes();
                (
                    [0, high, low],
                    3,
                    true,
                    Arc::clone(&tracer.profile_active_workers),
                )
            } else if let Some(file) = self.ports.get(&id).filter(|p| p.is_file_tracer()) {
                if operation != u32::from(b'f') || !file.file_tracer_is_live() {
                    return Err(crate::ResidentPortControlError::Badarg);
                }
                // Unbuffered regular-file writes complete in the same exclusive
                // driver turn; there is no deferred writer to flush or overtake.
                ([0, 0, 0], 1, false, file.profile_active_workers())
            } else {
                return Ok(None);
            };
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), workers)
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        Ok(Some(PreparedTracerPortControl {
            _table_borrow: std::marker::PhantomData,
            reply,
            reply_len,
            binary_reply,
            profile_activity,
        }))
    }

    /// Flush queued IP-tracer frames and retain fatal outcomes in the original FIFO.
    ///
    /// Listener-backed client failure returns to listening. A direct-connected
    /// fatal source stays in its installed driver until the scheduler consumes
    /// its exact Exit front through canonical close and source retirement.
    /// Already retained Exit sources are not polled or appended again.
    ///
    /// # Errors
    /// Returns storage refusal before polling any driver when the original
    /// delivery FIFO cannot admit every possible fatal outcome.
    pub fn flush_ip_tracers(&mut self) -> Result<bool, PortIdentityError> {
        self.reserve_pending_port_delivery_capacity(self.ip_tracers.len())?;
        let mut retained = false;
        for (id, (tracer, port, owner, _)) in &mut self.ip_tracers {
            if self.pending_port_deliveries.iter().any(|delivery| {
                delivery.driver().is_some_and(|delivery| {
                    delivery.port == *port && matches!(delivery.message, PortMessage::Exit)
                })
            }) {
                continue;
            }
            if tracer.flush().is_err() {
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.clone(),
                        owner: owner.clone(),
                        binary_mode: false,
                        owner_linked: self.id_gen.selected_port_linked_to(*id, owner),
                        message: PortMessage::Exit,
                    }));
                retained = true;
            }
        }
        Ok(retained)
    }

    /// Lend the existing table's closed trace-publication capability.
    #[doc(hidden)]
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self }
    }
}
