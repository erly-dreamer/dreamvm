//! Builds and wires the BEAM schedulers that belong to one VM.
//!
//! Each [`Scheduler`] owns one process-state half, one resident Store
//! containing resident processes, BEAM tasks and run lanes, timers, and
//! scheduler-local I/O state. Siblings share the VM environment, identity
//! generators, name and alias registries, and VM-wide live-process set. This
//! module connects the owned schedulers without making resident storage
//! concurrently mutable.
//!
//! [`SchedulerSet`] installs the shared topology:
//!
//! - a control inbox and wake notification for each scheduler;
//! - owner-routed host and process queries;
//! - one stable inbox directory for process messages and signals;
//! - a base pid-home resolver plus static overrides for non-default residents;
//! - VM-wide scheduler counts, run-queue observation, and quiescence tracking.
//!
//! # Ownership and lifecycle
//!
//! Construction is single-threaded. Scheduler IDs are one-based, while vectors
//! and routing indices are zero-based. Scheduler 1 is the primary used by boot
//! and lifecycle coordination; the remaining schedulers are equivalent owners
//! of resident processes.
//!
//! A runtime owner consumes the set with [`SchedulerSet::into_schedulers`] and
//! moves each scheduler to its dedicated OS thread. The set does not run or join
//! those threads. The owner must keep every worker driving scheduler control
//! work through startup rollback, shutdown, and drain, including workers above
//! the reported online count. Under pinned residency those workers must run
//! complete local slots. The shared halt state coordinates VM-wide termination;
//! dropping one worker is not a VM shutdown protocol.
//!
//! # Routing and placement
//!
//! The production base home is [`home_index`], `pid.id() % N`. Actual residency
//! may differ for processes created before sibling wiring. Those processes have
//! entries in the shared static-placement override directory.
//! Process messages and signals use a stable per-process inbox producer, so
//! delivery remains addressable while the lifecycle and interpreter records
//! remain in their original scheduler-owned stores. Scheduler control work uses
//! that fixed owner.
//!
//! # Invariants and errors
//!
//! Public constructors panic on an invalid topology because they are low-level
//! runtime assembly APIs. User configuration must be validated before reaching
//! them. A custom home resolver must return an index in the scheduler set and
//! must agree with the caller's initial placement. Only the owning scheduler may
//! mutate a process or task. A missing owner, duplicate installation, or invalid
//! routing topology is an internal runtime error rather than a recoverable user
//! failure.

use std::sync::Arc;

use crate::{Scheduler, SchedulerId};

use dreamvm_resources::cross_sched::{CrossSchedSignal, Sender as CrossSchedSender};
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;

/// Resolve a VM-owned pid to its zero-based default scheduler index.
///
/// The production resolver is `pid.id() % n`, but only after `pid` proves it
/// belongs to `domain`. External and foreign-VM pids return `None`; scheduler
/// placement must never infer local authority from visible node text.
///
/// This is a placement default, not an authoritative residency lookup: the
/// scheduler set consults its shared static-placement directory when a process
/// starts somewhere else.
///
/// At `n == 1`, every pid owned by `domain` resolves to index `0`.
///
/// # Panics
///
/// Panics when `n` is zero.
#[inline]
pub fn home_index(pid: &DreamPid, domain: &VmIdentityDomain, n: usize) -> Option<usize> {
    debug_assert!(n >= 1, "scheduler count must be >= 1");
    pid.local_parts(domain).map(|(id, _)| (id as usize) % n)
}

/// An owned, fully wired set of BEAM schedulers for one VM.
///
/// The set is an assembly-time owner. Call [`Self::into_schedulers`] to transfer
/// each scheduler to the runtime thread that will drive and eventually drain it.
pub struct SchedulerSet {
    /// Schedulers in ID order. Index `0` is the primary with scheduler ID 1.
    schedulers: Vec<Scheduler>,
    /// Wake notifications for scheduler control inboxes, in scheduler-ID order.
    notifies: Vec<Arc<tokio::sync::Notify>>,
}

impl SchedulerSet {
    /// Build a scheduler set with every worker reported online.
    ///
    /// `primary` supplies the shared VM environment and becomes scheduler 1.
    /// The method creates `n - 1` siblings, assigns IDs in ascending order, and
    /// wires routing and observation. With `n == 1`, it retains
    /// only the primary and does not install sibling transports.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero.
    pub fn build(primary: Scheduler, n: usize) -> Self {
        Self::build_with_online(primary, n, n)
    }

