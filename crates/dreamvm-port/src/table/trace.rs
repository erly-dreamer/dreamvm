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
