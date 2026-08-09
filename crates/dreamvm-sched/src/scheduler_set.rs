//! Builds and wires the BEAM schedulers that belong to one VM.
//!
//! Each [`Scheduler`] owns its process table, task pool, run queues, timers, and
//! scheduler-local I/O state. Siblings share the VM environment, identity
//! generators, name and alias registries, and VM-wide live-process set. This
//! module connects the owned schedulers without making their process tables
//! concurrently mutable.
//!
//! [`SchedulerSet`] installs the shared topology:
//!
//! - a control inbox and wake notification for each scheduler;
//! - owner-routed host and process queries;
//! - one migration-stable inbox directory for process messages and signals;
//! - a base pid-home resolver plus residency overrides for migrated or
//!   otherwise non-default residents;
//! - optional run-queue stealing and migration support; and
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
//! work through startup rollback, shutdown, and drain, including workers that
//! are offline for ordinary BEAM reductions. The shared halt state coordinates
//! VM-wide termination; dropping one worker is not a VM shutdown protocol.
//!
//! # Routing and migration
//!
//! The production base home is [`home_index`], `pid.id() % N`. Actual residency
//! may differ: processes created before sibling wiring and processes moved by
//! load balancing have entries in the shared residency override directory.
//! Process messages and signals use a stable per-process inbox producer, so
//! delivery remains addressable while the lifecycle and interpreter records
//! move between scheduler-owned tables. Scheduler control work uses the current
//! owner and waits for or follows an in-progress handoff.
//!
//! Migration runs only at scheduler boundaries. The old owner removes the
//! process and task records, and the new owner installs both before making the
//! process runnable. Enabling stealing wires both idle pulls and bounded
//! rebalancing; disabling it is useful for tests that require fixed placement.
//!
//! # Invariants and errors
//!
//! Public constructors panic on an invalid topology because they are low-level
//! runtime assembly APIs. User configuration must be validated before reaching
//! them. A custom home resolver must return an index in the scheduler set and
//! must agree with the caller's initial placement. Only the owning scheduler may
//! mutate a process or task; a missing owner, duplicate installation, or invalid
//! handoff is an internal runtime error rather than a recoverable user failure.

use std::sync::Arc;

use crate::queue::StealHandles;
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
/// scheduler set consults its shared override directory after a process moves
/// or starts somewhere else.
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
    /// Run-queue steal handles in scheduler-ID order.
    stealers: Vec<StealHandles>,
}

impl SchedulerSet {
    /// Build a scheduler set with every worker initially online.
    ///
    /// `primary` supplies the shared VM environment and becomes scheduler 1.
    /// The method creates `n - 1` siblings, assigns IDs in ascending order, and
    /// wires routing, observation, and load balancing. With `n == 1`, it retains
    /// only the primary and does not install sibling transports.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero.
    pub fn build(primary: Scheduler, n: usize) -> Self {
        Self::build_with_online(primary, n, n)
    }

