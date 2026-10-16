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

impl PortTable {
    /// Snapshot actual endpoints from the original shared canonical live index.
    /// Pending reservations are excluded; a controlling owner is not a link
    /// mirror. No process-side port-link index is maintained.
    ///
    /// # Errors
    /// Returns identity or storage refusal without changing any table row.
    #[doc(hidden)]
    pub fn linked_ports_for_owner(
        &self,
        owner: &DreamPid,
    ) -> Result<Vec<DreamPort>, PortIdentityError> {
        self.require_local_pid(owner)?;
        self.membership
            .linked_ports(owner)
            .map_err(|_| PortIdentityError::Storage)
    }

    /// Observe one original local classic seat linked to the exiting process.
    /// This borrows the actual graph; a connected owner without a link is not
    /// an exit-signal endpoint. Removing one seat or endpoint makes progress
    /// without a second owner index or a snapshot allocation.
    #[doc(hidden)]
    #[must_use]
    pub fn first_classic_linked_port(&self, owner: &DreamPid) -> Option<DreamPort> {
        self.classic_ports.iter().find_map(|(id, seat)| {
            let ClassicPortSeat::Live { port, .. } = seat else {
                return None;
            };
            self.id_gen
                .selected_port_linked_to(*id, owner)
                .then(|| port.clone())
        })
    }

    /// Borrow the actual endpoint of any original local canonical Live seat.
    /// Connected ownership alone never grants an owner-exit signal endpoint.
    #[doc(hidden)]
    #[must_use]
    pub fn port_linked_to(&self, port: &DreamPort, owner: &DreamPid) -> bool {
        port.local_parts(&self.identity_domain).is_some_and(|id| {
            self.port_exists(id)
                && self.id_gen.selected_port_identity(id).as_ref() == Some(port)
                && self.id_gen.selected_port_linked_to(id, owner)
        })
    }

    /// Withdraw the exact broken endpoint when a normal exit is ignored by
    /// a different connected process. No driver close occurs on this path.
    #[doc(hidden)]
    pub fn withdraw_port_exit_link(&mut self, port: &DreamPort, owner: &DreamPid) {
        if self.port_linked_to(port, owner) {
            let id = port
                .local_parts(&self.identity_domain)
                .expect("the original live endpoint was qualified");
            self.id_gen.unlink_selected_port(id, owner);
        }
    }

    pub(super) fn owner_linked_key(&self, id: u64) -> bool {
        let Some(port) = self.id_gen.selected_port_identity(id) else {
            return false;
        };
        self.owner_snapshot(&port)
            .ok()
            .flatten()
            .is_some_and(|owner| self.id_gen.selected_port_linked_to(id, &owner))
    }

