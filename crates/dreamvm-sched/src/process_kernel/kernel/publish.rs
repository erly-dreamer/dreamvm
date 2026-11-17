//! Selected publication: local, cross-scheduler and distribution delivery.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
enum PreparedClassicAsyncIoDirect<'a> {
    Ok(dreamvm_term::ExecutionWord),
    Error {
        err: dreamvm_term::ExecutionWord,
        reason: dreamvm_term::ExecutionWord,
    },
    TcpBytes {
        ok: dreamvm_term::ExecutionWord,
        bytes: &'a [u8],
        binary_mode: bool,
        header: u32,
    },
}

#[cfg(feature = "beam")]
fn build_classic_async_io_direct_term(
    cursor: &mut dreamvm_term::YoungCursor<'_>,
    listener: &dreamvm_term::Port,
    tag_word: dreamvm_term::ExecutionWord,
    ref_word: dreamvm_term::ExecutionWord,
    direct: &PreparedClassicAsyncIoDirect<'_>,
) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
    let word_proof = dreamvm_term::execution_word_proof();
    let port_word = cursor.alloc_port(listener)?;
    let res = match direct {
        PreparedClassicAsyncIoDirect::Ok(ok_word) => *ok_word,
        PreparedClassicAsyncIoDirect::Error { err, reason } => {
            cursor.alloc_tuple_from_slice(&[*err, *reason])?
        }
        PreparedClassicAsyncIoDirect::TcpBytes {
            ok,
            bytes,
            binary_mode,
            header,
        } => {
            let header_len = *header as usize;
            let alloc_bin = |cursor: &mut dreamvm_term::YoungCursor<'_>,
                             slice: &[u8]|
             -> Result<
                dreamvm_term::ExecutionWord,
                dreamvm_term::YoungAllocError,
            > {
                if slice.len() <= 64 {
                    cursor.alloc_heap_binary(slice)
                } else {
                    let mut owned = Vec::new();
                    owned
                        .try_reserve_exact(slice.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    owned.extend_from_slice(slice);
                    let bit_len = u64::try_from(owned.len())
                        .ok()
                        .and_then(|len| len.checked_mul(8))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    cursor.alloc_owned_heap_bitstring(owned, bit_len)
                }
            };
            let payload = if *binary_mode && header_len == 0 {
                alloc_bin(cursor, bytes)?
            } else if *binary_mode && header_len <= bytes.len() {
                let tail = alloc_bin(cursor, &bytes[header_len..])?;
                cursor.alloc_byte_list(&bytes[..header_len], tail)?
            } else {
                cursor.alloc_byte_list(bytes, word_proof.nil())?
            };
            cursor.alloc_tuple_from_slice(&[*ok, payload])?
        }
    };
    cursor.alloc_tuple_from_slice(&[tag_word, port_word, ref_word, res])
}

#[cfg(feature = "beam")]
// Routed delivery holds the exact ingress quiet guard across this check.
// Rechecking the generation ingress here would recursively lock that guard;
// the process-local frontier is qualified separately before Inbox publication.
fn is_guarded_quiet_local_beam_eligible(
    resident: &crate::resident_store::ActiveBeamResidentScope<'_>,
    heap_scope: &dreamvm_gc::ProcessTermScope<'_>,
    task: &crate::Task,
) -> bool {
    let process = resident.process();
    !heap_scope.is_encode_fenced()
        && !process.effective_message_queue_data_off_heap()
        && !process.has_selected_receive_trace_holder()
        && !process.has_pending_signals()
        && !process.has_pending_fatal_exit()
        && !process.has_staged_arrival()
        && !process.flags.is_fiber
        && !process.trap_wants_mailbox
        && process.pending_trap.is_none()
        && process.selected_mailbox_await_status().is_none()
        && !process.persistent_literal_release_freezes_source()
        && matches!(
            process.status,
            ProcessStatus::Waiting | ProcessStatus::Runnable
        )
        && resident
            .pending_gc
            .as_ref()
            .is_none_or(|seat| seat[0].is_none())
        && !resident.has_required_inbox_prefix()
        && !resident.has_pending_service()
        && !task.interp.has_active_resident_receive_candidate()
        && task.pending_resident_materialization.is_none()
}