    /// Build `total` scheduler workers with only `online` initially online.
    ///
    /// This is the low-level form of `+S N:M`. All workers and their control
    /// lanes exist immediately. [`Scheduler::run_one_gated`] prevents workers
    /// above `online` from running ordinary BEAM reductions, but they must still
    /// be driven so they can process evacuation, topology, fence, and shutdown
    /// work. [`Self::build`] is the all-online convenience form.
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
            true,
        )
    }

    /// Build an all-online scheduler set with a custom base-home resolver.
    ///
    /// `home_of` maps a VM-domain pid to a zero-based scheduler index. The
    /// scheduler set wraps it with the migration override directory, but it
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
        // The custom resolver owns initial placement, so no automatic residency
        // overrides are published. Migration still writes later overrides.
        Self::build_inner(primary, n, n, home_of, true, false)
    }

    /// Build an all-online set with a custom resolver and fixed placement.
    ///
    /// This has the same resolver contract as [`Self::build_with_home_of`], but
    /// does not install the idle-pull or periodic-push balancing state. Tests use
    /// it when a process must remain on a known scheduler so a cross-scheduler
    /// delivery path stays observable.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero. A resolver result outside `0..n` violates the
    /// routing contract and may panic when used.
    pub fn build_with_home_of_no_steal(
        primary: Scheduler,
        n: usize,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    ) -> Self {
        // Custom initial placement; migration support remains available to
        // explicitly routed control work, but balancing is not installed.
        Self::build_inner(primary, n, n, home_of, false, false)
    }

    fn build_inner(
        primary: Scheduler,
        n: usize,
        online: usize,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
        enable_steal: bool,
        publish_residency: bool,
    ) -> Self {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");

        // All siblings share these observable topology counts through the VM
        // environment. The workers themselves are created below.
        primary.set_scheduler_counts(n as u32, online as u32);

        // The base resolver describes initial placement. The shared override
        // directory is authoritative after migration or any other explicit
        // re-homing. Exit cleanup removes stale entries.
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

        let (notifies, stealers) = wire_schedulers(
            &mut schedulers,
            &home_of,
            enable_steal,
            publish_residency,
            n,
        );

        let set = SchedulerSet {
            schedulers,
            notifies,
            stealers,
        };
        set.install_run_queue_observer();
        set
    }

    /// Build and wire siblings while leaving the primary borrowed by the caller.
    ///
    /// This is the borrowed-primary counterpart of [`Self::build`]. It returns
    /// schedulers 2 through `n` in ID order while the caller retains scheduler 1,
    /// which is useful when boot code must keep driving the primary on the
    /// current thread. Routing, residency, observation, and optional balancing
    /// are wired across the primary and every returned sibling before this method
    /// returns.
    ///
    /// Set `enable_steal` to install idle pulls and bounded push rebalancing. At
    /// `n == 1`, the method returns an empty vector and leaves sibling routing
    /// uninstalled.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero.
    pub fn build_siblings_for(
        primary: &mut Scheduler,
        n: usize,
        enable_steal: bool,
    ) -> Vec<Scheduler> {
        Self::build_siblings_for_with_online(primary, n, n, enable_steal)
    }

    /// Borrowed-primary form of [`Self::build_with_online`].
    ///
    /// All `n` workers are assembled, but only the first `online` may initially
    /// run ordinary BEAM reductions. The caller retains the primary and receives
    /// the remaining workers in scheduler-ID order.
    ///
    /// # Panics
    ///
    /// Panics when `n` is zero, `online` is zero, or `online > n`.
    pub fn build_siblings_for_with_online(
        primary: &mut Scheduler,
        n: usize,
        online: usize,
        enable_steal: bool,
    ) -> Vec<Scheduler> {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");
        if n <= 1 {
            primary.set_scheduler_counts(1, 1);
            return Vec::new();
        }

        // Publish the topology before constructing siblings so every worker
        // reads the same total and online counts from the shared environment.
        primary.set_scheduler_counts(n as u32, online as u32);

        // Use the production base resolver, with actual residency taking
        // precedence after migration or explicit placement.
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
            wire_scheduler_refs(
                &mut all,
                &home_of,
                enable_steal,
                /* publish_residency */ true,
                n,
            );
        }
        // The observer reads every run queue and current-slot state in
        // scheduler-ID order for VM-wide scheduler statistics.
        let mut rq_entries = Vec::with_capacity(n);
        rq_entries.push((primary.pool_stealers(), primary.async_bif_vm_state()));
        rq_entries.extend(
            siblings
                .iter()
                .map(|s| (s.pool_stealers(), s.async_bif_vm_state())),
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
    /// parked or offline worker can service control traffic promptly.
    ///
    /// # Panics
    ///
    /// Panics when `i >= self.len()`.
    pub fn notify(&self, i: usize) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.notifies[i])
    }

    /// Borrow every scheduler's run-queue steal handles in scheduler-ID order.
    ///
    /// These handles expose queue candidates only. Ownership moves through the
    /// migration request and handoff protocol before a sibling may run a process.
    pub fn sibling_stealers(&self) -> &[StealHandles] {
        &self.stealers
    }

    /// Install the per-scheduler run-queue observer for
    /// `statistics(run_queue_lengths | active_tasks | total_* | run_queues)`.
    ///
    /// Gathers one `(StealHandles, AsyncBifVmState)` pair per scheduler in ID
    /// order and installs the closure into the shared VM registries. See
    /// [`Scheduler::install_run_queue_observer`].
    fn install_run_queue_observer(&self) {
        let entries = self
            .schedulers
            .iter()
            .map(|s| (s.pool_stealers(), s.async_bif_vm_state()))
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
    /// responsible for driving offline control work, coordinating the shared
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
    enable_steal: bool,
    publish_residency: bool,
    n: usize,
) -> (Vec<Arc<tokio::sync::Notify>>, Vec<StealHandles>) {
    let mut refs: Vec<&mut Scheduler> = schedulers.iter_mut().collect();
    wire_scheduler_refs(&mut refs, home_of, enable_steal, publish_residency, n)
}

