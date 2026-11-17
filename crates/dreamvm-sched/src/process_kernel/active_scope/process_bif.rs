//! Selected process BIF settlement: relationships, monitors, flags and direct process BIFs.

use crate::process_kernel::*;

#[cfg(test)]
thread_local! {
    // Force an exact peer close between route preparation and signal commit.
    static BEFORE_DIRECT_EXIT_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static DIRECT_EXIT_COMMIT_REJECTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Settle one already invoked selected process BIF without replaying its
    /// lexical instruction or constructing a shadow stateless request.
    fn prepare_running_selected_process_flag(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        flag: dreamvm_process::SelectedProcessFlag,
        task: &crate::Task,
    ) -> Result<
        (
            dreamvm_interp::ResidentStatelessBifStagedTerminal,
            Option<PreparedSelectedProcessFlag>,
            bool,
        ),
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::{ResidentStatelessBifFailure, ResidentStatelessBifStagedTerminal};

        enum Prior {
            Atom(erly_symbols::Atom),
            Unsigned(u64),
            MaxHeap {
                size: usize,
                kill: bool,
                error_logger: bool,
                include_shared_binaries: bool,
            },
        }

        let mut force_yield = false;
        let (prior, prepared) = match flag {
            dreamvm_process::SelectedProcessFlag::Scheduler(binding) => {
                let home = self
                    .context
                    .state
                    .resident_home()
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?
                    + 1;
                let total = self
                    .vm_registries
                    .map_or(1, |vm| vm.total_schedulers.load(Ordering::Relaxed));
                let moving = binding != 0 && binding != home;
                // The complete ordinary BEAM owner can travel. A suspended
                // Rust/Fiber/callback ancestor still belongs to its original
                // executor and must not be partially migrated.
                if binding > total || (moving && task.process_apply_parent.is_some()) {
                    let spec = if binding > total {
                        dreamvm_bif_traits::ExceptionSpec::Badarg
                    } else {
                        dreamvm_bif_traits::ExceptionSpec::SystemLimit
                    };
                    return Ok((
                        ResidentStatelessBifStagedTerminal::Exception { spec, value: None },
                        None,
                        false,
                    ));
                }
                let nomination = if moving {
                    // The prepared flag stays local to this synchronous
                    // owner invocation. The exclusive borrow prevents another
                    // append before commit. Materialization refusal drops the
                    // flag, and a retry reserves afresh.
                    let admitted = match self.migration_home.as_mut() {
                        Some(owner) => owner.binding_nominations.try_reserve(1).is_ok(),
                        None => false,
                    };
                    if !admitted {
                        return Ok((
                            ResidentStatelessBifStagedTerminal::Exception {
                                spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                                value: None,
                            },
                            None,
                            false,
                        ));
                    }
                    Some(self.process().pid.clone())
                } else {
                    None
                };
                force_yield = moving;
                (
                    Prior::Unsigned(self.process().scheduler_binding().unwrap_or(0) as u64),
                    PreparedSelectedProcessFlag::Scheduler {
                        binding,
                        nomination,
                    },
                )
            }
            dreamvm_process::SelectedProcessFlag::TrapExit(value) => (
                Prior::Atom(erly_symbols::Atom::known(
                    if self.process().flags.trap_exit {
                        "true"
                    } else {
                        "false"
                    },
                )),
                PreparedSelectedProcessFlag::Plain(dreamvm_process::SelectedProcessFlag::TrapExit(
                    value,
                )),
            ),
            dreamvm_process::SelectedProcessFlag::Priority(value) => {
                let prior = match self.process().flags.priority {
                    dreamvm_process::ProcessPriority::Max => "max",
                    dreamvm_process::ProcessPriority::High => "high",
                    dreamvm_process::ProcessPriority::Normal => "normal",
                    dreamvm_process::ProcessPriority::Low => "low",
                };
                (
                    Prior::Atom(erly_symbols::Atom::known(prior)),
                    PreparedSelectedProcessFlag::Plain(
                        dreamvm_process::SelectedProcessFlag::Priority(value),
                    ),
                )
            }
            dreamvm_process::SelectedProcessFlag::AsyncDist(value) => (
                Prior::Atom(erly_symbols::Atom::known(
                    if self.process().flags.async_dist {
                        "true"
                    } else {
                        "false"
                    },
                )),
                PreparedSelectedProcessFlag::Plain(
                    dreamvm_process::SelectedProcessFlag::AsyncDist(value),
                ),
            ),
            dreamvm_process::SelectedProcessFlag::ErrorHandler(value) => {
                let prior = self
                    .process()
                    .flags
                    .error_handler
                    .as_ref()
                    .map(|value| value.atom().clone())
                    .unwrap_or_else(|| erly_symbols::Atom::known("error_handler"));
                let value = self
                    .context
                    .state
                    .atom_table()
                    .intern(value.as_str())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                (
                    Prior::Atom(prior),
                    PreparedSelectedProcessFlag::ErrorHandler(value),
                )
            }
            dreamvm_process::SelectedProcessFlag::MinHeapSize(requested) => {
                let defaults = self.context.state.spawn_defaults().get();
                let requested = requested.max(defaults.min_heap_size);
                let value = dreamvm_gc::heap_sizes_slice()
                    .iter()
                    .copied()
                    .find(|size| *size >= requested)
                    .unwrap_or_else(|| {
                        *dreamvm_gc::heap_sizes_slice()
                            .last()
                            .expect("OTP heap table is nonempty")
                    });
                (
                    Prior::Unsigned(self.process().flags.min_heap_size as u64),
                    PreparedSelectedProcessFlag::Plain(
                        dreamvm_process::SelectedProcessFlag::MinHeapSize(value),
                    ),
                )
            }
            dreamvm_process::SelectedProcessFlag::FullsweepAfter(value) => {
                let heap = heap_scope.observation();
                (
                    Prior::Unsigned(heap.max_minor_gcs as u64),
                    PreparedSelectedProcessFlag::Plain(
                        dreamvm_process::SelectedProcessFlag::FullsweepAfter(value),
                    ),
                )
            }
            dreamvm_process::SelectedProcessFlag::MinBinVheapSize(requested) => {
                let defaults = self.context.state.spawn_defaults().get();
                let heap = heap_scope.observation();
                let value = dreamvm_gc::next_bin_vheap_size_with_floor(
                    requested,
                    defaults.min_bin_vheap_size,
                );
                (
                    Prior::Unsigned(heap.min_bin_vheap_size as u64),
                    PreparedSelectedProcessFlag::Plain(
                        dreamvm_process::SelectedProcessFlag::MinBinVheapSize(value),
                    ),
                )
            }
            dreamvm_process::SelectedProcessFlag::MaxHeapSize {
                size,
                kill,
                error_logger,
                include_shared_binaries,
            } => {
                let defaults = self.context.state.spawn_defaults().get();
                if size.is_some_and(|size| size < self.process().flags.min_heap_size) {
                    return Ok((
                        ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                            value: None,
                        },
                        None,
                        false,
                    ));
                }
                let prior = Prior::MaxHeap {
                    size: self.process().flags.max_heap_size.unwrap_or(0),
                    kill: self.process().flags.max_heap_size_kill,
                    error_logger: self.process().flags.max_heap_size_error_logger,
                    include_shared_binaries: self
                        .process()
                        .flags
                        .max_heap_size_include_shared_binaries,
                };
                let flag = dreamvm_process::SelectedProcessFlag::MaxHeapSize {
                    size,
                    kill: Some(kill.unwrap_or(defaults.max_heap_size_kill)),
                    error_logger: Some(error_logger.unwrap_or(defaults.max_heap_size_error_logger)),
                    include_shared_binaries: Some(
                        include_shared_binaries
                            .unwrap_or(defaults.max_heap_size_include_shared_binaries),
                    ),
                };
                (prior, PreparedSelectedProcessFlag::Plain(flag))
            }
            dreamvm_process::SelectedProcessFlag::MessageQueueDataOffHeap(value) => {
                let prior = Prior::Atom(erly_symbols::Atom::known(
                    if self.process().message_queue_data_off_heap() {
                        "off_heap"
                    } else {
                        "on_heap"
                    },
                ));
                let conversion = if value
                    && !self.process().message_queue_data_off_heap()
                    && !self.process().has_pending_message_queue_data_conversion()
                {
                    Some(
                        self.process_mut()
                            .prepare_message_queue_data_conversion()
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
                    )
                } else {
                    None
                };
                let wake = if conversion.is_some() {
                    Some(
                        self.context
                            .state
                            .prepare_mailbox_mode_wake(&self.process().pid)
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
                    )
                } else {
                    None
                };
                (
                    prior,
                    PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                        value,
                        conversion,
                        wake,
                    },
                )
            }
            dreamvm_process::SelectedProcessFlag::Sensitive(value) => {
                force_yield = true;
                (
                    Prior::Atom(erly_symbols::Atom::known(
                        if self.process().flags.sensitive {
                            "true"
                        } else {
                            "false"
                        },
                    )),
                    PreparedSelectedProcessFlag::Plain(
                        dreamvm_process::SelectedProcessFlag::Sensitive(value),
                    ),
                )
            }
            dreamvm_process::SelectedProcessFlag::MonitorNodes { enabled, options } => {
                let refcount = self
                    .process()
                    .flags
                    .monitor_nodes_refcounts
                    .iter()
                    .find_map(|(candidate, count)| (*candidate == options).then_some(*count));
                let has_refcount = refcount.is_some();
                let has_delivery = self.process().flags.monitor_nodes.contains(&options);
                let prior = refcount.unwrap_or_else(|| {
                    self.process()
                        .flags
                        .monitor_nodes
                        .iter()
                        .filter(|candidate| **candidate == options)
                        .count()
                });
                if enabled {
                    self.process_mut()
                        .flags
                        .monitor_nodes_refcounts
                        .try_reserve(usize::from(!has_refcount))
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    self.process_mut()
                        .flags
                        .monitor_nodes
                        .try_reserve(usize::from(!has_delivery))
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                }
                (
                    Prior::Unsigned(prior as u64),
                    PreparedSelectedProcessFlag::MonitorNodes {
                        enabled,
                        options,
                        prior,
                    },
                )
            }
            dreamvm_process::SelectedProcessFlag::SaveCalls(depth) => {
                let prior = self.process().flags.save_calls_depth.unwrap_or(0);
                let calls = prepare_save_calls_history(self.process_mut(), depth)
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                (
                    Prior::Unsigned(prior as u64),
                    PreparedSelectedProcessFlag::SaveCalls { depth, calls },
                )
            }
        };

        if matches!(
            prepared,
            PreparedSelectedProcessFlag::MessageQueueDataOffHeap { .. }
        ) {
            let Prior::Atom(atom) = prior else {
                unreachable!("mailbox mode always returns its prior atom");
            };
            return Ok((
                ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                Some(prepared),
                force_yield,
            ));
        }

        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let value = match prior {
                Prior::Atom(value) => builder.atom(value)?,
                Prior::Unsigned(value) => builder.unsigned_integer(value)?,
                Prior::MaxHeap {
                    size,
                    kill,
                    error_logger,
                    include_shared_binaries,
                } => {
                    let error_logger =
                        builder.atom(erly_symbols::Atom::known(if error_logger {
                            "true"
                        } else {
                            "false"
                        }))?;
                    let include_shared_binaries =
                        builder.atom(erly_symbols::Atom::known(if include_shared_binaries {
                            "true"
                        } else {
                            "false"
                        }))?;
                    let kill = builder.atom(erly_symbols::Atom::known(if kill {
                        "true"
                    } else {
                        "false"
                    }))?;
                    let size = builder.unsigned_integer(size as u64)?;
                    builder.ordered_atom_map(&[
                        (erly_symbols::Atom::known("error_logger"), error_logger),
                        (
                            erly_symbols::Atom::known("include_shared_binaries"),
                            include_shared_binaries,
                        ),
                        (erly_symbols::Atom::known("kill"), kill),
                        (erly_symbols::Atom::known("size"), size),
                    ])?
                }
            };
            builder.select_result(value)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        Ok((
            ResidentStatelessBifStagedTerminal::ReturnBuild {
                arguments: dreamvm_interp::ResidentBuildArgumentSelection::Explicit(Box::new([])),
                pins: Box::new([]),
                plan,
            },
            Some(prepared),
            force_yield,
        ))
    }

    fn commit_running_selected_process_flag(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        prepared: PreparedSelectedProcessFlag,
    ) {
        use dreamvm_process::SelectedProcessFlag as Flag;
        match prepared {
            PreparedSelectedProcessFlag::Scheduler {
                binding,
                nomination,
            } => {
                self.process_mut().set_scheduler_binding(binding);
                if let Some(pid) = nomination {
                    self.migration_home
                        .as_mut()
                        .expect("prepared binding retains its original movement owner")
                        .binding_nominations
                        .push_back(pid);
                }
            }
            PreparedSelectedProcessFlag::ErrorHandler(value) => {
                self.process_mut().flags.error_handler = Some(value);
            }
            PreparedSelectedProcessFlag::MonitorNodes {
                enabled,
                options,
                prior,
            } => {
                let flags = &mut self.process_mut().flags;
                flags
                    .monitor_nodes
                    .retain(|candidate| *candidate != options);
                flags
                    .monitor_nodes_refcounts
                    .retain(|(candidate, _)| *candidate != options);
                if enabled {
                    flags.monitor_nodes.push(options);
                    flags.monitor_nodes_refcounts.push((options, prior + 1));
                }
            }
            PreparedSelectedProcessFlag::SaveCalls { depth, calls } => {
                commit_save_calls_history(self.process_mut(), depth, calls);
            }
            PreparedSelectedProcessFlag::Plain(flag) => match flag {
                Flag::TrapExit(value) => self.process_mut().flags.trap_exit = value,
                Flag::Priority(value) => self.process_mut().flags.priority = value,
                Flag::AsyncDist(value) => self.process_mut().flags.async_dist = value,
                Flag::MinHeapSize(value) => self.process_mut().flags.min_heap_size = value,
                Flag::FullsweepAfter(value) => {
                    self.process_mut().flags.fullsweep_after = Some(value);
                    heap_scope.set_max_minor_gcs(value as u16);
                }
                Flag::MinBinVheapSize(value) => {
                    heap_scope.set_min_bin_vheap_size(value);
                }
                Flag::MaxHeapSize {
                    size,
                    kill: Some(kill),
                    error_logger: Some(error_logger),
                    include_shared_binaries: Some(include_shared_binaries),
                } => {
                    let flags = &mut self.process_mut().flags;
                    flags.max_heap_size = size;
                    flags.max_heap_size_kill = kill;
                    flags.max_heap_size_error_logger = error_logger;
                    flags.max_heap_size_include_shared_binaries = include_shared_binaries;
                }
                Flag::Sensitive(value) => self.process_mut().flags.sensitive = value,
                Flag::Scheduler(_)
                | Flag::ErrorHandler(_)
                | Flag::MonitorNodes { .. }
                | Flag::SaveCalls(_)
                | Flag::MessageQueueDataOffHeap(_)
                | Flag::MaxHeapSize { .. } => {
                    unreachable!("special selected process flags are prepared separately")
                }
            },
            PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                value,
                conversion,
                wake: _,
            } => {
                let process = self.process_mut();
                assert!(
                    conversion.is_none(),
                    "conversion commits at its guarded terminal"
                );
                process.set_message_queue_data_requested(value);
            }
        }
    }

    /// Admit one direct BEAM exit without advancing a sequential token.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller transaction joins the exact target, port authority and decoded exit semantics"
    )]
    fn settle_running_selected_direct_exit(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        target: dreamvm_process::process_bif::SelectedProcessExitTarget,
        exit2: bool,
        priority: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedProcessExitTarget as Target;
        // Keep the admitted destination or receipt inline; boxing adds a
        // refusal after source detachment or publication.
        #[allow(clippy::large_enum_variant)]
        enum Destination {
            Noop,
            Local {
                route: dreamvm_process::PreparedResidentDeliveryRoute,
                alias: Option<DreamRef>,
                self_target: bool,
                roots: Vec<OwnedTerm>,
            },
            Remote(dreamvm_process::PreparedOwnedDistExitAdmission),
        }
        let sender = self.process().pid.clone();
        let local = match &target {
            Target::Pid(pid)
                if pid
                    .local_parts(self.context.state.identity_domain())
                    .is_some() =>
            {
                Some((pid.clone(), None))
            }
            Target::Alias(alias)
                if alias
                    .local_parts(self.context.state.identity_domain())
                    .is_some() =>
            {
                self.context
                    .state
                    .resolve_selected_inbound_alias_exit(alias, priority)
                    .map(|target| (target.into_parts().0, Some(alias.clone())))
            }
            _ => None,
        };
        let ordered_peer = local.as_ref().map(|(pid, _)| pid.clone());
        let destination = if let Some((pid, alias)) = local {
            match self
                .context
                .state
                .prepare_resident_delivery_route(&pid)
                .map_err(|_| Failure::TerminalInstall)?
            {
                Some(route) => {
                    let mut roots = Vec::new();
                    roots
                        .try_reserve_exact(1)
                        .map_err(|_| Failure::TerminalInstall)?;
                    Destination::Local {
                        route,
                        alias,
                        self_target: pid == sender,
                        roots,
                    }
                }
                None => Destination::Noop,
            }
        } else {
            let remote = match target {
                Target::Pid(pid)
                    if pid
                        .local_parts(self.context.state.identity_domain())
                        .is_none() =>
                {
                    Some((
                        pid.node_atom().clone(),
                        dreamvm_process::DistExitTarget::Pid(pid),
                        priority,
                    ))
                }
                Target::Alias(alias)
                    if alias
                        .local_parts(self.context.state.identity_domain())
                        .is_none() =>
                {
                    Some((
                        alias.node_atom().clone(),
                        dreamvm_process::DistExitTarget::Alias(alias),
                        priority,
                    ))
                }
                Target::Port(port) => {
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let plan = RootCountPlan::running(
                        self.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let reason = self
                        .with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            plan,
                            |lease, inventory| {
                                inventory
                                    .detach_direct_process_bif_argument(heap_scope, lease, &call, 1)
                            },
                        )
                        .map_err(|_| Failure::RootInventory)??;
                    return self.settle_running_selected_direct_port_exit(
                        task, heap_scope, port_table, call, port, reason,
                    );
                }
                _ => None,
            };
            if let Some((node, target, wire_priority)) = remote {
                if !self.context.state.has_distribution_identity()
                    || self.context.state.is_local_node(&node)
                {
                    Destination::Noop
                } else if let Ok(node) = erly_symbols::NodeName::parse(node.as_str()) {
                    Destination::Remote(
                        self.context
                            .state_mut()
                            .prepare_owned_dist_exit(node, sender.clone(), target, wire_priority)
                            .map_err(|_| Failure::TerminalInstall)?,
                    )
                } else {
                    // An external identity with an unconnectable node remains
                    // a successful send to an absent destination in OTP.
                    Destination::Noop
                }
            } else {
                Destination::Noop
            }
        };
        let result = self
            .context
            .state
            .atom_table()
            .intern("true")
            .map_err(|_| Failure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &result)?;
        let mut containment = self.prepare_running_process_bif_postpublication_containment()?;
        if matches!(destination, Destination::Noop) {
            if let Some(peer) = ordered_peer {
                self.context
                    .flush_pending_local_monitor(Some(&peer))
                    .map_err(|_| Failure::HolderAllocation)?;
            }
            task.interp
                .finish_direct_process_bif_return_atom(heap_scope, call, &result)?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let reason = self
            .with_running_root_inventory(task, x_extent, y_extent, plan, |lease, inventory| {
                inventory.detach_direct_process_bif_argument(heap_scope, lease, &call, 1)
            })
            .map_err(|_| Failure::RootInventory)??;
        // Keep the admitted destination or receipt inline; boxing adds a
        // refusal after source detachment or publication.
        #[allow(clippy::large_enum_variant)]
        enum Receipt {
            Local(dreamvm_process::PreparedResidentSignalDelivery, bool),
            Remote(
                dreamvm_process::PreparedOwnedDistExitAdmission,
                dreamvm_process::ResidentOwnedSendPayload,
            ),
        }
        let receipt = match destination {
            Destination::Local {
                route,
                alias,
                self_target,
                roots,
            } => {
                let recipe = if let Some(alias) = alias {
                    let kind = match reason.as_portable_atom().map(|atom| atom.as_str()) {
                        Some("normal") => {
                            dreamvm_process::SelectedInboundDistExitReasonKind::Normal
                        }
                        Some("kill") => dreamvm_process::SelectedInboundDistExitReasonKind::Kill,
                        _ => dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
                    };
                    let mut roots = roots;
                    if kind == dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal {
                        roots.push(reason);
                    } else if let Some(incident) = retire_selected_send_values(reason) {
                        crate::host_attachment::retire_panic_contained(incident);
                        return Err(Failure::TerminalInstall);
                    }
                    dreamvm_process::ResidentSignalPublicationRecipe::selected_local_alias_exit(
                        sender, alias, kind, roots, priority,
                    )
                    .expect("an admitted alias exit binds its exact reason role")
                } else {
                    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dreamvm_process::ResidentOwnedSendPayload::from_owned_message(reason)
                            .into_exit_signal_with_storage(sender, exit2 && self_target, roots)
                    }));
                    match built {
                        Ok(recipe) => recipe,
                        Err(incident) => {
                            crate::host_attachment::retire_panic_contained(incident);
                            return Err(Failure::TerminalInstall);
                        }
                    }
                };
                match route.prepare_signal_recipe_recover(recipe) {
                    Ok(delivery) => Receipt::Local(delivery, self_target),
                    Err(rejected) => {
                        if let Some(incident) = retire_selected_send_values(rejected) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return Err(Failure::TerminalInstall);
                    }
                }
            }
            Destination::Remote(admission) => Receipt::Remote(
                admission,
                dreamvm_process::ResidentOwnedSendPayload::from_owned_message(reason),
            ),
            Destination::Noop => unreachable!("only admitted destinations detach a reason"),
        };
        if let Err(failure) = task
            .interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &result)
        {
            if let Some(incident) = retire_selected_send_values(receipt) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(failure);
        }
        match receipt {
            Receipt::Local(delivery, self_target) => {
                #[cfg(test)]
                if let Some(before_commit) =
                    BEFORE_DIRECT_EXIT_COMMIT.with(|hook| hook.borrow_mut().take())
                {
                    before_commit();
                }
                match self
                    .context
                    .commit_signal_with_pending_monitor(delivery, None, None, |_| {})
                {
                    Ok(dreamvm_process::PreparedResidentLinkDeliveryCommit::Settled) => {}
                    Ok(dreamvm_process::PreparedResidentLinkDeliveryCommit::Rejected(delivery)) => {
                        #[cfg(test)]
                        DIRECT_EXIT_COMMIT_REJECTED.with(|rejected| rejected.set(true));
                        // OTP send_exit_signal_bif returns true even when the
                        // local peer closes between lookup and publication.
                        // The parked MONITOR still owes its noproc DOWN.
                        let peer = delivery.destination_pid().clone();
                        if let Some(incident) = retire_selected_send_values(delivery) {
                            retain_first_panic(
                                Err(incident),
                                &mut containment.terminal.holder_drop_panic,
                            );
                        }
                        self.context
                            .flush_pending_local_monitor(Some(&peer))
                            .map_err(|_| Failure::HolderAllocation)?;
                    }
                    Ok(_) => return Err(Failure::HolderAllocation),
                    Err(incident) => retain_first_panic(
                        Err(incident),
                        &mut containment.terminal.holder_drop_panic,
                    ),
                }
                if self_target {
                    self.context.residents.request_self_signal_drain();
                }
            }
            Receipt::Remote(admission, payload) => self
                .context
                .state_mut()
                .commit_owned_dist_exit(admission, payload),
        }
        Ok(if containment.terminal.holder_drop_panic.is_some() {
            RunningSelectedProcessBifSettlement::PostpublicationIncident(containment)
        } else {
            RunningSelectedProcessBifSettlement::Continue
        })
    }

    /// Install the private terminal before publishing OTP's authored event.
    /// No BEAM continuation can run until this synchronous transaction returns.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact relationship transaction joins caller roots, provider tables and decoded link semantics"
    )]
    fn settle_running_selected_relationship(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        target: Result<DreamPid, dreamvm_bif_traits::ExceptionSpec>,
        priority: bool,
        unlink: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use PreparedSelectedCallerRelationship as Prepared;
        use dreamvm_interp::{
            ResidentStatelessBifFailure as Failure, ResidentStatelessBifInvocation,
            ResidentStatelessBifStagedTerminal,
        };
        use dreamvm_process::inbox::ResidentRelationshipTraceOperation as Operation;
        let ordered_peer = (!unlink).then(|| target.as_ref().ok().cloned()).flatten();
        // An accepted local link can freeze set_on_link inheritance before its
        // trace callback completes. Keep the original sender admission until
        // actual enqueue and source one-shot clearing, never target consumption.
        let mut lifecycle = if !unlink
            && target.as_ref().is_ok_and(|target| {
                target
                    .local_parts(self.context.state.identity_domain())
                    .is_some()
            }) {
            match self
                .context
                .state
                .pid_directory_handle()
                .try_admit_lifecycle()
            {
                Ok(permit) => permit,
                Err(_) => {
                    // No result, IP, source root, trace snapshot, or relationship
                    // has changed. The original admitted instruction retries.
                    return Ok(RunningSelectedProcessBifSettlement::Yield);
                }
            }
        } else {
            None
        };
        let observer = self.process().pid.clone();
        let event_target = target
            .as_ref()
            .ok()
            .cloned()
            .unwrap_or_else(|| observer.clone());
        let vm = self.vm_registries;
        let mut sessions = vm.map(|vm| vm.trace_write());
        let mut routes = match sessions.as_ref() {
            Some(sessions) => sessions
                .selected_proc_routes(&observer)
                .map_err(|_| Failure::TerminalInstall)?,
            None => Vec::new(),
        };
        let authored = if target.is_err() && !routes.is_empty() {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            Some(
                self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory
                            .detach_direct_process_bif_argument(heap_scope, term_lease, &call, 0)
                    },
                )
                .map_err(|_| Failure::RootInventory)??,
            )
        } else {
            None
        };
        let prepared = self.prepare_running_selected_relationship(
            target,
            priority,
            unlink,
            sessions.as_deref(),
        )?;
        let mut trace = prepare_selected_relationship_trace(
            self.context.state,
            Some(port_table),
            &observer,
            &routes,
            if unlink {
                Operation::Unlink
            } else {
                Operation::Link
            },
            &event_target,
            authored.as_ref(),
            self.tracer_scheduler_id,
            self.host_op_router.map(|router| router.senders.as_slice()),
        )
        .map_err(|_| Failure::TerminalInstall)?;
        let mut containment = self.prepare_running_process_bif_postpublication_containment()?;
        task.interp
            .charge_reductions(u32::try_from(trace.work_charged).unwrap_or(u32::MAX));
        trace.work_charged = 0;
        // A local unlink also retains its original call until the complete
        // MONITOR/UNLINK batch and sender mutation are admitted. No-op unlinks
        // emit no signal and must not publish a parked monitor.
        let local_unlink = match &prepared {
            Prepared::Unlink {
                delivery: Some(_), ..
            } => true,
            Prepared::Remove { target } => target.local_parts(self.identity_domain()).is_some(),
            _ => false,
        };
        if (lifecycle.is_some() || local_unlink) && !matches!(&prepared, Prepared::Exception(_)) {
            let result = self
                .context
                .state
                .atom_table()
                .intern("true")
                .map_err(|_| Failure::TerminalInstall)?;
            task.interp
                .prepare_direct_process_bif_return_atom(heap_scope, &call, &result)?;
            assert!(task.pending_resident_materialization.is_none());
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::RootlessTrace(
                    PendingSelectedRootlessTrace {
                        lifecycle: lifecycle.take(),
                        cohorts: [Some(trace), None, None],
                        next: 0,
                        complete: false,
                        relationship: Some(prepared),
                        relationship_call: Some(call),
                        relationship_result: Some(result),
                        relationship_settled: false,
                        relationship_revoked: false,
                        route_sources: std::mem::take(&mut routes),
                        retired: false,
                        terminal_incident: None,
                        port_birth: None,
                        port_call: None,
                        port_trace_phase: SelectedPortBirthTracePhase::None,
                        port_start: None,
                        start_exit: Vec::new(),
                    },
                ),
            ));
            // No result or continuation is visible until the original sender
            // enqueue and source-clear commit succeeds under its permit.
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        let prepared = match prepared {
            Prepared::Exception(spec) => {
                let settlement = self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                )?;
                if let Some(peer) = &ordered_peer {
                    self.context
                        .flush_pending_local_monitor(Some(peer))
                        .map_err(|_| Failure::HolderAllocation)?;
                }
                if !matches!(settlement, RunningSelectedProcessBifSettlement::Continue) {
                    return Ok(settlement);
                }
                Prepared::Noop
            }
            prepared => {
                let result = self
                    .context
                    .state
                    .atom_table()
                    .intern("true")
                    .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
                task.interp
                    .prepare_direct_process_bif_return_atom(heap_scope, &call, &result)?;
                task.interp
                    .finish_direct_process_bif_return_atom(heap_scope, call, &result)?;
                prepared
            }
        };
        if trace.needs_postlease() {
            assert!(task.pending_resident_materialization.is_none());
            task.pending_resident_materialization.set(Some(
                crate::task::PendingResidentMaterialization::RootlessTrace(
                    PendingSelectedRootlessTrace {
                        lifecycle: lifecycle.take(),
                        cohorts: [Some(trace), None, None],
                        next: 0,
                        complete: false,
                        relationship: Some(prepared),
                        relationship_call: None,
                        relationship_result: None,
                        relationship_settled: false,
                        relationship_revoked: false,
                        route_sources: std::mem::take(&mut routes),
                        retired: false,
                        terminal_incident: None,
                        port_birth: None,
                        port_call: None,
                        port_trace_phase: SelectedPortBirthTracePhase::None,
                        port_start: None,
                        start_exit: Vec::new(),
                    },
                ),
            ));
        } else {
            let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish_selected_relationship_trace(&mut self.context, Some(port_table), trace)
            }))
            .and_then(|publication| publication);
            if let Err(incident) = publication {
                retain_first_panic(Err(incident), &mut containment.terminal.holder_drop_panic);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(prepared);
                    })),
                    &mut containment.terminal.holder_drop_panic,
                );
            } else {
                let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.commit_running_selected_relationship(
                        prepared,
                        &observer,
                        sessions.as_deref_mut(),
                    )
                }))
                .and_then(|publication| publication);
                retain_first_panic(publication, &mut containment.terminal.holder_drop_panic);
            }
        }
        drop(sessions);
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((authored, routes));
            })),
            &mut containment.terminal.holder_drop_panic,
        );
        // A module callback moved this permit into the original RootlessTrace
        // seat. Synchronous commit releases only after sender source retirement.
        drop(lifecycle);
        if containment.terminal.holder_drop_panic.is_some() {
            Ok(RunningSelectedProcessBifSettlement::PostpublicationIncident(containment))
        } else {
            Ok(RunningSelectedProcessBifSettlement::Continue)
        }
    }

    /// Publish the original local relationship and finish its admitted call.
    /// The prepared carrier retains every unused entry until postlease cleanup.
    #[allow(
        clippy::too_many_arguments,
        reason = "the original call and prepared sender sources share one exact publication loan"
    )]
    pub(crate) fn commit_running_selected_relationship_with_call(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        prepared: &mut PreparedSelectedCallerRelationship,
        observer: &DreamPid,
        sessions: &mut Option<dreamvm_bif_erlang::vm_registries::TraceSessionWriteGuard<'_>>,
        permit: Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        call: &mut Option<dreamvm_interp::ResidentProcessBifCall>,
        result: &dreamvm_term::AtomIndex,
    ) -> std::thread::Result<SelectedCallerLinkPublication> {
        use PreparedSelectedCallerRelationship as Prepared;
        use dreamvm_process::PreparedResidentLinkDeliveryCommit as Outcome;
        let mut finish = || {
            task.interp
                .finish_direct_process_bif_return_atom(
                    heap_scope,
                    call.take()
                        .expect("the accepted sender owns its original call"),
                    result,
                )
                .expect("the original destination and atom were prepared before publication");
        };
        match prepared {
            Prepared::Noop | Prepared::Priority { .. } => {
                let mut commit = || {
                    if let Prepared::Priority { target, priority } = prepared {
                        self.process_mut()
                            .commit_selected_process_link_options(target.clone(), *priority);
                    }
                    finish();
                    drop(sessions.take());
                };
                Ok(
                    if match permit {
                        Some(permit) => permit.with_publication(&mut commit).is_some(),
                        None => {
                            commit();
                            true
                        }
                    } {
                        SelectedCallerLinkPublication::Committed
                    } else {
                        SelectedCallerLinkPublication::Revoked
                    },
                )
            }
            Prepared::Remove { target } => {
                // A previously linked local target disappeared before route
                // preparation. OTP's attempted UNLINK still flushes its parked
                // MONITOR, unlike unlink on an already unlinked peer.
                if self
                    .context
                    .flush_pending_local_monitor(Some(target))
                    .is_err()
                {
                    return Ok(SelectedCallerLinkPublication::Retry);
                }
                self.process_mut().take_selected_process_link(target);
                finish();
                drop(sessions.take());
                Ok(SelectedCallerLinkPublication::Committed)
            }
            Prepared::Unlink {
                target,
                id,
                delivery,
                distribution,
            } => {
                assert!(
                    distribution.is_none(),
                    "only a local unlink retains its call"
                );
                let committed = self.context.commit_signal_with_pending_monitor(
                    delivery
                        .take()
                        .expect("the original unlink remains unpublished"),
                    Some(target),
                    permit,
                    |owner| {
                        use dreamvm_process::ResidentOwner;
                        owner
                            .with_resident_mut(observer, |process| {
                                process.commit_selected_process_unlink(target.clone(), *id);
                            })
                            .expect("the admitted unlink sender remains its current owner");
                        finish();
                    },
                )?;
                drop(sessions.take());
                match committed {
                    Outcome::Settled => Ok(SelectedCallerLinkPublication::Committed),
                    Outcome::Retry(original) => {
                        *delivery = Some(original);
                        Ok(SelectedCallerLinkPublication::Retry)
                    }
                    Outcome::Revoked(original) => {
                        *delivery = Some(original);
                        Ok(SelectedCallerLinkPublication::Revoked)
                    }
                    Outcome::Rejected(original) => {
                        // The target closed after preparation. OTP still flushes
                        // its pending MONITOR before removing the absent link.
                        // Retain the original unlink until that flush admits.
                        *delivery = Some(original);
                        if self
                            .context
                            .flush_pending_local_monitor(Some(target))
                            .is_err()
                        {
                            return Ok(SelectedCallerLinkPublication::Retry);
                        }
                        self.process_mut().take_selected_process_link(target);
                        finish();
                        Ok(SelectedCallerLinkPublication::Committed)
                    }
                }
            }
            Prepared::Link {
                target,
                priority,
                route,
            } => {
                let parent_priority = *priority;
                let mut parent_commit = |owner: &mut ResidentCallbackContext<'_, '_>| {
                    use dreamvm_process::ResidentOwner;
                    owner
                        .with_resident_mut(observer, |process| {
                            process.commit_selected_process_link_options(
                                target.clone(),
                                parent_priority,
                            );
                        })
                        .expect("the admitted sender remains its current owner");
                    finish();
                };
                match route {
                    PreparedSelectedCallerLinkRoute::Local {
                        delivery,
                        fallback,
                        inheritance,
                    } => {
                        let source = inheritance.as_ref();
                        if let Some(source) = source {
                            sessions
                                .as_deref()
                                .expect("the source registry remains guarded")
                                .prepare_selected_link_trace_source_clear(observer, source)
                                .map_err(|error| {
                                    Box::new(error) as crate::host_attachment::HostPanic
                                })?;
                        }
                        let committed = self.context.commit_signal_with_pending_monitor(
                            delivery
                                .take()
                                .expect("the original target entry is unpublished"),
                            Some(target),
                            permit,
                            |owner| {
                                if let Some(source) = source {
                                    let flags = sessions
                                        .as_deref_mut()
                                        .expect("the original source sessions remain qualified")
                                        .commit_selected_link_trace_source(observer, source);
                                    use dreamvm_process::ResidentOwner;
                                    owner
                                        .with_resident_mut(observer, |process| {
                                            process.flags.trace_flags = flags;
                                        })
                                        .expect("the original sender retains its current owner");
                                }
                                parent_commit(owner);
                                drop(sessions.take());
                            },
                        )?;
                        match committed {
                            Outcome::Revoked(original) => {
                                *delivery = Some(original);
                                Ok(SelectedCallerLinkPublication::Revoked)
                            }
                            Outcome::Settled => Ok(SelectedCallerLinkPublication::Committed),
                            Outcome::Retry(original) => {
                                *delivery = Some(original);
                                Ok(SelectedCallerLinkPublication::Retry)
                            }
                            Outcome::Rejected(original) => {
                                *delivery = Some(original);
                                drop(sessions.take());
                                let committed = self.context.commit_signal_with_pending_monitor(
                                    fallback
                                        .take()
                                        .expect("the exact target-loss fallback remains owned"),
                                    Some(target),
                                    permit,
                                    parent_commit,
                                )?;
                                match committed {
                                    Outcome::Revoked(original) => {
                                        *fallback = Some(original);
                                        Ok(SelectedCallerLinkPublication::Revoked)
                                    }
                                    Outcome::Settled => {
                                        Ok(SelectedCallerLinkPublication::Committed)
                                    }
                                    Outcome::Retry(original) => {
                                        *fallback = Some(original);
                                        Ok(SelectedCallerLinkPublication::Retry)
                                    }
                                    Outcome::Rejected(original) => {
                                        *fallback = Some(original);
                                        Err(Box::new(dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall))
                                    }
                                }
                            }
                        }
                    }
                    PreparedSelectedCallerLinkRoute::Immediate(delivery) => {
                        drop(sessions.take());
                        match self.context.commit_signal_with_pending_monitor(
                            delivery
                                .take()
                                .expect("the original immediate entry remains owned"),
                            Some(target),
                            permit,
                            parent_commit,
                        )? {
                            Outcome::Revoked(original) => {
                                *delivery = Some(original);
                                Ok(SelectedCallerLinkPublication::Revoked)
                            }
                            Outcome::Settled => Ok(SelectedCallerLinkPublication::Committed),
                            Outcome::Retry(original) => {
                                *delivery = Some(original);
                                Ok(SelectedCallerLinkPublication::Retry)
                            }
                            Outcome::Rejected(original) => {
                                *delivery = Some(original);
                                Err(Box::new(
                                    dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
                                ))
                            }
                        }
                    }
                    PreparedSelectedCallerLinkRoute::Remote(_) => {
                        unreachable!("local admitted sender has no remote route")
                    }
                }
            }
            _ => unreachable!("only an original local relationship uses this publication boundary"),
        }
    }

    pub(crate) fn commit_running_selected_relationship(
        &mut self,
        prepared: PreparedSelectedCallerRelationship,
        observer: &DreamPid,
        sessions: Option<&mut dreamvm_trace::registry::SessionMap>,
    ) -> std::thread::Result<()> {
        use PreparedSelectedCallerRelationship as Prepared;
        match prepared {
            Prepared::Noop => {}
            Prepared::Exception(_) => {
                unreachable!("relationship errors install before publication")
            }
            Prepared::Priority { target, priority } => {
                self.process_mut()
                    .commit_selected_process_link_options(target, priority);
            }
            Prepared::Remove { target } => {
                self.process_mut().take_selected_process_link(&target);
            }
            Prepared::Unlink {
                target,
                id,
                delivery,
                distribution,
            } => {
                self.process_mut()
                    .commit_selected_process_unlink(target.clone(), id);
                assert!(
                    delivery.is_none(),
                    "a local unlink retains its original call"
                );
                if let Some(distribution) = distribution {
                    self.context.state.commit_selected_dist_unlink(distribution);
                }
            }
            Prepared::Link {
                target,
                priority,
                route,
            } => {
                self.process_mut()
                    .commit_selected_process_link_options(target, priority);
                match route {
                    PreparedSelectedCallerLinkRoute::Remote(admission) => {
                        self.context.state.commit_selected_dist_link(admission);
                    }
                    PreparedSelectedCallerLinkRoute::Immediate(delivery) => {
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            delivery.expect("an uncommitted immediate link retains its delivery"),
                        )?;
                    }
                    PreparedSelectedCallerLinkRoute::Local {
                        delivery,
                        fallback,
                        inheritance,
                    } => {
                        if dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            delivery.expect("an uncommitted legacy link retains its delivery"),
                        )? {
                            if let Some(inheritance) = inheritance.as_ref() {
                                let flags = sessions
                                    .expect("the source guard retains inherited sessions")
                                    .commit_selected_link_trace_source(observer, inheritance);
                                self.process_mut().flags.trace_flags = flags;
                            }
                        } else {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                &mut self.context,
                                fallback.expect("an uncommitted legacy link retains its fallback"),
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Admit the complete caller relationship without publishing a signal.
    /// The caller retains any source-session write guard through publication.
    fn prepare_running_selected_relationship(
        &mut self,
        target: Result<DreamPid, dreamvm_bif_traits::ExceptionSpec>,
        priority: bool,
        unlink: bool,
        sessions: Option<&dreamvm_trace::registry::SessionMap>,
    ) -> Result<PreparedSelectedCallerRelationship, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use PreparedSelectedCallerRelationship as Prepared;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::{PendingDistLink, PendingDistUnlink};
        let target = match target {
            Ok(target) => target,
            Err(spec) => return Ok(Prepared::Exception(spec)),
        };
        let observer = self.process().pid.clone();
        if observer == target {
            return Ok(Prepared::Noop);
        }
        let (linked, unlinking) = self.process().selected_process_link_state(&target);
        if unlink && (!linked || unlinking) {
            return Ok(Prepared::Noop);
        }
        if !unlink && linked && !unlinking {
            self.process_mut()
                .try_reserve_selected_process_link_change(&target, priority)
                .map_err(|_| Failure::TerminalInstall)?;
            return Ok(Prepared::Priority { target, priority });
        }
        let exact_local = target.local_parts(self.identity_domain()).is_some();
        let stale_local = !exact_local && self.context.state.is_local_node(&target.node_atom());
        if unlink {
            if stale_local || (!exact_local && !self.context.state.has_distribution_identity()) {
                return Ok(Prepared::Remove { target });
            }
            let route = if exact_local {
                match self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| Failure::TerminalInstall)?
                {
                    Some(route) => Some(route),
                    None => return Ok(Prepared::Remove { target }),
                }
            } else {
                None
            };
            self.process_mut()
                .try_reserve_selected_process_unlink()
                .map_err(|_| Failure::TerminalInstall)?;
            let id = self.process().next_unlink_id();
            let (delivery, distribution) = match route {
                Some(route) => (
                    Some(
                        route
                            .prepare_dist_unlink(observer, id)
                            .map_err(|_| Failure::TerminalInstall)?,
                    ),
                    None,
                ),
                None => {
                    let target_node = erly_symbols::NodeName::parse(target.node_atom().as_str())
                        .map_err(|_| Failure::TerminalInstall)?;
                    let admission = self
                        .context
                        .state
                        .prepare_selected_dist_unlink(PendingDistUnlink {
                            target_node,
                            id,
                            local: observer,
                            remote: target.clone(),
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                    (None, Some(admission))
                }
            };
            return Ok(Prepared::Unlink {
                target,
                id,
                delivery,
                distribution,
            });
        }
        let route = if exact_local {
            self.context
                .state
                .prepare_resident_delivery_route(&target)
                .map_err(|_| Failure::TerminalInstall)?
        } else {
            None
        };
        if (stale_local || (exact_local && route.is_none())) && !self.process().flags.trap_exit {
            return Ok(Prepared::Exception(
                dreamvm_bif_traits::ExceptionSpec::ErrorName("noproc"),
            ));
        }
        self.process_mut()
            .try_reserve_selected_process_link_change(&target, priority)
            .map_err(|_| Failure::TerminalInstall)?;
        if let Some(route) = route {
            if dreamvm_process::ResidentOwner::home_is_local(&self.context, &target) {
                let reserved = self.context.write_process(&target, |process| {
                    process.map(|process| process.try_reserve_selected_process_link())
                });
                if reserved.is_some_and(|reservation| reservation.is_err()) {
                    return Err(Failure::TerminalInstall);
                }
            }
            let inheritance = sessions
                .map(|sessions| sessions.prepare_selected_link_trace_source(&observer))
                .transpose()
                .map_err(|_| Failure::TerminalInstall)?;
            let delivery = match inheritance.as_ref() {
                Some(inheritance) => route
                    .prepare_selected_traced_link(
                        observer.clone(),
                        inheritance
                            .try_clone()
                            .map_err(|_| Failure::TerminalInstall)?,
                    )
                    .map_err(|_| Failure::TerminalInstall)?,
                None => route
                    .prepare_dist_link(observer.clone())
                    .map_err(|_| Failure::TerminalInstall)?,
            };
            let fallback =
                self.prepare_running_selected_link_failure(&observer, &target, "noproc")?;
            return Ok(Prepared::Link {
                target,
                priority,
                route: PreparedSelectedCallerLinkRoute::Local {
                    delivery: Some(delivery),
                    fallback: Some(fallback),
                    inheritance,
                },
            });
        }
        if stale_local || exact_local || !self.context.state.has_distribution_identity() {
            let reason = if stale_local || exact_local {
                "noproc"
            } else {
                "noconnection"
            };
            let delivery =
                self.prepare_running_selected_link_failure(&observer, &target, reason)?;
            return Ok(Prepared::Link {
                target,
                priority,
                route: PreparedSelectedCallerLinkRoute::Immediate(Some(delivery)),
            });
        }
        let target_node = erly_symbols::NodeName::parse(target.node_atom().as_str())
            .map_err(|_| Failure::TerminalInstall)?;
        let admission = self
            .context
            .state
            .prepare_selected_dist_link(PendingDistLink {
                target_node,
                local: observer,
                remote: target.clone(),
            })
            .map_err(|_| Failure::TerminalInstall)?;
        Ok(Prepared::Link {
            target,
            priority,
            route: PreparedSelectedCallerLinkRoute::Remote(admission),
        })
    }

    fn prepare_running_selected_link_failure(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
        reason: &'static str,
    ) -> Result<
        dreamvm_process::PreparedResidentSignalDelivery,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(1)
            .map_err(|_| Failure::TerminalInstall)?;
        roots.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)));
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::selected_link_failure(
            target.clone(),
            roots,
        )
        .map_err(|_| Failure::TerminalInstall)?;
        let route = self
            .context
            .state
            .prepare_resident_delivery_route(observer)
            .map_err(|_| Failure::TerminalInstall)?
            .ok_or(Failure::Dispatch)?;
        route
            .prepare_signal_recipe(recipe)
            .map_err(|_| Failure::TerminalInstall)
    }

    /// Commit the scalar fast-path result while the target owner lease is held.
    fn settle_running_selected_group_leader(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        leader: DreamPid,
        target: DreamPid,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let yes = self
            .context
            .state
            .atom_table()
            .intern("true")
            .map_err(|_| Failure::TerminalInstall)?;
        let no = self
            .context
            .state
            .atom_table()
            .intern("false")
            .map_err(|_| Failure::TerminalInstall)?;
        let badarg = self
            .context
            .state
            .atom_table()
            .intern("badarg")
            .map_err(|_| Failure::TerminalInstall)?;
        if target
            .local_parts(self.context.state.identity_domain())
            .is_none()
        {
            let node = target.node_atom();
            let target_node = erly_symbols::NodeName::parse(node.as_str()).ok();
            if !self.context.state.has_distribution_identity()
                || node.as_str() == "nonode@nohost"
                || target_node.is_none()
            {
                task.interp
                    .finish_direct_process_bif_return_atom(heap_scope, call, &yes)?;
                return Ok(RunningSelectedProcessBifSettlement::Continue);
            }
            let target_node =
                target_node.expect("the exact canonical node was parsed before admission");
            let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
            let connect = if vm.connected_node_entry(&node).is_none() {
                Some(
                    vm.connect_state
                        .prepare_auto_connect(target_node.clone())
                        .map_err(|_| Failure::TerminalInstall)?,
                )
            } else {
                None
            };
            struct Completion;
            impl dreamvm_error::ResumeRecipe for Completion {
                fn resume(
                    self: Box<Self>,
                    context: &mut dreamvm_error::ResumeContext<'_>,
                ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure>
                {
                    context.return_term_or_retry(self, |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let result = builder.atom(erly_symbols::Atom::known("true"))?;
                        builder.select_result(result)
                    })
                }
            }
            let (ack, wait) = dreamvm_resources::group_leader::GroupLeaderAdmissionAck::channel();
            let requester = self.process().pid.clone();
            let operation = self
                .context
                .state
                .prepare_dist_group_leader(target_node, leader, target, requester, ack)
                .map_err(|_| Failure::TerminalInstall)?;
            let containment = self.prepare_running_process_bif_postpublication_containment()?;
            let recipe = Box::new(Completion);
            let future: dreamvm_error::TrapFuture = Box::pin(async move {
                wait.await;
                dreamvm_error::TrapCompletion::Resume(recipe)
            });
            let effect = PreparedSelectedProcessBifEffect {
                monitor_flush_peer: None,
                request: None,
                failure_reply: None,
                pg_request: None,
                trace_delivered: None,
                relationship: Some(PreparedSelectedProcessBifRelationship::GroupLeader {
                    operation,
                    connect,
                }),
            };
            return Ok(RunningSelectedProcessBifSettlement::Trap {
                call,
                future,
                publication: Some(PreparedSelectedProcessBifPublication {
                    effect,
                    containment,
                }),
            });
        }
        if target == self.process().pid {
            task.interp
                .finish_direct_process_bif_return_atom(heap_scope, call, &yes)?;
            self.process_mut().group_leader = Some(leader);
        } else {
            let mut call = Some(call);
            let result = self.context.with_resident_mut(&target, |process| {
                let active = !matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                );
                let change = active && !process.has_pending_signals();
                task.interp.finish_direct_process_bif_return_atom(
                    heap_scope,
                    call.take().expect("one target lease owns the terminal"),
                    if change {
                        &yes
                    } else if active {
                        &no
                    } else {
                        &badarg
                    },
                )?;
                if change {
                    process.group_leader = Some(leader);
                }
                Ok::<(), Failure>(())
            });
            match result {
                Some(result) => result?,
                None => {
                    let live = self
                        .context
                        .state
                        .prepare_resident_delivery_route(&target)
                        .map_err(|_| Failure::Dispatch)?
                        .is_some();
                    task.interp.finish_direct_process_bif_return_atom(
                        heap_scope,
                        call.take()
                            .expect("a missing target has not consumed the terminal"),
                        if live { &no } else { &badarg },
                    )?;
                }
            }
        }
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Prepare the exact alias return before publishing or withdrawing its seat.
    fn settle_running_selected_alias(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        operation: dreamvm_process::process_bif::SelectedProcessAliasOperation,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedProcessAliasOperation as Operation;
        let registry = self.context.state.alias_registry_handle();
        match operation {
            Operation::Create {
                reference,
                priority,
                reply,
            } => {
                let owner = self.process().pid.clone();
                let reservation = dreamvm_process::reserve_selected_process_alias_options(
                    &registry,
                    reference.clone(),
                    owner,
                    priority,
                    reply,
                )
                .map_err(|_| Failure::HolderAllocation)?;
                let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                    let value = builder.reference(reference)?;
                    builder.select_result(value)
                })
                .map_err(|_| Failure::TerminalInstall)?;
                let RunningResidentStatelessBuild {
                    built,
                    retirement_incident,
                } =
                    self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
                task.interp
                    .finish_direct_process_bif_return_build(call, built)
                    .expect("the alias caller retains its admitted return destination");
                assert!(
                    reservation.commit(),
                    "a running alias owner cannot exit during its own transaction"
                );
                report_running_resident_stateless_build_retirement(retirement_incident, "alias");
            }
            Operation::Remove { reference } => {
                let owner = &self.process().pid;
                let mut aliases = registry
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let active = reference
                    .as_ref()
                    .is_some_and(|reference| aliases.get(reference).as_ref() == Some(owner));
                let atom = self
                    .context
                    .state
                    .atom_table()
                    .intern(if active { "true" } else { "false" })
                    .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
                task.interp
                    .finish_direct_process_bif_return_atom(heap_scope, call, &atom)?;
                if active {
                    let removed = aliases.remove(
                        reference
                            .as_ref()
                            .expect("an active alias retains its reference"),
                    );
                    assert_eq!(
                        removed.as_ref(),
                        Some(owner),
                        "one registry lock owns alias withdrawal"
                    );
                }
            }
        }
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Supply exact VM services only to the selected native diagnostic effect.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact caller roots and provider services consume the staged invocation and effect together"
    )]
    pub(crate) fn settle_running_process_bif_with_services(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        invocation: dreamvm_interp::ResidentStatelessBifInvocation,
        effect: Option<dreamvm_process::SelectedProcessBifEffect>,
        code_service: &dreamvm_interp::CodeServiceHandle,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        match (invocation, effect) {
            (
                dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                    terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::NativeInfo(query)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => self
                .settle_running_selected_native_info(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    query,
                    Arc::clone(code_service),
                ),
            (invocation, effect) => self.settle_running_direct_process_bif(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                invocation,
                effect,
            ),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the exact caller roots and provider tables consume the staged invocation and effect together"
    )]
    pub(crate) fn settle_running_direct_process_bif(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        invocation: dreamvm_interp::ResidentStatelessBifInvocation,
        effect: Option<dreamvm_process::SelectedProcessBifEffect>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata};
        use dreamvm_interp::{
            ResidentStatelessBifFailure, ResidentStatelessBifInvocation,
            ResidentStatelessBifStagedTerminal,
        };

        let (invocation, effect) = match (invocation, effect) {
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::DistSpawnAbandon(reference)),
            ) if atom.as_str() == "true" && retained_pins.is_empty() => {
                return self.settle_running_selected_dist_spawn_abandon(
                    task,
                    heap_scope,
                    call,
                    reference,
                    atom,
                    retained_pins,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::ProcessInfo {
                    target,
                    request,
                    item_reductions,
                    force_signal,
                }),
            ) if atom.as_str() == "ok"
                && retained_pins.is_empty()
                && process_table
                    .entry_view(call.bif().slot())
                    .is_some_and(|entry| {
                        entry.native_impl == "dreamvm-bif-erlang"
                            && entry.module == "erlang"
                            && entry.function == "process_info"
                            && matches!(entry.arity, 1 | 2)
                    }) =>
            {
                match target {
                    dreamvm_process::SelectedProcessInfoTarget::Current => {
                        if !self.context.residents.prepare_self_snapshot() {
                            task.interp.defer_direct_process_info_completion(
                                call,
                                dreamvm_process::SelectedProcessInfoTarget::Current,
                                request,
                                item_reductions,
                                force_signal,
                            )?;
                            return Ok(RunningSelectedProcessBifSettlement::Continue);
                        }
                        return self.settle_running_self_process_info(
                            task,
                            heap_scope,
                            process_table,
                            port_table,
                            call,
                            request,
                            item_reductions,
                            force_signal,
                        );
                    }
                    dreamvm_process::SelectedProcessInfoTarget::Pid(target) => {
                        return self.settle_running_foreign_process_info(
                            task,
                            heap_scope,
                            process_table,
                            call,
                            target,
                            request,
                            item_reductions,
                            force_signal,
                        );
                    }
                }
            }
            (invocation, Some(dreamvm_process::SelectedProcessBifEffect::Apply(mut request))) => {
                let marker_matches = matches!(invocation,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnNil,
                        ref retained_pins,
                    } if retained_pins.is_empty());
                let ready = matches!(
                    request.disposition,
                    dreamvm_process::process_bif::SelectedProcessApplyDisposition::Ready
                );
                if marker_matches && ready {
                    if task.interp.arm_direct_process_bif_trap(call).is_err() {
                        request.disposition =
                            dreamvm_process::process_bif::SelectedProcessApplyDisposition::Rejected {incident:None,outcome:None,prior:None};
                    }
                } else if ready {
                    request.disposition =
                        dreamvm_process::process_bif::SelectedProcessApplyDisposition::Rejected {
                            incident: None,
                            outcome: None,
                            prior: None,
                        };
                }
                self.process_mut().status = ProcessStatus::Waiting;
                return Ok(RunningSelectedProcessBifSettlement::CallbackApply(request));
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::GroupLeader(
                    dreamvm_process::process_bif::SelectedGroupLeaderOperation::Fast {
                        leader,
                        target,
                    },
                )),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self
                    .settle_running_selected_group_leader(task, heap_scope, call, leader, target);
            }

            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::RustlerCall(_)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_rustler_call(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::Allocator(request)),
            ) if atom.as_str() == "true" && retained_pins.is_empty() => {
                return self.settle_running_selected_allocator(task, heap_scope, call, request);
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::LinkAttempt { target, priority }),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_relationship(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    target,
                    priority,
                    false,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::UnlinkAttempt { target }),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_relationship(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    target,
                    false,
                    true,
                );
            }

            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::ExitSignal {
                    target,
                    exit2,
                    priority,
                }),
            ) if atom.as_str() == "true" && retained_pins.is_empty() => {
                return self.settle_running_selected_direct_exit(
                    task, heap_scope, port_table, call, target, exit2, priority,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::Alias(operation)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_alias(task, heap_scope, call, operation);
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::SeqTrace(operation)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_seq_trace(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    operation,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::SystemInfo(query)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_system_info_build(
                    task, heap_scope, port_table, call, query,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::Statistics(query)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_statistics(task, heap_scope, call, query);
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::SystemFlag(flag)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_system_flag(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    flag,
                );
            }

            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::Debugger(operation)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_debugger(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    operation,
                );
            }

            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::NameRegistry(operation)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_name_registry(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    operation,
                );
            }

            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::LocalTimerAccess {
                    reference,
                    cancel,
                    info,
                }),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_local_timer_access(
                    task, heap_scope, call, reference, cancel, info,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::AsyncTimerAccess {
                    reference,
                    arming_home,
                    cancel,
                    info,
                }),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_async_timer_access(
                    task,
                    heap_scope,
                    call,
                    reference,
                    arming_home,
                    cancel,
                    info,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::StartTimer(request)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_start_timer(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    request,
                );
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::NativeSpawn(request)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.start_running_selected_native_spawn(task, heap_scope, call, request);
            }
            (
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::LocalSpawn(request)),
            ) if atom.as_str() == "ok" && retained_pins.is_empty() => {
                return self.settle_running_selected_local_spawn(
                    task,
                    heap_scope,
                    port_table,
                    process_table,
                    call,
                    request,
                );
            }
            (
                ResidentStatelessBifInvocation::Yielding(start),
                Some(dreamvm_process::SelectedProcessBifEffect::DistSpawnRequest(ticket)),
            ) => {
                if task.pending_selected_dist_spawn.is_some() {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                task.pending_selected_dist_spawn =
                    Some(crate::task::ColdTaskBox::new_boxed(ticket));
                match task.interp.finish_direct_process_bif_yielding(call, start) {
                    Ok(_) => {
                        return Ok(RunningSelectedProcessBifSettlement::Yield);
                    }
                    Err(failure) => {
                        drop(task.pending_selected_dist_spawn.take());
                        return Err(failure);
                    }
                }
            }
            (
                ResidentStatelessBifInvocation::Trap(future),
                Some(dreamvm_process::SelectedProcessBifEffect::SocketSendfileDuplication(request)),
            ) => {
                if request.caller != self.process().pid {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let accounting = dreamvm_resources::blocking_pool::current();
                // Submission occurs on the first poll after the ordinary trap
                // is durable. The file mutex is acquired only by the worker.
                let future = Box::pin(async move {
                    use dreamvm_resources::sendfile_duplication::SelectedSendfileDuplicationFailure as Failure;
                    let (source, _caller, cancel, ack) = request.into_parts();
                    let task = dreamvm_resources::native_trap::submit_blocking_with(
                        accounting,
                        cancel,
                        move |token| {
                            if token.is_cancelled() {
                                return Err(Failure::Cancelled);
                            }
                            let result = dreamvm_bif_file::duplicate_selected_sendfile_resource(
                                &source,
                            ).map_err(|failure| match failure {
                                dreamvm_bif_file::SelectedSendfileSourceFailure::InvalidResource => Failure::InvalidResource,
                                dreamvm_bif_file::SelectedSendfileSourceFailure::Host(error) => Failure::Host(error),
                            });
                            if token.is_cancelled() {
                                drop(result);
                                Err(Failure::Cancelled)
                            } else {
                                result
                            }
                        },
                    );
                    ack.complete(task);
                    future.await
                });
                return Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: None,
                });
            }
            pair => pair,
        };

        let (invocation, effect, remote_flag_publication) = match effect {
            Some(dreamvm_process::SelectedProcessBifEffect::ProcessFlagRequest {
                target,
                requester,
                reference,
                save_calls,
            }) => {
                let route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                match route {
                    None => (
                        ResidentStatelessBifInvocation::Synchronous {
                            terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(
                                erly_symbols::Atom::known("badtype"),
                            ),
                            retained_pins: Vec::new(),
                        },
                        None,
                        None,
                    ),
                    Some(route) => {
                        let reply_route = self
                            .context
                            .state
                            .prepare_transferable_resident_delivery_route(&requester)
                            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        let reply = reply_route
                            .prepare_process_flag_reply(reference)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let mut request = route
                            .prepare_process_flag_request(save_calls, reply)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        request.retain_process_flag_inputs(
                            task.interp.share_remote_flag_source(&call)?,
                        );
                        let effect = PreparedSelectedProcessBifEffect {
                            monitor_flush_peer: Some(target.clone()),
                            request: Some(request),
                            failure_reply: None,
                            pg_request: None,
                            trace_delivered: None,
                            relationship: None,
                        };
                        (invocation, None, Some(effect))
                    }
                }
            }
            effect => (invocation, effect, None),
        };

        let (invocation, effect, process_flag, process_flag_yield) = match effect {
            Some(dreamvm_process::SelectedProcessBifEffect::ProcessFlag(flag)) => {
                let ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                    retained_pins,
                } = invocation
                else {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                };
                if atom.as_str() != "ok" || !retained_pins.is_empty() {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let (terminal, prepared, force_yield) =
                    self.prepare_running_selected_process_flag(heap_scope, flag, task)?;
                (
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal,
                        retained_pins: Vec::new(),
                    },
                    None,
                    prepared,
                    force_yield,
                )
            }
            effect => (invocation, effect, None, false),
        };

        // Yield and self-GC have no carrier to prepare or publish. Retain only
        // their scalar disposition until the synchronous return terminal has
        // committed below.
        #[cfg(feature = "test-observability")]
        let explicit_yield = matches!(
            &effect,
            Some(dreamvm_process::SelectedProcessBifEffect::Yield)
        );
        let (effect, force_yield, self_gc) = match effect {
            Some(dreamvm_process::SelectedProcessBifEffect::Yield) => (None, true, None),
            Some(dreamvm_process::SelectedProcessBifEffect::SelfGc { mode }) => {
                (None, false, Some(mode))
            }
            effect => (effect, process_flag_yield, None),
        };
        if (force_yield || self_gc.is_some())
            && !matches!(
                &invocation,
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnArgument(_)
                        | ResidentStatelessBifStagedTerminal::ReturnAtom(_)
                        | ResidentStatelessBifStagedTerminal::ReturnTerm(_)
                        | ResidentStatelessBifStagedTerminal::ReturnSmall(_)
                        | ResidentStatelessBifStagedTerminal::ReturnCurrentPid
                        | ResidentStatelessBifStagedTerminal::ReturnNil
                        | ResidentStatelessBifStagedTerminal::ReturnBuild { .. }
                        | ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(_),
                    ..
                }
            )
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }

        let demonitor_flush = match effect.as_ref() {
            Some(dreamvm_process::SelectedProcessBifEffect::Demonitor {
                reference,
                flush: true,
                ..
            }) => {
                let persistent = reference
                    .as_ref()
                    .is_some_and(|reference| self.process().has_time_offset_monitor(reference));
                let multi = self
                    .context
                    .state
                    .atom_table()
                    .intern(if persistent { "true" } else { "false" })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                Some(task.interp.prepare_direct_demonitor_flush(&call, multi)?)
            }
            _ => None,
        };

        let monitor_node_fallback = match effect.as_ref() {
            Some(dreamvm_process::SelectedProcessBifEffect::MonitorNode {
                fallback: true, ..
            }) => Some(task.interp.prepare_direct_monitor_node_fallback(&call)?),
            _ => None,
        };

        // PID trace-info carries its ordered owner request alongside the
        // yielding reply waiter. Other yielding effects require their own
        // producer-specific settlement rather than this publication join.
        let yielding_introspection = matches!(
            effect.as_ref(),
            Some(dreamvm_process::SelectedProcessBifEffect::Introspection {
                request: dreamvm_process::SelectedIntrospectRequest::TraceInfo { .. },
                ..
            })
        );
        if yielding_introspection {
            let entry = process_table
                .entry_view(call.bif().slot())
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            if !matches!(
                (entry.module, entry.function, entry.arity),
                ("erlang", "trace_info", 2) | ("erts_internal", "trace_info", 2 | 3)
            ) {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        }
        let prepared_effect = match effect {
            Some(effect) => Some(
                self.prepare_running_selected_process_bif_effect(task, heap_scope, &call, effect)?,
            ),
            None => remote_flag_publication,
        };
        let prepared_publication = match prepared_effect {
            Some(effect) => Some(PreparedSelectedProcessBifPublication {
                effect,
                containment: self.prepare_running_process_bif_postpublication_containment()?,
            }),
            None => None,
        };

        match invocation {
            ResidentStatelessBifInvocation::NotHandled => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            ResidentStatelessBifInvocation::Trap(future) => {
                let tail_return = call.heavy_tail_return_reductions(process_table);
                let future: dreamvm_process::TrapFuture = if tail_return == 0 {
                    future
                } else {
                    // Only the genuine future owns the original wrapper
                    // Return. A later InterruptedTrapClosed recipe does not.
                    Box::pin(async move {
                        let dreamvm_error::TrapCompletion::Resume(recipe) = future.await;
                        dreamvm_error::TrapCompletion::Resume(
                            dreamvm_error::resume::with_return_reductions(recipe, tail_return),
                        )
                    })
                };
                Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: prepared_publication,
                })
            }
            ResidentStatelessBifInvocation::Yielding(start) => {
                if prepared_publication.is_some() && !yielding_introspection {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                // Admit the exact call and complete root cohort before the
                // request becomes visible. Refusal retires the unpublished
                // receipt and waiter through the existing typed failure path.
                task.interp
                    .finish_direct_process_bif_yielding(call, start)?;
                match self.commit_running_selected_process_bif_effect(prepared_publication) {
                    RunningSelectedProcessBifEffectCommit::Committed => {
                        Ok(RunningSelectedProcessBifSettlement::Yield)
                    }
                    RunningSelectedProcessBifEffectCommit::PostpublicationIncident(containment) => {
                        Ok(
                            RunningSelectedProcessBifSettlement::PostpublicationIncident(
                                containment,
                            ),
                        )
                    }
                    RunningSelectedProcessBifEffectCommit::TraceDelivered(start) => {
                        Ok(RunningSelectedProcessBifSettlement::TraceDelivered(start))
                    }
                }
            }
            ResidentStatelessBifInvocation::MailboxAwait(start) => {
                if prepared_publication.is_some() {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                Ok(RunningSelectedProcessBifSettlement::MailboxAwait { call, start })
            }
            ResidentStatelessBifInvocation::ExitBuild(build) => {
                if prepared_publication.is_some() || call.has_failure_branch() {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let entry = process_table
                    .entry_view(call.bif().slot())
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let dreamvm_bif_traits::NativeExitBuild::CallingSelf = build;
                if entry.module != "dreamvm_native" || entry.function != "get_state" {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let arity = entry.arity as usize;
                if !matches!(arity, 1 | 2) {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                let mut selected = Vec::new();
                selected
                    .try_reserve_exact(arity)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                for index in 0..arity {
                    selected.push(
                        task.interp
                            .pin_direct_process_bif_argument(&call, heap_scope, index)?,
                    );
                }
                let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
                    let mut args = builder.nil()?;
                    for ordinal in (0..arity).rev() {
                        let argument = selected_existing_build_root(builder, roots, ordinal)?;
                        args = builder.cons(argument, args)?;
                    }
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let mfa = builder.tuple(&[module, function, args])?;
                    let calling_self = builder.atom(erly_symbols::Atom::known("calling_self"))?;
                    let reason = builder.tuple(&[calling_self, mfa])?;
                    let roles = builder.tuple(&[reason, module, function, args])?;
                    builder.select_result(roles)
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let RunningResidentStatelessBuild {
                    built,
                    retirement_incident,
                } = self.build_running_resident_stateless_term(task, heap_scope, plan, selected)?;
                let owner_nil = heap_scope.nil();
                let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
                let mut roles = [owner_nil; 4];
                let _literal_area_admissions =
                    match heap_scope.unpack_built_tuple_into(built, &mut roles) {
                        Ok(admissions) => admissions,
                        Err(_) => {
                            report_running_resident_stateless_build_retirement(
                                retirement_incident,
                                "calling-self-exit",
                            );
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                    };
                installed[..4].copy_from_slice(&roles);
                let exception = ResidentExceptionInstallMetadata::bif_exit_with_synthetic_frame()
                    .finish_installed(installed, owner_nil);
                let terminal = task
                    .interp
                    .finish_direct_process_bif_exception(call, exception);
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "calling-self-exit",
                );
                terminal?;
                Ok(RunningSelectedProcessBifSettlement::Continue)
            }
            ResidentStatelessBifInvocation::Synchronous {
                terminal,
                mut retained_pins,
            } => {
                enum PreparedDirectTerminal {
                    ReturnArgument(usize),
                    ReturnSmall(i64),
                    ReturnCurrentPid,
                    ReturnNil,
                    ReturnAtom(dreamvm_term::AtomIndex),
                    ReturnBuild(RunningResidentStatelessBuild),
                    GuardFailed,
                    Exception {
                        exception: dreamvm_error::ResidentException,
                        retirement_incident: bool,
                    },
                }

                let prepared_terminal = match terminal {
                    ResidentStatelessBifStagedTerminal::GuardFailed => {
                        PreparedDirectTerminal::GuardFailed
                    }
                    ResidentStatelessBifStagedTerminal::ReturnArgument(index) => {
                        PreparedDirectTerminal::ReturnArgument(index)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => {
                        let atom = self
                            .context
                            .state
                            .atom_table()
                            .intern(atom.as_str())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        PreparedDirectTerminal::ReturnAtom(atom)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnSmall(value) => {
                        PreparedDirectTerminal::ReturnSmall(value)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnCurrentPid => {
                        PreparedDirectTerminal::ReturnCurrentPid
                    }
                    ResidentStatelessBifStagedTerminal::ReturnNil => {
                        PreparedDirectTerminal::ReturnNil
                    }
                    ResidentStatelessBifStagedTerminal::ReturnTerm(pin) => {
                        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                            let value = builder.existing(
                                roots
                                    .get(0)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            builder.select_result(value)
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let built = self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            vec![pin],
                        )?;
                        PreparedDirectTerminal::ReturnBuild(built)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnBuild {
                        arguments,
                        pins,
                        plan,
                    } => {
                        let mut selected = Vec::new();
                        selected
                            .try_reserve_exact(arguments.len().saturating_add(pins.len()))
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        for index in arguments.iter() {
                            selected.push(
                                task.interp
                                    .pin_direct_process_bif_argument(&call, heap_scope, index)?,
                            );
                        }
                        for ordinal in pins {
                            selected.push(
                                retained_pins
                                    .get_mut(ordinal)
                                    .and_then(Option::take)
                                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                            );
                        }
                        let built = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        PreparedDirectTerminal::ReturnBuild(built)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending) => {
                        let built =
                            self.build_running_prepared_stateless_term(task, heap_scope, pending)?;
                        PreparedDirectTerminal::ReturnBuild(built)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_)
                    | ResidentStatelessBifStagedTerminal::ReturnEtfDecode { .. }
                    | ResidentStatelessBifStagedTerminal::UserRaise { .. } => {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    }
                    ResidentStatelessBifStagedTerminal::Exception { spec, value } => {
                        if call.has_failure_branch() {
                            PreparedDirectTerminal::GuardFailed
                        } else {
                            let entry = process_table
                                .entry_view(call.bif().slot())
                                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                            let mut selected = Vec::new();
                            selected
                                .try_reserve_exact(
                                    entry.arity as usize + usize::from(value.is_some()),
                                )
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            for index in 0..entry.arity as usize {
                                selected.push(
                                    task.interp.pin_direct_process_bif_argument(
                                        &call, heap_scope, index,
                                    )?,
                                );
                            }
                            let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                            let (exception, retirement_incident) = self.build_running_selected_exception(
                                task, heap_scope, spec, value, selected, module, function,
                                entry.arity as usize,
                                entry.cost_metadata.authoring_surface == dreamvm_bif_traits::NativeAuthoringSurface::Rustler,
                                call.site() == dreamvm_interp::ResidentStatelessBifSite::NifStartBifIntercept,
                            )?;
                            PreparedDirectTerminal::Exception {
                                exception,
                                retirement_incident,
                            }
                        }
                    }
                };

                let mut clock_retirement = None;
                let clock_registry;
                let clock_relationship = prepared_publication
                    .as_ref()
                    .and_then(|publication| publication.effect.relationship.as_ref());
                let mut clock_cohort = match clock_relationship {
                    Some(PreparedSelectedProcessBifRelationship::Monitor {
                        setup: PreparedSelectedProcessMonitor::TimeOffset,
                        ..
                    })
                    | Some(PreparedSelectedProcessBifRelationship::TimeOffsetDemonitor {
                        ..
                    }) => {
                        clock_registry = self.context.state.clock_monitor_registry();
                        Some(clock_registry.lock())
                    }
                    _ => None,
                };
                if let Some(cohort) = &mut clock_cohort {
                    match clock_relationship {
                        Some(PreparedSelectedProcessBifRelationship::Monitor {
                            reference, ..
                        }) => cohort
                            .prepare_insert(reference)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        Some(PreparedSelectedProcessBifRelationship::TimeOffsetDemonitor {
                            reference,
                            ..
                        }) => {
                            if !cohort
                                .prepare_remove(&self.process().pid, reference)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                            {
                                return Err(ResidentStatelessBifFailure::TerminalInstall);
                            }
                        }
                        _ => {
                            unreachable!("clock cohort belongs to the exact prepared relationship")
                        }
                    }
                }
                let deferred_monitor_flush = match (demonitor_flush.is_some(), clock_relationship) {
                    (
                        true,
                        Some(
                            PreparedSelectedProcessBifRelationship::TimeOffsetDemonitor {
                                reference,
                                ..
                            }
                            | PreparedSelectedProcessBifRelationship::Demonitor {
                                reference: Some(reference),
                                ..
                            },
                        ),
                    ) => Some(
                        self.prepare_running_deferred_monitor_flush(
                            task,
                            std::slice::from_ref(reference),
                        )
                        .map_err(|()| ResidentStatelessBifFailure::TerminalInstall)?,
                    ),
                    _ => None,
                };
                let mut process_flag = process_flag;
                if matches!(
                    &process_flag,
                    Some(PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                        conversion: None,
                        ..
                    })
                ) {
                    let Some(PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                        value,
                        conversion: None,
                        ..
                    }) = process_flag.take()
                    else {
                        unreachable!();
                    };
                    let PreparedDirectTerminal::ReturnAtom(atom) = prepared_terminal else {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    };
                    let mut terminal_result = None;
                    self.process_mut()
                        .commit_message_queue_data_requested_with(value, || {
                            let result = task
                                .interp
                                .finish_direct_process_bif_return_atom(heap_scope, call, &atom);
                            let accepted = result.is_ok();
                            terminal_result = Some(result);
                            accepted
                        });
                    terminal_result.expect("the mode terminal runs once")?;
                    return Ok(RunningSelectedProcessBifSettlement::Continue);
                }
                if matches!(
                    &process_flag,
                    Some(PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                        conversion: Some(_),
                        ..
                    })
                ) {
                    let Some(PreparedSelectedProcessFlag::MessageQueueDataOffHeap {
                        value: true,
                        conversion: Some(conversion),
                        wake: Some(wake),
                    }) = process_flag.take()
                    else {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    };
                    let PreparedDirectTerminal::ReturnAtom(atom) = prepared_terminal else {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    };
                    let pid = self.process().pid.clone();
                    self.context
                        .prepare_general_service(&pid)
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    let mut containment =
                        self.prepare_running_process_bif_postpublication_containment()?;
                    let mut original_call = Some(call);
                    let mut terminal_result = None;
                    let terminal_called = std::cell::Cell::new(false);
                    let mut terminal = || {
                        terminal_called.set(true);
                        let result = task.interp.finish_direct_process_bif_return_atom(
                            heap_scope,
                            original_call
                                .take()
                                .expect("the conversion terminal runs once"),
                            &atom,
                        );
                        let accepted = result.is_ok();
                        terminal_result = Some(result);
                        accepted
                    };
                    let direct = self
                        .process_mut()
                        .try_commit_direct_message_queue_data_conversion(conversion, &mut terminal);
                    let routed = match direct {
                        Ok(()) => None,
                        Err(conversion) if !terminal_called.get() => {
                            match self
                                .process_mut()
                                .try_commit_routed_message_queue_data_conversion(
                                    conversion,
                                    &wake,
                                    &mut terminal,
                                ) {
                                Ok(claim) => Some(claim),
                                Err(_) if !terminal_called.get() => {
                                    return Ok(RunningSelectedProcessBifSettlement::Yield);
                                }
                                Err(_) => None,
                            }
                        }
                        Err(_) => None,
                    };
                    if let Some(Err(failure)) = terminal_result {
                        return Err(failure);
                    }
                    if let Some(claim) = routed
                        && let Err(incident) = dreamvm_process::complete_mailbox_mode_wake(
                            &mut self.context,
                            wake,
                            claim,
                        )
                    {
                        retain_first_panic(
                            Err(incident),
                            &mut containment.terminal.holder_drop_panic,
                        );
                    }
                    return Ok(if containment.terminal.holder_drop_panic.is_some() {
                        RunningSelectedProcessBifSettlement::PostpublicationIncident(containment)
                    } else {
                        RunningSelectedProcessBifSettlement::Continue
                    });
                }
                let (terminal, retirement_incident) = match prepared_terminal {
                    PreparedDirectTerminal::ReturnArgument(index) => (
                        task.interp
                            .finish_direct_process_bif_return_argument(call, index),
                        false,
                    ),
                    PreparedDirectTerminal::ReturnSmall(value) => (
                        task.interp
                            .finish_direct_process_bif_return_small(heap_scope, call, value),
                        false,
                    ),
                    PreparedDirectTerminal::ReturnCurrentPid => (
                        task.interp
                            .finish_direct_process_bif_return_current_pid(heap_scope, call),
                        false,
                    ),
                    PreparedDirectTerminal::ReturnNil => (
                        task.interp
                            .finish_direct_process_bif_return_nil(heap_scope, call),
                        false,
                    ),
                    PreparedDirectTerminal::ReturnAtom(atom) => (
                        match (demonitor_flush, monitor_node_fallback) {
                            (Some(flush), None) => task
                                .interp
                                .finish_direct_demonitor_flush(heap_scope, call, flush, &atom),
                            (None, Some(fallback)) => task
                                .interp
                                .finish_direct_monitor_node_fallback(call, fallback),
                            (None, None) if self_gc.is_some() => task
                                .interp
                                .finish_direct_self_gc_return_atom(heap_scope, call, &atom),
                            (None, None) => task
                                .interp
                                .finish_direct_process_bif_return_atom(heap_scope, call, &atom),
                            (Some(_), Some(_)) => Err(ResidentStatelessBifFailure::Dispatch),
                        },
                        false,
                    ),
                    PreparedDirectTerminal::ReturnBuild(build) => (
                        task.interp
                            .finish_direct_process_bif_return_build(call, build.built),
                        build.retirement_incident,
                    ),
                    PreparedDirectTerminal::GuardFailed => (
                        task.interp.finish_direct_process_bif_guard_failure(call),
                        false,
                    ),
                    PreparedDirectTerminal::Exception {
                        exception,
                        retirement_incident,
                    } => (
                        task.interp
                            .finish_direct_process_bif_exception(call, exception),
                        retirement_incident,
                    ),
                };
                if let Err(failure) = terminal {
                    drop(clock_cohort);
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "direct-process-bif",
                    );
                    return Err(failure);
                }
                if let Some(flush) = deferred_monitor_flush {
                    self.commit_running_deferred_monitor_flush(task, flush);
                }
                if let Some(process_flag) = process_flag {
                    if let PreparedSelectedProcessFlag::SaveCalls { depth, .. } = &process_flag
                        && self.process().flags.save_calls_depth.is_some() != (*depth != 0)
                    {
                        task.interp.defer_saved_call_refresh();
                    }
                    self.commit_running_selected_process_flag(heap_scope, process_flag);
                }
                if let Some(mode) = self_gc {
                    task.interp.release_saved_call_refresh();
                    let resume_ip = task.interp.ip;
                    self.process_mut().request_gc(mode);
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "direct-process-bif",
                    );
                    return Ok(RunningSelectedProcessBifSettlement::SelfGcYield { resume_ip });
                }
                if force_yield {
                    task.interp.release_saved_call_refresh();
                    #[cfg(feature = "test-observability")]
                    if explicit_yield {
                        crate::run_loop::direct_yield_observation::record(&self.process().pid);
                    }
                    let resume_ip = task.interp.ip;
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "direct-process-bif",
                    );
                    return Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                        resume_ip,
                    });
                }
                let settlement = match self.commit_running_selected_process_bif_effect_with_clock(
                    prepared_publication,
                    clock_cohort.as_mut(),
                    &mut clock_retirement,
                ) {
                    RunningSelectedProcessBifEffectCommit::Committed => {
                        Ok(RunningSelectedProcessBifSettlement::Continue)
                    }
                    RunningSelectedProcessBifEffectCommit::TraceDelivered(start) => {
                        Ok(RunningSelectedProcessBifSettlement::TraceDelivered(start))
                    }
                    RunningSelectedProcessBifEffectCommit::PostpublicationIncident(containment) => {
                        Ok(
                            RunningSelectedProcessBifSettlement::PostpublicationIncident(
                                containment,
                            ),
                        )
                    }
                };
                drop(clock_cohort);
                drop(clock_retirement);
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "direct-process-bif",
                );
                settlement
            }
        }
    }

    pub(crate) fn prepare_running_process_bif_postpublication_containment(
        &mut self,
    ) -> Result<PreparedRunningProcessBifContainment, dreamvm_interp::ResidentStatelessBifFailure>
    {
        let sender = self.process().pid.clone();
        prepare_send_postpublication_containment(
            &mut self.context,
            &sender,
            self.hosts,
            self.fibers,
        )
    }

    fn detach_running_introspect_items(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: &dreamvm_interp::ResidentProcessBifCall,
        request: dreamvm_process::SelectedIntrospectRequest,
    ) -> Result<dreamvm_resources::IntrospectItems, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;
        Ok(match request {
            dreamvm_process::SelectedIntrospectRequest::Debugger(query) => {
                dreamvm_resources::IntrospectItems::Debugger(query)
            }
            dreamvm_process::SelectedIntrospectRequest::TraceInfo { session } => {
                dreamvm_resources::IntrospectItems::TraceInfo { session }
            }
            dreamvm_process::SelectedIntrospectRequest::DefaultList => {
                dreamvm_resources::IntrospectItems::DefaultList
            }
            dreamvm_process::SelectedIntrospectRequest::CurrentStacktrace => {
                dreamvm_resources::IntrospectItems::CurrentStacktrace
            }
            dreamvm_process::SelectedIntrospectRequest::Dictionary => {
                dreamvm_resources::IntrospectItems::Dictionary
            }
            dreamvm_process::SelectedIntrospectRequest::StackSize => {
                dreamvm_resources::IntrospectItems::StackSize
            }
            dreamvm_process::SelectedIntrospectRequest::CatchLevel => {
                dreamvm_resources::IntrospectItems::CatchLevel
            }
            dreamvm_process::SelectedIntrospectRequest::Label => {
                dreamvm_resources::IntrospectItems::Label
            }
            dreamvm_process::SelectedIntrospectRequest::Backtrace => {
                dreamvm_resources::IntrospectItems::Backtrace
            }
            dreamvm_process::SelectedIntrospectRequest::ProcessDisplay => {
                dreamvm_resources::IntrospectItems::ProcessDisplay
            }
            dreamvm_process::SelectedIntrospectRequest::CurrentFunction => {
                dreamvm_resources::IntrospectItems::CurrentFunction
            }
            dreamvm_process::SelectedIntrospectRequest::CurrentLocation => {
                dreamvm_resources::IntrospectItems::CurrentLocation
            }
            dreamvm_process::SelectedIntrospectRequest::GcInfo => {
                dreamvm_resources::IntrospectItems::GcInfo
            }
            dreamvm_process::SelectedIntrospectRequest::DictionaryKey {
                request_argument,
                tuple_element,
            } => {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let key = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            inventory.detach_direct_process_bif_tuple_element(
                                heap_scope,
                                term_lease,
                                call,
                                request_argument,
                                tuple_element,
                            )
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                dreamvm_resources::IntrospectItems::DictionaryKey(key)
            }
            dreamvm_process::SelectedIntrospectRequest::KeyList { request_argument } => {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let owned = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            inventory.detach_direct_process_bif_argument(
                                heap_scope,
                                term_lease,
                                call,
                                request_argument,
                            )
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                dreamvm_resources::IntrospectItems::KeyList(owned)
            }
            dreamvm_process::SelectedIntrospectRequest::OwnerRead { request_argument } => {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let owned = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            inventory.detach_direct_process_bif_argument(
                                heap_scope,
                                term_lease,
                                call,
                                request_argument,
                            )
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                dreamvm_resources::IntrospectItems::OwnerRead(owned)
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_running_foreign_process_info(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        target: dreamvm_term::Pid,
        request: dreamvm_process::SelectedIntrospectRequest,
        item_reductions: u32,
        force_signal: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        if !force_signal {
            return self.prepare_running_process_info_probe(
                task,
                heap_scope,
                process_table,
                call,
                target,
                request,
                item_reductions,
            );
        }
        self.settle_running_signaled_process_info(
            task,
            heap_scope,
            process_table,
            call,
            target,
            request,
            force_signal,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn settle_running_signaled_process_info(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        target: dreamvm_term::Pid,
        request: dreamvm_process::SelectedIntrospectRequest,
        force_signal: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::PreparedResidentLinkDeliveryCommit as Commit;
        let target_route = self
            .context
            .state
            .prepare_resident_delivery_route(&target)
            .map_err(|_| Failure::HolderAllocation)?;
        if target_route.is_none() {
            return self.finish_running_missing_process_info(
                task,
                heap_scope,
                call,
                force_signal,
                force_signal.then_some(&target),
            );
        }
        // Every fallible caller continuation and marker reservation precedes
        // both ordered publication and target visibility.
        let prepared = task
            .interp
            .prepare_direct_process_info_await(&call, process_table)?;
        let reference = self.context.state.mint_ref();
        let words: [u32; 3] = reference
            .ids()
            .try_into()
            .expect("the VM mints three-word ordinary references");
        let caller = self.process().pid.clone();
        let marker = self
            .context
            .state
            .prepare_resident_delivery_route(&caller)
            .map_err(|_| Failure::HolderAllocation)?
            .ok_or(Failure::Dispatch)?
            .prepare_implicit_receive_marker(reference.clone())
            .map_err(|_| Failure::HolderAllocation)?;
        let reply = self
            .context
            .state
            .prepare_transferable_resident_delivery_route(&caller)
            .map_err(|_| Failure::HolderAllocation)?
            .ok_or(Failure::Dispatch)?
            .prepare_process_info_reply(reference.clone())
            .map_err(|_| Failure::HolderAllocation)?;
        let items = self.detach_running_introspect_items(task, heap_scope, &call, request)?;
        let delivery = target_route
            .expect("a present route remains the selected original owner")
            .prepare_introspect_request(items, reply, false)
            .map_err(|_| Failure::HolderAllocation)?;
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let reference = builder.reference(reference)?;
            builder.select_result(reference)
        })
        .map_err(|_| Failure::TerminalInstall)?;
        let RunningResidentStatelessBuild {
            built,
            retirement_incident,
        } = self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
        let mut containment = self.prepare_running_process_bif_postpublication_containment()?;
        if !self.process_mut().inbox.reserve_required_recv_marker(words) {
            return Err(Failure::HolderAllocation);
        }
        let marker_commit =
            self.context
                .commit_signal_with_pending_monitor(marker, None, None, |_| {});
        match marker_commit {
            Ok(Commit::Settled) => {}
            Ok(Commit::Rejected(_) | Commit::Retry(_) | Commit::Revoked(_)) => {
                self.process_mut()
                    .inbox
                    .clear_recv_marker(Some(words), None);
                return Err(Failure::HolderAllocation);
            }
            Err(incident) => {
                self.process_mut()
                    .inbox
                    .clear_recv_marker(Some(words), None);
                retain_first_panic(Err(incident), &mut containment.terminal.holder_drop_panic);
                return Ok(
                    RunningSelectedProcessBifSettlement::PostpublicationIncident(containment),
                );
            }
        }
        let accepted =
            self.context
                .commit_signal_with_pending_monitor(delivery, None, None, |_| {});
        match accepted {
            Ok(Commit::Settled) => {
                task.interp
                    .finish_direct_process_info_await(call, prepared, built)?;
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "process-info-ref",
                );
                // OTP's accepted process_info trap schedules before dispatching
                // await_result's body. The ordered SaveEnd marker must reach
                // its Inbox before that helper can scan the old inner prefix.
                Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                    resume_ip: task.interp.ip,
                })
            }
            Ok(Commit::Rejected(_)) => {
                self.process_mut()
                    .inbox
                    .clear_recv_marker(Some(words), None);
                self.finish_running_missing_process_info(
                    task,
                    heap_scope,
                    call,
                    true,
                    Some(&target),
                )
            }
            Ok(Commit::Retry(_) | Commit::Revoked(_)) => {
                self.process_mut()
                    .inbox
                    .clear_recv_marker(Some(words), None);
                Err(Failure::HolderAllocation)
            }
            Err(incident) => {
                self.process_mut()
                    .inbox
                    .clear_recv_marker(Some(words), None);
                retain_first_panic(Err(incident), &mut containment.terminal.holder_drop_panic);
                Ok(RunningSelectedProcessBifSettlement::PostpublicationIncident(containment))
            }
        }
    }

    fn finish_running_missing_process_info(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        reset_save: bool,
        pending_peer: Option<&DreamPid>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        let atom = self
            .context
            .state
            .atom_table()
            .intern("undefined")
            .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &atom)?;
        if let Some(peer) = pending_peer {
            self.context
                .flush_pending_local_monitor(Some(peer))
                .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
        }
        if reset_save {
            self.process_mut().inbox.reset_save();
            task.interp.authorize_current_receive_cursor();
        }
        task.interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &atom)?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    fn settle_running_selected_dist_spawn_abandon(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        reference: dreamvm_term::Ref,
        placeholder: erly_symbols::Atom,
        retained_pins: Vec<Option<dreamvm_term::RegionSetPinnedTerm>>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::{ResidentStatelessBifInvocation, ResidentStatelessBifStagedTerminal};
        let requester = self.process().pid.clone();
        let exists = reference
            .local_parts(self.context.state.identity_domain())
            .is_some()
            && self
                .process()
                .rare_opt()
                .is_some_and(|rare| rare.dist_spawn_reply_state.get(&reference).is_some());
        let result_atom =
            self.context
                .state
                .atom_table()
                .intern(if exists { "true" } else { "false" });
        let retry = |task: &mut crate::Task, call, reference| {
            task.interp.restore_process_bif_completion(
                call,
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(placeholder),
                    retained_pins,
                },
                Some(dreamvm_process::SelectedProcessBifEffect::DistSpawnAbandon(
                    reference,
                )),
            );
            RunningSelectedProcessBifSettlement::Service {
                resume_ip: task.interp.ip,
                retire_sources: false,
            }
        };
        let Ok(result_atom) = result_atom else {
            return Ok(retry(task, call, reference));
        };
        let prepared =
            match task
                .interp
                .prepare_owned_direct_process_bif_atom(heap_scope, call, &result_atom)
            {
                Ok(prepared) => prepared,
                Err((call, _)) => return Ok(retry(task, call, reference)),
            };
        if !exists {
            task.interp
                .finish_prepared_direct_process_bif_atom(prepared);
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        let Ok(retirement) = self
            .context
            .state
            .prepare_dist_spawn_abandon_retirement(&requester, &reference)
        else {
            return Ok(retry(task, prepared.into_call(), reference));
        };
        if task
            .interp
            .prepare_dist_spawn_abandon_retirement(prepared.call())
            .is_err()
        {
            return Ok(retry(task, prepared.into_call(), reference));
        }
        task.interp
            .retain_dist_spawn_abandon_retirement(prepared.call(), retirement);
        let context = &mut self.context;
        let process = match &mut context.residents {
            ResidentAccess::Current(resident) => resident.process_mut(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => unreachable!("an active BEAM scope owns its process"),
        };
        let committed =
            task.interp
                .with_dist_spawn_abandon_retirement(prepared.call(), |retirement| {
                    context
                        .state
                        .commit_selected_dist_spawn_abandon(process, &reference, retirement)
                });
        match committed {
            Err(_) => {
                drop(
                    task.interp
                        .take_empty_dist_spawn_abandon_retirement(prepared.call()),
                );
                Ok(retry(task, prepared.into_call(), reference))
            }
            Ok(true) => {
                task.interp
                    .finish_prepared_direct_process_bif_atom(prepared);
                Ok(RunningSelectedProcessBifSettlement::Service {
                    resume_ip: task.interp.ip,
                    retire_sources: true,
                })
            }
            Ok(false) => unreachable!("the selected reply remains under the resident lease"),
        }
    }

    fn prepare_running_selected_process_bif_effect(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: &dreamvm_interp::ResidentProcessBifCall,
        effect: dreamvm_process::SelectedProcessBifEffect,
    ) -> Result<PreparedSelectedProcessBifEffect, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure;

        use dreamvm_process::SelectedProcessBifEffect as Effect;
        let ordered_peer = match &effect {
            Effect::SystemTask { target, .. }
            | Effect::ProcessSuspension { target, .. }
            | Effect::ProcessLiveness { target, .. }
            | Effect::Introspection { target, .. }
            | Effect::GroupLeader(
                dreamvm_process::process_bif::SelectedGroupLeaderOperation::Request {
                    target, ..
                },
            ) => Some(target.clone()),
            _ => None,
        };
        let prepared = match effect {
            dreamvm_process::SelectedProcessBifEffect::Apply(_)
            | dreamvm_process::SelectedProcessBifEffect::RustlerCall(_) => {
                // A callback purpose must consume its control terminal in its
                // owning settlement path. Never publish that marker as a NIF
                // result or invoke a callback from generic effect preparation.
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::Yield
            | dreamvm_process::SelectedProcessBifEffect::SelfGc { .. }
            | dreamvm_process::SelectedProcessBifEffect::ProcessFlag(_)
            | dreamvm_process::SelectedProcessBifEffect::ProcessFlagRequest { .. }
            | dreamvm_process::SelectedProcessBifEffect::ProcessInfo { .. }
            | dreamvm_process::SelectedProcessBifEffect::SystemFlag(_)
            | dreamvm_process::SelectedProcessBifEffect::SystemInfo(_)
            | dreamvm_process::SelectedProcessBifEffect::NativeInfo(_)
            | dreamvm_process::SelectedProcessBifEffect::Statistics(_)
            | dreamvm_process::SelectedProcessBifEffect::Allocator(_)
            | dreamvm_process::SelectedProcessBifEffect::SeqTrace(_)
            | dreamvm_process::SelectedProcessBifEffect::LinkAttempt { .. }
            | dreamvm_process::SelectedProcessBifEffect::UnlinkAttempt { .. } => {
                // The direct settlement path extracts this rootless effect
                // before any publication preparation.
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::PgHost {
                group_argument,
                producer,
            } => {
                let group = match group_argument {
                    Some(group_argument) => {
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            self.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        Some(
                            self.with_running_root_inventory(
                                task,
                                x_extent,
                                y_extent,
                                root_plan,
                                |term_lease, inventory| {
                                    inventory.detach_direct_process_bif_argument(
                                        heap_scope,
                                        term_lease,
                                        call,
                                        group_argument,
                                    )
                                },
                            )
                            .map_err(|_| ResidentStatelessBifFailure::RootInventory)??,
                        )
                    }
                    None => None,
                };
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: Some((producer, group)),
                    trace_delivered: None,
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::TraceDelivered(request) => {
                let mut start =
                    dreamvm_resources::cross_sched::PreparedOwnedBatch::try_with_capacity(1)
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                start.push_prepared(crate::io::SelectedTraceDeliveredStart::new(request));
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: Some(start),
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::Monitor {
                reference,
                target,
                options,
            } => {
                let setup = self.context.prepare_selected_process_monitor(
                    &reference,
                    target,
                    self.vm_registries,
                )?;
                let self_target = matches!(&setup, PreparedSelectedProcessMonitor::SelfTarget);
                let tag =
                    if let Some(option_index) = options.tag_option_index.filter(|_| !self_target) {
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            self.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        Some(
                            self.with_running_root_inventory(
                                task,
                                x_extent,
                                y_extent,
                                root_plan,
                                |term_lease, inventory| {
                                    inventory.detach_direct_process_bif_monitor_tag(
                                        heap_scope,
                                        term_lease,
                                        call,
                                        option_index,
                                    )
                                },
                            )
                            .map_err(|_| {
                                dreamvm_interp::ResidentStatelessBifFailure::RootInventory
                            })??,
                        )
                    } else {
                        None
                    };
                let options = self.context.prepare_selected_process_monitor_options(
                    &reference,
                    options,
                    tag,
                    self_target,
                )?;
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(PreparedSelectedProcessBifRelationship::Monitor {
                        reference,
                        setup,
                        options,
                    }),
                })
            }
            dreamvm_process::SelectedProcessBifEffect::Demonitor {
                reference, flush, ..
            } => {
                let relationship = self
                    .context
                    .prepare_selected_process_demonitor(reference, flush)?;
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(relationship),
                })
            }
            dreamvm_process::SelectedProcessBifEffect::MonitorNode {
                node,
                enabled,
                connect,
                fallback,
            } => {
                if enabled && !fallback {
                    self.process_mut()
                        .rare_mut()
                        .node_monitors
                        .try_reserve(1)
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                }
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: (!fallback).then_some(
                        PreparedSelectedProcessBifRelationship::MonitorNode {
                            node,
                            enabled,
                            connect,
                        },
                    ),
                })
            }
            dreamvm_process::SelectedProcessBifEffect::RecipientTimer { request, ack } => {
                let dreamvm_timer::SelectedTimerDestination::Pid(target) = request.destination
                else {
                    ack.complete(dreamvm_resources::SelectedTimerArmResult::SystemLimit);
                    return Err(ResidentStatelessBifFailure::Dispatch);
                };
                let route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let Some(route) = route else {
                    // Request retirement returns the caller's no-timer default.
                    drop(ack);
                    return Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: None,
                        failure_reply: None,
                        pg_request: None,
                        trace_delivered: None,
                        relationship: None,
                    });
                };
                let term_lease = self.context.state.term_domain_lease();
                let payload = task.interp.detach_direct_process_bif_argument(
                    call,
                    heap_scope,
                    term_lease,
                    request.message_argument,
                )?;
                let delivery = route
                    .prepare_recipient_timer_arm(request.deadline, payload, request.kind, ack)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: Some(delivery),
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::SystemTask {
                target: task_target,
                requester,
                kind,
                request_argument,
            } => {
                let request_route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&task_target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let reply_route = if request_route.is_some() {
                    self.context
                        .state
                        .prepare_transferable_resident_delivery_route(&requester)
                } else {
                    self.context
                        .state
                        .prepare_resident_delivery_route(&requester)
                }
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;

                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let request_id = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            inventory.detach_direct_process_bif_tuple_element(
                                heap_scope,
                                term_lease,
                                call,
                                request_argument,
                                1,
                            )
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;

                let request_id_for_request = request_route.as_ref().map(|_| request_id.clone());
                let mut failure_reply = match reply_route {
                    Some(route) => Some(
                        route
                            .prepare_system_task_reply(request_id, &kind, false)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                    ),
                    None => None,
                };
                let request = match (request_route, request_id_for_request) {
                    (Some(route), Some(request_id)) => {
                        let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        roles.push(request_id);
                        let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        Some(
                            route
                                .prepare_system_task(roles, requester, kind, failure_reply.take())
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        )
                    }
                    (None, None) => None,
                    _ => return Err(ResidentStatelessBifFailure::TerminalInstall),
                };
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request,
                    failure_reply,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::ProcessSuspension {
                target,
                requester,
                operation,
                tag_option_index,
                ack,
            } => {
                use dreamvm_process::SelectedProcessSuspensionOperation as Operation;
                use dreamvm_process::signal_queue::ProcessSuspensionControl as Control;
                let route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let remote = !dreamvm_process::ResidentOwner::home_is_local(&self.context, &target);
                let (control, origin, refused) = match operation {
                    Operation::Suspend {
                        unless_suspending,
                        asynchronous,
                    } => {
                        let increment = !unless_suspending
                            || self.process().selected_suspend_origin_count(&target) == 0;
                        let admission = if route.is_some() && increment {
                            self.process_mut().prepare_selected_suspend_origin(
                                target.clone(),
                                false,
                                remote,
                            )
                        } else {
                            Ok(None)
                        };
                        match admission {
                            Ok(origin) => (
                                Control::Suspend {
                                    increment,
                                    asynchronous,
                                },
                                origin,
                                false,
                            ),
                            Err(_) => (
                                Control::Suspend {
                                    increment,
                                    asynchronous,
                                },
                                None,
                                true,
                            ),
                        }
                    }
                    Operation::Resume => (Control::Resume, None, false),
                };
                let missing_origin = matches!(control, Control::Resume)
                    && self.process().selected_suspend_origin_count(&target) == 0;
                let request_exists = route.is_some() && !refused && !missing_origin;
                let reply_route = if request_exists {
                    self.context
                        .state
                        .prepare_transferable_resident_delivery_route(&requester)
                } else {
                    self.context
                        .state
                        .prepare_resident_delivery_route(&requester)
                }
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let reply_control = if refused {
                    match control {
                        Control::Suspend { asynchronous, .. } => Control::Suspend {
                            increment: false,
                            asynchronous,
                        },
                        Control::Resume => Control::Resume,
                    }
                } else {
                    control
                };
                let mut reply = reply_route
                    .prepare_process_suspension_reply(target.clone(), reply_control, ack)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if refused {
                    reply.select_process_suspension_result(
                        dreamvm_resources::ProcessSuspensionResult::SystemLimit,
                    );
                }
                let tag_reply = if !refused {
                    if let Some(option_index) = tag_option_index {
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            self.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let tag = self
                            .with_running_root_inventory(
                                task,
                                x_extent,
                                y_extent,
                                root_plan,
                                |term_lease, inventory| {
                                    inventory.detach_direct_process_bif_suspend_tag(
                                        heap_scope,
                                        term_lease,
                                        call,
                                        option_index,
                                    )
                                },
                            )
                            .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                        let tag_route = if request_exists {
                            self.context
                                .state
                                .prepare_transferable_resident_delivery_route(&requester)
                        } else {
                            self.context
                                .state
                                .prepare_resident_delivery_route(&requester)
                        }
                        .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                        Some(
                            tag_route
                                .prepare_suspension_tag_reply(
                                    tag,
                                    erly_symbols::Atom::known(if request_exists {
                                        "exited"
                                    } else {
                                        "badarg"
                                    }),
                                )
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                };
                if request_exists {
                    Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: Some(
                            route
                                .expect("accepted target retains its route")
                                .prepare_process_suspension_request(
                                    requester, control, reply, tag_reply,
                                )
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        ),
                        failure_reply: None,
                        pg_request: None,
                        trace_delivered: None,
                        relationship: origin.map(|origin| {
                            PreparedSelectedProcessBifRelationship::SuspensionOrigin {
                                origin: Some(origin),
                                failure_tag: None,
                            }
                        }),
                    })
                } else {
                    Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: None,
                        failure_reply: Some(reply),
                        pg_request: None,
                        trace_delivered: None,
                        relationship: tag_reply.map(|tag| {
                            PreparedSelectedProcessBifRelationship::SuspensionOrigin {
                                origin: None,
                                failure_tag: Some(tag),
                            }
                        }),
                    })
                }
            }
            dreamvm_process::SelectedProcessBifEffect::GroupLeader(
                dreamvm_process::process_bif::SelectedGroupLeaderOperation::Request {
                    leader,
                    target,
                },
            ) => {
                let route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let requester = &self
                    .context
                    .residents
                    .current_process()
                    .expect("an active BEAM scope owns its current process")
                    .pid;
                let reply_route = if route.is_some() {
                    self.context
                        .state
                        .prepare_transferable_resident_delivery_route(requester)
                } else {
                    self.context
                        .state
                        .prepare_resident_delivery_route(requester)
                }
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let tag = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |lease, inventory| {
                            inventory.detach_direct_process_bif_argument(heap_scope, lease, call, 2)
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                let reply = reply_route
                    .prepare_suspension_tag_reply(tag, erly_symbols::Atom::known("badarg"))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let (request, failure_reply) = match route {
                    Some(route) => (
                        Some(
                            route
                                .prepare_group_leader_request(leader, reply)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        ),
                        None,
                    ),
                    None => (None, Some(reply)),
                };
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request,
                    failure_reply,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::GroupLeader(_) => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::SelfCodeCheck { module, ack } => {
                let requester = self.process().pid.clone();
                let request_route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&requester)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let reply_route = self
                    .context
                    .state
                    .prepare_transferable_resident_delivery_route(&requester)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let reply = reply_route
                    .prepare_process_liveness_reply(ack)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let request = request_route
                    .prepare_internal_system_task_request(
                        dreamvm_process::SystemTaskKind::CheckProcessCode { module },
                        reply,
                    )
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                Ok(PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: Some(request),
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: None,
                })
            }
            dreamvm_process::SelectedProcessBifEffect::ProcessLiveness {
                query,
                target,
                requester,
                ack,
            } => {
                let request_route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let reply_route = if request_route.is_some() {
                    self.context
                        .state
                        .prepare_transferable_resident_delivery_route(&requester)
                } else {
                    self.context
                        .state
                        .prepare_resident_delivery_route(&requester)
                }
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let reply = reply_route
                    .prepare_process_liveness_reply(ack)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                match request_route {
                    Some(route) => Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: Some(
                            route
                                .prepare_process_boolean_query(query, reply)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        ),
                        failure_reply: None,
                        pg_request: None,
                        trace_delivered: None,
                        relationship: None,
                    }),
                    None => Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: None,
                        failure_reply: Some(reply),
                        pg_request: None,
                        trace_delivered: None,
                        relationship: None,
                    }),
                }
            }
            dreamvm_process::SelectedProcessBifEffect::Introspection {
                target: introspect_target,
                requester,
                observe_self_as_running,
                request,
                ack,
            } => {
                let request_route = self
                    .context
                    .state
                    .prepare_resident_delivery_route(&introspect_target)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let reply_route = if request_route.is_some() {
                    self.context
                        .state
                        .prepare_transferable_resident_delivery_route(&requester)
                } else {
                    self.context
                        .state
                        .prepare_resident_delivery_route(&requester)
                }
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let reply = reply_route
                    .prepare_introspect_reply(ack)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let items =
                    self.detach_running_introspect_items(task, heap_scope, call, request)?;

                match request_route {
                    Some(route) => Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: Some(
                            route
                                .prepare_introspect_request(items, reply, observe_self_as_running)
                                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                        ),
                        failure_reply: None,
                        pg_request: None,
                        trace_delivered: None,
                        relationship: None,
                    }),
                    None => Ok(PreparedSelectedProcessBifEffect {
                        monitor_flush_peer: None,
                        request: None,
                        failure_reply: Some(reply),
                        pg_request: None,
                        trace_delivered: None,
                        relationship: None,
                    }),
                }
            }
            dreamvm_process::SelectedProcessBifEffect::DistSpawnAbandon(_) => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::DistSpawnRequest(ticket) => {
                // The validated yielding pair is consumed before generic effect
                // preparation. A mismatched pair fails closed without reviving
                // the retired direct-delivery path.
                drop(ticket);
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::ExitSignal { .. } => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::Alias(_) => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::NameRegistry(_)
            | dreamvm_process::SelectedProcessBifEffect::Debugger(_) => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::NativeSpawn(_) => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::LocalSpawn(_) => {
                // The local-spawn transaction replaces the validated lexical
                // placeholder in the direct settlement path before generic
                // effect preparation.
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::StartTimer(_) => {
                // The direct timer transaction consumes its validated lexical
                // placeholder before generic effect preparation.
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::LocalTimerAccess { .. } => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::AsyncTimerAccess { .. } => {
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::SocketSendfileDuplication(_) => {
                // Consumed by the direct trap settlement before generic effects.
                Err(ResidentStatelessBifFailure::Dispatch)
            }
            dreamvm_process::SelectedProcessBifEffect::RemoteTimerAccess {
                arming_home,
                reference,
                cancel,
                ack,
            } => Ok(PreparedSelectedProcessBifEffect {
                monitor_flush_peer: None,
                request: None,
                failure_reply: None,
                pg_request: None,
                trace_delivered: None,
                relationship: Some(PreparedSelectedProcessBifRelationship::RemoteTimerAccess {
                    requester: self.process().pid.clone(),
                    arming_home,
                    reference,
                    cancel,
                    ack,
                }),
            }),
        };
        prepared.map(|mut prepared| {
            prepared.monitor_flush_peer = ordered_peer;
            prepared
        })
    }

    fn commit_prepared_selected_process_bif_effect(
        &mut self,
        effect: PreparedSelectedProcessBifEffect,
        mut clock_cohort: Option<
            &mut dreamvm_process::clock_monitor::ClockMonitorRegistryGuard<'_>,
        >,
        clock_retirement: &mut Option<dreamvm_process::clock_monitor::ClockMonitorLocator>,
    ) -> Result<Option<crate::io::SelectedTraceDeliveredStartBatch>, ()> {
        let PreparedSelectedProcessBifEffect {
            monitor_flush_peer,
            request,
            failure_reply,
            pg_request,
            trace_delivered,
            relationship,
        } = effect;
        if request.is_none()
            && let Some(peer) = &monitor_flush_peer
        {
            // The typed no-target outcome and its continuation are admitted.
            // There is no target signal left to co-publish with this flush.
            self.context.flush_pending_local_monitor(Some(peer))?;
        }
        if let Some(relationship) = relationship {
            match relationship {
                PreparedSelectedProcessBifRelationship::TimeOffsetDemonitor {
                    reference,
                    flush,
                } => {
                    let observer = self.process().pid.clone();
                    let cohort = clock_cohort
                        .as_deref_mut()
                        .expect("clock withdrawal retains its admitted cohort");
                    let locator = cohort.remove_prepared(&observer, &reference);
                    ResidentCallbackContext::commit_selected_process_demonitor(
                        &mut self.context,
                        &observer,
                        None,
                        &reference,
                    );
                    if flush {
                        self.process_mut()
                            .flush_selected_materialized_monitor_messages(&reference);
                    }
                    *clock_retirement = Some(locator);
                }
                PreparedSelectedProcessBifRelationship::GroupLeader { operation, connect } => {
                    if let Some(connect) = connect {
                        connect.commit();
                    }
                    self.context.state.commit_dist_group_leader(operation);
                }
                PreparedSelectedProcessBifRelationship::Allocator { requests }
                | PreparedSelectedProcessBifRelationship::AllocatedAreas { requests }
                | PreparedSelectedProcessBifRelationship::Procs { requests } => {
                    for (sender, notify, request) in requests {
                        sender.send(request).map_err(|_| ())?;
                        notify.notify_one();
                    }
                }
                PreparedSelectedProcessBifRelationship::NativeInfo { requests } => {
                    for request in requests {
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            request,
                        )
                        .map_err(|_| ())?;
                    }
                }
                PreparedSelectedProcessBifRelationship::ResetSeqTrace {
                    generation,
                    activated,
                    requests,
                } => {
                    if generation.advance().is_ok() {
                        activated.store(true, std::sync::atomic::Ordering::Release);
                        for request in requests {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                &mut self.context,
                                request,
                            )
                            .map_err(|_| ())?;
                        }
                    }
                }
                PreparedSelectedProcessBifRelationship::SuspensionOrigin {
                    origin,
                    failure_tag,
                } => {
                    if let Some(origin) = origin {
                        self.process_mut().commit_selected_suspend_origin(origin);
                    }
                    if let Some(tag) = failure_tag {
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            tag,
                        )
                        .map_err(|_| ())?;
                    }
                }
                relationship @ (PreparedSelectedProcessBifRelationship::Monitor { .. }
                | PreparedSelectedProcessBifRelationship::Demonitor { .. }) => {
                    self.context
                        .commit_selected_process_relationship(relationship, clock_cohort)?;
                }
                PreparedSelectedProcessBifRelationship::RemoteTimerAccess {
                    requester,
                    arming_home,
                    reference,
                    cancel,
                    ack,
                } => {
                    // A failed home route drops the unique producer and wakes
                    // the trapped caller with OTP's `false` miss result.
                    let _ = self.context.state.route_control_to_home(
                        arming_home,
                        dreamvm_resources::CrossSchedSignal::SelectedTimerAccess {
                            requester,
                            arming_home,
                            timer_ref: reference,
                            cancel,
                            completion: dreamvm_resources::SelectedTimerAccessCompletion::Sync(ack),
                        },
                    );
                }
                PreparedSelectedProcessBifRelationship::MonitorNode {
                    node,
                    enabled,
                    connect,
                } => {
                    if enabled {
                        self.process_mut().rare_mut().node_monitors.push(node);
                        if let Some(connect) = connect {
                            connect.commit();
                        }
                    } else if let Some(index) = self.process().rare_opt().and_then(|rare| {
                        rare.node_monitors
                            .iter()
                            .position(|watched| watched == &node)
                    }) {
                        self.process_mut().rare_mut().node_monitors.remove(index);
                    }
                }
            }
        }
        if let Some((producer, group)) = pg_request {
            producer.publish(group)?;
        }
        if let Some(request) = request {
            use dreamvm_process::PreparedResidentLinkDeliveryCommit as Commit;
            match self
                .context
                .commit_signal_with_pending_monitor(request, None, None, |_| {})
            {
                Ok(Commit::Settled) => return Ok(trace_delivered),
                Ok(Commit::Rejected(_)) => {
                    if let Some(peer) = &monitor_flush_peer {
                        self.context.flush_pending_local_monitor(Some(peer))?;
                    }
                }
                Ok(Commit::Retry(_) | Commit::Revoked(_)) | Err(_) => return Err(()),
            }
        }
        if let Some(reply) = failure_reply {
            match dreamvm_process::commit_prepared_resident_signal_delivery(
                &mut self.context,
                reply,
            ) {
                Ok(_) => {}
                Err(_) => return Err(()),
            }
        }
        Ok(trace_delivered)
    }

    /// Publish a prepared direct process-BIF effect after its trap authority is
    /// durably installed. A caught postpublication incident is returned for
    /// caller-fatal containment and never resumed through the scheduler.
    pub(crate) fn commit_running_selected_process_bif_effect(
        &mut self,
        publication: Option<PreparedSelectedProcessBifPublication>,
    ) -> RunningSelectedProcessBifEffectCommit {
        let mut clock_retirement = None;
        let result = self.commit_running_selected_process_bif_effect_with_clock(
            publication,
            None,
            &mut clock_retirement,
        );
        assert!(
            clock_retirement.is_none(),
            "ordinary publication has no clock locator retirement"
        );
        result
    }

    fn commit_running_selected_process_bif_effect_with_clock(
        &mut self,
        publication: Option<PreparedSelectedProcessBifPublication>,
        clock_cohort: Option<&mut dreamvm_process::clock_monitor::ClockMonitorRegistryGuard<'_>>,
        clock_retirement: &mut Option<dreamvm_process::clock_monitor::ClockMonitorLocator>,
    ) -> RunningSelectedProcessBifEffectCommit {
        match publication {
            Some(PreparedSelectedProcessBifPublication {
                effect,
                containment,
            }) => match self.commit_prepared_selected_process_bif_effect(
                effect,
                clock_cohort,
                clock_retirement,
            ) {
                Ok(Some(start)) => RunningSelectedProcessBifEffectCommit::TraceDelivered(start),
                Ok(None) => RunningSelectedProcessBifEffectCommit::Committed,
                Err(()) => {
                    RunningSelectedProcessBifEffectCommit::PostpublicationIncident(containment)
                }
            },
            None => RunningSelectedProcessBifEffectCommit::Committed,
        }
    }

    /// Consume the prevalidated fail-closed authority after a direct process
    /// BIF effect has become durable.
    ///
    /// This path never returns to BEAM exception handling. The synchronous
    /// return or trap seat is already private and installed; containment clears
    /// the pending tail-return continuation, selects a rootless `system_limit`
    /// owner exit, and retains the ordinary close transaction for the outer
    /// lease. No fallible preparation or unwind remains after publication.
    pub(crate) fn contain_running_process_bif_postpublication(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut containment: PreparedRunningProcessBifContainment,
        completion: crate::run_loop::PendingActiveBeamCompletion,
    ) {
        let pending_trap = self.process_mut().pending_trap.take();
        if task.interp.has_parked_direct_process_bif_trap() {
            let _ = task.interp.abort_parked_direct_process_bif_trap();
        }
        task.interp.cancel_direct_process_bif_tail_return();
        let original_rust = task.original_rust_apply_parent().is_some();
        if let Some(parent) = task
            .process_apply_parent
            .as_mut()
            .map(|parent| &mut parent[0])
            .filter(|_| original_rust)
        {
            assert!(
                parent.result.is_none(),
                "one published effect selects one terminal"
            );
            let incident = containment.terminal.holder_drop_panic.take();
            parent.result = Some(crate::task::ProcessApplySettlement::Terminal {
                reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("system_limit")),
                force_immediate: false,
                containment_retirement: Some(crate::task::ProcessApplyPostpublicationRetirement {
                    containment,
                    trap: pending_trap,
                }),
                completion,
                incident,
            });
            self.process_mut().status = ProcessStatus::Waiting;
            return;
        }
        let pending_trap_retirement = pending_trap
            .map(|future| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(future))));
        let PreparedRunningProcessBifContainment {
            retry,
            mut terminal,
        } = containment;
        // This BEAM terminal contains an already-durable effect. Keep the
        // chronological incident through physical close, then retire its
        // payload under containment instead of replaying a framework unwind.
        // The original Rust-apply parent above retains its separate incident
        // delivery contract after its lender has ended.
        terminal.absorb_holder_drop_panic = true;
        match snapshot_selected_exit_trace(self.vm_registries, self.process()) {
            Ok((exit_traces, trace_incident)) => {
                terminal.cleanup.exit_traces = exit_traces;
                if let Some(incident) = trace_incident {
                    retain_first_panic(Err(incident), &mut terminal.holder_drop_panic);
                }
            }
            Err(()) => terminal.exit_trace_snapshot_pending = true,
        }
        if let Some(retirement) = pending_trap_retirement {
            retain_first_panic(retirement, &mut terminal.holder_drop_panic);
        }
        let status = ExitStatusReason { is_normal: false };
        let reason = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                return;
            };
            match terminal.select_active_exit_selected(
                resident,
                ExitReason::SystemLimit,
                status.clone(),
            ) {
                Ok(reason) => reason,
                Err(_) => {
                    // Preparation and selection hold the same withdrawn active
                    // resident, so this is an invariant containment fallback,
                    // not a retryable BEAM exception.
                    resident.process_mut().transition_to_exiting(status);
                    terminal.startup_selected = true;
                    ExitReason::SystemLimit
                }
            }
        };
        terminal.cleanup.set_active_completion(completion);
        terminal.cleanup.active_reason_replacement = None;
        terminal.cleanup.active_status_replacement = Some(ExitStatusReason { is_normal: false });
        terminal.selected_prefix_drained = false;
        let mut selected = SelectedResidentTerminal {
            prepared: terminal,
            reason,
            halted: false,
            retry: Some(retry),
        };
        self.process_mut().seal_running_resident_inbox_admission();
        let mut drain = self.drain_current_selected_staging(task, heap_scope);
        let failure = match &mut drain {
            ActiveSelectedStagingDrain::Fatal(fatal) => {
                Some(commit_contained_staged_failures(&mut self.context, fatal))
            }
            ActiveSelectedStagingDrain::Drained { .. }
            | ActiveSelectedStagingDrain::Parked { .. } => None,
        };
        match drain {
            ActiveSelectedStagingDrain::Drained { preclose_panic } => {
                if let Some(preclose_panic) = preclose_panic {
                    retain_first_panic(
                        Err(preclose_panic),
                        &mut selected.prepared.holder_drop_panic,
                    );
                }
                selected.prepared.selected_prefix_drained = true;
            }
            ActiveSelectedStagingDrain::Parked { preclose_panic } => {
                if let Some(preclose_panic) = preclose_panic {
                    retain_first_panic(
                        Err(preclose_panic),
                        &mut selected.prepared.holder_drop_panic,
                    );
                }
            }
            ActiveSelectedStagingDrain::Fatal(fatal) => {
                if let Some(failure) = failure {
                    retain_first_panic(failure, &mut selected.prepared.holder_drop_panic);
                }
                selected.prepared.selected_prefix_drained = true;
                selected.replace_reason(fatal.reason);
            }
        }
        *self.terminal = Some(PreparedBeamTerminal::Selected(selected));
    }
}