    /// Build `total` scheduler workers with `online` reported online.
    ///
    /// This is the low-level form of `+S N:M`. All workers and their control
    /// lanes exist immediately. Workers above `online` remain complete owners
    /// under the pinned-residency fallback and must still be driven so timers,
    /// ingress, local residue, topology, fences, and shutdown make progress.
    /// The online count is reported faithfully but cannot suspend an owner
    /// before owner-granted transfer exists. [`Self::build`] is the all-online
    /// convenience form.
    ///
    /// # Panics
    ///
    /// Panics when `total` is zero, `online` is zero, or `online > total`.
    pub fn build_with_online(primary: Scheduler, total: usize, online: usize) -> Self {
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= total, "online schedulers cannot exceed total");
        // The production base resolver is pid.id() % total. Residency overrides
        // account for processes that do not live at that default index.
        //
        // Processes may predate sibling wiring, so the production builders
        // publish overrides for existing residents whose actual owner differs
        // from the base resolver. Custom-resolver builders own that agreement.
        let domain = primary.vm_identity_domain().clone();
        Self::build_inner(
            primary,
            total,
            online,
            Arc::new(move |pid: &DreamPid| {
                home_index(pid, &domain, total)
                    .expect("scheduler placement only accepts pids owned by this VM")
            }),
            true,
        )
    }

    /// Build an all-online scheduler set with a custom base-home resolver.
    ///
    /// `home_of` maps a VM-domain pid to a zero-based scheduler index. The
    /// scheduler set wraps it with the static-placement override directory, but it
    /// does not publish initial overrides for processes that already exist.
    /// The caller must make the resolver agree with that initial placement.
    ///
    /// This constructor is primarily useful for deterministic routing tests and
    /// custom low-level runtime assembly. Normal runtimes use [`Self::build`].
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero. A resolver result outside `0..n` violates the
    /// routing contract and may panic when used.
    pub fn build_with_home_of(
        primary: Scheduler,
        n: usize,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    ) -> Self {
        // The custom resolver owns initial placement, so no automatic static
        // overrides are published.
        Self::build_inner(primary, n, n, home_of, false)
    }

    fn build_inner(
        primary: Scheduler,
        n: usize,
        online: usize,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
        publish_residency: bool,
    ) -> Self {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");

        // All siblings share these observable topology counts through the VM
        // environment. The workers themselves are created below.
        primary.set_scheduler_counts(n as u32, online as u32);

        // The base resolver describes initial placement. The shared override
        // directory records only pre-wiring residents whose actual owner does
        // not match that resolver. Exit cleanup removes stale entries.
        let override_dir = primary.migration_override();
        let pure_resolver = Arc::clone(&home_of);
        let home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync> =
            Arc::new(move |pid: &DreamPid| {
                override_dir.get(pid).unwrap_or_else(|| pure_resolver(pid))
            });

        let mut schedulers = Vec::with_capacity(n);
        schedulers.push(primary);
        for i in 1..n {
            let sibling = schedulers[0].new_sibling(SchedulerId(i as u32 + 1));
            schedulers.push(sibling);
        }

        let notifies = wire_schedulers(&mut schedulers, &home_of, publish_residency, n);

        let set = SchedulerSet {
            schedulers,
            notifies,
        };
        set.install_run_queue_observer();
        set
    }

    /// Build and wire siblings while leaving the primary borrowed by the caller.
    ///
    /// This is the borrowed-primary counterpart of [`Self::build`]. It returns
    /// schedulers 2 through `n` in ID order while the caller retains scheduler 1,
    /// which is useful when boot code must keep driving the primary on the
    /// current thread. Routing, residency, and observation are wired across the
    /// primary and every returned sibling before this method returns.
    ///
    /// At `n == 1`, the method returns an empty vector and leaves sibling routing
    /// uninstalled.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero.
    pub fn build_siblings_for(primary: &mut Scheduler, n: usize) -> Vec<Scheduler> {
        Self::build_siblings_for_with_online(primary, n, n)
    }

    /// Borrowed-primary form of [`Self::build_with_online`].
    ///
    /// All `n` workers are assembled and the first `online` are reported online.
    /// Under pinned residency every physical worker still runs its complete local
    /// event loop. The caller retains the primary and receives the remaining
    /// workers in scheduler-ID order.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero, `online` is zero, or `online > n`.
    pub fn build_siblings_for_with_online(
        primary: &mut Scheduler,
        n: usize,
        online: usize,
    ) -> Vec<Scheduler> {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");
        if n <= 1 {
            primary.set_scheduler_counts(1, 1);
            primary.install_run_queue_observer(vec![(
                primary.resident_run_queue_observer(),
                primary.async_bif_vm_state(),
            )]);
            return Vec::new();
        }

        // Publish the topology before constructing siblings so every worker
        // reads the same total and online counts from the shared environment.
        primary.set_scheduler_counts(n as u32, online as u32);

        // Use the production base resolver, with static pre-wiring placement
        // taking precedence when the resident already has a different owner.
        let domain = primary.vm_identity_domain().clone();
        let pure: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync> =
            Arc::new(move |pid: &DreamPid| {
                home_index(pid, &domain, n)
                    .expect("scheduler placement only accepts pids owned by this VM")
            });
        let override_dir = primary.migration_override();
        let home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync> =
            Arc::new(move |pid: &DreamPid| override_dir.get(pid).unwrap_or_else(|| pure(pid)));

        // Build schedulers 2 through n, then lend all workers to the common
        // wiring routine while retaining ownership in their original containers.
        let mut siblings: Vec<Scheduler> = (1..n)
            .map(|i| primary.new_sibling(SchedulerId(i as u32 + 1)))
            .collect();
        {
            let mut all: Vec<&mut Scheduler> = Vec::with_capacity(n);
            all.push(primary);
            all.extend(siblings.iter_mut());
            // The primary may already contain boot processes. Publish overrides
            // for any resident whose default pid home names another scheduler.
            wire_scheduler_refs(&mut all, &home_of, /* publish_residency */ true, n);
        }
        // The observer reads every run queue and current-slot state in
        // scheduler-ID order for VM-wide scheduler statistics.
        let mut rq_entries = Vec::with_capacity(n);
        rq_entries.push((
            primary.resident_run_queue_observer(),
            primary.async_bif_vm_state(),
        ));
        rq_entries.extend(
            siblings
                .iter()
                .map(|s| (s.resident_run_queue_observer(), s.async_bif_vm_state())),
        );
        primary.install_run_queue_observer(rq_entries);
        siblings
    }

    /// Return the total scheduler count.
    pub fn len(&self) -> usize {
        self.schedulers.len()
    }

    /// Return whether the set contains no schedulers.
    ///
    /// Valid constructors always create at least the primary, so this returns
    /// `false` for every successfully built set.
    pub fn is_empty(&self) -> bool {
        self.schedulers.is_empty()
    }

    /// Clone the control-inbox wake notification for zero-based scheduler `i`.
    ///
    /// Producers notify this handle after queueing scheduler-owned work so a
    /// parked worker can service control traffic promptly.
    ///
    /// # Panics
    ///
    /// Panics when `i >= self.len()`.
    pub fn notify(&self, i: usize) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.notifies[i])
    }

    /// Install the per-scheduler run-queue observer for
    /// `statistics(run_queue_lengths | active_tasks | total_* | run_queues)`.
    ///
    /// Gathers one `(RunQueueObserver, AsyncBifVmState)` pair per scheduler in ID
    /// order and installs the closure into the shared VM registries. See
    /// [`Scheduler::install_run_queue_observer`].
    fn install_run_queue_observer(&self) {
        let entries = self
            .schedulers
            .iter()
            .map(|s| (s.resident_run_queue_observer(), s.async_bif_vm_state()))
            .collect();
        self.schedulers[0].install_run_queue_observer(entries);
    }

    /// Borrow scheduler 1, the primary used for boot and lifecycle coordination.
    pub fn primary(&self) -> &Scheduler {
        &self.schedulers[0]
    }

    /// Mutably borrow scheduler 1 for boot or lifecycle coordination.
    pub fn primary_mut(&mut self) -> &mut Scheduler {
        &mut self.schedulers[0]
    }

    /// Consume the set and return its schedulers in ID order.
    ///
    /// Runtime owners move each scheduler to its dedicated thread and remain
    /// responsible for driving every physical worker, coordinating the shared
    /// halt and shutdown state, and joining every worker. A scheduler that has
    /// polled a fiber must also be destroyed on its owning thread.
    pub fn into_schedulers(self) -> Vec<Scheduler> {
        self.schedulers
    }
}