/// Install the shared routing, delivery, wake, residency, and balancing state.
///
/// `scheds` is in scheduler-ID order, so each index is also that scheduler's
/// routing index. A one-scheduler slice needs no sibling transports and is left
/// on the direct local path.
fn wire_scheduler_refs(
    scheds: &mut [&mut Scheduler],
    home_of: &Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    enable_steal: bool,
    publish_residency: bool,
    n: usize,
) -> (Vec<Arc<tokio::sync::Notify>>, Vec<StealHandles>) {
    // Collect every endpoint before installation because each scheduler needs
    // the complete vector to address its siblings.
    let senders: Vec<CrossSchedSender<CrossSchedSignal>> = scheds
        .iter()
        .map(|s| s.cross_sched_inbox_sender())
        .collect();
    let routed_senders: Vec<CrossSchedSender<dreamvm_process::RoutedPidSignal>> = scheds
        .iter()
        .map(|s| s.routed_pid_inbox_sender())
        .collect();
    let dist_routes: Vec<_> = scheds
        .iter()
        .map(|scheduler| (scheduler.dist_inbox_sender(), scheduler.dist_inbox_notify()))
        .collect();
    let notifies: Vec<Arc<tokio::sync::Notify>> =
        scheds.iter().map(|s| s.scheduler_inbox_notify()).collect();
    let query_senders: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.substrate_query_sender())
        .collect();
    let stealers: Vec<StealHandles> = scheds.iter().map(|s| s.pool_stealers()).collect();
    let host_op_senders: Vec<std::sync::mpsc::Sender<dreamvm_node_substrate::HostOp>> =
        scheds.iter().map(|s| s.raw_host_op_sender()).collect();
    let quiescence_wakes: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.quiescence_wake_handle())
        .collect();
    let crashdump_targets: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.crashdump_target())
        .collect();
    scheds[0].install_crashdump_targets(crashdump_targets);
    let cross_sched_activity = Arc::new(dreamvm_resources::CrossSchedulerActivity::new(n));

    // Every scheduler shares one PID directory. Process delivery resolves one
    // exact cell observation without mutably borrowing the owner, stages through
    // its stable producer, and posts the paired wake on the typed lane.
    // Scheduler-control traffic continues to use the raw per-scheduler inboxes.
    let dist_spawn_cleanup = scheds[0].process_table().dist_spawn_cleanup_registry();
    scheds[0]
        .process_table()
        .set_dist_spawn_cleanup_scheduler_shards(n);
    for scheduler in scheds.iter_mut() {
        scheduler
            .process_table_mut()
            .install_dist_spawn_cleanup_registry(Arc::clone(&dist_spawn_cleanup));
    }
    if scheds.len() > 1 {
        let pid_directory = scheds[0].process_table().pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let dist_routes = Arc::new(dist_routes);
        for (i, sched) in scheds.iter_mut().enumerate() {
            sched.install_dist_inbox_routes(Arc::clone(&dist_routes));
            sched.install_substrate_query_router(i, query_senders.clone(), notifies.clone());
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
            let migration_override = sched.migration_override();
            sched.install_routed_cross_sched_outbox(
                routed_senders.clone(),
                Box::new(move |pid| migration_override.get(pid)),
            );
            sched
                .process_table_mut()
                .install_cross_sched_activity(Arc::clone(&cross_sched_activity));
            // Install the producer directory and publish processes that existed
            // before sibling wiring. Later spawns publish themselves. Directory
            // absence is the delivery path's liveness check, so every live
            // process needs an entry even when it lives at its default home.
            sched
                .process_table_mut()
                .install_inbox_directory(Arc::clone(&inbox_directory));
            let existing_pids: Vec<DreamPid> = sched.process_table().iter_pids().collect();
            for pid in existing_pids {
                if let Some(proc) = sched.process_table().get(&pid) {
                    let generation = pid_directory
                        .directory_generation(&proc.pid)
                        .expect("a resident process retains a live directory generation");
                    pid_directory
                        .seed_initial_route(&proc.pid, generation, i, proc.inbox.producer())
                        .expect("scheduler assembly seeds a live process route");
                }
            }
            // Wake a destination after queueing scheduler-control traffic so a
            // parked worker does not wait for its next I/O polling interval.
            let notifies_for_i = notifies.clone();
            sched
                .process_table_mut()
                .set_cross_sched_waker(Box::new(move |home: usize| {
                    if let Some(n) = notifies_for_i.get(home) {
                        n.notify_one();
                    }
                }));
            // Balancing needs the complete run-queue and wake vectors. A worker
            // skips its own index when probing siblings. Fixed-placement tests
            // disable this state while keeping routing and migration available.
            if enable_steal {
                sched.install_steal_state(i, stealers.clone(), notifies.clone());
            }

            // Production builders publish overrides for processes placed before
            // sibling wiring when their actual owner differs from `pid.id() % N`.
            // Later spawns and migrations maintain their own residency entries.
            // Custom-resolver builders skip this step because the caller owns the
            // agreement between initial placement and its resolver. Default-home
            // residents need no override, keeping the common lookup inexpensive.
            if publish_residency {
                let override_dir = sched.migration_override();
                let domain = sched.vm_identity_domain().clone();
                let existing: Vec<_> = sched.process_table().iter_pids().collect();
                for pid in existing {
                    let Some(pid_term) = sched
                        .process_table()
                        .get(&pid)
                        .map(|process| process.pid.clone())
                    else {
                        continue;
                    };
                    if home_index(&pid_term, &domain, n) != Some(i) {
                        override_dir.set(pid_term, i);
                    }
                }
            }
        }
    }

    (notifies, stealers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::{AtomLimit, AtomTable};
    use dreamvm_bif_erlang::BifTable;
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_term::{TermPublicationPhase, VmIdentityRuntimeOwner};

    fn primary() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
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
        // With no siblings, local delivery stays on the direct process-table path.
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

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn global_halt_publication_enters_the_same_shutdown_authority() {
        let scheduler = primary();
        let env = scheduler.arc_environment();
        assert!(scheduler.request_global_halt(7, crate::environment::HaltKind::Drain));
        assert!(!scheduler.request_global_halt(
            9,
            crate::environment::HaltKind::Immediate
        ));
        assert_eq!(env.halt_cell.get(), Some((7, crate::environment::HaltKind::Drain)));
        let closing = env.term_domain_lifecycle_snapshot();
        assert_eq!(closing.phase, TermPublicationPhase::Closing);
        assert_eq!(closing.close_transitions, 1);
        drop(scheduler);
        assert_eq!(
            env.term_domain_lifecycle_snapshot().phase,
            TermPublicationPhase::Terminal
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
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
        let admitted = u32::try_from(partial_primary.process_table().len())
            .expect("startup process count fits +P");
        partial_primary
            .process_table()
            .set_max_processes(admitted + 1);
        let partial = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            SchedulerSet::build(partial_primary, 3)
        }));
        assert!(partial.is_err());
        let partial_terminal = partial_env.term_domain_lifecycle_snapshot();
        assert_eq!(partial_terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(partial_terminal.leases_acquired, 2);
        assert_eq!(partial_terminal.leases_released, 2);
        assert_eq!(partial_terminal.terminalizations, 1);
        assert!(!partial_identity.accepts_local_identity());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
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
        let primary = Scheduler::new(AtomTable::with_limit(limit), BifTable::new());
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
        let mut primary = primary();
        let limit =
            dreamvm_process::DistributedSpawnCleanupLimit::new(17).expect("non-zero cleanup limit");
        primary
            .process_table_mut()
            .set_dist_spawn_cleanup_limit(limit);
        let set = SchedulerSet::build(primary, 3);
        let shared = set.schedulers[0]
            .process_table()
            .dist_spawn_cleanup_registry();

        for scheduler in &set.schedulers {
            assert_eq!(scheduler.process_table().dist_spawn_cleanup_limit(), limit);
            assert!(Arc::ptr_eq(
                &shared,
                &scheduler.process_table().dist_spawn_cleanup_registry()
            ));
        }
    }

    #[test]
    fn cleanup_quarantine_waits_for_every_scheduler_nodedown_shard() {
        use dreamvm_process::{DistSpawnCleanupState, DistributedSpawnCleanupLimit};
        use erly_symbols::NodeName;

        let mut primary = primary();
        primary.process_table_mut().set_dist_spawn_cleanup_limit(
            DistributedSpawnCleanupLimit::new(1).expect("non-zero cleanup limit"),
        );
        let set = SchedulerSet::build(primary, 3);
        let domain = set.schedulers[0].vm_identity_domain().clone();
        let requester = domain.mint_pid(1, 0).expect("valid local pid");
        let peer = NodeName::parse("peer@host").expect("valid peer node");
        let cleanup = || DistSpawnCleanupState {
            peer_node: peer.clone(),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        };
        assert!(set.schedulers[0].process_table().record_dist_spawn_cleanup(
            requester.clone(),
            domain.mint_ref([1, 0, 0]).expect("valid local ref"),
            cleanup(),
        ));
        assert!(
            !set.schedulers[1].process_table().record_dist_spawn_cleanup(
                requester,
                domain.mint_ref([2, 0, 0]).expect("valid local ref"),
                cleanup(),
            )
        );

        for scheduler in set.schedulers.iter().take(2) {
            scheduler
                .process_table()
                .drop_dist_spawn_cleanup_for_node(&peer);
            assert!(
                scheduler
                    .process_table()
                    .dist_spawn_cleanup_peer_quarantined(&peer),
                "a fresh connection must wait for the remaining scheduler shard"
            );
        }
        set.schedulers[2]
            .process_table()
            .drop_dist_spawn_cleanup_for_node(&peer);
        assert!(
            !set.schedulers[0]
                .process_table()
                .dist_spawn_cleanup_peer_quarantined(&peer)
        );
    }

    #[test]
    fn cleanup_quarantine_crosses_pending_reply_migration_handoff() {
        use dreamvm_process::{
            DistSpawnCleanupState, DistSpawnReplyState, DistributedSpawnCleanupLimit, SpawnOpts,
        };
        use dreamvm_term::{OffHeapTerm, Term};
        use erly_symbols::NodeName;

        let mut primary = primary();
        primary.process_table_mut().set_dist_spawn_cleanup_limit(
            DistributedSpawnCleanupLimit::new(1).expect("non-zero cleanup limit"),
        );
        let mut set = SchedulerSet::build(primary, 2);
        let requester = set.schedulers[0]
            .process_table_mut()
            .spawn(SpawnOpts::default());
        let domain = set.schedulers[0].vm_identity_domain().clone();
        let request_ref = domain.mint_ref([10, 0, 0]).expect("valid request ref");
        let peer = NodeName::parse("peer@host").expect("valid peer node");
        assert!(
            set.schedulers[0]
                .process_table_mut()
                .record_dist_spawn_reply_state(
                    &requester,
                    request_ref.clone(),
                    DistSpawnReplyState {
                        peer_node: peer.clone(),
                        reply_tag: OffHeapTerm::detach(&Term::from(0i64)),
                        no_smsg: false,
                        no_emsg: false,
                        link: true,
                        monitor: true,
                        monitor_tag: None,
                    },
                )
        );

        let cleanup = || DistSpawnCleanupState {
            peer_node: peer.clone(),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        };
        assert!(set.schedulers[0].process_table().record_dist_spawn_cleanup(
            domain.mint_pid(100, 0).expect("valid local pid"),
            domain.mint_ref([11, 0, 0]).expect("valid local ref"),
            cleanup(),
        ));
        assert!(
            !set.schedulers[0].process_table().record_dist_spawn_cleanup(
                domain.mint_pid(101, 0).expect("valid local pid"),
                domain.mint_ref([12, 0, 0]).expect("valid local ref"),
                cleanup(),
            )
        );

        let migrating = set.schedulers[0]
            .process_table_mut()
            .pack_for_migration(&requester)
            .expect("pending reply ownership remains migratable");
        for scheduler in &mut set.schedulers {
            scheduler
                .process_table_mut()
                .resolve_dist_spawn_nodedown(&peer);
            scheduler
                .process_table()
                .drop_dist_spawn_cleanup_for_node(&peer);
        }
        assert!(
            set.schedulers[0]
                .process_table()
                .dist_spawn_cleanup_peer_quarantined(&peer)
        );

        set.schedulers[1]
            .process_table_mut()
            .install_migrated(migrating);
        assert!(
            !set.schedulers[1]
                .process_table()
                .has_dist_spawn_reply_state(&requester, &request_ref)
        );
        assert!(
            !set.schedulers[0]
                .process_table()
                .dist_spawn_cleanup_peer_quarantined(&peer)
        );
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
    fn n4_set_routes_a_sibling_owned_send_off_the_local_table() {
        // Each process table uses the same base resolver after wiring.
        let set = SchedulerSet::build(primary(), 4);
        // id 6 homes on scheduler index 2 (6 % 4 == 2).
        let pid = set.schedulers[0]
            .vm_identity_domain()
            .mint_pid(6, 0)
            .expect("valid local pid");
        assert!(
            !set.schedulers[0].process_table().home_is_local(&pid),
            "scheduler 0 does not own pid id 6 (homes on 2)"
        );
        assert!(
            set.schedulers[2].process_table().home_is_local(&pid),
            "scheduler 2 owns pid id 6 (6 % 4 == 2)"
        );
    }

    #[test]
    fn build_siblings_for_wires_borrowed_primary_like_build() {
        let mut prim = primary();
        let siblings = SchedulerSet::build_siblings_for(&mut prim, 4, /* enable_steal */ true);

        assert_eq!(siblings.len(), 3, "n=4 yields 3 siblings");
        let ids: Vec<u32> = siblings.iter().map(|s| s.scheduler_id().get()).collect();
        assert_eq!(ids, vec![2, 3, 4], "sibling ids follow the primary");

        // The borrowed primary observes the shared scheduler count.
        assert_eq!(prim.scheduler_count(), 4);

        // The primary routes pids assigned to siblings through its outbox.
        assert!(
            prim.process_table().has_cross_sched_outbox(),
            "the borrowed primary gets the cross-scheduler outbox installed"
        );
        let pid = prim
            .vm_identity_domain()
            .mint_pid(6, 0)
            .expect("valid local pid"); // 6 % 4 == 2 -> not home on the primary
        assert!(
            !prim.process_table().home_is_local(&pid),
            "primary does not own pid id 6 (homes on sibling index 2) after wiring"
        );
        // A pid assigned to the primary stays local (id 8 % 4 == 0).
        let local = prim
            .vm_identity_domain()
            .mint_pid(8, 0)
            .expect("valid local pid");
        assert!(
            prim.process_table().home_is_local(&local),
            "primary owns pid id 8 (8 % 4 == 0)"
        );
    }

    #[test]
    fn build_siblings_for_is_inert_at_n1() {
        let mut prim = primary();
        let siblings = SchedulerSet::build_siblings_for(&mut prim, 1, true);
        assert!(siblings.is_empty(), "n=1 yields no siblings");
        assert!(
            !prim.process_table().has_cross_sched_outbox(),
            "n=1 installs no cross-scheduler outbox"
        );
    }
}