    /// Whether the current controlling owner has an actual port link.
    /// Other endpoints may remain linked after `port_connect/2`; use
    /// `linked_processes` for the complete cohort.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn owner_linked(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self
            .owner_snapshot(port)?
            .is_some_and(|owner| self.id_gen.selected_port_linked_to(id, &owner)))
    }

    /// Remove the current controlling owner endpoint from the port link cohort.
    ///
    /// Idempotent, and defined for a port this table no longer holds: OTP's
    /// `bif.c::unlink_1` port arm returns `true` whether or not a link was
    /// there to remove.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn drop_owner_link(&mut self, port: &DreamPort) -> Result<(), PortIdentityError> {
        let id = self.require_local_port(port)?;
        if let Some(owner) = self.owner_snapshot(port)? {
            self.id_gen.unlink_selected_port(id, &owner);
        }
        Ok(())
    }

    /// Reserve one endpoint in the original Live row without changing ownership.
    ///
    /// A missing local Port returns `None`; identity and storage refusals remain
    /// distinct and leave the original graph untouched.
    #[doc(hidden)]
    pub fn prepare_port_link(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
    ) -> Result<Option<PreparedPortLink<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        self.require_local_pid(caller)?;
        if !self.port_exists(id) {
            return Ok(None);
        }
        let link = self.id_gen.prepare_selected_port_link(id, port, caller)?;
        Ok(Some(PreparedPortLink { table: self, link }))
    }

    /// Reserve an exact selected owner-link removal before terminal
    /// publication.
    ///
    /// A dead port or an absent caller endpoint prepares an allocation-free
    /// no-op, matching OTP's idempotent `unlink(Port)` result.
    #[doc(hidden)]
    pub fn prepare_port_unlink(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
    ) -> Result<PreparedPortUnlink<'_>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(caller)?;
        let remove =
            self.port_exists(port_id) && self.id_gen.selected_port_linked_to(port_id, caller);
        if remove {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_owner_unlink_reservation) {
                return Err(PortIdentityError::Storage);
            }
        }
        let profile_activity = if remove {
            Some(
                self.profile_activity
                    .reserve(
                        port.clone(),
                        self.selected_profile_workers_for_port(port_id),
                    )
                    .map_err(|()| PortIdentityError::Storage)?,
            )
        } else {
            None
        };
        Ok(PreparedPortUnlink {
            table: self,
            port_id,
            remove,
            caller: caller.clone(),
            profile_activity,
        })
    }

    /// Reserve one selected port-monitor target half while the port is live.
    ///
    /// The returned guard keeps the sole mutable table authority through the
    /// process-side origin preparation and commits the target half without
    /// allocation. A missing local port returns `Ok(None)` for the immediate
    /// `noproc` path.
    #[doc(hidden)]
    pub fn prepare_port_monitor(
        &mut self,
        port: &DreamPort,
        observer: &DreamPid,
        mref: &DreamRef,
    ) -> Result<Option<PreparedPortMonitor<'_>>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(observer)?;
        self.require_local_ref(mref)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_monitor_reservation) {
            return Err(PortIdentityError::Storage);
        }
        let new_cohort = if let Some(monitors) = self.monitored_by.get_mut(&port_id) {
            monitors
                .try_reserve_exact(1)
                .map_err(|_| PortIdentityError::Storage)?;
            None
        } else {
            self.monitored_by
                .try_reserve(1)
                .map_err(|_| PortIdentityError::Storage)?;
            let mut monitors = Vec::new();
            monitors
                .try_reserve_exact(1)
                .map_err(|_| PortIdentityError::Storage)?;
            Some(monitors)
        };
        Ok(Some(PreparedPortMonitor {
            table: self,
            port_id,
            new_cohort,
        }))
    }

    /// Reserve the absent-target DOWN selected by `monitor(port, Target)`.
    ///
    /// The exact table borrow prevents another notification from consuming
    /// the reserved deque capacity before the caller publishes its reference
    /// terminal. Commit then queues `noproc` without allocation.
    #[doc(hidden)]
    pub fn prepare_port_monitor_noproc(
        &mut self,
        observer: DreamPid,
        mref: DreamRef,
        object: PortDownObject,
    ) -> Result<PreparedPortMonitorNoproc<'_>, PortIdentityError> {
        self.require_local_pid(&observer)?;
        self.require_local_ref(&mref)?;
        self.reserve_selected_monitor_downs(1)?;
        Ok(PreparedPortMonitorNoproc {
            table: self,
            down: PortMonitorDown {
                owner_exit_receipt: None,
                observer,
                mref,
                object,
                reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc")),
            },
        })
    }

    /// Prepare one selected port-monitor removal without changing either FIFO.
    ///
    /// `port` is present while the process still retains its origin half. A
    /// missing port selects a pending or already-delivered DOWN whose target
    /// half is gone. `flush` additionally retains the exact queued DOWN
    /// position. The guard keeps table authority until commit, so neither
    /// position can become stale and commit performs no allocation.
    #[doc(hidden)]
    pub fn prepare_port_demonitor(
        &mut self,
        port: Option<&DreamPort>,
        mref: &DreamRef,
        flush: bool,
    ) -> Result<PreparedPortDemonitor<'_>, PortIdentityError> {
        let port_id = match port {
            Some(port) => Some(self.require_local_port(port)?),
            None => None,
        };
        self.require_local_ref(mref)?;
        let monitor_position = port_id.and_then(|port_id| {
            self.monitored_by
                .get(&port_id)
                .and_then(|monitors| monitors.iter().position(|monitor| &monitor.mref == mref))
        });
        let pending_down_position = flush
            .then(|| {
                self.pending_monitor_downs
                    .iter()
                    .position(|down| &down.mref == mref)
            })
            .flatten();
        Ok(PreparedPortDemonitor {
            table: self,
            port_id,
            monitor_position,
            pending_down_position,
        })
    }

    /// Qualify both halves of an original Home demonitor before preparing
    /// removal. Another observer's reference never names this caller's entry.
    ///
    /// # Errors
    /// Returns the original domain refusal before changing monitor state.
    #[doc(hidden)]
    pub fn prepare_port_demonitor_for_observer(
        &mut self,
        port: &DreamPort,
        observer: &DreamPid,
        mref: &DreamRef,
        flush: bool,
    ) -> Result<PreparedPortDemonitor<'_>, PortIdentityError> {
        self.require_local_pid(observer)?;
        let mut prepared = self.prepare_port_demonitor(Some(port), mref, flush)?;
        if let (Some(id), Some(position)) = (prepared.port_id, prepared.monitor_position)
            && prepared
                .table
                .monitored_by
                .get(&id)
                .and_then(|monitors| monitors.get(position))
                .is_none_or(|monitor| &monitor.observer != observer)
        {
            prepared.monitor_position = None;
        }
        if let Some(position) = prepared.pending_down_position
            && prepared
                .table
                .pending_monitor_downs
                .get(position)
                .is_none_or(|down| &down.observer != observer)
        {
            prepared.pending_down_position = None;
        }
        Ok(prepared)
    }

    /// Record a process's monitor on a live port (`erlang:monitor(port, _)`).
    ///
    /// Returns `true` if the port is open (the observer was recorded), `false`
    /// if the ID names no live port: the caller then delivers an immediate
    /// `noproc` DOWN instead of a lasting monitor, matching OTP's dead-target
    /// path (`erts_monitor` returning `am_noproc`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, `PortIdentityError::NonLocalPid` if
    /// `monitor.observer` is not, or `PortIdentityError::NonLocalRef` if
    /// `monitor.mref` is not.
    pub fn add_port_monitor(
        &mut self,
        port: &DreamPort,
        monitor: PortMonitor,
    ) -> Result<bool, PortIdentityError> {
        {
            let Some(prepared) =
                self.prepare_port_monitor(port, &monitor.observer, &monitor.mref)?
            else {
                return Ok(false);
            };
            prepared.commit(monitor);
            Ok(true)
        }
    }

    /// Remove one monitor ref from a port's observer set (`demonitor/1,2`).
    ///
    /// Returns the removed [`PortMonitor`] when the ref was an active monitor of
    /// that port, or `None` otherwise.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, or `PortIdentityError::NonLocalRef` if
    /// `mref` is not.
    pub fn remove_port_monitor(
        &mut self,
        port: &DreamPort,
        mref: &DreamRef,
    ) -> Result<Option<PortMonitor>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_ref(mref)?;
        let Some(list) = self.monitored_by.get_mut(&port_id) else {
            return Ok(None);
        };
        let Some(pos) = list.iter().position(|m| &m.mref == mref) else {
            return Ok(None);
        };
        let removed = list.remove(pos);
        if list.is_empty() {
            self.monitored_by.remove(&port_id);
        }
        Ok(Some(removed))
    }

    /// The pids monitoring a port, in insertion order
    /// (`erlang:port_info(P, monitored_by)`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn port_monitored_by(&self, port: &DreamPort) -> Result<Vec<DreamPid>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        let monitored = self
            .monitored_by
            .get(&port_id)
            .map_or(&[][..], Vec::as_slice);
        let mut observers = Vec::new();
        observers
            .try_reserve_exact(monitored.len())
            .map_err(|_| PortIdentityError::Storage)?;
        observers.extend(monitored.iter().map(|monitor| monitor.observer.clone()));
        Ok(observers)
    }
}