/// Wire an owned scheduler slice and return the handles retained by the set.
///
/// The slice is in scheduler-ID order, with the primary at index `0`. This
/// adapter lets owned-set and borrowed-primary construction use the same wiring
/// routine.
fn wire_schedulers(
    schedulers: &mut [Scheduler],
    home_of: &Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    publish_residency: bool,
    n: usize,
) -> Vec<Arc<tokio::sync::Notify>> {
    let mut refs: Vec<&mut Scheduler> = schedulers.iter_mut().collect();
    wire_scheduler_refs(&mut refs, home_of, publish_residency, n)
}

/// Install the shared routing, delivery, wake, and residency state.
///
/// `scheds` is in scheduler-ID order, so each index is also that scheduler's
/// routing index. A one-scheduler slice needs no sibling transports and is left
/// on the direct local path.
fn wire_scheduler_refs(
    scheds: &mut [&mut Scheduler],
    home_of: &Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    publish_residency: bool,
    n: usize,
) -> Vec<Arc<tokio::sync::Notify>> {
    let trace_owners = scheds[0]
        .arc_environment()
        .trace_lifecycle
        .try_set_owners(n)
        .expect("scheduler assembly admits its complete trace control topology");
    for (scheduler, grant) in scheds.iter_mut().zip(trace_owners) {
        scheduler.install_trace_lifecycle_owner(grant);
    }
    let notifies: Vec<Arc<tokio::sync::Notify>> =
        scheds.iter().map(|s| s.scheduler_inbox_notify()).collect();
    let doorbells: Vec<_> = scheds.iter().map(|s| s.scheduler_doorbell()).collect();

    let trace_delivered_routes: Arc<[crate::io::SelectedTraceDeliveredRoute]> = Arc::from(
        scheds
            .iter()
            .zip(notifies.iter())
            .map(
                |(scheduler, notify)| crate::io::SelectedTraceDeliveredRoute {
                    sender: scheduler.trace_delivered_participant_sender(),
                    notify: Arc::clone(notify),
                },
            )
            .collect::<Vec<_>>(),
    );
    let beam_birth_routes: Arc<[crate::spawn_child::SelectedBeamBirthRoute]> = Arc::from(
        scheds
            .iter()
            .map(|scheduler| crate::spawn_child::SelectedBeamBirthRoute {
                sender: scheduler.spawn_child_sender(),
            })
            .collect::<Vec<_>>(),
    );
    let query_senders: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.substrate_query_sender())
        .collect();
    let crashdump_targets: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.crashdump_target())
        .collect();
    scheds[0].install_crashdump_targets(crashdump_targets);
    let migration_homes = crate::offline_evacuation::MigrationHome::topology(&notifies, &doorbells);
    let online_transitions = crate::offline_evacuation::SchedulerOnlineTransitions::new(
        scheds[0].vm_registries(),
        notifies.clone().into_boxed_slice(),
        scheds[0].scheduler_doorbells(),
    );

    for ((home, scheduler), migration_home) in scheds.iter_mut().enumerate().zip(migration_homes) {
        scheduler.install_migration_home(migration_home);
        scheduler.install_online_transitions(Arc::clone(&online_transitions));
        scheduler.install_substrate_query_router(home, query_senders.clone(), notifies.clone());
        scheduler.install_process_capacity_notifies(notifies.clone());

        scheduler.install_trace_delivered_routes(Arc::clone(&trace_delivered_routes));
        scheduler.install_selected_beam_birth_routes(Arc::clone(&beam_birth_routes));
    }

    // Every scheduler shares one PID directory. Selected process delivery
    // resolves one exact cell without mutably borrowing the owner, stages
    // through its lazy ArrivalIngress, and posts the paired notice on the typed
    // lane. The default profile retains its producer and delivery wake.
    // Scheduler-control traffic continues to use its distinct lanes.
    let dist_spawn_cleanup = scheds[0].process_state().dist_spawn_cleanup_registry();
    scheds[0]
        .process_state()
        .set_dist_spawn_cleanup_scheduler_shards(n);
    for scheduler in scheds.iter_mut() {
        scheduler
            .process_state_mut()
            .install_dist_spawn_cleanup_registry(Arc::clone(&dist_spawn_cleanup));
    }
    if scheds.len() > 1 {
        let senders: Vec<CrossSchedSender<CrossSchedSignal>> = scheds
            .iter()
            .map(|s| s.cross_sched_inbox_sender())
            .collect();
        let routed_senders: Vec<CrossSchedSender<dreamvm_process::RoutedPidSignal>> =
            scheds.iter().map(|s| s.routed_pid_inbox_sender()).collect();
        let arrival_senders: Vec<CrossSchedSender<dreamvm_process::ArrivalWakeNotice>> =
            scheds.iter().map(|s| s.arrival_inbox_sender()).collect();
        let dist_routes: Vec<_> = scheds
            .iter()
            .map(|scheduler| (scheduler.dist_inbox_sender(), scheduler.dist_inbox_notify()))
            .collect();
        let host_op_senders: Vec<_> = scheds.iter().map(|s| s.raw_host_op_sender()).collect();
        let quiescence_wakes: Vec<_> = scheds
            .iter()
            .map(|scheduler| scheduler.quiescence_wake_handle())
            .collect();
        let cross_sched_activity = Arc::new(dreamvm_resources::CrossSchedulerActivity::new(n));

        let pid_directory = scheds[0].process_state().pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let socket_pid_directory = Arc::clone(&pid_directory);
        scheds[0]
            .arc_environment()
            .socket_delivery_registry
            .install_home_resolver(Arc::new(move |pid: &DreamPid| {
                socket_pid_directory.peek_route_home(pid).ok().flatten()
            }));
        let dist_routes = Arc::new(dist_routes);
        for (i, sched) in scheds.iter_mut().enumerate() {
            sched.install_dist_inbox_routes(Arc::clone(&dist_routes));
            let host_resolver = Arc::clone(home_of);
            sched.install_host_op_router(
                i,
                host_op_senders.clone(),
                notifies.clone(),
                Arc::new(move |pid: &DreamPid| host_resolver(pid)),
                Arc::clone(&cross_sched_activity),
                quiescence_wakes.clone(),
            );
            let senders_for_i = senders.clone();
            let resolver = Arc::clone(home_of);
            sched.install_cross_sched_outbox(
                i,
                senders_for_i,
                Box::new(move |pid: &DreamPid| resolver(pid)),
            );
            let placement_override = sched.migration_override();
            sched.install_routed_cross_sched_outbox(
                routed_senders.clone(),
                Box::new(move |pid| placement_override.get(pid)),
            );

            sched.install_arrival_cross_sched_outbox(arrival_senders.clone());
            sched
                .process_state_mut()
                .install_cross_sched_activity(Arc::clone(&cross_sched_activity));
            // Install the producer directory and publish processes that existed
            // before sibling wiring. Later spawns publish themselves. Directory
            // absence is the delivery path's liveness check, so every live
            // process needs an entry even when it lives at its default home.
            sched
                .process_state_mut()
                .install_inbox_directory(Arc::clone(&inbox_directory));
            sched.publish_initial_resident_routes(i);
            // Wake a destination after queueing scheduler-control traffic so a
            // parked worker does not wait for its next I/O polling interval.
            let notifies_for_i = notifies.clone();
            sched
                .process_state_mut()
                .set_cross_sched_waker(Box::new(move |home: usize| {
                    if let Some(n) = notifies_for_i.get(home) {
                        n.notify_one();
                    }
                }));
            // Production builders publish overrides for processes placed before
            // sibling wiring when their actual owner differs from `pid.id() % N`.
            // Later spawns publish their owner directly.
            // Custom-resolver builders skip this step because the caller owns the
            // agreement between initial placement and its resolver. Default-home
            // residents need no override, keeping the common lookup inexpensive.
            if publish_residency {
                let override_dir = sched.migration_override();
                let domain = sched.vm_identity_domain().clone();
                let existing = sched.resident_pids();
                for pid in existing {
                    let pid_term = pid;
                    if home_index(&pid_term, &domain, n) != Some(i) {
                        override_dir
                            .prepare_fresh_set(&pid_term, i)
                            .expect("a pre-wired resident must have one fresh static home")
                            .publish();
                    }
                }
            }
        }
    }

    notifies
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::{AtomLimit, AtomTable};
    use dreamvm_bif_erlang::BifTable;

    use dreamvm_term::{TermPublicationPhase, VmIdentityRuntimeOwner};

    fn primary() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
    }

    fn primary_with_cleanup_limit(
        limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) -> Scheduler {
        Scheduler::with_shared_atom_table_logging_and_native_code_service(
            Arc::new(AtomTable::default()),
            BifTable::new(),
            Arc::new(dreamvm_logging::Backend::new(16)),
            None,
            crate::SchedulerRuntimeLimits::new(
                dreamvm_process::ProcessLimit::default(),
                dreamvm_process::PendingWorkLimits::default(),
                limit,
            ),
        )
        .expect("qualified test VM clock")
    }

    #[test]
    fn home_index_is_pid_id_modulo_n() {
        let domain = VmIdentityDomain::new();
        let p = domain.mint_pid(7, 0).expect("valid local pid");
        assert_eq!(
            home_index(&p, &domain, 1),
            Some(0),
            "one scheduler always has index 0"
        );
        assert_eq!(home_index(&p, &domain, 4), Some(3), "7 % 4 == 3");
        assert_eq!(home_index(&p, &domain, 3), Some(1), "7 % 3 == 1");
    }

    #[test]
    fn home_index_rejects_external_and_foreign_domain_pids() {
        let domain = VmIdentityDomain::new();
        let foreign_domain = VmIdentityDomain::new();
        let external = DreamPid::external(ErlPid::new(
            "remote@host".parse().expect("valid node"),
            7,
            0,
            1,
        ));
        let foreign = foreign_domain.mint_pid(7, 0).expect("valid foreign pid");

        assert_eq!(home_index(&external, &domain, 4), None);
        assert_eq!(home_index(&foreign, &domain, 4), None);
    }

    #[test]
    fn n1_set_holds_only_primary_and_leaves_count_at_one() {
        let set = SchedulerSet::build(primary(), 1);
        assert_eq!(set.len(), 1);
        assert!(
            !set.primary().process_state().inbox_directory_installed(),
            "one scheduler must not install the shared arrival directory",
        );
        // With no siblings, local delivery stays on the direct resident path.
        assert_eq!(
            set.primary().scheduler_count(),
            1,
            "the runtime scheduler count stays 1"
        );
    }

    #[test]
    fn n4_set_builds_four_siblings_with_distinct_ids() {
        let set = SchedulerSet::build(primary(), 4);
        assert_eq!(set.len(), 4);
        let ids: Vec<u32> = set
            .schedulers
            .iter()
            .map(|s| s.scheduler_id().get())
            .collect();
        assert_eq!(ids, vec![1, 2, 3, 4], "ids are assigned in order");
        // The shared environment reports the complete scheduler topology.
        assert_eq!(set.primary().scheduler_count(), 4);
    }

    #[test]
    fn term_domain_lease_cardinality_matches_constructed_schedulers() {
        let one = SchedulerSet::build(primary(), 1);
        let one_env = one.primary().arc_environment();
        let one_snapshot = one_env.term_domain_lifecycle_snapshot();
        assert_eq!(one_snapshot.phase, TermPublicationPhase::Open);
        assert_eq!(one_snapshot.leases_acquired, 1);
        assert_eq!(one_snapshot.active_leases, 1);
        drop(one);
        let one_terminal = one_env.term_domain_lifecycle_snapshot();
        assert_eq!(one_terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(one_terminal.leases_released, 1);
        assert_eq!(one_terminal.terminalizations, 1);

        let four = SchedulerSet::build(primary(), 4);
        let four_env = four.primary().arc_environment();
        let four_snapshot = four_env.term_domain_lifecycle_snapshot();
        assert_eq!(four_snapshot.phase, TermPublicationPhase::Open);
        assert_eq!(four_snapshot.leases_acquired, 4);
        assert_eq!(four_snapshot.active_leases, 4);
        drop(four);
        let four_terminal = four_env.term_domain_lifecycle_snapshot();
        assert_eq!(four_terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(four_terminal.leases_released, 4);
        assert_eq!(four_terminal.terminalizations, 1);
    }

    #[test]
    fn sibling_drop_releases_only_its_fresh_lease() {
        let set = SchedulerSet::build(primary(), 4);
        let env = set.primary().arc_environment();
        let identity = set.primary().vm_identity_domain().clone();
        let mut schedulers = set.into_schedulers();

        drop(schedulers.pop().expect("scheduler four exists"));
        let after_sibling_drop = env.term_domain_lifecycle_snapshot();
        assert_eq!(after_sibling_drop.phase, TermPublicationPhase::Open);
        assert_eq!(after_sibling_drop.active_leases, 3);
        assert_eq!(after_sibling_drop.leases_released, 1);
        assert!(identity.accepts_local_identity());

        let replacement = schedulers[0].new_sibling(SchedulerId(4));
        let after_replacement = env.term_domain_lifecycle_snapshot();
        assert_eq!(after_replacement.active_leases, 4);
        assert_eq!(after_replacement.leases_acquired, 5);
        drop(replacement);
        assert_eq!(env.term_domain_lifecycle_snapshot().active_leases, 3);

        schedulers[0].begin_vm_shutdown();
        drop(schedulers);
        let terminal = env.term_domain_lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.terminalizations, 1);
        assert!(!identity.accepts_local_identity());
    }

    #[test]
    fn vm_shutdown_seal_is_concurrent_idempotent_and_worker_drain_is_local() {
        let mut set = SchedulerSet::build(primary(), 4);
        let env = set.primary().arc_environment();

        set.schedulers[1].begin_shutdown_drain();
        assert_eq!(
            env.term_domain_lifecycle_snapshot().phase,
            TermPublicationPhase::Open,
            "one worker's local drain is not a VM shutdown decision"
        );

        let callers: Vec<_> = (0..8)
            .map(|_| {
                let env = Arc::clone(&env);
                std::thread::spawn(move || {
                    for _ in 0..32 {
                        env.begin_vm_shutdown();
                    }
                })
            })
            .collect();
        for caller in callers {
            caller.join().expect("shutdown seal caller must not panic");
        }

        let closing = env.term_domain_lifecycle_snapshot();
        assert_eq!(closing.phase, TermPublicationPhase::Closing);
        assert_eq!(closing.close_transitions, 1);
        assert_eq!(closing.active_leases, 4);
        drop(set);
        let terminal = env.term_domain_lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.close_transitions, 1);
        assert_eq!(terminal.terminalizations, 1);
    }

    #[test]
    fn global_halt_publication_enters_the_same_shutdown_authority() {
        let scheduler = primary();
        let env = scheduler.arc_environment();
        assert!(scheduler.request_global_halt(7, crate::environment::HaltKind::Drain));
        assert!(!scheduler.request_global_halt(9, crate::environment::HaltKind::Immediate));
        assert_eq!(
            env.halt_cell.get(),
            Some((7, crate::environment::HaltKind::Drain))
        );
        let closing = env.term_domain_lifecycle_snapshot();
        assert_eq!(closing.phase, TermPublicationPhase::Closing);
        assert_eq!(closing.close_transitions, 1);
        drop(scheduler);
        assert_eq!(
            env.term_domain_lifecycle_snapshot().phase,
            TermPublicationPhase::Terminal
        );
    }

    #[test]
    fn scheduler_set_startup_failures_release_every_acquired_lease() {
        let invalid_primary = primary();
        let invalid_env = invalid_primary.arc_environment();
        let invalid_identity = invalid_primary.vm_identity_domain().clone();
        let invalid = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            SchedulerSet::build(invalid_primary, 0)
        }));
        assert!(invalid.is_err());
        let invalid_terminal = invalid_env.term_domain_lifecycle_snapshot();
        assert_eq!(invalid_terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(invalid_terminal.leases_acquired, 1);
        assert_eq!(invalid_terminal.leases_released, 1);
        assert!(!invalid_identity.accepts_local_identity());

        let partial_primary = primary();
        let partial_env = partial_primary.arc_environment();
        let partial_identity = partial_primary.vm_identity_domain().clone();
        let admitted = u32::try_from(partial_primary.test_resident_count())
            .expect("startup process count fits +P");
        partial_primary.set_max_processes(admitted + 1);
        let partial = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            SchedulerSet::build(partial_primary, 3)
        }));
        assert!(partial.is_err());
        let partial_terminal = partial_env.term_domain_lifecycle_snapshot();
        assert_eq!(partial_terminal.phase, TermPublicationPhase::Terminal);
        // The final sibling acquires its lease before runtime-helper admission
        // refuses. Unwinding retires that partial kernel and both completed
        // schedulers through the same domain lease owner.
        assert_eq!(partial_terminal.leases_acquired, 3);
        assert_eq!(partial_terminal.leases_released, 3);
        assert_eq!(partial_terminal.terminalizations, 1);
        assert!(!partial_identity.accepts_local_identity());
    }

    #[test]
    fn final_term_lease_terminalizes_before_identity_runtime_ownership() {
        let set = SchedulerSet::build(primary(), 2);
        let env = set.primary().arc_environment();
        let identity = set.primary().vm_identity_domain().clone();
        let retained_identity_owner = VmIdentityRuntimeOwner::new(identity.clone());

        set.primary().begin_vm_shutdown();
        drop(set);
        assert_eq!(
            env.term_domain_lifecycle_snapshot().phase,
            TermPublicationPhase::Terminal,
            "retaining Environment cannot retain the final scheduler lease"
        );
        assert!(
            identity.accepts_local_identity(),
            "the independent identity owner proves term terminalized first"
        );

        drop(retained_identity_owner);
        assert!(!identity.accepts_local_identity());
    }

    #[test]
    fn scheduler_siblings_share_one_configured_atom_limit() {
        let limit = AtomLimit::new(32_768).expect("supported atom limit");
        let primary = Scheduler::new(AtomTable::with_limit(limit), BifTable::new())
            .expect("qualified test VM clock");
        let set = SchedulerSet::build(primary, 4);
        let shared = set.schedulers[0].arc_atom_table();

        for scheduler in &set.schedulers {
            assert_eq!(scheduler.atom_table().capacity(), limit.get());
            assert!(Arc::ptr_eq(&shared, &scheduler.arc_atom_table()));
        }
        set.schedulers[2]
            .atom_table()
            .intern("interned_on_scheduler_three")
            .unwrap();
        assert!(
            set.schedulers[0]
                .atom_table()
                .existing("interned_on_scheduler_three")
                .is_some()
        );
    }

    #[test]
    fn scheduler_siblings_share_configured_dist_spawn_cleanup_budget() {
        let limit =
            dreamvm_process::DistributedSpawnCleanupLimit::new(17).expect("non-zero cleanup limit");
        let mut set = SchedulerSet::build(primary_with_cleanup_limit(limit), 3);
        let domain = set.schedulers[0].vm_identity_domain().clone();
        let requester = domain.mint_pid(1, 0).expect("valid local pid");
        let peer = erly_symbols::NodeName::parse("peer@host").expect("valid peer node");
        let connection = domain
            .prepare_node_entry(peer.as_atom().clone())
            .expect("node entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("live connection");
        let epoch = connection.epoch();
        for id in 0..limit.get() {
            let request_ref = domain.mint_ref([id + 1, 0, 0]).expect("valid local ref");
            assert!(
                set.schedulers[id as usize % 3].test_with_resident_ops(|residents| {
                    residents.record_dist_spawn_cleanup(
                        requester.clone(),
                        request_ref,
                        dreamvm_process::DistSpawnCleanupState {
                            peer_node: peer.clone(),
                            connection_epoch: Some(epoch.clone()),
                            link: true,
                            monitor: true,
                            abandoned: true,
                            exit_reason: None,
                        },
                    )
                })
            );
        }
        assert!(!set.schedulers[1].test_with_resident_ops(|residents| {
            residents.record_dist_spawn_cleanup(
                requester,
                domain.mint_ref([99, 0, 0]).expect("valid local ref"),
                dreamvm_process::DistSpawnCleanupState {
                    peer_node: peer,
                    connection_epoch: Some(epoch.clone()),
                    link: true,
                    monitor: true,
                    abandoned: true,
                    exit_reason: None,
                },
            )
        }));
    }

    #[test]
    fn cleanup_quarantine_waits_for_every_scheduler_nodedown_shard() {
        use dreamvm_process::{DistSpawnCleanupState, DistributedSpawnCleanupLimit};
        use erly_symbols::NodeName;

        let mut set = SchedulerSet::build(
            primary_with_cleanup_limit(
                DistributedSpawnCleanupLimit::new(1).expect("non-zero cleanup limit"),
            ),
            3,
        );
        let domain = set.schedulers[0].vm_identity_domain().clone();
        let requester = domain.mint_pid(1, 0).expect("valid local pid");
        let peer = NodeName::parse("peer@host").expect("valid peer node");
        let connection = domain
            .prepare_node_entry(peer.as_atom().clone())
            .expect("node entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("live connection");
        let epoch = connection.epoch();
        let cleanup = || DistSpawnCleanupState {
            peer_node: peer.clone(),
            connection_epoch: Some(epoch.clone()),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        };
        assert!(set.schedulers[0].test_with_resident_ops(|residents| {
            residents.record_dist_spawn_cleanup(
                requester.clone(),
                domain.mint_ref([1, 0, 0]).expect("valid local ref"),
                cleanup(),
            )
        }));
        assert!(!set.schedulers[1].test_with_resident_ops(|residents| {
            residents.record_dist_spawn_cleanup(
                requester.clone(),
                domain.mint_ref([2, 0, 0]).expect("valid local ref"),
                cleanup(),
            )
        }));

        for scheduler in set.schedulers.iter_mut().take(2) {
            scheduler
                .dist_inbox_sender()
                .push(dreamvm_resources::DistEvent::NodeDown {
                    connection_epoch: Some(epoch.clone()),
                    node: peer.clone(),
                    cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                    is_hidden: false,
                    notify_node_observers: false,
                    link_pairs: vec![],
                    local_monitors: vec![],
                });
            let _ = scheduler.run_one();
            assert!(
                scheduler.dist_spawn_cleanup_peer_quarantined(&peer),
                "a fresh connection must wait for the remaining scheduler shard"
            );
        }
        let replacement = domain
            .prepare_node_entry(peer.as_atom().clone())
            .expect("replacement entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("replacement connection");
        let replacement_epoch = replacement.epoch();
        for (id, expected) in [(3, true), (4, false)] {
            assert_eq!(
                set.schedulers[0].test_with_resident_ops(|residents| {
                    residents.record_dist_spawn_cleanup(
                        requester.clone(),
                        domain.mint_ref([id, 0, 0]).unwrap(),
                        DistSpawnCleanupState {
                            connection_epoch: Some(replacement_epoch.clone()),
                            ..cleanup()
                        },
                    )
                }),
                expected
            );
        }
        set.schedulers[2]
            .dist_inbox_sender()
            .push(dreamvm_resources::DistEvent::NodeDown {
                connection_epoch: Some(epoch.clone()),
                node: peer.clone(),
                cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                is_hidden: false,
                notify_node_observers: false,
                link_pairs: vec![],
                local_monitors: vec![],
            });
        let _ = set.schedulers[2].run_one();
        assert!(
            set.schedulers[0].dist_spawn_cleanup_peer_quarantined(&peer),
            "old connection acknowledgments must not release replacement quarantine"
        );
        assert_eq!(
            set.schedulers[0].dist_spawn_cleanup_quarantined_peers(),
            vec![(peer.clone(), replacement_epoch.clone())]
        );
        for scheduler in &mut set.schedulers {
            scheduler
                .dist_inbox_sender()
                .push(dreamvm_resources::DistEvent::NodeDown {
                    node: peer.clone(),
                    connection_epoch: Some(replacement_epoch.clone()),
                    cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                    is_hidden: false,
                    notify_node_observers: false,
                    link_pairs: vec![],
                    local_monitors: vec![],
                });
        }
        // One original cleanup retirement advances only one fanout cursor.
        // Drive the existing FIFO until every Home acknowledges the new cohort.
        for _ in 0..32 {
            for scheduler in &mut set.schedulers {
                let _ = scheduler.run_one();
            }
            if !set.schedulers[0].dist_spawn_cleanup_peer_quarantined(&peer) {
                break;
            }
        }
        assert!(!set.schedulers[0].dist_spawn_cleanup_peer_quarantined(&peer));
    }

    #[test]
    fn n4_set_builds_all_workers_but_starts_two_online() {
        let set = SchedulerSet::build_with_online(primary(), 4, 2);
        assert_eq!(set.len(), 4);
        assert_eq!(set.primary().scheduler_count(), 4);
        assert_eq!(set.primary().online_scheduler_count(), 2);
        assert_eq!(
            set.primary()
                .vm_registries()
                .dirty_cpu_schedulers
                .load(std::sync::atomic::Ordering::Relaxed),
            4
        );
        assert_eq!(
            set.primary()
                .vm_registries()
                .dirty_cpu_schedulers_online
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        let online: Vec<bool> = set.schedulers.iter().map(Scheduler::is_online).collect();
        assert_eq!(online, vec![true, true, false, false]);
    }

    #[test]
    fn online_request_rings_every_home_with_frozen_virtual_time() {
        let mut set = SchedulerSet::build_with_online(primary(), 2, 2);
        let clock = set.primary().enable_virtual_clock();
        clock.freeze();
        let requester = set.schedulers[0].test_admit_resident(Default::default());
        let transitions = crate::offline_evacuation::SchedulerOnlineTransitions::new(
            set.primary().vm_registries(),
            set.notifies.clone().into_boxed_slice(),
            set.primary().scheduler_doorbells(),
        );
        let bells: Vec<_> = set
            .schedulers
            .iter()
            .map(Scheduler::scheduler_doorbell)
            .collect();
        let (request, mut completion) = transitions
            .prepare(1, set.primary().process_state(), &requester)
            .expect("the seated requester admits an exact online transition");
        for bell in &bells {
            let _ = bell.take();
        }
        request.publish();
        assert!(transitions.home_request(0).is_some());
        assert!(transitions.home_request(1).is_some());
        assert!(
            completion
                .poll()
                .expect("completion remains open")
                .is_none()
        );
        assert!(bells.iter().all(|bell| bell.has_pending()));
    }

    #[test]
    fn n4_set_routes_a_sibling_owned_send_off_the_local_owner() {
        let mut set = SchedulerSet::build(primary(), 4);
        for scheduler in &mut set.schedulers {
            scheduler
                .kernel
                .claim_resident_home()
                .expect("the routing fixture operates each Store on this thread");
        }
        let from = set.schedulers[0].test_admit_resident(Default::default());
        let pid = set.schedulers[2].test_admit_resident(Default::default());
        assert!(set.schedulers[0].test_try_route_cross_sched(
            dreamvm_resources::cross_sched::CrossSchedSignal::Link {
                target: pid.clone(),
                from: from.clone(),
            }
        ));
        assert!(!set.schedulers[2].test_try_route_cross_sched(
            dreamvm_resources::cross_sched::CrossSchedSignal::Link { target: pid, from }
        ));
    }

    #[test]
    fn build_siblings_for_wires_borrowed_primary_like_build() {
        let mut prim = primary();
        let mut siblings = SchedulerSet::build_siblings_for(&mut prim, 4);

        prim.kernel
            .claim_resident_home()
            .expect("the borrowed primary operates on its Store home");
        for sibling in &mut siblings {
            sibling
                .kernel
                .claim_resident_home()
                .expect("the borrowed sibling fixture operates on its Store home");
        }

        assert_eq!(siblings.len(), 3, "n=4 yields 3 siblings");
        let ids: Vec<u32> = siblings.iter().map(|s| s.scheduler_id().get()).collect();
        assert_eq!(ids, vec![2, 3, 4], "sibling ids follow the primary");

        // The borrowed primary observes the shared scheduler count.
        assert_eq!(prim.scheduler_count(), 4);

        // The primary routes a published sibling resident through its outbox.
        let source = prim.test_admit_resident(Default::default());
        let pid = siblings[1].test_admit_resident(Default::default());
        assert!(prim.test_try_route_cross_sched(
            dreamvm_resources::cross_sched::CrossSchedSignal::Link {
                target: pid,
                from: source,
            }
        ));
        // A published primary resident stays local.
        let local = prim.test_admit_resident(Default::default());
        let from = prim.test_admit_resident(Default::default());
        assert!(!prim.test_try_route_cross_sched(
            dreamvm_resources::cross_sched::CrossSchedSignal::Link {
                target: local,
                from,
            }
        ));
    }

    #[test]
    fn build_siblings_for_is_inert_at_n1() {
        let mut prim = primary();
        let siblings = SchedulerSet::build_siblings_for(&mut prim, 1);
        assert!(siblings.is_empty(), "n=1 yields no siblings");
        let domain = prim.vm_identity_domain();
        let target = domain.mint_pid(1, 0).expect("valid local target pid");
        let from = domain.mint_pid(2, 0).expect("valid local source pid");
        assert!(!prim.test_try_route_cross_sched(
            dreamvm_resources::cross_sched::CrossSchedSignal::Link { target, from }
        ));
    }
}