#[cfg(test)]
mod direct_exit_tests {
    use super::{BEFORE_DIRECT_EXIT_COMMIT, DIRECT_EXIT_COMMIT_REJECTED};
    use crate::{EntryPoint, RunResult, Scheduler, SchedulerSet};
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::SpawnOpts;
    use erly_etf::Term;
    use erly_symbols::Atom;

    fn call(scheduler: &mut Scheduler, name: &str, args: &[Term]) -> dreamvm_term::Pid {
        let name_atom = scheduler
            .atom_table()
            .intern("monitor_exit_shutdown")
            .unwrap();
        let module = if let Some(module) = scheduler.acquire_current_dispatch_module(&name_atom) {
            module
        } else {
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "monitor_exit_shutdown",
            ))
            .unwrap();
            let module =
                dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .unwrap();
            scheduler
                .activate_portable_module(std::sync::Arc::new(module))
                .unwrap()
        };
        let function = scheduler.atom_table().intern(name).unwrap();
        let entry: EntryPoint = scheduler
            .prepare_selected_direct_entry(function, args)
            .unwrap();
        scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
    }

    #[test]
    fn rejected_exit_commit_flushes_monitor_and_returns_true() {
        use crate::process_kernel::{ResidentExitMode, ResidentTerminalStart};
        use dreamvm_process::ExitReason;
        for fully_closed in [false, true] {
            DIRECT_EXIT_COMMIT_REJECTED.with(|rejected| rejected.set(false));
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut schedulers = SchedulerSet::build(primary, 2).into_schedulers();
            let mut peer = schedulers.pop().unwrap();
            let mut sender = schedulers.pop().unwrap();
            let target = call(&mut peer, "resident", &[]);
            for _ in 0..8 {
                let _ = peer.run_one();
            }
            let caller = call(&mut sender, "race", &[Term::Pid(target.to_erly())]);
            let peer = std::rc::Rc::new(std::cell::RefCell::new(peer));
            let closing_peer = std::rc::Rc::clone(&peer);
            BEFORE_DIRECT_EXIT_COMMIT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    let mut peer = closing_peer.borrow_mut();
                    // Establish the same retained ingress owner as a live OTP server
                    // before its terminal seals that owner's admission.
                    let route = peer
                        .process_state()
                        .prepare_resident_delivery_route(&target)
                        .unwrap()
                        .unwrap();
                    let message =
                        dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                            dreamvm_term::OwnedTerm::portable_atom(Atom::known("prime")),
                            dreamvm_resources::SelectedMessageFrom::Atom(Atom::known(
                                "test_driver",
                            )),
                        )
                        .unwrap();
                    let delivery = route
                        .prepare_user_message(message)
                        .unwrap_or_else(|_| panic!("the prime arrival prepares"));
                    assert!(
                        peer.kernel
                            .with_resident_owner(|owner| {
                                dreamvm_process::commit_prepared_resident_signal_delivery(
                                    owner, delivery,
                                )
                            })
                            .unwrap()
                    );
                    let ResidentTerminalStart::Ready(selected) = peer
                        .kernel
                        .select_resident_exit_with_mode(
                            &target,
                            ExitReason::Normal,
                            ResidentExitMode::Ordinary,
                            None,
                            None,
                        )
                        .unwrap()
                    else {
                        panic!("the original peer selects its terminal");
                    };
                    assert!(
                        peer.kernel
                            .prepare_selected_resident_terminal(selected)
                            .unwrap_or_else(|_| panic!("the original terminal prefix prepares"))
                            .is_none()
                    );
                    assert!(peer.process_state().live_set_handle().contains(&target));
                    if fully_closed {
                        for _ in 0..64 {
                            let _ = peer.run_one();
                            if !peer.test_contains_resident(&target) {
                                return;
                            }
                        }
                        panic!("the peer must complete its terminal");
                    }
                    // Retain the actual scheduler after this hook. Its ingress
                    // is sealed while its directory generation is still live.
                }));
            });
            let mut completed = false;
            for _ in 0..64 {
                if let RunResult::Exited(pid, reason, value) = sender.run_one()
                    && pid == caller
                {
                    assert!(
                        matches!(reason, crate::SchedulerExitReason::Normal),
                        "exit to a closed peer must succeed: {reason:?}"
                    );
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Atom(Atom::known("ok"))
                    );
                    completed = true;
                    break;
                }
            }
            assert!(
                completed,
                "the rejected exit must deliver its pending noproc DOWN"
            );
            assert!(BEFORE_DIRECT_EXIT_COMMIT.with(|hook| hook.borrow().is_none()));
            assert!(
                DIRECT_EXIT_COMMIT_REJECTED.with(std::cell::Cell::get),
                "the test forces rejection of the original prepared exit"
            );
            drop(peer);
        }
    }
}