impl ProcessKernel {
    /// Publish one completely prepared native resident with its fixed home.
    ///
    /// The optional directory is present only in a BEAM scheduler set. Its
    /// fallible reservation happens while the process remains private. The
    /// consuming tail publishes the fixed-home record before the resident, so
    /// a PID cannot escape without coherent control routing.
    pub(crate) fn publish_reserved_native_process<F>(
        &mut self,
        reserved: dreamvm_process::ReservedProcess,
        execution: ResidentExecution,
        prepared_attachment: PreparedResidentAttachment,
        placement_directory: Option<&MigrationOverride>,
        before_publish: F,
    ) -> Result<(DreamPid, bool), NativePlacementCapacity>
    where
        F: FnOnce(),
    {
        assert!(
            prepared_attachment.matches_execution(&execution),
            "one native resident publication joins its exact prepared attachment"
        );
        let pid = reserved.pid().clone();
        let placement = if let (Some(directory), Some(home)) =
            (placement_directory, self.state().cross_sched_home())
            && self.state().resolve_home(&pid) != Some(home)
        {
            Some(
                directory
                    .prepare_fresh_set(&pid, home)
                    .map_err(|error| match error {
                        MigrationOverrideReservationError::Capacity => NativePlacementCapacity,
                        MigrationOverrideReservationError::ForeignPid => {
                            panic!("a reserved native pid must belong to the placement VM domain")
                        }
                        MigrationOverrideReservationError::AlreadyPresent => {
                            panic!("a reserved native pid cannot retain stale placement metadata")
                        }
                    })?,
            )
        } else {
            None
        };

        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a store admission rejects a table-bound reservation");
        let Self {
            state: _,
            residents,
            host_attachments,
            fibers,
            #[cfg(feature = "beam")]
                vm_registries: _,
            ..
        } = self;
        let seat = residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                execution,
                InitialMembership::Parked,
            )
            .map_err(|_| NativePlacementCapacity)?;
        let attachment = prepared_attachment.install(host_attachments, fibers);
        let resident = seat.install();
        before_publish();
        let placement_published = placement.is_some();
        if let Some(placement) = placement {
            placement.publish();
        }
        assert!(
            resident.try_publish(&mut publication),
            "a private native PID publishes once"
        );
        attachment.commit();
        Ok((pid, placement_published))
    }

    /// Publish one selected heap-independent value into an exact local mailbox.
    ///
    /// Capacity and FIFO position are reserved while the destination resident
    /// is withdrawn. The complete destination root inventory then participates
    /// in one import transaction, after which publication is infallible. An
    /// import failure cancels the still-current reservation before restoring
    /// the resident's exact prior membership.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_message_envelope(
        &mut self,
        target: &DreamPid,
        message: OwnedMessageEnvelope,
        wake_target: bool,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        // The receiver's enqueue-side trace transaction must consume this
        // identity before mailbox publication. That terminal is pending; the
        // origin is explicit here so this interim drop remains visible.
        let (payload, staged_token, priority, from) = message.into_parts();
        let (payload, token) = match (payload, staged_token) {
            (OwnedMessagePayload::Etf(payload), StagedToken::InstallEtf(token)) => {
                let (label, metadata) = token.into_parts();
                let plan = payload
                    .prepare_mailbox_payload_and_label_plan(label.as_ref())
                    .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;
                (
                    SelectedMailboxPayload::BuildPair(plan),
                    dreamvm_process::InboxMessageTokenPurpose::Install(metadata),
                )
            }
            (OwnedMessagePayload::Etf(payload), StagedToken::Preserve) => (
                SelectedMailboxPayload::Build(
                    payload
                        .prepare_plan()
                        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?,
                ),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
            ),
            (OwnedMessagePayload::Etf(payload), StagedToken::Reset) => (
                SelectedMailboxPayload::Build(
                    payload
                        .prepare_plan()
                        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?,
                ),
                dreamvm_process::InboxMessageTokenPurpose::Reset,
            ),
            (OwnedMessagePayload::Owned(message), StagedToken::Install(token)) => {
                let (label, metadata) = token.into_parts();
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(2)
                    .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;
                owned.push(message);
                owned.push(label);
                (
                    SelectedMailboxPayload::OwnedPair(owned),
                    dreamvm_process::InboxMessageTokenPurpose::Install(metadata),
                )
            }
            (OwnedMessagePayload::Owned(message), StagedToken::Preserve) => (
                SelectedMailboxPayload::Owned(message),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
            ),
            (OwnedMessagePayload::Owned(message), StagedToken::Reset) => (
                SelectedMailboxPayload::Owned(message),
                dreamvm_process::InboxMessageTokenPurpose::Reset,
            ),
            (OwnedMessagePayload::Recipe(recipe), StagedToken::Preserve) => {
                let (plan, owned) = recipe
                    .as_ref()
                    .clone()
                    .prepare_plan_with_owned()
                    .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;
                let payload = match owned {
                    Some(owned) => SelectedMailboxPayload::BuildOwned { plan, owned },
                    None => SelectedMailboxPayload::Build(plan),
                };
                (payload, dreamvm_process::InboxMessageTokenPurpose::Preserve)
            }
            (OwnedMessagePayload::Recipe(recipe), StagedToken::Reset) => {
                let (plan, owned) = recipe
                    .as_ref()
                    .clone()
                    .prepare_plan_with_owned()
                    .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;
                let payload = match owned {
                    Some(owned) => SelectedMailboxPayload::BuildOwned { plan, owned },
                    None => SelectedMailboxPayload::Build(plan),
                };
                (payload, dreamvm_process::InboxMessageTokenPurpose::Reset)
            }
            (_, StagedToken::Install(_) | StagedToken::InstallEtf(_)) => {
                return Err(ResidentMailboxPublicationFailure::UnsupportedToken);
            }
        };
        self.publish_selected_mailbox_payload(
            target,
            payload,
            token,
            priority,
            wake_target,
            Some(from),
            None,
        )
    }

    /// Publish one cross-scheduler DOWN from an immutable reason owner.
    ///
    /// The watcher-side origin requalifies the exact visible monitor object.
    /// A custom monitor tag is removed only after route and root storage are
    /// prepared, and is restored if signal-batch admission rejects.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_cross_sched_monitor_down(
        &mut self,
        target: &DreamPid,
        ref_: &DreamRef,
        object: &dreamvm_resources::CrossSchedMonitorObject,
        reason: OwnedTerm,
    ) -> SelectedInboundMonitorExitPublication {
        let origin = self
            .with_resident(target, |process| {
                let rare = process.rare_opt()?;
                Some((
                    rare.monitors_out.get(ref_)?.clone(),
                    rare.selected_monitor_tags.contains_key(ref_),
                ))
            })
            .flatten();
        let Some((origin, tagged)) = origin else {
            return SelectedInboundMonitorExitPublication::Settled {
                retirement_incident: false,
                incident: None,
            };
        };
        let object = match (origin, object) {
            (
                dreamvm_process::OutgoingMonitorTarget::Pid(stored),
                dreamvm_resources::CrossSchedMonitorObject::Pid(expected),
            ) if &stored == expected => dreamvm_process::signal_queue::MonitorObject::Pid(stored),
            (
                dreamvm_process::OutgoingMonitorTarget::Name { name, node, .. },
                dreamvm_resources::CrossSchedMonitorObject::Name {
                    name: expected_name,
                    node: expected_node,
                },
            ) if &name == expected_name && &node == expected_node => {
                dreamvm_process::signal_queue::MonitorObject::Name { name, node }
            }
            _ => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
        };
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundMonitorExitPublication::Retry,
        };
        let mut roots = Vec::new();
        let cohort = if tagged {
            if roots.try_reserve_exact(2).is_err() || roots.capacity() != 2 {
                return SelectedInboundMonitorExitPublication::Retry;
            }
            None
        } else {
            match dreamvm_term::OwnedTermCohort::reserve_exact_storage(1) {
                Ok(roots) => Some(roots),
                Err(_) => return SelectedInboundMonitorExitPublication::Retry,
            }
        };
        let recipe = if tagged {
            let tag = self
                .with_resident_mut(target, |process| {
                    process.rare_opt_mut()?.selected_monitor_tags.remove(ref_)
                })
                .flatten();
            let Some(tag) = tag else {
                let incident = retire_selected_send_values((route, reason));
                return SelectedInboundMonitorExitPublication::Fatal {
                    retirement_incident: false,
                    incident,
                };
            };
            roots.push(tag);
            roots.push(reason);
            dreamvm_process::ResidentSignalPublicationRecipe::tagged_down(
                ref_.clone(),
                object,
                roots,
            )
            .expect("one tagged monitor completion retains tag then reason")
        } else {
            let mut roots = cohort.expect("one untagged DOWN reserves exact cohort storage");
            roots.push(reason);
            let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots)
                .expect("one preallocated monitor reason forms one exact cohort");
            dreamvm_process::ResidentSignalPublicationRecipe::down(ref_.clone(), object, roots)
                .expect("one monitor completion retains one exact reason owner")
        };
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                if tagged {
                    let (tag, reason) = recipe
                        .into_tagged_down_sources()
                        .expect("one rejected tagged DOWN retains its exact two roles");
                    let restored = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.with_resident_mut(target, |process| {
                            process
                                .rare_mut()
                                .selected_monitor_tags
                                .insert(ref_.clone(), tag)
                        })
                    }));
                    drop(route);
                    let mut incident = retire_selected_send_values(reason);
                    let restored_exact = match restored {
                        Ok(Some(None)) => true,
                        Ok(Some(Some(replaced))) => {
                            if let Some(later) = retire_selected_send_values(replaced) {
                                if incident.is_none() {
                                    incident = Some(later);
                                } else {
                                    crate::host_attachment::retire_panic_contained(later);
                                }
                            }
                            false
                        }
                        Ok(None) => false,
                        Err(later) => {
                            if incident.is_none() {
                                incident = Some(later);
                            } else {
                                crate::host_attachment::retire_panic_contained(later);
                            }
                            false
                        }
                    };
                    if restored_exact && incident.is_none() {
                        return SelectedInboundMonitorExitPublication::Retry;
                    }
                    return SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident: false,
                        incident,
                    };
                }
                let incident = retire_selected_send_values((route, recipe));
                if incident.is_none() {
                    return SelectedInboundMonitorExitPublication::Retry;
                }
                return SelectedInboundMonitorExitPublication::Fatal {
                    retirement_incident: false,
                    incident,
                };
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundMonitorExitPublication::Settled {
            retirement_incident: false,
            incident,
        }
    }

    /// Publish a monitor-creation failure without the retired raw-term owner
    /// facade.
    ///
    /// The observer origin and its arrival-ordered `DOWN` become visible only
    /// after the exact destination route, signal carrier, reason cohort, and
    /// origin-map seat are all prepared. A retry therefore leaves no monitor
    /// half behind. Once committed, the ordinary selected signal fold removes
    /// that origin while publishing the `DOWN` mailbox message.
    pub(crate) fn publish_selected_immediate_monitor_down(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
        object: dreamvm_process::signal_queue::MonitorObject,
        reason: erly_symbols::Atom,
    ) -> SelectedInboundMonitorExitPublication {
        enum Origin {
            Pid(DreamPid),
            Name { name: AtomIndex, node: AtomIndex },
        }

        let origin = match &object {
            dreamvm_process::signal_queue::MonitorObject::Pid(pid) => Origin::Pid(pid.clone()),
            dreamvm_process::signal_queue::MonitorObject::Name { name, node } => Origin::Name {
                name: name.clone(),
                node: node.clone(),
            },
        };
        let route = match self.state.prepare_resident_delivery_route(observer) {
            Ok(Some(route)) => route,
            Ok(None) => {
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident: None,
                };
            }
            Err(()) => return SelectedInboundMonitorExitPublication::Retry,
        };
        let mut roots = match dreamvm_term::OwnedTermCohort::reserve_exact_storage(1) {
            Ok(roots) => roots,
            Err(_) => return SelectedInboundMonitorExitPublication::Retry,
        };
        roots.push(OwnedTerm::portable_atom(reason));
        let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots)
            .expect("one preallocated immediate DOWN reason forms one exact cohort");
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
            monitor_ref.clone(),
            object,
            roots,
        )
        .expect("one immediate monitor completion retains one exact reason owner");
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                let incident = retire_selected_send_values((route, recipe));
                return if incident.is_some() {
                    SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident: false,
                        incident,
                    }
                } else {
                    SelectedInboundMonitorExitPublication::Retry
                };
            }
        };
        let reserved = self.with_resident_mut(observer, |process| {
            process
                .try_reserve_selected_process_monitor_origin()
                .is_ok()
        });
        match reserved {
            Some(true) => {}
            Some(false) => {
                let incident = retire_selected_send_values(delivery);
                return if incident.is_some() {
                    SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident: false,
                        incident,
                    }
                } else {
                    SelectedInboundMonitorExitPublication::Retry
                };
            }
            None => {
                let incident = retire_selected_send_values(delivery);
                return SelectedInboundMonitorExitPublication::Settled {
                    retirement_incident: false,
                    incident,
                };
            }
        }
        let committed = self.with_resident_mut(observer, |process| match origin {
            Origin::Pid(target) => {
                process.commit_selected_process_monitor_origin(monitor_ref.clone(), target)
            }
            Origin::Name { name, node } => {
                process.commit_selected_process_name_monitor_origin(monitor_ref.clone(), name, node)
            }
        });
        if committed.is_none() {
            let incident = retire_selected_send_values(delivery);
            return SelectedInboundMonitorExitPublication::Settled {
                retirement_incident: false,
                incident,
            };
        }
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let incident =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery).err();
        SelectedInboundMonitorExitPublication::Settled {
            retirement_incident: false,
            incident,
        }
    }

    /// Publish one local cross-scheduler monitor or its immediate `noproc`
    /// DOWN through allocation-complete resident recipes.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_cross_sched_monitor(
        &mut self,
        target: &DreamPid,
        watcher: &DreamPid,
        ref_: &DreamRef,
        registered_name: Option<AtomIndex>,
    ) -> Result<SelectedInboundRelationshipPublication, SelectedInboundMonitorExitPublication> {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                if watcher.local_parts(self.state.identity_domain()).is_none() {
                    let pending = match registered_name {
                        Some(name) => dreamvm_process::PendingDistRelationshipNoproc::MonitorName {
                            name: name.atom().clone(),
                            watcher: watcher.clone(),
                            ref_: ref_.clone(),
                        },
                        None => dreamvm_process::PendingDistRelationshipNoproc::Monitor {
                            local: target.clone(),
                            watcher: watcher.clone(),
                            ref_: ref_.clone(),
                        },
                    };
                    let pending = match self.state.prepare_dist_relationship_noproc(pending) {
                        Ok(pending) => pending,
                        Err(_) => return Ok(SelectedInboundRelationshipPublication::Retry),
                    };
                    self.state.commit_dist_relationship_noproc(pending);
                    return Ok(SelectedInboundRelationshipPublication::Settled { incident: None });
                }
                let object = match registered_name {
                    Some(name) => dreamvm_resources::CrossSchedMonitorObject::Name {
                        name,
                        node: AtomIndex::pack(self.state.local_node(), 0, 0),
                    },
                    None => dreamvm_resources::CrossSchedMonitorObject::Pid(target.clone()),
                };
                return Err(self.publish_selected_cross_sched_monitor_down(
                    watcher,
                    ref_,
                    &object,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc")),
                ));
            }
            Err(()) => return Ok(SelectedInboundRelationshipPublication::Retry),
        };
        let delivery = match route.prepare_process_monitor_with_name(
            ref_.clone(),
            watcher.clone(),
            registered_name,
        ) {
            Ok(delivery) => Some(delivery),
            Err(()) => return Ok(SelectedInboundRelationshipPublication::Retry),
        };
        Ok(self.commit_selected_dist_relationship_delivery(delivery))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn build_selected_inbound_monitor_reason(
        &self,
        reason: dreamvm_resources::SelectedEtfExitReason,
    ) -> Result<(OwnedTerm, bool), SelectedInboundExitRoleBuildFailure> {
        if reason.is_normal() {
            return Ok((
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                false,
            ));
        }
        if reason.is_kill() {
            return Ok((
                OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
                false,
            ));
        }
        if reason.is_noconnection() {
            return Ok((
                OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
                false,
            ));
        }
        let recipe = reason
            .into_recipe()
            .expect("one non-sentinel monitor reason retains its ETF recipe");
        self.build_selected_inbound_exit_role(recipe.as_ref())
    }

    /// Retire one exact `monitor_node` watch after its selected nodedown
    /// message commits.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_selected_node_monitor_down(
        &mut self,
        target: &DreamPid,
        node: &erly_symbols::Atom,
    ) -> bool {
        self.with_resident_mut(target, |process| {
            let Some(at) = process.rare_opt().and_then(|rare| {
                rare.node_monitors
                    .iter()
                    .position(|watched| watched == node)
            }) else {
                return false;
            };
            process.rare_mut().node_monitors.remove(at);
            true
        })
        .unwrap_or(false)
    }

    /// Publish one inbound distribution link or its exact `noproc` response.
    ///
    /// The response batch and destination route are allocation-complete before
    /// the signal producer is touched. If liveness changes at commit, the
    /// prebuilt response replaces the signal without a second allocation.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_link(
        &mut self,
        target: &DreamPid,
        remote: &DreamPid,
    ) -> SelectedInboundRelationshipPublication {
        let pending = dreamvm_process::PendingDistRelationshipNoproc::Link {
            local: target.clone(),
            remote: remote.clone(),
        };
        let noproc = match self.state.prepare_dist_relationship_noproc(pending) {
            Ok(noproc) => noproc,
            Err(_) => return SelectedInboundRelationshipPublication::Retry,
        };
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_dist_link(remote.clone()) {
                Ok(delivery) => Some(delivery),
                Err(_) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };

        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        match delivery {
            None => {
                context.state.commit_dist_relationship_noproc(noproc);
                SelectedInboundRelationshipPublication::Settled { incident: None }
            }
            Some(delivery) => {
                match dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                ) {
                    Ok(true) => SelectedInboundRelationshipPublication::Settled { incident: None },
                    Ok(false) => {
                        context.state.commit_dist_relationship_noproc(noproc);
                        SelectedInboundRelationshipPublication::Settled { incident: None }
                    }
                    Err(incident) => SelectedInboundRelationshipPublication::Settled {
                        incident: Some(incident),
                    },
                }
            }
        }
    }

    /// Publish one inbound pid monitor or its exact `noproc` response.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_monitor(
        &mut self,
        target: &DreamPid,
        watcher: &DreamPid,
        ref_: &DreamRef,
    ) -> SelectedInboundRelationshipPublication {
        let pending = dreamvm_process::PendingDistRelationshipNoproc::Monitor {
            local: target.clone(),
            watcher: watcher.clone(),
            ref_: ref_.clone(),
        };
        let noproc = match self.state.prepare_dist_relationship_noproc(pending) {
            Ok(noproc) => noproc,
            Err(_) => return SelectedInboundRelationshipPublication::Retry,
        };
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_process_monitor(ref_.clone(), watcher.clone()) {
                Ok(delivery) => Some(delivery),
                Err(()) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };

        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        match delivery {
            None => {
                context.state.commit_dist_relationship_noproc(noproc);
                SelectedInboundRelationshipPublication::Settled { incident: None }
            }
            Some(delivery) => {
                match dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                ) {
                    Ok(true) => SelectedInboundRelationshipPublication::Settled { incident: None },
                    Ok(false) => {
                        context.state.commit_dist_relationship_noproc(noproc);
                        SelectedInboundRelationshipPublication::Settled { incident: None }
                    }
                    Err(incident) => SelectedInboundRelationshipPublication::Settled {
                        incident: Some(incident),
                    },
                }
            }
        }
    }

    /// Publish one inbound pid demonitor in the target's signal order.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_demonitor(
        &mut self,
        target: &DreamPid,
        ref_: &DreamRef,
    ) -> SelectedInboundRelationshipPublication {
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_process_demonitor(ref_.clone()) {
                Ok(delivery) => Some(delivery),
                Err(()) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };
        self.commit_selected_dist_relationship_delivery(delivery)
    }

    /// Commit one host-requested demonitor through the selected relationship
    /// authority without exposing either resident endpoint.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_selected_host_demonitor(
        &mut self,
        observer: &DreamPid,
        reference: &DreamRef,
    ) -> Result<bool, ()> {
        let target = self
            .with_resident(observer, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(reference).cloned())
            })
            .flatten();
        let Some(target) = target else {
            return Ok(false);
        };

        if matches!(&target, OutgoingMonitorTarget::TimeOffset) {
            let registry = self.state.clock_monitor_registry();
            let mut cohort = registry.lock();
            if !cohort.prepare_remove(observer, reference).map_err(|_| ())? {
                return Err(());
            }
            let locator = cohort.remove_prepared(observer, reference);
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            let active = ResidentCallbackContext::commit_selected_process_demonitor(
                &mut context,
                observer,
                None,
                reference,
            );
            drop(cohort);
            drop(locator);
            return Ok(active);
        }
        let cleanup_target = match target {
            OutgoingMonitorTarget::TimeOffset => {
                unreachable!("clock target withdrawn under its original cohort above")
            }

            OutgoingMonitorTarget::Pid(target)
                if target.local_parts(self.state.identity_domain()).is_none() =>
            {
                let pending = dreamvm_process::PendingDistDemonitor {
                    watcher: observer.clone(),
                    target: dreamvm_process::DistMonitorTarget::Pid(target),
                    ref_: reference.clone(),
                };
                let admission = self
                    .state
                    .prepare_selected_dist_demonitor(pending)
                    .map_err(|_| ())?;
                self.state.commit_selected_dist_demonitor(admission);
                None
            }
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: _,
            } if node.atom() != &self.state.local_node() => {
                let pending = dreamvm_process::PendingDistDemonitor {
                    watcher: observer.clone(),
                    target: dreamvm_process::DistMonitorTarget::Name {
                        node: node.into(),
                        name: name.into(),
                    },
                    ref_: reference.clone(),
                };
                let admission = self
                    .state
                    .prepare_selected_dist_demonitor(pending)
                    .map_err(|_| ())?;
                self.state.commit_selected_dist_demonitor(admission);
                None
            }
            OutgoingMonitorTarget::Pid(target) if self.home_is_local(&target) => Some(target),
            OutgoingMonitorTarget::Pid(target) => {
                let route = self
                    .state
                    .prepare_resident_delivery_route(&target)?
                    .ok_or(())?;
                let delivery = route.prepare_process_demonitor(reference.clone())?;
                let mut context = ResidentCallbackContext {
                    state: &mut self.state,
                    residents: ResidentAccess::Unleased(&mut self.residents),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                if let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                ) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                None
            }
            OutgoingMonitorTarget::Name { .. } => None,
        };

        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        Ok(ResidentCallbackContext::commit_selected_process_demonitor(
            &mut context,
            observer,
            cleanup_target.as_ref(),
            reference,
        ))
    }

    /// Publish one inbound group-leader update after exact route preparation.
    ///
    /// Both identities are rootless. The destination route and boxed signal
    /// are nevertheless reserved before the durable distribution front may
    /// advance, so inbox pressure returns `Retry` without losing the event.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_group_leader(
        &mut self,
        target: &DreamPid,
        leader: &DreamPid,
    ) -> SelectedInboundRelationshipPublication {
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_dist_group_leader(leader.clone()) {
                Ok(delivery) => Some(delivery),
                Err(_) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };
        self.commit_selected_dist_relationship_delivery(delivery)
    }

    /// Publish one inbound registered-name monitor against its resolved pid.
    ///
    /// Both the wire `noproc` outcome and the ref-to-pid binding are prepared
    /// before the resident signal. A route race therefore selects one complete
    /// terminal without repeating the name lookup or allocating after effect.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_name_monitor(
        &mut self,
        peer_node: &erly_symbols::NodeName,
        name: erly_symbols::Atom,
        target: Option<DreamPid>,
        watcher: &DreamPid,
        ref_: &DreamRef,
    ) -> SelectedInboundRelationshipPublication {
        let registered_name = AtomIndex::pack(name.clone(), 0, 0);
        let pending = dreamvm_process::PendingDistRelationshipNoproc::MonitorName {
            name,
            watcher: watcher.clone(),
            ref_: ref_.clone(),
        };
        let noproc = match self.state.prepare_dist_relationship_noproc(pending) {
            Ok(noproc) => noproc,
            Err(_) => return SelectedInboundRelationshipPublication::Retry,
        };
        let Some(target) = target else {
            self.state.commit_dist_relationship_noproc(noproc);
            return SelectedInboundRelationshipPublication::Settled { incident: None };
        };
        let binding = match self.state.prepare_inbound_dist_name_monitor_bind(
            peer_node.clone(),
            ref_.clone(),
            target.clone(),
        ) {
            Ok(binding) => binding,
            Err(dreamvm_process::PreparedDistNameMonitorBindFailure::Storage) => {
                return SelectedInboundRelationshipPublication::Retry;
            }
            Err(dreamvm_process::PreparedDistNameMonitorBindFailure::Occupied) => {
                return SelectedInboundRelationshipPublication::Settled { incident: None };
            }
        };
        let delivery = match self.state.prepare_resident_delivery_route(&target) {
            Ok(Some(route)) => match route.prepare_process_monitor_with_name(
                ref_.clone(),
                watcher.clone(),
                Some(registered_name),
            ) {
                Ok(delivery) => Some(delivery),
                Err(()) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };

        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        match delivery {
            None => {
                drop(binding);
                context.state.commit_dist_relationship_noproc(noproc);
                SelectedInboundRelationshipPublication::Settled { incident: None }
            }
            Some(delivery) => {
                match dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut context,
                    delivery,
                ) {
                    Ok(true) => {
                        context.state.commit_inbound_dist_name_monitor_bind(binding);
                        SelectedInboundRelationshipPublication::Settled { incident: None }
                    }
                    Ok(false) => {
                        drop(binding);
                        context.state.commit_dist_relationship_noproc(noproc);
                        SelectedInboundRelationshipPublication::Settled { incident: None }
                    }
                    Err(incident) => {
                        context.state.commit_inbound_dist_name_monitor_bind(binding);
                        SelectedInboundRelationshipPublication::Settled {
                            incident: Some(incident),
                        }
                    }
                }
            }
        }
    }

    /// Publish one ref-keyed registered-name demonitor without a second lookup.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_name_demonitor(
        &mut self,
        peer_node: &erly_symbols::NodeName,
        ref_: &DreamRef,
    ) -> SelectedInboundRelationshipPublication {
        let Some(target) = self.state.inbound_dist_name_monitor_target(peer_node, ref_) else {
            return SelectedInboundRelationshipPublication::Settled { incident: None };
        };
        let delivery = match self.state.prepare_resident_delivery_route(&target) {
            Ok(Some(route)) => match route.prepare_process_demonitor(ref_.clone()) {
                Ok(delivery) => Some(delivery),
                Err(()) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };
        if !self
            .state
            .commit_inbound_dist_name_demonitor(peer_node, ref_, &target)
        {
            return SelectedInboundRelationshipPublication::Settled { incident: None };
        }
        self.commit_selected_dist_relationship_delivery(delivery)
    }

    /// Publish one inbound distribution unlink after exact route preparation.
    ///
    /// The connection removes its link half before FIFO admission and emits
    /// the correlated wire acknowledgement before this resident effect. A
    /// missing local target is therefore a settled no-op.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_unlink(
        &mut self,
        target: &DreamPid,
        remote: &DreamPid,
        id: u64,
    ) -> SelectedInboundRelationshipPublication {
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_dist_unlink(remote.clone(), id) {
                Ok(delivery) => Some(delivery),
                Err(_) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };
        self.commit_selected_dist_relationship_delivery(delivery)
    }

    /// Publish one inbound distribution unlink acknowledgement.
    ///
    /// The signal's exact unlink id remains scalar and is interpreted only by
    /// the destination process, which makes duplicates and stale ids no-ops.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_unlink_ack(
        &mut self,
        target: &DreamPid,
        remote: &DreamPid,
        id: u64,
    ) -> SelectedInboundRelationshipPublication {
        let delivery = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => match route.prepare_dist_unlink_ack(remote.clone(), id) {
                Ok(delivery) => Some(delivery),
                Err(_) => return SelectedInboundRelationshipPublication::Retry,
            },
            Ok(None) => None,
            Err(()) => return SelectedInboundRelationshipPublication::Retry,
        };
        self.commit_selected_dist_relationship_delivery(delivery)
    }

    #[cfg(feature = "beam")]
    fn commit_selected_dist_relationship_delivery(
        &mut self,
        delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ) -> SelectedInboundRelationshipPublication {
        let Some(delivery) = delivery else {
            return SelectedInboundRelationshipPublication::Settled { incident: None };
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        match dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery) {
            Ok(_) => SelectedInboundRelationshipPublication::Settled { incident: None },
            Err(incident) => SelectedInboundRelationshipPublication::Settled {
                incident: Some(incident),
            },
        }
    }

    /// Build and publish one inbound value to an off-VM channel alias.
    ///
    /// The exact one-shot route stays reserved while the immutable ETF recipe
    /// builds through a private zero-root owner. Every retry gate precedes the
    /// owner swap and restores that reservation. After success, the carried
    /// sequence token retires before the route commits and invokes its external
    /// callback, matching the selected native channel-send ordering without
    /// fabricating a process or resident root inventory.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_channel_alias_envelope(
        &mut self,
        alias: &DreamRef,
        message: OwnedMessageEnvelope,
    ) -> SelectedInboundChannelAliasPublication {
        use dreamvm_gc::OffVmOwnedTermBuildFailure as BuildFailure;
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            RegionSetOwnerBuildRejection, RegionSetTermBuildRejection,
            TermBuildPlanPreparationRejection,
        };

        let reservation = match self.state.prepare_selected_channel_reply(alias) {
            Ok(Some(reservation)) => reservation,
            Ok(None) => return SelectedInboundChannelAliasPublication::Missing,
            Err(()) => return SelectedInboundChannelAliasPublication::Retry,
        };
        let (payload, token, _priority, _from) = message.into_parts();
        let payload = match payload {
            OwnedMessagePayload::Etf(payload) => payload,
            other => {
                let incident = retire_selected_send_values((reservation, other, token));
                return SelectedInboundChannelAliasPublication::Fatal {
                    retirement_incident: incident.is_some(),
                    incident,
                };
            }
        };
        let plan = match payload.prepare_plan() {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                if let Some(incident) = retire_selected_send_values((reservation, payload, token)) {
                    return SelectedInboundChannelAliasPublication::Fatal {
                        retirement_incident: true,
                        incident: Some(incident),
                    };
                }
                return SelectedInboundChannelAliasPublication::Retry;
            }
            Err(_) => {
                let incident = retire_selected_send_values((reservation, payload, token));
                return SelectedInboundChannelAliasPublication::Fatal {
                    retirement_incident: incident.is_some(),
                    incident,
                };
            }
        };
        let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        );
        let (owned, retirement_incident) = match built {
            Ok(ready) => ready,
            Err(
                BuildFailure::Owner(RegionSetOwnerBuildRejection::AllocationFailure)
                | BuildFailure::Preparation(PreparationFailure::Plan(
                    TermBuildPlanPreparationRejection::Allocation,
                ))
                | BuildFailure::Preparation(PreparationFailure::RootScratchAllocationFailure)
                | BuildFailure::Build(RegionSetTermBuildRejection::Allocation),
            ) => {
                if let Some(incident) = retire_selected_send_values((reservation, payload, token)) {
                    return SelectedInboundChannelAliasPublication::Fatal {
                        retirement_incident: true,
                        incident: Some(incident),
                    };
                }
                return SelectedInboundChannelAliasPublication::Retry;
            }
            Err(failure) => {
                let postcommit = failure.is_postcommit();
                let mut first = None;
                retain_first_panic(
                    retire_selected_send_values(payload).map_or(Ok(()), Err),
                    &mut first,
                );
                retain_first_panic(
                    retire_selected_send_values(token).map_or(Ok(()), Err),
                    &mut first,
                );
                if postcommit {
                    let (sender, request) = self.state.commit_selected_channel_reply(reservation);
                    retain_first_panic(
                        retire_selected_send_values(sender).map_or(Ok(()), Err),
                        &mut first,
                    );
                    retain_first_panic(
                        retire_selected_send_values(request).map_or(Ok(()), Err),
                        &mut first,
                    );
                } else {
                    retain_first_panic(
                        retire_selected_send_values(reservation).map_or(Ok(()), Err),
                        &mut first,
                    );
                }
                return SelectedInboundChannelAliasPublication::Fatal {
                    retirement_incident: first.is_some(),
                    incident: first,
                };
            }
        };

        let mut incident = None;
        retain_first_panic(
            retire_selected_send_values(payload).map_or(Ok(()), Err),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(token).map_or(Ok(()), Err),
            &mut incident,
        );
        let (sender, request) = self.state.commit_selected_channel_reply(reservation);
        // An accepted reply remains terminal after an earlier source-retirement
        // incident. Invoke its callback and retire its request independently.
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(sender) = sender {
                    sender.send_owned(owned);
                } else {
                    drop(owned);
                }
            })),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(request).map_or(Ok(()), Err),
            &mut incident,
        );
        match incident {
            Some(incident) => SelectedInboundChannelAliasPublication::Fatal {
                retirement_incident,
                incident: Some(incident),
            },
            None => SelectedInboundChannelAliasPublication::Installed {
                retirement_incident,
            },
        }
    }

    /// Publish a VM-generated system payload (profile, process-group and
    /// system-monitor events) through its exact owner route, which reaches a
    /// recipient homed on any scheduler. A dead recipient consumes the event.
    /// Prepublication refusal leaves the caller's captured edge available.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_system_message(
        &mut self,
        target: &DreamPid,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), ()> {
        self.publish_selected_generated_message(
            target,
            plan,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        )
    }

    #[cfg(feature = "beam")]
    fn try_publish_selected_generated_message_quiet_local(
        &mut self,
        target: &DreamPid,
        route: &dreamvm_process::PreparedResidentDeliveryRoute,
        plan: &mut Option<PreparedTermBuildPlan>,
        from: &dreamvm_resources::SelectedMessageFrom,
    ) -> Option<Result<(), ()>> {
        if self.resident_execution_kind(target) != Some(ResidentExecutionKind::Beam) {
            return None;
        }
        let vm_registries = self.vm_registries.clone();
        let atom_table = Arc::clone(&self.atom_table);
        let Ok((state, residents, absence)) = self.split_resident_gc_owner(target) else {
            return None;
        };
        let mut owner_ctx = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let mut outcome: Option<Result<(), ()>> = None;
        route.with_quiet_owner_local_message_copy(
            &mut owner_ctx,
            |owner_ctx, target_pid, action| {
                let term_lease = owner_ctx.state.term_domain_lease();
                let state_roots = owner_ctx.state.gc_root_authorities();
                let ResidentAccess::Unleased(store) = &mut owner_ctx.residents else {
                    return;
                };
                if store
                    .resident_has_pending_owner_exit(&target_pid)
                    .unwrap_or(true)
                {
                    return;
                }
                let Ok(Some(mut lease)) = store.lease_pid(&target_pid) else {
                    return;
                };
                let result = lease.with_active_beam(|scope| {
                    let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                    if !is_guarded_quiet_local_beam_eligible(&resident, &heap_scope, task) {
                        return Ok(None);
                    }
                    let Ok(routes) = prepare_selected_receive_trace_routes(
                        vm_registries.as_deref(),
                        resident.process_mut(),
                    ) else {
                        return Ok(None);
                    };
                    if !routes.is_empty() {
                        return Ok(None);
                    }
                    let _ = from;
                    let mut output_vec = Vec::new();
                    if output_vec.try_reserve_exact(1).is_err() {
                        return Ok(None);
                    }
                    output_vec.push(heap_scope.non_value());
                    let mut output = output_vec.into_boxed_slice();
                    let reservation = match resident
                        .process_mut()
                        .with_empty_owner_local_arrival_frontier(|process| {
                            process
                                .inbox
                                .reserve_message_insertion_with_mode(
                                    dreamvm_process::InboxMessageTokenPurpose::Preserve,
                                    false,
                                    output.len(),
                                    dreamvm_process::inbox::InboxMessageDataMode::OnHeap,
                                )
                                .ok()
                        }) {
                        Some(reservation) => reservation,
                        None => return Ok(None),
                    };
                    let incoming_message_allocation =
                        heap_scope.incoming_message_allocation(true, task.interp.stack_words);
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let root_plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let authorities = BeamResidentRootAuthorities {
                        state: state_roots,
                        store,
                    };
                    let mut task_roots = task.split_gc_roots();
                    let root_scope = RootScope::split_running(
                        resident.process_mut(),
                        &mut task_roots,
                        TaskNativeOwnerAuthority { absence },
                        x_extent,
                        y_extent,
                        authorities,
                    );
                    let inventory = RunningRootInventory::new(root_scope, root_plan);
                    let built_plan = plan
                        .take()
                        .expect("qualified quiet-local build retains its original plan");
                    let installed = match install_selected_built_mailbox_message(
                        &mut heap_scope,
                        term_lease,
                        incoming_message_allocation,
                        inventory,
                        &atom_table,
                        built_plan,
                        &mut output,
                        None,
                    ) {
                        Ok(installed) => installed,
                        Err(_) => {
                            resident
                                .process_mut()
                                .inbox
                                .cancel_message_insertion(reservation)
                                .expect("an exclusive destination retains its reservation");
                            return Err(());
                        }
                    };
                    if installed.retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::generated_message",
                            "direct generated message build contained an owner-retirement panic"
                        );
                    }
                    let marker_units = resident
                        .process_mut()
                        .inbox
                        .publish_reserved_messages_with_fragment_span(
                            reservation,
                            output,
                            installed.fragment_words,
                            installed.fragment_span,
                        );
                    resident.process_mut().add_signal_count_units(marker_units);
                    let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                        ResidentExecutionKind::Beam,
                        resident.process_mut(),
                        true,
                        Some(task),
                        false,
                    );
                    Ok(Some((wake, disposition)))
                });
                match result {
                    Ok(Ok(Some((_wake, disposition)))) => {
                        if finish_selected_lease_disposition(lease, disposition).is_err() {
                            owner_ctx.residents.commit_pending(action);
                        }
                        outcome = Some(Ok(()));
                    }
                    Ok(Ok(None)) => {
                        let _ = lease.restore_origin();
                    }
                    Ok(Err(())) => {
                        let _ = lease.restore_origin();
                        outcome = Some(Err(()));
                    }
                    Err(_) => {
                        let _ = lease.restore_origin();
                    }
                }
            },
        );
        outcome
    }

    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_generated_message(
        &mut self,
        target: &DreamPid,
        plan: PreparedTermBuildPlan,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<(), ()> {
        let Some(route) = self
            .state
            .prepare_resident_delivery_route(target)
            .map_err(|_| ())?
        else {
            return Ok(());
        };
        let mut plan = Some(plan);
        if let Some(result) = self
            .try_publish_selected_generated_message_quiet_local(target, &route, &mut plan, &from)
        {
            return result;
        }
        let plan = plan.expect("fallback retains its original build plan");
        let (payload, retirement_incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        )
        .map_err(|_| ())?;
        if retirement_incident {
            tracing::error!(target: "dreamvm_sched::generated_message",
                "generated payload build contained an owner-retirement panic");
        }
        let message = match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
            payload, from,
        ) {
            Ok(message) => message,
            Err(payload) => {
                if let Some(incident) = retire_selected_send_values(payload) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
        };
        let delivery = match route.prepare_user_message_recover(message) {
            Ok(delivery) => delivery,
            Err((route, message)) => {
                if let Some(incident) = retire_selected_send_values((route, message)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
        };
        // Commit owns accepted arrival entries, including sibling-home notices.
        // A contained postpublication incident must never replay the edge.
        if let Err(incident) = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "quiet local async IO delivery borrows the exact prepared words, route, and destination kernel"
    )]
    fn try_publish_classic_async_io_quiet_local(
        &mut self,
        caller: &DreamPid,
        route: &dreamvm_process::PreparedResidentDeliveryRoute,
        listener: &dreamvm_term::Port,
        tag_word: dreamvm_term::ExecutionWord,
        ref_word: dreamvm_term::ExecutionWord,
        direct: &PreparedClassicAsyncIoDirect<'_>,
        young_capacity_need: usize,
    ) -> bool {
        if self.resident_execution_kind(caller) != Some(ResidentExecutionKind::Beam) {
            return false;
        }
        let vm_registries = self.vm_registries.clone();
        let Ok((state, residents, absence)) = self.split_resident_gc_owner(caller) else {
            return false;
        };
        let mut owner_ctx = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        let mut published = false;
        route.with_quiet_owner_local_message_copy(
            &mut owner_ctx,
            |owner_ctx, target_pid, action| {
                let term_lease = owner_ctx.state.term_domain_lease();
                let state_roots = owner_ctx.state.gc_root_authorities();
                let ResidentAccess::Unleased(store) = &mut owner_ctx.residents else {
                    return;
                };
                if store
                    .resident_has_pending_owner_exit(&target_pid)
                    .unwrap_or(true)
                {
                    return;
                }
                let Ok(Some(mut lease)) = store.lease_pid(&target_pid) else {
                    return;
                };
                let result = lease.with_active_beam(|scope| {
                    enum DirectBuildAttempt {
                        Published((ResidentDeliveryWake, PeerDisposition)),
                        OutOfSpace(Box<[dreamvm_term::ExecutionWord]>),
                        Declined,
                    }

                    let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                    let mut store = Some(store);
                    if !is_guarded_quiet_local_beam_eligible(&resident, &heap_scope, task) {
                        return Err(());
                    }
                    let routes = prepare_selected_receive_trace_routes(
                        vm_registries.as_deref(),
                        resident.process_mut(),
                    )?;
                    if !routes.is_empty() {
                        return Err(());
                    }
                    let mut output_vec = Vec::new();
                    if output_vec.try_reserve_exact(1).is_err() {
                        return Err(());
                    }
                    output_vec.push(heap_scope.non_value());
                    let output = output_vec.into_boxed_slice();

                    let try_direct_install =
                        |resident: &mut crate::resident_store::ActiveBeamResidentScope<'_>,
                         heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                         task: &crate::Task,
                         mut output: Box<[dreamvm_term::ExecutionWord]>|
                         -> DirectBuildAttempt {
                            resident
                                .process_mut()
                                .with_empty_owner_local_arrival_frontier(|process| {
                                    let Ok(reservation) =
                                        process.inbox.reserve_message_insertion_with_mode(
                                            dreamvm_process::InboxMessageTokenPurpose::Preserve,
                                            false,
                                            output.len(),
                                            dreamvm_process::inbox::InboxMessageDataMode::OnHeap,
                                        )
                                    else {
                                        return Some(DirectBuildAttempt::Declined);
                                    };
                                    match heap_scope.with_stopped_young_cursor(
                                        term_lease,
                                        |cursor| {
                                            build_classic_async_io_direct_term(
                                                cursor, listener, tag_word, ref_word, direct,
                                            )
                                        },
                                    ) {
                                        Ok(Some(msg_word)) => {
                                            output[0] = msg_word;
                                            let marker_units = process
                                                .inbox
                                                .publish_reserved_messages_with_fragment_span(
                                                    reservation,
                                                    output,
                                                    0,
                                                    None,
                                                );
                                            process.add_signal_count_units(marker_units);
                                            let (wake, disposition) =
                                                ResidentCallbackContext::classify_delivery_wake(
                                                    ResidentExecutionKind::Beam,
                                                    process,
                                                    true,
                                                    Some(task),
                                                    false,
                                                );
                                            Some(DirectBuildAttempt::Published((wake, disposition)))
                                        }
                                        Ok(None) => {
                                            process
                                        .inbox
                                        .cancel_message_insertion(reservation)
                                        .expect("an exclusive destination retains its reservation");
                                            Some(DirectBuildAttempt::OutOfSpace(output))
                                        }
                                        Err(_) => {
                                            process
                                        .inbox
                                        .cancel_message_insertion(reservation)
                                        .expect("an exclusive destination retains its reservation");
                                            Some(DirectBuildAttempt::Declined)
                                        }
                                    }
                                })
                                .unwrap_or(DirectBuildAttempt::Declined)
                        };

                    let output =
                        match try_direct_install(&mut resident, &mut heap_scope, task, output) {
                            DirectBuildAttempt::Published(done) => return Ok(done),
                            DirectBuildAttempt::Declined => return Err(()),
                            DirectBuildAttempt::OutOfSpace(output) => output,
                        };

                    let can_grow = !resident.process().has_deferred_message_builders()
                        && !resident.process().has_pending_persistent_literal_release()
                        && resident.process().flags.max_heap_size.is_none()
                        && resident.process().flags.gc_request.is_none()
                        && resident.process().flags.effective_trace_flags()
                            & dreamvm_trace::flags::TRACE_GC
                            == 0;
                    if !can_grow {
                        return Err(());
                    }

                    let before = heap_scope.observation();
                    let kind = if before.minor_escalates
                        || (before.young_survivor_len != 0
                            && before.old_len.saturating_add(before.young_survivor_len)
                                > before.old_limit)
                        || before.bin_old_vheap >= before.bin_old_vheap_size
                    {
                        dreamvm_term::RegionSetCollectionKind::Full
                    } else {
                        dreamvm_term::RegionSetCollectionKind::Minor
                    };
                    let min_heap_size = resident.process().flags.min_heap_size;
                    let stack_guard = task
                        .interp
                        .stack_words
                        .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                    let capacity = dreamvm_gc::ProcessRegionCollectionCapacity::new(
                        stack_guard,
                        stack_guard,
                        young_capacity_need,
                    );
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let root_plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    task.interp.seed_activated_dispatch_module(&task.module);
                    let Some(authority) = task.interp.current_dispatch_literal_semantic_authority()
                    else {
                        return Err(());
                    };
                    let off_heap = resident.process().message_queue_data_off_heap();
                    let mut task_roots = task.split_gc_roots();
                    let roots = RootScope::split_running(
                        resident.process_mut(),
                        &mut task_roots,
                        TaskNativeOwnerAuthority {
                            absence: absence.reborrow(),
                        },
                        x_extent,
                        y_extent,
                        BeamResidentRootAuthorities {
                            state: state_roots,
                            store: store
                                .take()
                                .expect("inline async IO growth consumes store once"),
                        },
                    );
                    let inventory = RunningRootInventory::new(roots, root_plan);
                    let mut zero = None;
                    let collected = authority.consume(|capability| {
                        heap_scope
                            .collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                                term_lease,
                                &capability,
                                kind,
                                min_heap_size,
                                capacity,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let excluded =
                                        off_heap.then(|| inventory.selected_mailbox_root_range());
                                    let (roots, zero_roots, post) =
                                        inventory.into_process_region_collection_parts();
                                    zero = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                        roots, post, excluded,
                                    ))
                                },
                            )
                    });
                    drop(zero);
                    let collected = collected.map_err(|_| ())?;
                    let process = resident.process_mut();
                    process
                        .inbox
                        .collection_completed(process.message_queue_data_off_heap());
                    if collected.retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::generated_message",
                            "inline async IO collection contained owner retirement panic"
                        );
                    }

                    match try_direct_install(&mut resident, &mut heap_scope, task, output) {
                        DirectBuildAttempt::Published(done) => Ok(done),
                        DirectBuildAttempt::OutOfSpace(_) | DirectBuildAttempt::Declined => Err(()),
                    }
                });
                match result {
                    Ok(Ok((_wake, disposition))) => {
                        if finish_selected_lease_disposition(lease, disposition).is_err() {
                            owner_ctx.residents.commit_pending(action);
                        }
                        published = true;
                    }
                    Ok(Err(())) | Err(_) => {
                        let _ = lease.restore_origin();
                    }
                }
            },
        );
        published
    }

    /// Publish the original async IO receipt under its destination acceptance guard.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_classic_async_io(
        &mut self,
        operation: &mut dreamvm_port::PendingClassicAsyncIo,
    ) -> bool {
        if !operation.caller_is_live() {
            return true;
        }
        if operation.delivery_mut().is_none() {
            let (caller, listener, reference) = operation.destination();
            let caller = caller.clone();
            let listener = listener.clone();
            let from = dreamvm_resources::SelectedMessageFrom::Port(listener.clone());
            let Some(route) = self
                .state
                .prepare_resident_delivery_route(&caller)
                .ok()
                .flatten()
            else {
                return false;
            };
            let direct = operation.direct_result();
            let (payload, retirement_incident) = match direct {
                None => return false,
                Some(dreamvm_port::ClassicAsyncIoDirectResult::PlanFallback) => {
                    let plan = match PreparedTermBuildPlan::build(0, |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let tag = builder.atom(erly_symbols::Atom::known("inet_async"))?;
                        let listener = builder.port(listener)?;
                        let reference = builder.small(i64::from(reference))?;
                        let result = operation.build_result(builder)?;
                        let result = builder.tuple(&[tag, listener, reference, result])?;
                        builder.select_result(result)
                    }) {
                        Ok(plan) => plan,
                        Err(_) => return false,
                    };
                    match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        self.state.term_domain_lease(),
                        plan,
                        |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                    ) {
                        Ok(value) => value,
                        Err(_) => return false,
                    }
                }
                Some(direct_kind) => {
                    let word_proof = dreamvm_term::execution_word_proof();
                    let Ok(inet_async_atom) = self.atom_table.intern("inet_async") else {
                        return false;
                    };
                    let Ok(tag_word) = word_proof.atom(inet_async_atom.index()) else {
                        return false;
                    };
                    let Ok(ref_word) = word_proof.small(i64::from(reference)) else {
                        return false;
                    };
                    let (prepared_direct, young_capacity, cold_capacity) = match direct_kind {
                        dreamvm_port::ClassicAsyncIoDirectResult::Ok => {
                            let Ok(ok_atom) = self.atom_table.intern("ok") else {
                                return false;
                            };
                            let Ok(ok_word) = word_proof.atom(ok_atom.index()) else {
                                return false;
                            };
                            (PreparedClassicAsyncIoDirect::Ok(ok_word), 16, 1)
                        }
                        dreamvm_port::ClassicAsyncIoDirectResult::Error(reason) => {
                            let Ok(err_atom) = self.atom_table.intern("error") else {
                                return false;
                            };
                            let Ok(reason_atom) = self.atom_table.intern(reason.as_str()) else {
                                return false;
                            };
                            let (Ok(err_word), Ok(reason_word)) = (
                                word_proof.atom(err_atom.index()),
                                word_proof.atom(reason_atom.index()),
                            ) else {
                                return false;
                            };
                            (
                                PreparedClassicAsyncIoDirect::Error {
                                    err: err_word,
                                    reason: reason_word,
                                },
                                16,
                                1,
                            )
                        }
                        dreamvm_port::ClassicAsyncIoDirectResult::TcpBytes {
                            bytes,
                            binary_mode,
                            header,
                        } => {
                            let Ok(ok_atom) = self.atom_table.intern("ok") else {
                                return false;
                            };
                            let Ok(ok_word) = word_proof.atom(ok_atom.index()) else {
                                return false;
                            };
                            let header_len = header as usize;
                            let (payload_words, extra_cold) = if binary_mode && header_len == 0 {
                                if bytes.len() <= 64 {
                                    (2 + bytes.len().div_ceil(8), 0)
                                } else {
                                    (6, 1)
                                }
                            } else if binary_mode && header_len <= bytes.len() {
                                let tail_len = bytes.len() - header_len;
                                let (tail_words, cold) = if tail_len <= 64 {
                                    (2 + tail_len.div_ceil(8), 0)
                                } else {
                                    (6, 1)
                                };
                                (
                                    tail_words.saturating_add(header_len.saturating_mul(2)),
                                    cold,
                                )
                            } else {
                                (bytes.len().saturating_mul(2), 0)
                            };
                            let Some(young_capacity) = payload_words.checked_add(32) else {
                                return false;
                            };
                            (
                                PreparedClassicAsyncIoDirect::TcpBytes {
                                    ok: ok_word,
                                    bytes,
                                    binary_mode,
                                    header,
                                },
                                young_capacity,
                                1 + extra_cold,
                            )
                        }
                        dreamvm_port::ClassicAsyncIoDirectResult::PlanFallback => unreachable!(),
                    };
                    if self.try_publish_classic_async_io_quiet_local(
                        &caller,
                        &route,
                        &listener,
                        tag_word,
                        ref_word,
                        &prepared_direct,
                        young_capacity,
                    ) {
                        return true;
                    }
                    let built = dreamvm_gc::ProcessHeap::build_off_vm_young_term(
                        self.state.term_domain_lease(),
                        young_capacity,
                        cold_capacity,
                        |cursor| {
                            build_classic_async_io_direct_term(
                                cursor,
                                &listener,
                                tag_word,
                                ref_word,
                                &prepared_direct,
                            )
                        },
                    );
                    match built {
                        Ok(value) => value,
                        Err(retirement_incident) => {
                            if retirement_incident {
                                tracing::error!(target: "dreamvm_sched::generated_message", "async accept payload build contained owner retirement panic");
                            }
                            return false;
                        }
                    }
                }
            };
            if retirement_incident {
                tracing::error!(target: "dreamvm_sched::generated_message", "async accept payload build contained owner retirement panic");
            }
            let message =
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    payload, from,
                ) {
                    Ok(message) => message,
                    Err(payload) => {
                        if let Some(incident) = retire_selected_send_values(payload) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return false;
                    }
                };
            let delivery = match route.prepare_user_message_recover(message) {
                Ok(delivery) => delivery,
                Err((route, message)) => {
                    for incident in [
                        retire_selected_send_values(route),
                        retire_selected_send_values(message),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return false;
                }
            };
            *operation.delivery_mut() = Some(delivery);
        }
        let mut delivery = operation.delivery_mut().take();
        let mut committed = false;
        let result = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_message_delivery_with(
                owner,
                delivery.take().expect("same original async IO message"),
                || {
                    committed = true;
                    true
                },
            )
        });
        let accepted = match result {
            Ok(Ok(accepted)) => accepted,
            Ok(Err(original)) => {
                delivery = Some(original);
                false
            }
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                committed
            }
        };
        *operation.delivery_mut() = delivery;
        accepted
    }

    /// Publish one original async accept under its destination acceptance guard.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_classic_async_accept(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        operation: &mut dreamvm_port::PendingClassicAsyncAccept,
    ) -> bool {
        if operation.prepare_ready(table).is_err() {
            return false;
        }
        if operation.delivery_mut().is_none() {
            let (caller, listener, reference) = operation.destination();
            let listener = listener.clone();
            let result = match operation.result_identity() {
                Some(Ok(port)) => Ok(port.clone()),
                Some(Err(reason)) => Err(reason),
                None => return false,
            };
            let from = dreamvm_resources::SelectedMessageFrom::Port(listener.clone());
            let plan = match PreparedTermBuildPlan::build(0, move |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let tag = builder.atom(erly_symbols::Atom::known("inet_async"))?;
                let listener = builder.port(listener)?;
                let reference = builder.small(i64::from(reference))?;
                let result = match result {
                    Ok(port) => {
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        let port = builder.port(port)?;
                        builder.tuple(&[ok, port])?
                    }
                    Err(reason) => {
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let reason = builder.atom(reason)?;
                        builder.tuple(&[error, reason])?
                    }
                };
                let result = builder.tuple(&[tag, listener, reference, result])?;
                builder.select_result(result)
            }) {
                Ok(plan) => plan,
                Err(_) => return false,
            };
            let Some(route) = self
                .state
                .prepare_resident_delivery_route(caller)
                .ok()
                .flatten()
            else {
                return false;
            };
            let (payload, retirement_incident) =
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    self.state.term_domain_lease(),
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                ) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
            if retirement_incident {
                tracing::error!(target: "dreamvm_sched::generated_message", "async accept payload build contained owner retirement panic");
            }
            let message =
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    payload, from,
                ) {
                    Ok(message) => message,
                    Err(payload) => {
                        if let Some(incident) = retire_selected_send_values(payload) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return false;
                    }
                };
            let delivery = match route.prepare_user_message_recover(message) {
                Ok(delivery) => delivery,
                Err((route, message)) => {
                    for incident in [
                        retire_selected_send_values(route),
                        retire_selected_send_values(message),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return false;
                }
            };
            *operation.delivery_mut() = Some(delivery);
        }
        let vm = self.vm_registries.as_ref().map(Arc::clone);
        let mut sessions = vm.as_ref().map(|vm| vm.trace_write());
        let mut birth = None;
        if let Some(Ok(port)) = operation.result_identity()
            && sessions
                .as_ref()
                .is_some_and(|sessions| sessions.has_selected_new_port_trace())
        {
            let domain = table.identity_domain();
            let identity =
                dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain)
                    .expect("original pending async child belongs to the Home VM");
            birth = match sessions
                .as_mut()
                .expect("same trace guard")
                .prepare_selected_port_trace_birth(identity, domain)
            {
                Ok(birth) => Some(birth),
                Err(_) => return false,
            };
        }
        let mut delivery = operation.delivery_mut().take();
        let mut effect_committed = false;
        let mut incident = None;
        let trace = match (sessions.as_mut(), birth.as_mut()) {
            (Some(sessions), Some(birth)) => Some((&mut **sessions, birth)),
            _ => None,
        };
        let accepted = operation.commit_ready_with(table, trace, |commit| {
            let result = self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_message_delivery_with(
                    owner,
                    delivery.take().expect("same original async message"),
                    || {
                        let accepted = commit();
                        effect_committed = accepted;
                        accepted
                    },
                )
            });
            match result {
                Ok(Ok(accepted)) => accepted,
                Ok(Err(original)) => {
                    delivery = Some(original);
                    false
                }
                Err(panic) => {
                    incident = Some(panic);
                    effect_committed
                }
            }
        });
        drop(sessions);
        if let Some(birth) = birth
            && let Err(panic) = birth.retire()
        {
            if incident.is_none() {
                incident = Some(panic);
            } else {
                crate::host_attachment::retire_panic_contained(panic);
            }
        }
        *operation.delivery_mut() = delivery;
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
        accepted
    }

    /// Publish one already-prepared rootless build into an exact mailbox.
    ///
    /// Port delivery uses this entry after cloning and preparing the guarded
    /// host source but before committing that FIFO front.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_message_build_plan(
        &mut self,
        target: &DreamPid,
        plan: PreparedTermBuildPlan,
        wake_target: bool,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        self.publish_selected_mailbox_payload(
            target,
            SelectedMailboxPayload::Build(plan),
            dreamvm_process::InboxMessageTokenPurpose::Preserve,
            false,
            wake_target,
            None,
            None,
        )
    }

    /// Publish one selected file-device apply result under destination roots.
    ///
    /// Temporary immutable roles and their semantic plan stay in recoverable
    /// options until complete root admission. The mailbox reservation and
    /// resident owner-service capacity are reserved before installation. A
    /// result can therefore retry only before publication; membership failure
    /// after `publish_reserved_messages` is reported as postcommit and the
    /// already-visible message is never replayed.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_device_apply_message(
        &mut self,
        target: &DreamPid,
        plan: PreparedTermBuildPlan,
        owned: Vec<OwnedTerm>,
        #[cfg(test)] inject_root_scratch_failure: bool,
        #[cfg(test)] inject_postcommit_failure: bool,
    ) -> SelectedDeviceApplyPublication {
        use dreamvm_process::{
            InboxMessageInsertionReservationRejection as ReservationFailure,
            ResidentInboxPublicationReservationRejection as EpochFailure,
        };

        // Keep the admitted destination or receipt inline; boxing adds a
        // refusal after source detachment or publication.
        #[allow(clippy::large_enum_variant)]
        enum Transaction {
            Retry {
                failure: ResidentMailboxPublicationFailure,
            },
            Fatal {
                failure: ResidentMailboxPublicationFailure,
                retirement_incident: bool,
            },
            Published {
                outcome: ResidentMailboxPublicationOutcome,
                wake: ResidentDeliveryWake,
                disposition: PeerDisposition,
            },
        }

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = match self.split_resident_gc_owner(target) {
            Ok(parts) => parts,
            Err(_) => {
                let retirement_incident =
                    retire_selected_device_apply_attempt(&mut owned, &mut plan);
                return SelectedDeviceApplyPublication::Fatal {
                    failure: ResidentMailboxPublicationFailure::NativeOwner,
                    retirement_incident,
                };
            }
        };
        let mut lease = match residents.lease_pid(target) {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                let retirement_incident =
                    retire_selected_device_apply_attempt(&mut owned, &mut plan);
                return SelectedDeviceApplyPublication::Absent {
                    retirement_incident,
                };
            }
            Err(failure) => {
                let retry = matches!(
                    failure,
                    ResidentSeatError::Allocation | ResidentSeatError::RecoveryPending
                );
                let retirement_incident =
                    retire_selected_device_apply_attempt(&mut owned, &mut plan);
                if retry && !retirement_incident {
                    return SelectedDeviceApplyPublication::Retry;
                }
                return SelectedDeviceApplyPublication::Fatal {
                    failure: ResidentMailboxPublicationFailure::Resident,
                    retirement_incident,
                };
            }
        };
        let kind = lease.execution_kind();
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();

        let transaction = match kind {
            ResidentExecutionKind::Beam => {
                let native_owner = TaskNativeOwnerAuthority { absence };
                lease
                    .with_active_beam(|scope| {
                        let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                        let mut output = Vec::new();
                        if output.try_reserve_exact(1).is_err() {
                            return Transaction::Retry {
                                failure: ResidentMailboxPublicationFailure::OutputAllocation,
                            };
                        }
                        output.push(heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                            resident.process().effective_message_queue_data_off_heap(),
                        );
                        let mut reservation = match resident
                            .process_mut()
                            .inbox
                            .reserve_message_insertion_with_mode(
                                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                                false,
                                1,
                                data_mode,
                            ) {
                            Ok(reservation) => reservation,
                            Err(failure) => {
                                let retry = matches!(
                                    &failure,
                                    ReservationFailure::Allocation(_)
                                        | ReservationFailure::Reservation(EpochFailure::Busy)
                                );
                                let failure = ResidentMailboxPublicationFailure::Reservation;
                                return if retry {
                                    Transaction::Retry { failure }
                                } else {
                                    Transaction::Fatal {
                                        failure,
                                        retirement_incident: false,
                                    }
                                };
                            }
                        };
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            resident.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let authorities = BeamResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let mut task_roots = task.split_gc_roots();
                        let scope = RootScope::split_running(
                            resident.process_mut(),
                            &mut task_roots,
                            native_owner,
                            x_extent,
                            y_extent,
                            authorities,
                        );
                        let inventory = RunningRootInventory::new(scope, root_plan);
                        let retirement_incident =
                            match install_selected_device_apply_mailbox_message(
                                &mut heap_scope,
                                term_lease,
                                inventory,
                                &atom_table,
                                &mut owned,
                                &mut plan,
                                &mut reservation,
                                &mut output,
                                #[cfg(test)]
                                inject_root_scratch_failure,
                            ) {
                                Ok(retirement_incident) => retirement_incident,
                                Err(SelectedDeviceApplyInstallFailure::Retry { failure }) => {
                                    resident
                                        .process_mut()
                                        .inbox
                                        .cancel_message_insertion(reservation)
                                        .expect(
                                            "an exclusive device target retains its reservation",
                                        );
                                    return Transaction::Retry { failure };
                                }
                                Err(SelectedDeviceApplyInstallFailure::Fatal {
                                    failure,
                                    retirement_incident,
                                }) => {
                                    resident
                                        .process_mut()
                                        .inbox
                                        .cancel_message_insertion(reservation)
                                        .expect(
                                            "an exclusive device target retains its reservation",
                                        );
                                    return Transaction::Fatal {
                                        failure,
                                        retirement_incident,
                                    };
                                }
                            };
                        resident
                            .process_mut()
                            .inbox
                            .publish_reserved_messages(reservation, output);
                        let target = resident.process().pid.clone();
                        let pending_gc = resident
                            .pending_gc
                            .as_ref()
                            .is_some_and(|seat| seat[0].is_some());
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind,
                            resident.process_mut(),
                            true,
                            Some(task),
                            pending_gc,
                        );
                        Transaction::Published {
                            outcome: ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        }
                    })
                    .unwrap_or(Transaction::Fatal {
                        failure: ResidentMailboxPublicationFailure::UnsupportedExecution,
                        retirement_incident: false,
                    })
            }
            ResidentExecutionKind::Taskless => {
                let native_owner = TasklessNativeOwnerAuthority { absence };
                lease
                    .with_taskless_gc_scope(|process, mut heap_scope, store| {
                        let mut output = Vec::new();
                        if output.try_reserve_exact(1).is_err() {
                            return Transaction::Retry {
                                failure: ResidentMailboxPublicationFailure::OutputAllocation,
                            };
                        }
                        output.push(heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                            process.effective_message_queue_data_off_heap(),
                        );
                        let mut reservation =
                            match process.inbox.reserve_message_insertion_with_mode(
                                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                                false,
                                1,
                                data_mode,
                            ) {
                                Ok(reservation) => reservation,
                                Err(failure) => {
                                    let retry = matches!(
                                        &failure,
                                        ReservationFailure::Allocation(_)
                                            | ReservationFailure::Reservation(EpochFailure::Busy)
                                    );
                                    let failure = ResidentMailboxPublicationFailure::Reservation;
                                    return if retry {
                                        Transaction::Retry { failure }
                                    } else {
                                        Transaction::Fatal {
                                            failure,
                                            retirement_incident: false,
                                        }
                                    };
                                }
                            };
                        let root_plan = RootCountPlan::taskless(process);
                        let authorities = TasklessResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let scope = RootScope::split_taskless(process, authorities, native_owner);
                        let inventory = RunningRootInventory::new(scope, root_plan);
                        let retirement_incident =
                            match install_selected_device_apply_mailbox_message(
                                &mut heap_scope,
                                term_lease,
                                inventory,
                                &atom_table,
                                &mut owned,
                                &mut plan,
                                &mut reservation,
                                &mut output,
                                #[cfg(test)]
                                inject_root_scratch_failure,
                            ) {
                                Ok(retirement_incident) => retirement_incident,
                                Err(SelectedDeviceApplyInstallFailure::Retry { failure }) => {
                                    process.inbox.cancel_message_insertion(reservation).expect(
                                        "an exclusive device target retains its reservation",
                                    );
                                    return Transaction::Retry { failure };
                                }
                                Err(SelectedDeviceApplyInstallFailure::Fatal {
                                    failure,
                                    retirement_incident,
                                }) => {
                                    process.inbox.cancel_message_insertion(reservation).expect(
                                        "an exclusive device target retains its reservation",
                                    );
                                    return Transaction::Fatal {
                                        failure,
                                        retirement_incident,
                                    };
                                }
                            };
                        process.inbox.publish_reserved_messages(reservation, output);
                        let target = process.pid.clone();
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind, process, true, None, false,
                        );
                        Transaction::Published {
                            outcome: ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        }
                    })
                    .unwrap_or_else(|block| match block {
                        crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease => {
                            Transaction::Retry {
                                failure: ResidentMailboxPublicationFailure::RootInventory,
                            }
                        }
                        crate::resident_store::ResidentRootAuthorityBlock::Execution(_) => {
                            Transaction::Fatal {
                                failure: ResidentMailboxPublicationFailure::UnsupportedExecution,
                                retirement_incident: false,
                            }
                        }
                    })
            }
            ResidentExecutionKind::Fiber
            | ResidentExecutionKind::RustHost
            | ResidentExecutionKind::PendingSpawn => Transaction::Fatal {
                failure: ResidentMailboxPublicationFailure::UnsupportedExecution,
                retirement_incident: false,
            },
        };

        match transaction {
            Transaction::Retry { failure } => {
                let retirement_incident =
                    retire_selected_device_apply_attempt(&mut owned, &mut plan);
                let restored = finish_selected_lease_disposition(lease, PeerDisposition::Restore);
                if retirement_incident {
                    return SelectedDeviceApplyPublication::Fatal {
                        failure,
                        retirement_incident: true,
                    };
                }
                match restored {
                    Ok(()) => SelectedDeviceApplyPublication::Retry,
                    Err(_) => SelectedDeviceApplyPublication::Fatal {
                        failure: ResidentMailboxPublicationFailure::Resident,
                        retirement_incident: false,
                    },
                }
            }
            Transaction::Fatal {
                failure,
                retirement_incident,
            } => {
                let retirement_incident = retirement_incident
                    | retire_selected_device_apply_attempt(&mut owned, &mut plan);
                let failure =
                    match finish_selected_lease_disposition(lease, PeerDisposition::Restore) {
                        Ok(()) => failure,
                        Err(_) => ResidentMailboxPublicationFailure::Resident,
                    };
                SelectedDeviceApplyPublication::Fatal {
                    failure,
                    retirement_incident,
                }
            }
            Transaction::Published {
                outcome,
                wake,
                disposition,
            } => {
                let postcommit_failure =
                    finish_selected_lease_disposition(lease, disposition).err();
                #[cfg(test)]
                let postcommit_failure = postcommit_failure.or_else(|| {
                    inject_postcommit_failure.then_some(ResidentSeatError::RecoveryPending)
                });
                let postcommit_failure =
                    if postcommit_failure.is_none() && wake == ResidentDeliveryWake::Owner {
                        // Direct device publication has no arrival Action. Its
                        // restored owner needs the same service handoff to observe
                        // the committed reply. A refusal is postcommit, never retry.
                        self.nominate_pending_resident_service(
                            &outcome.target,
                            0,
                            dreamvm_timer::now_ms(),
                        )
                        .err()
                    } else {
                        postcommit_failure
                    };
                SelectedDeviceApplyPublication::Published {
                    outcome,
                    postcommit_failure,
                }
            }
        }
    }

    /// Apply one initiator-side distributed-spawn reply under its requester.
    ///
    /// The exact reply state remains installed while every destination,
    /// relationship, output, and root-scratch reservation runs. Only the
    /// fused owned-tag build consumes that state. Inventory and scratch
    /// refusal restore the original state before the resident lease returns,
    /// so the unchanged distribution FIFO head may retry without replaying a
    /// link, monitor, custom tag, or mailbox publication.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_dist_spawn_reply(
        &mut self,
        requester: &DreamPid,
        request_ref: &DreamRef,
        result: &dreamvm_process::DistSpawnReplyResult,
        link_confirmed: bool,
        monitor_confirmed: bool,
        trace_token: Option<&dreamvm_resources::SelectedEtfSeqTraceToken>,
    ) -> SelectedDistSpawnReplyPublication {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_process::{DistSpawnLinkOutcome, OutgoingMonitorTarget};

        struct Snapshot {
            no_smsg: bool,
            no_emsg: bool,
            link: bool,
            monitor: bool,
            tagged_monitor: bool,
        }

        let accepted_child = match result {
            dreamvm_process::DistSpawnReplyResult::Accepted(child) => Some(child),
            dreamvm_process::DistSpawnReplyResult::Refused(_) => None,
        };
        let snapshot = self
            .with_resident(requester, |process| {
                process
                    .rare_opt()?
                    .dist_spawn_reply_state
                    .get(request_ref)
                    .map(|state| Snapshot {
                        no_smsg: state.no_smsg,
                        no_emsg: state.no_emsg,
                        link: state.link,
                        monitor: state.monitor,
                        tagged_monitor: state.monitor_tag.is_some(),
                    })
            })
            .flatten();
        let Some(snapshot) = snapshot else {
            let prepared = match self.state.prepare_selected_dist_spawn_late_reply(
                requester,
                request_ref,
                accepted_child,
                link_confirmed,
                monitor_confirmed,
            ) {
                Ok(prepared) => prepared,
                Err(()) => return SelectedDistSpawnReplyPublication::Retry,
            };
            let Some(prepared) = prepared else {
                return SelectedDistSpawnReplyPublication::Settled {
                    incident: None,
                    retirement_incident: false,
                };
            };
            let (cleanup, demonitor) = prepared.into_parts();
            if let Some(demonitor) = demonitor {
                self.state.commit_selected_dist_demonitor(demonitor);
            }
            let dreamvm_process::DistSpawnCleanupState {
                peer_node,
                connection_epoch,
                link,
                monitor: _,
                abandoned,
                mut exit_reason,
            } = cleanup;
            if let Some(child) = accepted_child
                && link_confirmed
                && link
            {
                let reason = if abandoned {
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("abandoned"))
                } else {
                    exit_reason
                        .take()
                        .expect("requester-exit cleanup retains its exact reason")
                };
                self.state
                    .queue_dist_spawn_link(dreamvm_process::PendingDistSpawnLink {
                        peer_node,
                        connection_epoch,
                        requester: requester.clone(),
                        child: child.clone(),
                        outcome: DistSpawnLinkOutcome::Exit(reason),
                    });
            }
            let incident = retire_selected_send_values(exit_reason);
            return SelectedDistSpawnReplyPublication::Settled {
                incident,
                retirement_incident: false,
            };
        };
        let install_link = accepted_child.is_some() && link_confirmed && snapshot.link;
        let install_monitor = accepted_child.is_some() && monitor_confirmed && snapshot.monitor;
        let suppressed = match result {
            dreamvm_process::DistSpawnReplyResult::Accepted(_) => snapshot.no_smsg,
            dreamvm_process::DistSpawnReplyResult::Refused(_) => snapshot.no_emsg,
        };

        if install_link && self.state.reserve_dist_spawn_link().is_err() {
            return SelectedDistSpawnReplyPublication::Retry;
        }
        if install_monitor && self.state.reserve_dist_spawn_monitor().is_err() {
            return SelectedDistSpawnReplyPublication::Retry;
        }
        let relationship_ready = self.with_resident_mut(requester, |process| {
            if install_link && process.try_reserve_selected_process_link().is_err() {
                return false;
            }
            if install_monitor
                && process
                    .try_reserve_selected_process_monitor_origin()
                    .is_err()
            {
                return false;
            }
            if install_monitor
                && snapshot.tagged_monitor
                && process.try_reserve_selected_monitor_tag().is_err()
            {
                return false;
            }
            true
        });
        if relationship_ready != Some(true) {
            return SelectedDistSpawnReplyPublication::Retry;
        }

        let trace = trace_token.cloned().map(|token| {
            let (label, mut metadata) = token.into_parts();
            metadata.admit_destination(&self.state.seq_trace_generation());
            (label, metadata)
        });
        let output_arity = 1 + usize::from(trace.is_some());
        let plan = if suppressed {
            None
        } else {
            let request_ref = request_ref.clone();
            let result = match result {
                dreamvm_process::DistSpawnReplyResult::Accepted(child) => {
                    Ok::<_, erly_symbols::Atom>(child.clone())
                }
                dreamvm_process::DistSpawnReplyResult::Refused(reason) => {
                    Err(erly_symbols::Atom::from_utf8(reason.as_bytes())
                        .unwrap_or_else(|_| erly_symbols::Atom::known("system_limit")))
                }
            };
            let label = trace.as_ref().map(|(label, _)| Arc::clone(label));
            match PreparedTermBuildPlan::build(1, move |builder, roots| {
                let tag = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let request_ref = builder.reference(request_ref)?;
                let (status, value) = match result {
                    Ok(child) => (
                        builder.atom(erly_symbols::Atom::known("ok"))?,
                        builder.pid(child)?,
                    ),
                    Err(reason) => (
                        builder.atom(erly_symbols::Atom::known("error"))?,
                        builder.atom(reason)?,
                    ),
                };
                let reply = builder.tuple(&[tag, request_ref, status, value])?;
                let output = if let Some(label) = label {
                    let label = label.stage_value(builder)?;
                    builder.tuple(&[reply, label])?
                } else {
                    reply
                };
                builder.select_result(output)
            }) {
                Ok(plan) => Some(plan),
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                    return SelectedDistSpawnReplyPublication::Retry;
                }
                Err(_) => {
                    return SelectedDistSpawnReplyPublication::Fatal {
                        incident: None,
                        retirement_incident: false,
                    };
                }
            }
        };

        let mut role_storage = Vec::new();
        if !suppressed
            && (role_storage.try_reserve_exact(1).is_err() || role_storage.capacity() != 1)
        {
            return SelectedDistSpawnReplyPublication::Retry;
        }

        // A suppressed reply has no heap transaction. Every capacity gate has
        // already completed, so state removal and relationship publication are
        // infallible apart from contained OwnedTerm retirement.
        if suppressed {
            let Some(reply_state) = self
                .with_resident_mut(requester, |process| {
                    process
                        .rare_opt_mut()?
                        .dist_spawn_reply_state
                        .remove(request_ref)
                })
                .flatten()
            else {
                return SelectedDistSpawnReplyPublication::Settled {
                    incident: None,
                    retirement_incident: false,
                };
            };
            let dreamvm_process::DistSpawnReplyState {
                peer_node,
                connection_epoch,
                reply_tag,
                no_smsg: _,
                no_emsg: _,
                link: _,
                monitor: _,
                monitor_tag,
            } = reply_state;
            let mut unused_tag = monitor_tag;
            if let Some(child) = accepted_child {
                self.with_resident_mut(requester, |process| {
                    let rare = process.rare_mut();
                    if install_link {
                        rare.links.insert(child.clone());
                    }
                    if install_monitor {
                        rare.monitors_out.insert(
                            request_ref.clone(),
                            OutgoingMonitorTarget::Pid(child.clone()),
                        );
                        if let Some(tag) = unused_tag.take() {
                            rare.selected_monitor_tags.insert(request_ref.clone(), tag);
                        }
                    }
                });
                if install_link {
                    self.state
                        .queue_dist_spawn_link(dreamvm_process::PendingDistSpawnLink {
                            peer_node: peer_node.clone(),
                            connection_epoch: connection_epoch.clone(),
                            requester: requester.clone(),
                            child: child.clone(),
                            outcome: DistSpawnLinkOutcome::Bind,
                        });
                }
                if install_monitor {
                    self.state
                        .queue_dist_spawn_monitor(dreamvm_process::PendingDistSpawnMonitor {
                            peer_node,
                            connection_epoch,
                            watcher: requester.clone(),
                            child: child.clone(),
                            ref_: request_ref.clone(),
                        });
                }
            }
            let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((reply_tag, unused_tag))
            }))
            .err();
            return SelectedDistSpawnReplyPublication::Settled {
                incident,
                retirement_incident: false,
            };
        }

        #[allow(
            clippy::large_enum_variant,
            reason = "the committed reply retains relationship receipts and its detached tag inline without allocating after publication"
        )]
        enum Transaction {
            Retry,
            Installed {
                target: DreamPid,
                wake: ResidentDeliveryWake,
                disposition: PeerDisposition,
                retirement_incident: bool,
                link: Option<dreamvm_process::PendingDistSpawnLink>,
                monitor: Option<dreamvm_process::PendingDistSpawnMonitor>,
                unused_tag: Option<OwnedTerm>,
            },
            Fatal {
                disposition: PeerDisposition,
                incident: Option<crate::host_attachment::HostPanic>,
                retirement_incident: bool,
            },
        }

        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = match self.split_resident_gc_owner(requester) {
            Ok(parts) => parts,
            Err(_) => return SelectedDistSpawnReplyPublication::Retry,
        };
        let Some(mut lease) = (match residents.lease_pid(requester) {
            Ok(lease) => lease,
            Err(_) => return SelectedDistSpawnReplyPublication::Retry,
        }) else {
            return SelectedDistSpawnReplyPublication::Retry;
        };
        let kind = lease.execution_kind();
        if kind != ResidentExecutionKind::Beam {
            lease
                .restore_origin()
                .expect("an unsupported spawn requester restores its exact seat");
            return SelectedDistSpawnReplyPublication::Fatal {
                incident: None,
                retirement_incident: false,
            };
        }
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let mut plan = plan;
        let transaction = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                let mut output = Vec::new();
                if output.try_reserve_exact(output_arity).is_err()
                    || output.capacity() != output_arity
                {
                    return Transaction::Retry;
                }
                output.resize(output_arity, heap_scope.non_value());
                let mut output = output.into_boxed_slice();
                let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                    resident.process().effective_message_queue_data_off_heap(),
                );
                let reservation = match resident
                    .process_mut()
                    .inbox
                    .reserve_message_insertion_with_mode(
                        trace.as_ref().map_or(
                            dreamvm_process::InboxMessageTokenPurpose::Preserve,
                            |(_, metadata)| {
                                dreamvm_process::InboxMessageTokenPurpose::Install(metadata.clone())
                            },
                        ),
                        false,
                        output_arity,
                        data_mode,
                    ) {
                    Ok(reservation) => reservation,
                    Err(_) => return Transaction::Retry,
                };
                let Some(reply_state) = resident
                    .process_mut()
                    .rare_opt_mut()
                    .and_then(|rare| rare.dist_spawn_reply_state.remove(request_ref))
                else {
                    let _ = resident
                        .process_mut()
                        .inbox
                        .cancel_message_insertion(reservation);
                    return Transaction::Fatal {
                        disposition: PeerDisposition::Restore,
                        incident: None,
                        retirement_incident: false,
                    };
                };
                let dreamvm_process::DistSpawnReplyState {
                    peer_node,
                    connection_epoch,
                    reply_tag,
                    no_smsg,
                    no_emsg,
                    link,
                    monitor,
                    monitor_tag,
                } = reply_state;
                role_storage.push(reply_tag);
                let mut owned = Some(role_storage);
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    resident.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    native_owner,
                    x_extent,
                    y_extent,
                    authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let mut retained_zero_roots = None;
                let (installer, preparation_failure) = match heap_scope
                    .prepare_guarded_owned_term_term_build(
                        term_lease,
                        &mut owned,
                        &mut plan,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    ) {
                    Ok(installer) => (Some(installer), None),
                    Err(failure) => (None, Some(failure)),
                };
                if let Some(failure) = preparation_failure {
                    // End the complete root loan before restoring process-owned state.
                    drop(installer);
                    drop(retained_zero_roots);
                    match failure {
                        PreparationFailure::Inventory(_)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::EncodeFenced => {
                            let mut roles = owned.expect("retry retains the custom reply tag");
                            let reply_tag = roles
                                .pop()
                                .expect("one spawn reply retains exactly one owned role");
                            debug_assert!(roles.is_empty());
                            resident
                                .process_mut()
                                .rare_mut()
                                .dist_spawn_reply_state
                                .insert(
                                    request_ref.clone(),
                                    dreamvm_process::DistSpawnReplyState {
                                        peer_node,
                                        connection_epoch,
                                        reply_tag,
                                        no_smsg,
                                        no_emsg,
                                        link,
                                        monitor,
                                        monitor_tag,
                                    },
                                );
                            let _ = resident
                                .process_mut()
                                .inbox
                                .cancel_message_insertion(reservation);
                            return Transaction::Retry;
                        }
                        PreparationFailure::TermDomain(_) | PreparationFailure::Build(_) => {
                            let _ = resident
                                .process_mut()
                                .inbox
                                .cancel_message_insertion(reservation);
                            let mut incident = None;
                            if let Some(roles) = owned {
                                incident = retire_selected_send_values(roles);
                            }
                            if let Some(plan) = plan.take()
                                && let Some(later) = retire_selected_send_values(plan)
                            {
                                if incident.is_none() {
                                    incident = Some(later);
                                } else {
                                    crate::host_attachment::retire_panic_contained(later);
                                }
                            }
                            if let Some(tag) = monitor_tag
                                && let Some(later) = retire_selected_send_values(tag)
                            {
                                if incident.is_none() {
                                    incident = Some(later);
                                } else {
                                    crate::host_attachment::retire_panic_contained(later);
                                }
                            }
                            return Transaction::Fatal {
                                disposition: PeerDisposition::Restore,
                                incident,
                                retirement_incident: false,
                            };
                        }
                    }
                }
                let installer = installer.expect("successful preparation retains its installer");

                let retained_zero_roots = retained_zero_roots
                    .expect("a selected spawn reply admitted every requester root");
                let commit = match installer.install_recoverable() {
                    Ok(commit) => commit,
                    Err(failure) => {
                        let dreamvm_gc::ProcessRecoverableOwnedTermInstallFailure {
                            mut owned,
                            plan: retry_plan,
                            failure: _,
                        } = failure;
                        let reply_tag = owned
                            .pop()
                            .expect("one rejected spawn reply install retains its tag");
                        debug_assert!(owned.is_empty());
                        resident
                            .process_mut()
                            .rare_mut()
                            .dist_spawn_reply_state
                            .insert(
                                request_ref.clone(),
                                dreamvm_process::DistSpawnReplyState {
                                    peer_node,
                                    connection_epoch,
                                    reply_tag,
                                    no_smsg,
                                    no_emsg,
                                    link,
                                    monitor,
                                    monitor_tag,
                                },
                            );
                        let _ = resident
                            .process_mut()
                            .inbox
                            .cancel_message_insertion(reservation);
                        drop(retry_plan);
                        return Transaction::Retry;
                    }
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                let literal_area_admissions = if trace.is_some() {
                    let slots: &mut [ExecutionWord; 2] = output
                        .as_mut()
                        .try_into()
                        .expect("a tokenized reply reserved its exact pair");
                    match heap_scope.unpack_built_tuple_into(built, slots) {
                        Ok(admissions) => admissions,
                        Err(_) => {
                            drop(retained_zero_roots);
                            let _ = resident
                                .process_mut()
                                .inbox
                                .cancel_message_insertion(reservation);
                            return Transaction::Fatal {
                                disposition: PeerDisposition::Restore,
                                incident: retire_selected_send_values(monitor_tag),
                                retirement_incident,
                            };
                        }
                    }
                } else {
                    let mut built = built;
                    let literal_area_admissions = built.take_literal_area_admission_custody();
                    built.publish_into(&mut output[0]);
                    literal_area_admissions
                };
                drop(retained_zero_roots);

                let rare = resident.process_mut().rare_mut();
                let link_action = install_link.then(|| {
                    let child = accepted_child
                        .expect("one confirmed selected spawn link retains its child");
                    rare.links.insert(child.clone());
                    dreamvm_process::PendingDistSpawnLink {
                        peer_node: peer_node.clone(),
                        connection_epoch: connection_epoch.clone(),
                        requester: requester.clone(),
                        child: child.clone(),
                        outcome: DistSpawnLinkOutcome::Bind,
                    }
                });
                let mut unused_tag = monitor_tag;
                let monitor_action = install_monitor.then(|| {
                    let child = accepted_child
                        .expect("one confirmed selected spawn monitor retains its child");
                    rare.monitors_out.insert(
                        request_ref.clone(),
                        OutgoingMonitorTarget::Pid(child.clone()),
                    );
                    if let Some(tag) = unused_tag.take() {
                        rare.selected_monitor_tags.insert(request_ref.clone(), tag);
                    }
                    dreamvm_process::PendingDistSpawnMonitor {
                        peer_node,
                        connection_epoch,
                        watcher: requester.clone(),
                        child: child.clone(),
                        ref_: request_ref.clone(),
                    }
                });
                resident
                    .process_mut()
                    .inbox
                    .publish_reserved_messages(reservation, output);
                drop(literal_area_admissions);
                let target = resident.process().pid.clone();
                let pending_gc = resident
                    .pending_gc
                    .as_ref()
                    .is_some_and(|seat| seat[0].is_some());
                let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                    kind,
                    resident.process_mut(),
                    true,
                    Some(task),
                    pending_gc,
                );
                Transaction::Installed {
                    target,
                    wake,
                    disposition,
                    retirement_incident,
                    link: link_action,
                    monitor: monitor_action,
                    unused_tag,
                }
            })
            .unwrap_or(Transaction::Fatal {
                disposition: PeerDisposition::Restore,
                incident: None,
                retirement_incident: false,
            });

        match transaction {
            Transaction::Retry => {
                if finish_selected_lease_disposition(lease, PeerDisposition::Restore).is_err() {
                    return SelectedDistSpawnReplyPublication::Fatal {
                        incident: None,
                        retirement_incident: false,
                    };
                }
                SelectedDistSpawnReplyPublication::Retry
            }
            Transaction::Fatal {
                disposition,
                incident,
                retirement_incident,
            } => {
                if finish_selected_lease_disposition(lease, disposition).is_err() {
                    return SelectedDistSpawnReplyPublication::Fatal {
                        incident: None,
                        retirement_incident: false,
                    };
                }
                SelectedDistSpawnReplyPublication::Fatal {
                    incident,
                    retirement_incident,
                }
            }
            Transaction::Installed {
                target,
                wake,
                disposition,
                retirement_incident,
                link,
                monitor,
                unused_tag,
            } => {
                if finish_selected_lease_disposition(lease, disposition).is_err() {
                    return SelectedDistSpawnReplyPublication::Fatal {
                        incident: None,
                        retirement_incident: false,
                    };
                }
                if let Some(link) = link {
                    state.queue_dist_spawn_link(link);
                }
                if let Some(monitor) = monitor {
                    state.queue_dist_spawn_monitor(monitor);
                }
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(unused_tag)))
                        .err();
                if wake == ResidentDeliveryWake::Owner {
                    // Direct reply publication owns no arrival Action. Hand the
                    // committed mailbox to its restored continuation's Service.
                    if self
                        .nominate_pending_resident_service(&target, 0, dreamvm_timer::now_ms())
                        .is_err()
                    {
                        return SelectedDistSpawnReplyPublication::Fatal {
                            incident,
                            retirement_incident,
                        };
                    }
                }
                SelectedDistSpawnReplyPublication::Settled {
                    incident,
                    retirement_incident,
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "message source, original monitor identity and delivery custody join the same transaction"
    )]
    pub(crate) fn publish_selected_mailbox_payload(
        &mut self,
        target: &DreamPid,
        payload: SelectedMailboxPayload,
        token: dreamvm_process::InboxMessageTokenPurpose,
        priority: bool,
        wake_target: bool,
        from: Option<dreamvm_resources::SelectedMessageFrom>,
        monitor_down: Option<DreamRef>,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        let token_has_label = matches!(
            &token,
            dreamvm_process::InboxMessageTokenPurpose::Install(_)
        );
        if token_has_label
            != matches!(
                &payload,
                SelectedMailboxPayload::BuildPair(_) | SelectedMailboxPayload::OwnedPair(_)
            )
        {
            return Err(ResidentMailboxPublicationFailure::UnsupportedToken);
        }
        let output_count = 1 + usize::from(token_has_label);
        let Some(kind) = self.resident_execution_kind(target) else {
            return Ok(None);
        };
        if kind == ResidentExecutionKind::RustHost {
            return self.publish_selected_rust_host_mailbox_payload(
                target,
                payload,
                token,
                priority,
                wake_target,
                output_count,
                from,
                monitor_down,
            );
        }
        let receive_vm = self.vm_registries.clone();
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(target)
            .map_err(|_| ResidentMailboxPublicationFailure::NativeOwner)?;
        let Some(mut lease) = residents
            .lease_pid(target)
            .map_err(|_| ResidentMailboxPublicationFailure::Resident)?
        else {
            return Ok(None);
        };
        let kind = lease.execution_kind();
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();

        let transaction = match kind {
            ResidentExecutionKind::Beam => {
                let native_owner = TaskNativeOwnerAuthority { absence };
                lease
                    .with_active_beam(|scope| {
                        let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                        if resident.process().has_selected_receive_trace_holder() {
                            return Err(ResidentMailboxPublicationFailure::TracePending);
                        }
                        let routes = if from.is_some() {
                            prepare_selected_receive_trace_routes(
                                receive_vm.as_deref(),
                                resident.process_mut(),
                            )
                            .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?
                        } else {
                            Vec::new()
                        };
                        let mut output = Vec::new();
                        output
                            .try_reserve_exact(output_count)
                            .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?;
                        output.resize(output_count, heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        if priority
                            && resident
                                .process_mut()
                                .try_prepare_signal_count_units()
                                .is_err()
                        {
                            return Err(ResidentMailboxPublicationFailure::RootInventory);
                        }
                        let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                            resident.process().effective_message_queue_data_off_heap(),
                        );
                        let mut reservation = match monitor_down {
                            Some(reference) => resident
                                .process_mut()
                                .inbox
                                .reserve_monitor_down_message_insertion_with_mode(
                                    reference,
                                    token,
                                    priority,
                                    output.len(),
                                    data_mode,
                                ),
                            None => resident
                                .process_mut()
                                .inbox
                                .reserve_message_insertion_with_mode(
                                    token,
                                    priority,
                                    output.len(),
                                    data_mode,
                                ),
                        }
                        .map_err(|_| ResidentMailboxPublicationFailure::Reservation)?;
                        let receive_trace = from.and_then(|from| {
                            (!routes.is_empty()).then(|| {
                                dreamvm_process::SelectedPendingReceiveTrace {
                                    bookmark: reservation.selected_message_bookmark(),
                                    from,
                                    routes,
                                    message_source: None,
                                    batch_prepared: false,
                                }
                            })
                        });

                        let target = resident.process().pid.clone();
                        let incoming_message_allocation = heap_scope.incoming_message_allocation(
                            !resident.process().effective_message_queue_data_off_heap(),
                            task.interp.stack_words,
                        );
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let plan = RootCountPlan::running(
                            resident.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let authorities = BeamResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let mut task_roots = task.split_gc_roots();
                        let scope = RootScope::split_running(
                            resident.process_mut(),
                            &mut task_roots,
                            native_owner,
                            x_extent,
                            y_extent,
                            authorities,
                        );
                        let inventory = RunningRootInventory::new(scope, plan);
                        let installed = {
                            let mut observe_reference = |reference| {
                                reservation.observe_priority_marker_reference(reference);
                            };
                            let ref_events = priority
                                .then_some(&mut observe_reference as &mut dyn FnMut([u32; 3]));
                            match payload {
                                SelectedMailboxPayload::Owned(message) => {
                                    install_selected_owned_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        message,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::OwnedPair(owned) => {
                                    install_selected_owned_mailbox_pair(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        owned,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::Build(plan) => {
                                    install_selected_built_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::BuildPair(plan) => {
                                    install_selected_built_mailbox_pair(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::BuildOwned { plan, owned } => {
                                    install_selected_owned_built_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        owned,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                            }
                        };
                        let installed = match installed {
                            Ok(installed) => installed,
                            Err(error) => {
                                resident
                                    .process_mut()
                                    .inbox
                                    .cancel_message_insertion(reservation)
                                    .expect("an exclusive destination retains its reservation");
                                return Err(error);
                            }
                        };
                        let marker_units = resident
                            .process_mut()
                            .inbox
                            .publish_reserved_messages_with_fragment_span(
                                reservation,
                                output,
                                installed.fragment_words,
                                installed.fragment_span,
                            );
                        resident.process_mut().add_signal_count_units(marker_units);
                        let retirement_incident = installed.retirement_incident;
                        if let Some(receive_trace) = receive_trace {
                            resident
                                .process_mut()
                                .install_selected_receive_trace_holder(receive_trace);
                        }
                        let pending_gc = resident
                            .pending_gc
                            .as_ref()
                            .is_some_and(|seat| seat[0].is_some());
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind,
                            resident.process_mut(),
                            wake_target,
                            Some(task),
                            pending_gc,
                        );
                        Ok((
                            ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        ))
                    })
                    .map_err(|_| ResidentMailboxPublicationFailure::UnsupportedExecution)?
            }
            ResidentExecutionKind::Taskless => {
                let native_owner = TasklessNativeOwnerAuthority { absence };
                lease
                    .with_taskless_gc_scope(|process, mut heap_scope, store| {
                        if process.has_selected_receive_trace_holder() {
                            return Err(ResidentMailboxPublicationFailure::TracePending);
                        }
                        let routes = if from.is_some() {
                            prepare_selected_receive_trace_routes(receive_vm.as_deref(), process)
                                .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?
                        } else {
                            Vec::new()
                        };
                        let mut output = Vec::new();
                        output
                            .try_reserve_exact(output_count)
                            .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?;
                        output.resize(output_count, heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        if priority && process.try_prepare_signal_count_units().is_err() {
                            return Err(ResidentMailboxPublicationFailure::RootInventory);
                        }
                        let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                            process.effective_message_queue_data_off_heap(),
                        );
                        let mut reservation = match monitor_down {
                            Some(reference) => process
                                .inbox
                                .reserve_monitor_down_message_insertion_with_mode(
                                    reference,
                                    token,
                                    priority,
                                    output.len(),
                                    data_mode,
                                ),
                            None => process.inbox.reserve_message_insertion_with_mode(
                                token,
                                priority,
                                output.len(),
                                data_mode,
                            ),
                        }
                        .map_err(|_| ResidentMailboxPublicationFailure::Reservation)?;
                        let receive_trace = from.and_then(|from| {
                            (!routes.is_empty()).then(|| {
                                dreamvm_process::SelectedPendingReceiveTrace {
                                    bookmark: reservation.selected_message_bookmark(),
                                    from,
                                    routes,
                                    message_source: None,
                                    batch_prepared: false,
                                }
                            })
                        });

                        let target = process.pid.clone();
                        let incoming_message_allocation = heap_scope.incoming_message_allocation(
                            !process.effective_message_queue_data_off_heap(),
                            0,
                        );
                        let plan = RootCountPlan::taskless(process);
                        let authorities = TasklessResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let scope = RootScope::split_taskless(process, authorities, native_owner);
                        let inventory = RunningRootInventory::new(scope, plan);
                        let installed = {
                            let mut observe_reference = |reference| {
                                reservation.observe_priority_marker_reference(reference);
                            };
                            let ref_events = priority
                                .then_some(&mut observe_reference as &mut dyn FnMut([u32; 3]));
                            match payload {
                                SelectedMailboxPayload::Owned(message) => {
                                    install_selected_owned_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        message,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::OwnedPair(owned) => {
                                    install_selected_owned_mailbox_pair(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        owned,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::Build(plan) => {
                                    install_selected_built_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::BuildPair(plan) => {
                                    install_selected_built_mailbox_pair(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                                SelectedMailboxPayload::BuildOwned { plan, owned } => {
                                    install_selected_owned_built_mailbox_message(
                                        &mut heap_scope,
                                        term_lease,
                                        incoming_message_allocation,
                                        inventory,
                                        &atom_table,
                                        owned,
                                        plan,
                                        &mut output,
                                        ref_events,
                                    )
                                }
                            }
                        };
                        let installed = match installed {
                            Ok(installed) => installed,
                            Err(error) => {
                                process
                                    .inbox
                                    .cancel_message_insertion(reservation)
                                    .expect("an exclusive destination retains its reservation");
                                return Err(error);
                            }
                        };
                        let marker_units =
                            process.inbox.publish_reserved_messages_with_fragment_span(
                                reservation,
                                output,
                                installed.fragment_words,
                                installed.fragment_span,
                            );
                        process.add_signal_count_units(marker_units);
                        let retirement_incident = installed.retirement_incident;
                        if let Some(receive_trace) = receive_trace {
                            process.install_selected_receive_trace_holder(receive_trace);
                        }
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind,
                            process,
                            wake_target,
                            None,
                            false,
                        );
                        Ok((
                            ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        ))
                    })
                    .map_err(|block| match block {
                        crate::resident_store::ResidentRootAuthorityBlock::Execution(_) => {
                            ResidentMailboxPublicationFailure::UnsupportedExecution
                        }
                        crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease => {
                            ResidentMailboxPublicationFailure::RootInventory
                        }
                    })?
            }
            ResidentExecutionKind::Fiber
            | ResidentExecutionKind::RustHost
            | ResidentExecutionKind::PendingSpawn => {
                Err(ResidentMailboxPublicationFailure::UnsupportedExecution)
            }
        };

        let (outcome, wake, disposition) = match transaction {
            Ok(transaction) => transaction,
            Err(failure) => {
                finish_selected_lease_disposition(lease, PeerDisposition::Restore)
                    .map_err(|_| ResidentMailboxPublicationFailure::Resident)?;
                return Err(failure);
            }
        };
        finish_selected_lease_disposition(lease, disposition)
            .map_err(|_| ResidentMailboxPublicationFailure::Resident)?;
        if wake == ResidentDeliveryWake::Owner {
            // A direct import has no arrival Action to nominate its owner
            // service. Publish the same handoff only after the exact seat is
            // restored, so a parked native continuation observes the committed message.
            self.nominate_pending_resident_service(&outcome.target, 0, dreamvm_timer::now_ms())
                .expect("a published mailbox retains its pre-reserved owner Service seat");
        }
        Ok(Some(outcome))
    }

    /// Nominate side consumers from the original idle holder without opening
    /// another heap/root scope. Each nominated consumer still takes its own
    /// current lease and qualifies the exact source before changing it.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_send_side_consumers(
        &mut self,
        pid: &DreamPid,
    ) -> std::thread::Result<SelectedSendSideConsumers> {
        use crate::task::{
            PendingResidentMaterialization as Purpose, PendingResidentOrdinarySendTrace as Trace,
            PendingResidentSend as Send, PendingResidentSendPayload as Payload,
        };
        self.residents
            .claim_current_thread()
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)?;
        self.residents
            .with_beam_task(pid, |task| {
                match task.pending_resident_materialization.as_ref() {
                    Some(Purpose::Send(Send::Prepared {
                        ordinary, payload, ..
                    })) => {
                        SelectedSendSideConsumers {
                            // Nominate by payload family, not cached readiness.
                            channel_reply: matches!(payload, Payload::ChannelReplyReady { .. }),
                            port_trace: ordinary.iter().any(|entry| {
                                matches!(
                                    entry,
                                    Trace::RoutedPort(_)
                                        | Trace::PortBatch { .. }
                                        | Trace::PortBatched(_)
                                )
                            }),
                            custom_trace: ordinary.iter().any(|entry| {
                                matches!(
                                    entry,
                                    Trace::CustomRecipe { .. }
                                        | Trace::ModuleEvent(_)
                                        | Trace::CallbackReady(_)
                                        | Trace::PreparedModuleEvent(_)
                                )
                            }),
                        }
                    }
                    _ => SelectedSendSideConsumers::default(),
                }
            })
            .map(|nomination| nomination.unwrap_or_default())
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)
    }

    #[cfg(feature = "beam")]
    fn selected_channel_reply_ready(pending: &crate::task::PendingResidentSend) -> bool {
        use crate::task::{
            PendingResidentOrdinarySendTrace as Trace, PendingResidentSend as Send,
            PendingResidentSendPayload as Payload, PendingResidentSeqTraceSend as Seq,
        };
        matches!(pending, Send::Prepared { payload: Payload::ChannelReplyReady { .. }, ordinary, seq_trace, .. }
            if ordinary.iter().all(|entry| matches!(entry, Trace::Ready(_) | Trace::Dropped))
                && matches!(seq_trace, None | Some(Seq::Ready(_))))
    }

    /// Settle the exact channel payload only after all original trace callbacks.
    /// This runs with no resident lease and leaves the original completion intact.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_selected_channel_reply_after_loan(
        &mut self,
        pending: &mut crate::task::PendingResidentSend,
    ) -> Result<bool, Option<crate::host_attachment::HostPanic>> {
        use crate::task::{PendingResidentSend as Send, PendingResidentSendPayload as Payload};
        if !Self::selected_channel_reply_ready(pending) {
            return Ok(false);
        }
        let Send::Prepared {
            ordinary,
            seq_trace,
            payload,
            ..
        } = pending
        else {
            unreachable!("the exact original channel send is prepared");
        };
        let Payload::ChannelReplyReady { reservation, .. } = payload else {
            unreachable!("the original channel reply remains ready");
        };
        self.state
            .prepare_selected_channel_reply_cleanup(reservation.alias())
            .map_err(|()| None)?;
        {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            ActiveBeamKernelResidentScope::<'_>::commit_prepared_selected_send_traces_in(
                &mut context,
                std::mem::take(ordinary),
                seq_trace.take(),
            )
            .map_err(Some)?;
        }
        let Payload::ChannelReplyReady {
            reservation,
            payload: source,
        } = std::mem::replace(payload, Payload::Dropped)
        else {
            unreachable!("the original reply source is withdrawn once");
        };
        let (message, token) = source.into_owned_parts();
        let mut first = retire_selected_send_values(token);
        let (sender, request) = self.state.commit_selected_channel_reply(reservation);
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(sender) = sender {
                    sender.send_owned(message);
                } else {
                    drop(message);
                }
            })),
            &mut first,
        );
        retain_first_panic(
            retire_selected_send_values(request).map_or(Ok(()), Err),
            &mut first,
        );
        first.map_or(Ok(true), |incident| Err(Some(incident)))
    }

    /// Withdraw and restore the same send holder around its postloan channel reply.
    /// Returns true when this turn handles the ready reply, including capacity
    /// refusal that restores the original source for service retry.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_send_channel_reply(
        &mut self,
        pid: &DreamPid,
    ) -> std::thread::Result<bool> {
        use crate::task::PendingResidentMaterialization as Purpose;
        self.residents
            .claim_current_thread()
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)?
        else {
            return Ok(false);
        };
        let mut pending = lease
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, _resident) = scope.into_parts();
                let Some(Purpose::Send(pending)) = task.pending_resident_materialization.as_ref()
                else {
                    return None;
                };
                if !Self::selected_channel_reply_ready(pending) {
                    return None;
                }
                task.pending_resident_materialization.take()
            })
            .ok()
            .flatten();
        if let Err(error) = lease.restore_origin() {
            let mut first = Some(Box::new(error) as crate::host_attachment::HostPanic);
            if let Some(Purpose::Send(source)) = pending.take() {
                retain_first_panic(
                    source.retire_with_incident().map_or(Ok(()), Err),
                    &mut first,
                );
            }
            return Err(first.expect("original restoration incident"));
        }
        let Some(Purpose::Send(mut original)) = pending else {
            return Ok(false);
        };
        let result = match self.commit_selected_channel_reply_after_loan(&mut original) {
            Ok(progressed) => Ok(progressed),
            Err(None) => Ok(true),
            Err(Some(incident)) => Err(incident),
        };
        let mut source = Some(original);
        let restored = self.resident_is_alive(pid)
            && self
                .with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "the original send owns its withdrawn completion"
                    );
                    task.pending_resident_materialization
                        .set(Some(Purpose::Send(
                            source.take().expect("one original prepared send"),
                        )));
                })
                .is_some();
        if !restored {
            let mut first = result.err();
            if let Some(source) = source {
                retain_first_panic(
                    source.retire_with_incident().map_or(Ok(()), Err),
                    &mut first,
                );
            }
            return first.map_or(Ok(false), Err);
        }
        result
    }

    /// Return an empty admitted cleanup slot to its exact ongoing ETS call.
    /// The unique token leaves every refusal after the scoped lease ends.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_selected_ets_retirement_token(
        &mut self,
        pid: &DreamPid,
        completed_terminal: Option<&PreparedSelectedResidentTerminal>,
        token: dreamvm_interp::ResidentEtsClearRetirementOwner,
    ) -> Result<
        Option<dreamvm_interp::ResidentEtsClearRetirementOwner>,
        (
            ResidentSeatError,
            Option<dreamvm_interp::ResidentEtsClearRetirementOwner>,
        ),
    > {
        let mut token = Some(token);
        if let Err(error) = self.residents.claim_current_thread() {
            return Err((error, token));
        }
        // A completed slot may already own the prepared close outside the
        // installed body. Qualify that original authority before Live lookup.
        if let Some(prepared) = completed_terminal {
            return match self
                .residents
                .validate_completed_slot_closing(pid, prepared)
            {
                Ok(()) => Ok(token),
                Err(error) => Err((error, token)),
            };
        }
        match self.residents.resident_has_pending_owner_exit(pid) {
            Ok(true) => return Ok(token),
            Ok(false) => {}
            Err(error) => return Err((error, token)),
        }
        let mut lease = match self.residents.lease_pid(pid) {
            Ok(Some(lease)) => lease,
            Ok(None) => return Ok(token),
            Err(error) => return Err((error, token)),
        };
        let _ = lease.with_active_beam_state(|scope| {
            let (task, _encode_fenced, _resident) = scope.into_parts();
            token = task.interp.restore_ets_retirement_token(
                token.take().expect("one exact ETS retirement token"),
            );
        });
        match lease.restore_origin() {
            Ok(()) => Ok(token),
            Err(error) => Err((error, token)),
        }
    }

    /// Count the VM's live aliases without exposing resident storage.
    ///
    /// This scalar observation exists for the host-runtime cancellation census.
    /// It performs no resident lookup and returns no registry or table borrow.
    #[doc(hidden)]
    #[must_use]
    pub fn channel_alias_count_for_runtime_observation(&self) -> usize {
        self.state().alias_registry_len()
    }

    pub(crate) fn complete_selected_host_publication_failure(
        &mut self,
        pid: DreamPid,
        purpose: PendingSelectedHostPublicationPurpose,
        failure: ProcessEffectError,
    ) {
        match purpose {
            PendingSelectedHostPublicationPurpose::Exit { ack: Some(ack), .. } => {
                ack.complete(Err(failure));
            }
            PendingSelectedHostPublicationPurpose::NativeExit {
                generation,
                startup,
                ..
            } => {
                let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("system_limit"));
                if let Some(startup) = startup {
                    self.settle_selected_native_startup_exit(
                        pid,
                        generation,
                        SelectedNativeExitDisposition::SystemLimit,
                        startup,
                        reason,
                    );
                } else {
                    self.exit_process(&pid, ExitReason::SystemLimit);
                }
            }
            #[cfg(feature = "beam")]
            PendingSelectedHostPublicationPurpose::Send { .. } => {
                tracing::error!(
                    target: "dreamvm_sched::off_vm_send",
                    ?failure,
                    "accepted send source rejected during delayed preparation"
                );
            }
            PendingSelectedHostPublicationPurpose::Exit { ack: None, .. } => {}
            #[cfg(not(feature = "beam"))]
            PendingSelectedHostPublicationPurpose::NativeSend { .. } => {}
            PendingSelectedHostPublicationPurpose::NativeTimer { ack, .. } => {
                if let Some(ack) = ack {
                    ack.complete(Err(failure));
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn publish_pending_trap(&mut self, pid: &DreamPid) -> bool {
        self.with_resident_owner(|owner| ResidentOwner::publish_pending_trap(owner, pid))
    }

    /// Re-publish one pending child after an asynchronous module-load terminal.
    ///
    /// The spawn drain consumes the candidate publication before it starts an
    /// autoload flight. The resident retains the exact intent while parked, so
    /// the completion event owes one new candidate publication. Without it an
    /// unresolved child remains `Created` forever after the load worker settles.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_spawn_intent(&mut self, pid: &DreamPid) {
        self.with_resident_owner(|owner| ResidentOwner::publish_spawn_intent(owner, pid));
    }

    /// Resume one autoload waiter through an exact-generation owner action.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_autoload_ready(&mut self, target: &DreamPid) -> bool {
        let route = match self.state.pid_directory_handle().resolve_route(target) {
            Ok(route) => route,
            Err(dreamvm_process::PidMigrationError::RoutesDisabled) => {
                return self
                    .with_rescheduled_resident_mut(target, |process| {
                        if process.wake_eligible() {
                            process.status = ProcessStatus::Runnable;
                        }
                    })
                    .is_some();
            }
            Err(_) => return false,
        };
        let home = match route.state() {
            dreamvm_process::ResolvedPidRouteState::PendingSpawn { home }
            | dreamvm_process::ResolvedPidRouteState::Active { home } => home,
            dreamvm_process::ResolvedPidRouteState::Moving { .. } => return false,
        };
        if self.state.cross_sched_home() == Some(home) || self.contains_resident(target) {
            return self.commit_routed_resident_action(
                dreamvm_process::PreparedResidentPostleaseReconcile::autoload_ready(route),
            );
        }
        let signal = dreamvm_resources::cross_sched::CrossSchedSignal::AutoloadReady {
            target: target.clone(),
        };
        let routed = match dreamvm_process::RoutedPidSignal::new(route, signal) {
            Ok(routed) => routed,
            Err(_) => return false,
        };
        self.state.repost_routed_pid_signal(home, routed)
    }
}

