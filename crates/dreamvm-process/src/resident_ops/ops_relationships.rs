//! `ResidentOps` links, monitors, aliases and distribution relationship queues.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Install an ordinary process alias.
    pub fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        self.backend.insert_alias(alias, owner)
    }

    /// Install a priority process alias.
    pub fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        self.backend.insert_priority_alias(alias, owner)
    }

    /// Resolve a process alias to an owned pid.
    #[must_use]
    pub fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        self.backend.resolve_alias(alias)
    }

    /// Whether an alias is currently a priority alias.
    #[must_use]
    pub fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        self.backend.is_priority_alias(alias)
    }

    /// Remove a process alias and return its former owner.
    pub fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        self.backend.remove_alias(alias)
    }

    /// Establish a co-resident process link.
    pub fn link(&mut self, left: &Pid, right: &Pid) -> bool {
        self.backend.link(
            self.current.as_mut().map(|current| &mut *current.process),
            left,
            right,
        )
    }

    /// Remove a co-resident process link.
    pub fn unlink(&mut self, left: &Pid, right: &Pid) -> bool {
        self.backend.unlink(
            self.current.as_mut().map(|current| &mut *current.process),
            left,
            right,
        )
    }

    /// Mark one process's link half as priority.
    pub fn mark_link_priority(&mut self, linker: &Pid, peer: &Pid) {
        self.backend.mark_link_priority(
            self.current.as_mut().map(|current| &mut *current.process),
            linker,
            peer,
        );
    }

    /// Establish a co-resident process monitor.
    pub fn monitor(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: DreamRef,
    ) -> Option<MonitorRef> {
        self.backend.monitor(
            self.current.as_mut().map(|current| &mut *current.process),
            observer,
            target,
            monitor_ref,
            None,
        )
    }

    /// Establish a co-resident registered-name process monitor.
    pub fn monitor_with_registered_name(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: DreamRef,
        registered_name: AtomIndex,
    ) -> Option<MonitorRef> {
        self.backend.monitor(
            self.current.as_mut().map(|current| &mut *current.process),
            observer,
            target,
            monitor_ref,
            Some(registered_name),
        )
    }

    /// Mark an outgoing monitor as priority.
    pub fn mark_monitor_priority(&mut self, observer: &Pid, monitor_ref: &DreamRef) {
        self.backend.mark_monitor_priority(
            self.current.as_mut().map(|current| &mut *current.process),
            observer,
            monitor_ref,
        );
    }

    /// Record state for an outstanding distributed spawn reply.
    pub fn record_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: DreamRef,
        state: DistSpawnReplyState,
    ) -> bool {
        self.backend.record_dist_spawn_reply_state(
            self.current.as_mut().map(|current| &mut *current.process),
            requester,
            request_ref,
            state,
        )
    }

    /// Consume state for an outstanding distributed spawn reply.
    pub fn take_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnReplyState> {
        self.backend.take_dist_spawn_reply_state(
            self.current.as_mut().map(|current| &mut *current.process),
            requester,
            request_ref,
        )
    }

    /// Retain cleanup for a distributed spawn whose requester disappeared.
    pub fn record_dist_spawn_cleanup(
        &self,
        requester: Pid,
        request_ref: DreamRef,
        state: DistSpawnCleanupState,
    ) -> bool {
        self.backend
            .record_dist_spawn_cleanup(requester, request_ref, state)
    }

    /// Queue one outbound distributed-spawn request.
    pub fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        self.backend.queue_dist_spawn_request(request);
    }

    /// Apply an exit signal without exposing the resident or its link trees.
    #[allow(clippy::too_many_arguments)]
    /// Whether an outgoing process monitor still owns this reference.
    #[must_use]
    pub fn has_outgoing_monitor(&self, pid: &Pid, monitor_ref: &DreamRef) -> bool {
        self.read_process(pid, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.monitors_out.contains_key(monitor_ref))
        })
    }

    /// Resolve a reply-demonitor alias to its monitor and target.
    #[must_use]
    pub fn reply_demonitor_target(&self, pid: &Pid, alias: &DreamRef) -> Option<(DreamRef, Pid)> {
        self.read_process(pid, |process| {
            let rare = process?.rare_opt()?;
            let (monitor_ref, _) = rare.alias_monitors_out.iter().find(|(candidate, mode)| {
                *candidate == alias && matches!(mode, AliasMonitorMode::ReplyDemonitor)
            })?;
            let target = rare.monitors_out.get(monitor_ref)?.process_pid()?.clone();
            Some((monitor_ref.clone(), target))
        })
    }

    /// Arm the process-owned and outbound halves of a remote I/O monitor.
    pub fn arm_remote_io_monitor(
        &mut self,
        watcher: Pid,
        target: Pid,
        monitor_ref: DreamRef,
    ) -> bool {
        self.backend.queue_dist_monitor(PendingDistMonitor {
            connection_epoch: None,
            watcher: watcher.clone(),
            target: DistMonitorTarget::Pid(target.clone()),
            ref_: monitor_ref.clone(),
        });
        self.write_process(&watcher, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .monitors_out
                .insert(monitor_ref, OutgoingMonitorTarget::Pid(target));
            true
        })
    }

    /// Record the alias lifetime mode attached to a monitor reference.
    pub fn record_alias_monitor_mode(
        &mut self,
        owner: &Pid,
        monitor_ref: DreamRef,
        mode: AliasMonitorMode,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .alias_monitors_out
                .insert(monitor_ref, mode);
            true
        })
    }

    /// Whether one resident owns an alias lifetime for a monitor ref.
    #[must_use]
    pub fn has_alias_monitor(&self, owner: &Pid, monitor_ref: &DreamRef) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.alias_monitors_out.contains_key(monitor_ref))
        })
    }

    /// Add one named-node monitor subscription.
    pub fn add_node_monitor(&mut self, owner: &Pid, node: erly_symbols::Atom) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().node_monitors.push(node);
            true
        })
    }

    /// Remove one named-node monitor subscription.
    pub fn remove_node_monitor(&mut self, owner: &Pid, node: &erly_symbols::Atom) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let Some(index) = process
                .rare_opt()
                .and_then(|state| state.node_monitors.iter().position(|entry| entry == node))
            else {
                return false;
            };
            process.rare_mut().node_monitors.remove(index);
            true
        })
    }

    /// Record the process-owned half of a port monitor.
    pub fn record_port_monitor(
        &mut self,
        owner: &Pid,
        monitor_ref: DreamRef,
        monitor: PortMonitorOut,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .port_monitors_out
                .insert(monitor_ref, monitor);
            true
        })
    }

    /// Return the target port of one process-owned monitor.
    #[must_use]
    pub fn port_monitor_target(&self, owner: &Pid, monitor_ref: &DreamRef) -> Option<DreamPort> {
        self.read_process(owner, |process| {
            process?
                .rare_opt()?
                .port_monitors_out
                .get(monitor_ref)
                .map(|monitor| monitor.port.clone())
        })
    }

    /// Return the actor's target port for this actual monitor reference.
    #[doc(hidden)]
    pub fn actor_port_monitor_target(
        &self,
        owner: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<DreamPort> {
        self.read_actor_process(owner, |process| {
            process?
                .rare_opt()?
                .port_monitors_out
                .get(monitor_ref)
                .map(|monitor| monitor.port.clone())
        })
    }

    /// Remove the process-owned half of a port monitor.
    pub fn remove_port_monitor(&mut self, owner: &Pid, monitor_ref: &DreamRef) {
        self.write_process(owner, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.port_monitors_out.remove(monitor_ref);
            }
        });
    }

    /// Add one topology subscription and return the prior subscription count.
    pub fn subscribe_monitor_nodes(
        &mut self,
        pid: &Pid,
        options: MonitorNodesOpts,
    ) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(process?.flags.monitor_nodes_subscribe(options))
        })
    }

    /// Remove one matching topology subscription and return the prior count.
    pub fn unsubscribe_monitor_nodes(
        &mut self,
        pid: &Pid,
        options: MonitorNodesOpts,
    ) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(process?.flags.monitor_nodes_unsubscribe(options))
        })
    }

    /// Return the current topology-subscription count.
    #[must_use]
    pub fn monitor_nodes_count(&self, pid: &Pid) -> Option<usize> {
        self.read_process(pid, |process| Some(process?.flags.monitor_nodes.len()))
    }

    /// Subscribe a native process to full node events and arm its classifier.
    pub fn subscribe_native_monitor_nodes(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .flags
                .monitor_nodes_subscribe(MonitorNodesOpts::NATIVE_FULL);
            process
                .flags
                .arm_kernel(dreamvm_bif_traits::KernelMask::NODES);
            true
        })
    }

    /// Record the caller-owned half of a link.
    pub fn record_link_half(&mut self, owner: &Pid, peer: Pid) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let rare = process.rare_mut();
            rare.links.insert(peer.clone());
            rare.links_unlinking.remove(&peer);
            true
        })
    }

    /// Remove the caller-owned half and any pending unlink for a peer.
    pub fn remove_link_half(&mut self, owner: &Pid, peer: &Pid) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let rare = process.rare_mut();
            rare.links.remove(peer);
            rare.priority_links.remove(peer);
            rare.links_unlinking.remove(peer);
            true
        })
    }

    /// Whether a process owns an active link half to a peer.
    #[must_use]
    pub fn has_link(&self, owner: &Pid, peer: &Pid) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.links.contains(peer))
        })
    }

    /// Whether a process already has an unlink in flight for a peer.
    #[must_use]
    pub fn has_pending_unlink(&self, owner: &Pid, peer: &Pid) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.links_unlinking.contains_key(peer))
        })
    }

    /// Mint the next unlink id for one process.
    pub fn next_unlink_id(&self, owner: &Pid) -> Option<u64> {
        self.read_process(owner, |process| Some(process?.next_unlink_id()))
    }

    /// Record one unlink id as in flight for a peer.
    pub fn record_pending_unlink(&mut self, owner: &Pid, peer: Pid, id: u64) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().links_unlinking.insert(peer, id);
            true
        })
    }

    /// Record a remote distribution link request.
    pub fn queue_dist_link(&mut self, pending: PendingDistLink) {
        self.backend.queue_dist_link(pending);
    }

    /// Record a remote distribution unlink request.
    pub fn queue_dist_unlink(&mut self, pending: PendingDistUnlink) {
        self.backend.queue_dist_unlink(pending);
    }

    /// Record a remote distribution exit request.
    pub fn queue_dist_exit(&mut self, pending: PendingDistExit) {
        self.backend.queue_dist_exit(pending);
    }

    /// Record one accepted inbound distribution relationship which lost exit.
    pub fn queue_dist_relationship_noproc(&mut self, pending: PendingDistRelationshipNoproc) {
        self.backend.queue_dist_relationship_noproc(pending);
    }

    /// Install one process-owned synchronous sibling-reply slot.
    pub fn register_sibling_reply(
        &mut self,
        owner: &Pid,
        request_ref: DreamRef,
        slot: IntrospectReplyCell,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .introspect_reply_waiters
                .insert(request_ref, slot);
            true
        })
    }

    /// Remove a sibling-reply slot after an outbound route fails.
    pub fn remove_sibling_reply(&mut self, owner: &Pid, request_ref: &DreamRef) {
        self.write_process(owner, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.introspect_reply_waiters.remove(request_ref);
            }
        });
    }

    /// Enqueue an unlink signal on a resident and publish its wake obligation.
    pub fn enqueue_unlink_signal(&mut self, target: &Pid, from: Pid, id: u64) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            process.push_signal(crate::Signal::Unlink { from, id });
            Some(process.status == ProcessStatus::Waiting)
        }) else {
            return false;
        };

        let _ = wake;
        true
    }

    /// Enqueue one direct exit signal on a resident.
    pub fn enqueue_exit_signal(
        &mut self,
        target: &Pid,
        from: Pid,
        reason: crate::ExitReason,
        normal_kills: bool,
        priority: bool,
    ) -> bool {
        if !self.backend.is_alive(
            self.current.as_ref().map(|current| &*current.process),
            target,
        ) {
            return false;
        }
        let delivered = self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(crate::Signal::Exit {
                from,

                origin: crate::ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit: false,
                normal_kills,
                trace_token: None,
                priority,
            });
            true
        });
        if normal_kills && delivered {
            self.request_pending_self_signal_drain();
        }
        delivered
    }

    /// Enqueue a port's exit signal on the process still linked to it.
    ///
    /// A port exit is its own signal kind, not a process exit: the drain reads
    /// the receiver's `trap_exit` at the point of observation and either
    /// delivers `{'EXIT', Port, Reason}` or terminates the receiver, keeping
    /// signal/message arrival order intact either way. Both arms are needed:
    /// `erlang:exit(Port, Reason)` carries an arbitrary reason, so unlike the
    /// natural-EOF path it can be lethal to a non-trapping owner.
    ///
    /// `reason` arrives already rewritten: `kill` reaches this function as
    /// `killed`, per `erts/emulator/beam/io.c:3850`.
    ///
    /// `sender` is the process that raised the signal, so a process killing the
    /// port it owns drains the result before running on rather than outliving
    /// its own death. The scheduler applies the self-signal rule before the
    /// caller continues execution.
    ///
    /// Returns whether the signal was enqueued; a dead target takes nothing.
    ///
    /// OTP: `erts_port_exit` -> `erts_deliver_port_exit`'s `link_port_exit`
    /// walk over the port's link tree (`erts/emulator/beam/io.c`).
    pub fn enqueue_port_exit_signal(
        &mut self,
        target: &Pid,
        sender: &Pid,
        from: DreamPort,
        reason: crate::ExitReason,
    ) -> bool {
        if !self.backend.is_alive(
            self.current.as_ref().map(|current| &*current.process),
            target,
        ) {
            return false;
        }
        let delivered = self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(crate::Signal::PortExit { from, reason });
            if process.status == ProcessStatus::Waiting {
                process.status = ProcessStatus::Runnable;
            }
            true
        });
        if delivered && target == sender {
            self.request_pending_self_signal_drain();
        }
        delivered
    }

    /// Fully release an exiting resident's suspend hold on one local target.
    pub fn release_suspend_of(&mut self, suspender: &Pid, target: &Pid) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            let Some(rare) = process.rare_opt_mut() else {
                return Some(None);
            };
            if rare.suspenders.remove(suspender).is_none() {
                return Some(None);
            }
            let wake = !process.has_suspend_hold() && process.status == ProcessStatus::Suspended;
            if wake {
                process.status = ProcessStatus::Runnable;
            }
            Some(wake.then(|| process.pid.clone()))
        }) else {
            return false;
        };
        if let Some(wake) = wake {
            drop(wake);
        }
        true
    }

    /// Drop one dead target from a surviving suspender's origin half.
    pub fn remove_suspending_target(&mut self, suspender: &Pid, target: &Pid) {
        self.write_process(suspender, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.suspending.remove(target);
                rare.suspending_remote.remove(target);
            }
        });
    }

    /// Return the owned target of one outgoing monitor.
    #[must_use]
    pub fn outgoing_monitor_target(
        &self,
        observer: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<OutgoingMonitorTarget> {
        self.read_process(observer, |process| {
            process?.rare_opt()?.monitors_out.get(monitor_ref).cloned()
        })
    }

    pub(crate) fn current_monitor_active(&self, monitor_ref: &DreamRef) -> bool {
        self.read_current_process(|process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(monitor_ref))
            })
        })
    }

    /// Record an outgoing monitor half on its observer.
    pub fn record_outgoing_monitor(
        &mut self,
        observer: &Pid,
        monitor_ref: DreamRef,
        target: OutgoingMonitorTarget,
    ) -> bool {
        self.write_process(observer, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().monitors_out.insert(monitor_ref, target);
            true
        })
    }

    /// Record one incoming process monitor.
    pub fn record_incoming_monitor(
        &mut self,
        pid: &Pid,
        monitor_ref: DreamRef,
        observer: Pid,
        registered_name: Option<AtomIndex>,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.record_incoming_monitor(monitor_ref, observer, registered_name);
            true
        })
    }

    /// Remove one incoming process monitor.
    pub fn remove_incoming_monitor(&mut self, pid: &Pid, monitor_ref: &DreamRef) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.remove_incoming_monitor(monitor_ref);
            }
        });
    }

    /// Apply the target half of an asynchronous unlink and return its identity.
    pub fn accept_unlink(&mut self, pid: &Pid, from: &Pid) -> Option<Pid> {
        self.write_process(pid, |process| {
            let process = process?;
            let self_pid = process.pid.clone();
            let initiator_unlinking_back = process
                .rare_opt()
                .is_some_and(|rare| rare.links_unlinking.contains_key(from));
            if !initiator_unlinking_back {
                let rare = process.rare_mut();
                rare.links.remove(from);
                rare.priority_links.remove(from);
            }
            Some(self_pid)
        })
    }

    /// Enqueue a local unlink acknowledgement and report whether it needs wake.
    pub fn enqueue_unlink_ack(&mut self, target: &Pid, from: Pid, id: u64) -> bool {
        self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(Signal::UnlinkAck { from, id });
            process.status == ProcessStatus::Waiting
        })
    }

    /// Apply a correlated unlink acknowledgement.
    pub fn accept_unlink_ack(&mut self, pid: &Pid, from: &Pid, id: u64) {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return;
            };
            let pending_id = process
                .rare_opt()
                .and_then(|rare| rare.links_unlinking.get(from).copied());
            if pending_id != Some(id) {
                return;
            }
            let rare = process.rare_mut();
            rare.links.remove(from);
            rare.links_unlinking.remove(from);
            rare.priority_links.remove(from);
        });
    }

    /// Record an outbound distribution monitor.
    pub fn queue_dist_monitor(&mut self, pending: PendingDistMonitor) {
        self.backend.queue_dist_monitor(pending);
    }

    /// Record an outbound distribution demonitor.
    pub fn queue_dist_demonitor(&mut self, pending: PendingDistDemonitor) {
        self.backend.queue_dist_demonitor(pending);
    }
}
