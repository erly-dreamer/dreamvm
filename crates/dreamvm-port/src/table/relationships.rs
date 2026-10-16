//! Port link, unlink, monitor, and demonitor staging.

use super::*;

/// Allocation-complete authority for one selected port monitor target half.
#[doc(hidden)]
#[must_use = "a prepared port monitor must commit before releasing table authority"]
pub struct PreparedPortMonitor<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port_id: u64,
    pub(super) new_cohort: Option<Vec<PortMonitor>>,
}

/// Allocation-complete immediate `noproc` DOWN for one absent port monitor.
#[doc(hidden)]
#[must_use = "a prepared immediate port DOWN must commit before releasing table authority"]
pub struct PreparedPortMonitorNoproc<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) down: PortMonitorDown,
}

/// Borrowing selected teardown of one port-monitor target half.
#[doc(hidden)]
#[must_use = "a prepared port demonitor must commit before releasing table authority"]
pub struct PreparedPortDemonitor<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port_id: Option<u64>,
    pub(super) monitor_position: Option<usize>,
    pub(super) pending_down_position: Option<usize>,
}

/// An original Live-row link reservation held through trace admission.
#[doc(hidden)]
#[must_use = "a prepared link must commit or release its reservation"]
pub struct PreparedPortLink<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) link: crate::port_id::PreparedSelectedPortLink,
}

impl PreparedPortLink<'_> {
    /// Borrow the original Home table for trace admission.
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        self.table
    }
    /// Install the reserved endpoint after all fallible preparation.
    pub fn commit(self) -> bool {
        self.link.commit()
    }
}

/// Allocation-complete selected owner-link removal.
#[doc(hidden)]
#[must_use = "a prepared port unlink must commit or release its table borrow"]
pub struct PreparedPortUnlink<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port_id: u64,
    pub(super) remove: bool,
    pub(super) caller: DreamPid,
    pub(super) profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

/// Original committed unlink observer source, completed outside trace loans.
#[doc(hidden)]
pub struct SelectedPortUnlinkCommit {
    sources: SelectedPortRetirement,
}

impl SelectedPortUnlinkCommit {
    /// Attempt the original observer once and retain its incident for retirement.
    #[doc(hidden)]
    pub fn finish_callbacks(mut self) -> (bool, SelectedPortRetirement) {
        let activation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.sources
                .observer_activity
                .as_ref()
                .is_some_and(|activity| activity.activate())
        }));
        let captured = match activation {
            Ok(captured) => captured,
            Err(incident) => {
                self.sources.observer_incident = Some(incident);
                self.sources
                    .observer_activity
                    .as_ref()
                    .is_some_and(|activity| activity.captured_activation())
            }
        };
        (captured, self.sources)
    }
}

impl PreparedPortUnlink<'_> {
    /// Whether this exact preparation will remove an original linked endpoint.
    #[doc(hidden)]
    pub fn removes_link(&self) -> bool {
        self.remove
    }

    /// Borrow the original table while lifecycle output is preadmitted.
    #[doc(hidden)]
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Remove only the canonical endpoint while retaining observer ownership.
    #[doc(hidden)]
    pub fn commit_canonical(self) -> SelectedPortUnlinkCommit {
        let Self {
            table,
            port_id,
            remove,
            caller,
            profile_activity,
        } = self;
        if remove {
            let removed = table.id_gen.unlink_selected_port(port_id, &caller);
            debug_assert!(removed, "an admitted unlink removes the original endpoint");
        }
        SelectedPortUnlinkCommit {
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: profile_activity,
            },
        }
    }

    /// Commit the admitted unlink while retaining observer sources for retirement.
    #[doc(hidden)]
    pub fn commit_contained(self) -> (bool, SelectedPortRetirement) {
        self.commit_canonical().finish_callbacks()
    }

    /// Remove the exact owner link without allocation or failure.
    /// Returns whether the committed callback captured a profile edge.
    pub fn commit(self) -> bool {
        let Self {
            table,
            port_id,
            remove,
            caller,
            profile_activity,
        } = self;
        let captured = profile_activity
            .as_ref()
            .is_some_and(|activity| activity.activate());
        if remove {
            let inserted = table.id_gen.unlink_selected_port(port_id, &caller);
            debug_assert!(
                inserted,
                "a prepared port unlink removes one live link once"
            );
        }
        captured
    }
}

impl PreparedPortMonitor<'_> {
    /// Commit one already-validated monitor without allocation.
    #[doc(hidden)]
    pub fn commit(self, monitor: PortMonitor) {
        let Self {
            table,
            port_id,
            new_cohort,
        } = self;
        if let Some(mut monitors) = new_cohort {
            debug_assert!(monitors.capacity() >= 1);
            monitors.push(monitor);
            let displaced = table.monitored_by.insert(port_id, monitors);
            debug_assert!(displaced.is_none());
        } else {
            let monitors = table
                .monitored_by
                .get_mut(&port_id)
                .expect("a prepared selected monitor retains its target cohort");
            debug_assert!(monitors.len() < monitors.capacity());
            monitors.push(monitor);
        }
    }
}

impl PreparedPortMonitorNoproc<'_> {
    /// Queue the exact immediate DOWN without allocation.
    pub fn commit(self) {
        debug_assert!(
            self.table.pending_monitor_downs.len() < self.table.pending_monitor_downs.capacity()
        );
        self.table.pending_monitor_downs.push_back(self.down);
    }
}

impl PreparedPortDemonitor<'_> {
    /// Whether this terminal removes a monitor which is still active at its
    /// target port.
    #[must_use]
    pub fn was_active(&self) -> bool {
        self.monitor_position.is_some()
    }

    /// Remove the target half and recover any queued DOWN selected by `flush`.
    ///
    /// # Panics
    ///
    /// Panics if the retained monitor cohort or prepared removal position
    /// becomes invalid despite the exclusive table borrow.
    pub fn commit(self) -> Option<PortMonitorDown> {
        let Self {
            table,
            port_id,
            monitor_position,
            pending_down_position,
        } = self;
        if let (Some(port_id), Some(position)) = (port_id, monitor_position) {
            let monitors = table
                .monitored_by
                .get_mut(&port_id)
                .expect("a prepared port demonitor retains its target cohort");
            monitors.remove(position);
            if monitors.is_empty() {
                table.monitored_by.remove(&port_id);
            }
        }
        pending_down_position.and_then(|position| table.pending_monitor_downs.remove(position))
    }
}