#[cfg(all(test, feature = "beam"))]
mod classic_async_io_direct_tests {
    use super::*;

    #[test]
    fn quiet_local_classic_async_io_builds_tcp_byte_list_directly_and_grows_small_heap() {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let receiver = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut parked = false;
        for _ in 0..32 {
            if matches!(
                scheduler.run_one(),
                crate::RunResult::Waiting(ref p) if p == &receiver
            ) {
                parked = true;
                break;
            }
        }
        assert!(parked, "receiver should park in Waiting");

        let listener = scheduler
            .io
            .port_table
            .register_ram_file(true, receiver.clone())
            .unwrap();
        // Give the receiver's initial heap cold capacity (e.g., from prior port
        // ownership) while young_capacity remains 233.
        let seed_port = listener.clone();
        let seed_plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let p1 = builder.port(seed_port.clone())?;
            let p2 = builder.port(seed_port.clone())?;
            let p3 = builder.port(seed_port.clone())?;
            let p4 = builder.port(seed_port.clone())?;
            let p5 = builder.port(seed_port)?;
            let tuple = builder.tuple(&[p1, p2, p3, p4, p5])?;
            builder.select_result(tuple)
        })
        .unwrap();
        assert!(
            scheduler
                .kernel
                .publish_selected_generated_message(
                    &receiver,
                    seed_plan,
                    dreamvm_resources::SelectedMessageFrom::Port(listener.clone()),
                )
                .is_ok()
        );
        // Drain the queued run-slot without consuming the seeded message (or wait again).
        // `receive_two` in `selected_send_destinations` receives two messages, so after
        // 1 message it returns to Waiting after consuming it!
        let mut re_parked = false;
        for _ in 0..32 {
            if matches!(
                scheduler.run_one(),
                crate::RunResult::Waiting(ref p) if p == &receiver
            ) {
                re_parked = true;
                break;
            }
        }
        assert!(re_parked, "receiver should re-park after first message");

        let route = scheduler
            .kernel
            .state
            .prepare_resident_delivery_route(&receiver)
            .unwrap()
            .unwrap();
        let word_proof = dreamvm_term::execution_word_proof();
        let inet_async_atom = scheduler.atom_table().intern("inet_async").unwrap();
        let ok_atom = scheduler.atom_table().intern("ok").unwrap();
        let tag_word = word_proof.atom(inet_async_atom.index()).unwrap();
        let ok_word = word_proof.atom(ok_atom.index()).unwrap();
        let ref_word = word_proof.small(42).unwrap();
        let payload: Vec<u8> = (0..2_000).map(|i| (i % 251) as u8).collect();
        let direct = PreparedClassicAsyncIoDirect::TcpBytes {
            ok: ok_word,
            bytes: &payload,
            binary_mode: false,
            header: 0,
        };
        let young_need = payload.len() * 2 + 32;

        // Packet 1: grows small young heap via inline GC and publishes directly.
        assert!(scheduler.kernel.try_publish_classic_async_io_quiet_local(
            &receiver, &route, &listener, tag_word, ref_word, &direct, young_need,
        ));
        let status_after_first = scheduler
            .kernel
            .with_resident(&receiver, |p| (p.status.clone(), p.inbox.message_len()));
        assert_eq!(status_after_first, Some((ProcessStatus::Runnable, 1)));
        assert!(!scheduler.kernel.resident_has_staged_ingress(&receiver));

        // Packet 2: fits directly in grown heap while receiver is Runnable.
        assert!(scheduler.kernel.try_publish_classic_async_io_quiet_local(
            &receiver, &route, &listener, tag_word, ref_word, &direct, young_need,
        ));
        let status_after_second = scheduler
            .kernel
            .with_resident(&receiver, |p| (p.status.clone(), p.inbox.message_len()));
        assert_eq!(status_after_second, Some((ProcessStatus::Runnable, 2)));

        // Inspect delivered message tuple shape and byte list contents on the receiver heap.
        let mut lease = scheduler
            .kernel
            .residents
            .lease_pid(&receiver)
            .unwrap()
            .unwrap();
        let verified = lease
            .with_active_beam(|scope| {
                let (_task, mut heap_scope, _store, mut resident) = scope.into_parts();
                let mut msg_words = Vec::new();
                resident
                    .process_mut()
                    .inbox
                    .visit_roots_mut(|kind, word| {
                        assert_eq!(kind, dreamvm_process::InboxRootKind::Message);
                        msg_words.push(*word);
                    })
                    .retain();
                assert_eq!(msg_words.len(), 2);
                for word in msg_words {
                    heap_scope
                        .with_term_ref(word, |term| {
                            assert_eq!(term.tuple_arity().unwrap(), Some(4));
                            let tag = term
                                .with_tuple_element(0, |el| el.as_atom().unwrap().unwrap())
                                .unwrap()
                                .unwrap();
                            assert_eq!(tag.as_str(), "inet_async");
                            let r = term
                                .with_tuple_element(2, |el| el.as_small().unwrap())
                                .unwrap()
                                .unwrap();
                            assert_eq!(r, 42);
                            term.with_tuple_element(3, |res| {
                                assert_eq!(res.tuple_arity().unwrap(), Some(2));
                                let status = res
                                    .with_tuple_element(0, |el| el.as_atom().unwrap().unwrap())
                                    .unwrap()
                                    .unwrap();
                                assert_eq!(status.as_str(), "ok");
                            })
                            .unwrap()
                            .unwrap();
                        })
                        .unwrap();
                    let mut res_word = heap_scope.non_value();
                    assert!(
                        heap_scope
                            .project_tuple_element_into(word, 3, &mut res_word)
                            .unwrap()
                    );
                    let mut list_word = heap_scope.non_value();
                    assert!(
                        heap_scope
                            .project_tuple_element_into(res_word, 1, &mut list_word)
                            .unwrap()
                    );
                    let mut drained_bytes = vec![0_u8; payload.len()];
                    let drained = heap_scope
                        .drain_byte_list_prefix_into(&mut list_word, &mut drained_bytes)
                        .unwrap();
                    assert_eq!(drained, payload.len());
                    assert_eq!(drained_bytes, payload);
                    assert_eq!(list_word, heap_scope.nil());
                }
            })
            .is_ok();
        assert!(verified);
        lease.restore_origin().unwrap();

        // Off-heap receiver declines cleanly without modifying inbox length.
        scheduler.kernel.with_resident_mut(&receiver, |p| {
            p.set_message_queue_data_requested(true);
        });
        assert!(!scheduler.kernel.try_publish_classic_async_io_quiet_local(
            &receiver, &route, &listener, tag_word, ref_word, &direct, young_need,
        ));
        let len_after_decline = scheduler
            .kernel
            .with_resident(&receiver, |p| p.inbox.message_len());
        assert_eq!(len_after_decline, Some(2));
    }
}
