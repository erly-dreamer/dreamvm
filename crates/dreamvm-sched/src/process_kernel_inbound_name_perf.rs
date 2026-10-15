//! Natural selected exits with constructed, production-admitted name bindings.
use super::*;
use std::collections::HashSet;
use std::sync::mpsc;

const PREPARE: Duration = Duration::from_secs(600);
const WORK: Duration = Duration::from_secs(180);
const TEARDOWN: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Exit,
    Demonitor,
    Peer,
}

#[derive(Clone)]
struct Binding {
    peer: erly_symbols::NodeName,
    reference: DreamRef,
    target: DreamPid,
}

impl Binding {
    fn new(owner: usize, slot: usize, peer: &str, target: &DreamPid) -> Self {
        Self {
            peer: erly_symbols::NodeName::parse(peer).unwrap(),
            // Stable external provenance deliberately differs from transport.
            reference: DreamRef::external(
                erly_symbols::Ref::new(
                    erly_symbols::Atom::known("selected_exit_reference@host"),
                    4,
                    &[owner as u32 + 1, 0, slot as u32],
                )
                .unwrap(),
            ),
            target: target.clone(),
        }
    }
    fn install(&self, scheduler: &mut crate::Scheduler) {
        let state = scheduler.kernel.state_mut();
        let prepared = state
            .prepare_inbound_dist_name_monitor_bind(
                self.peer.clone(),
                self.reference.clone(),
                self.target.clone(),
            )
            .unwrap_or_else(|error| panic!("actual binding admission: {error:?}"));
        state.commit_inbound_dist_name_monitor_bind(prepared);
    }
    fn assert_present(&self, scheduler: &crate::Scheduler) {
        assert_eq!(
            scheduler
                .kernel
                .state()
                .inbound_dist_name_monitor_target(&self.peer, &self.reference),
            Some(self.target.clone())
        );
    }
    fn assert_absent(&self, scheduler: &crate::Scheduler) {
        assert!(
            scheduler
                .kernel
                .state()
                .inbound_dist_name_monitor_target(&self.peer, &self.reference)
                .is_none()
        );
    }
    fn demonitor(&self, scheduler: &mut crate::Scheduler) {
        assert!(
            scheduler
                .kernel
                .state_mut()
                .commit_inbound_dist_name_demonitor(&self.peer, &self.reference, &self.target)
        );
        self.assert_absent(scheduler);
    }
}

fn take_pending(scheduler: &mut crate::Scheduler, expected: &[Binding]) {
    let pending = scheduler
        .kernel
        .state_mut()
        .take_pending_dist_name_monitor_binds();
    assert_eq!(pending.len(), expected.len());
    for (actual, expected) in pending.iter().zip(expected) {
        assert_eq!(actual.peer_node, expected.peer);
        assert_eq!(actual.ref_, expected.reference);
        assert_eq!(actual.target, expected.target);
    }
}

fn pin(cpu: usize) {
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), set);
}

fn physically_present(scheduler: &crate::Scheduler, pid: &DreamPid) -> bool {
    let mut present = false;
    // Unlike live-only getters, the original complete Store census includes
    // retained closing bodies, even after directory withdrawal.
    scheduler.kernel.residents.visit_residents(|process| {
        present |= process.pid == *pid;
    });
    present
}

fn assert_retired(scheduler: &crate::Scheduler, pid: &DreamPid) {
    assert!(!physically_present(scheduler, pid));
    assert!(!scheduler.kernel.contains_resident(pid));
    assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
    assert!(!scheduler.kernel.resident_has_pending_owner_exit(pid));
    assert!(!scheduler.kernel.resident_has_pending_service(pid));
}

fn assert_quiescent(scheduler: &mut crate::Scheduler) {
    assert!(!scheduler.kernel.has_beam_tasks());
    assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
    assert_eq!(scheduler.kernel.pending_resident_service_len(), 0);
    assert_eq!(scheduler.kernel.pending_resident_action_len(), 0);
    take_pending(scheduler, &[]);
}

fn retire_helper(scheduler: &mut crate::Scheduler, pid: &DreamPid) {
    assert!(scheduler.kernel.contains_resident(pid));
    assert!(scheduler.kernel.state().live_set_handle().contains(pid));
    let selected = match scheduler.kernel.select_resident_halt(pid).unwrap() {
        ResidentHaltStart::Ready(selected) => selected,
        ResidentHaltStart::Missing => panic!("background resident remains admitted"),
    };
    // Background teardown uses explicit halt. Every work target instead runs
    // real BEAM code through selected natural exit.
    scheduler.kernel.finish_selected_halt_terminal(selected);
    assert_retired(scheduler, pid);
}

enum Command {
    Prepare(Instant),
    Run(Instant, Arc<Vec<Binding>>),
    BeginTeardown(Instant),
    Clear,
    Retire,
    Stop,
}
enum Report {
    Ready(usize),
    Prepared(usize, Vec<Binding>, usize, u128),
    Done(usize, Vec<(u32, u32)>, usize, u64, usize),
    Cleared,
    Retired(usize),
    Failed(usize),
}
fn receive(commands: &mpsc::Receiver<Command>, deadline: Instant) -> Command {
    commands
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap()
}
fn report(reports: &mpsc::Receiver<Report>, deadline: Instant) -> Report {
    let result = reports
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap();
    if let Report::Failed(owner) = result {
        panic!("selected-exit owner {owner} failed");
    }
    result
}
#[derive(Clone, Copy)]
struct Input {
    work: Work,
    retained: usize,
    prefill: usize,
    target_keys: usize,
    total: usize,
}

fn worker(
    mut scheduler: crate::Scheduler,
    owner: usize,
    homes: usize,
    cpu: usize,
    input: Input,
    commands: mpsc::Receiver<Command>,
    reports: &mpsc::Sender<Report>,
) {
    pin(cpu);
    scheduler.kernel.claim_resident_home().unwrap();
    assert_eq!(scheduler.scheduler_id().0 as usize, owner + 1);
    reports.send(Report::Ready(owner)).unwrap();
    let Command::Prepare(deadline) = receive(&commands, Instant::now() + PREPARE) else {
        panic!("prepare phase")
    };
    let started = Instant::now();
    if owner == 0 {
        let parsed = dreamvm_loader::parse_beam(include_bytes!(
            "../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam"
        ))
        .unwrap();
        let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
    }
    let mut background = Vec::new();
    let mut bindings = Vec::new();
    for index in (owner..input.prefill.min(64)).step_by(homes) {
        let pid = scheduler.kernel.admit_runtime_helper();
        assert!(scheduler.kernel.contains_resident(&pid));
        assert!(scheduler.kernel.state().live_set_handle().contains(&pid));
        let name = scheduler
            .atom_table()
            .intern(&format!("selected_exit_background_{index}"))
            .unwrap();
        scheduler
            .kernel
            .register_child_name(name.clone(), pid.clone())
            .unwrap();
        assert!(matches!(scheduler.kernel.state().whereis_name(&name),
            Some(dreamvm_process::RegName::Pid(ref actual)) if actual == &pid));
        background.push((name, pid));
    }
    for index in (owner..input.prefill).step_by(homes) {
        assert!(Instant::now() < deadline, "binding preparation deadline");
        let (name, pid) = &background[(index / homes) % background.len()];
        assert!(matches!(scheduler.kernel.state().whereis_name(name),
            Some(dreamvm_process::RegName::Pid(ref actual)) if actual == pid));
        let binding = Binding::new(owner, index, "selected_exit_retained_peer@host", pid);
        binding.install(&mut scheduler);
        bindings.push(binding);
    }
    take_pending(&mut scheduler, &bindings);
    let mut retained = Vec::new();
    for (index, binding) in (owner..input.prefill).step_by(homes).zip(bindings) {
        if index < input.retained {
            retained.push(binding);
        } else {
            binding.demonitor(&mut scheduler);
        }
    }
    assert!(Instant::now() < deadline, "preparation shared deadline");
    reports
        .send(Report::Prepared(
            owner,
            retained.clone(),
            background.len(),
            started.elapsed().as_millis(),
        ))
        .unwrap();
    let Command::Run(deadline, all_retained) = receive(&commands, deadline) else {
        panic!("work phase")
    };
    for binding in all_retained.iter() {
        binding.assert_present(&scheduler);
    }
    let slots_before = scheduler.logical_slot_clock;
    let mut numbers = HashSet::new();
    let mut removed_keys = 0;
    for _ in 0..input.total / homes {
        assert!(Instant::now() < deadline, "selected-exit work deadline");
        let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
        let dispatch = scheduler
            .env
            .modules
            .acquire_current_dispatch(&module)
            .unwrap();
        let pid = scheduler.spawn_activated_module(
            dispatch,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("run").unwrap(),
                args: vec![OwnedTerm::portable_small(0).unwrap()],
            },
            SpawnOpts::default(),
        );
        assert!(
            numbers.insert((pid.id(), pid.serial())),
            "target numeric identity is not reused"
        );
        assert!(scheduler.kernel.contains_resident(&pid));
        assert!(scheduler.kernel.state().live_set_handle().contains(&pid));
        let name = scheduler
            .atom_table()
            .intern(&format!("selected_exit_current_{owner}"))
            .unwrap();
        scheduler
            .kernel
            .register_child_name(name.clone(), pid.clone())
            .unwrap();
        assert!(matches!(scheduler.kernel.state().whereis_name(&name),
            Some(dreamvm_process::RegName::Pid(ref actual)) if actual == &pid));
        let key_count = match input.work {
            Work::Exit => input.target_keys,
            Work::Demonitor => 1,
            Work::Peer => 2,
        };
        let target_bindings: Vec<_> = (0..key_count)
            .map(|slot| {
                // Reuse exact slots only after previous physical retirement and
                // getter absence. Distinct owner peers isolate concurrent cleanup.
                let peer = format!(
                    "selected_exit_owner_{owner}_peer_{}@host",
                    usize::from(input.work == Work::Peer && slot == 1)
                );
                Binding::new(
                    owner,
                    100_000 + if input.work == Work::Peer { 0 } else { slot },
                    &peer,
                    &pid,
                )
            })
            .collect();
        for binding in &target_bindings {
            binding.install(&mut scheduler);
        }
        take_pending(&mut scheduler, &target_bindings);
        match input.work {
            Work::Exit => {}
            Work::Demonitor => target_bindings[0].demonitor(&mut scheduler),
            Work::Peer => {
                let removed = scheduler
                    .kernel
                    .state_mut()
                    .cancel_inbound_dist_name_monitors_for_peer(&target_bindings[0].peer);
                assert_eq!(removed.len(), 1);
                assert_eq!(removed[0].0, target_bindings[0].reference);
                assert_eq!(removed[0].1, pid);
                target_bindings[0].assert_absent(&scheduler);
                target_bindings[1].assert_present(&scheduler);
                target_bindings[1].demonitor(&mut scheduler);
            }
        }
        let value = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
        assert!(
            matches!(value, erly_etf::Term::SmallInteger(0))
                || matches!(value, erly_etf::Term::Integer(ref n) if i64::from(*n) == 0)
        );
        // A value alone cannot certify original physical close/retry cleanup.
        while physically_present(&scheduler, &pid)
            || scheduler.kernel.pending_owner_exit_retry_len() != 0
            || scheduler.kernel.pending_resident_service_len() != 0
            || scheduler.kernel.pending_resident_action_len() != 0
        {
            assert!(Instant::now() < deadline, "physical close deadline");
            match scheduler.run_one() {
                crate::RunResult::Drained => {}
                crate::RunResult::ResidentActionWait(blocked) => assert_eq!(blocked, pid),
                other => panic!("unexpected post-result service outcome: {other:?}"),
            }
        }
        assert_retired(&scheduler, &pid);
        assert!(scheduler.kernel.state().whereis_name(&name).is_none());
        assert_quiescent(&mut scheduler);
        for binding in &target_bindings {
            binding.assert_absent(&scheduler);
        }
        removed_keys += key_count;
    }
    for binding in all_retained.iter() {
        binding.assert_present(&scheduler);
    }
    assert_quiescent(&mut scheduler);
    let mut numbers: Vec<_> = numbers.into_iter().collect();
    numbers.sort_unstable();
    reports
        .send(Report::Done(
            owner,
            numbers,
            removed_keys,
            scheduler.logical_slot_clock.wrapping_sub(slots_before),
            background.len(),
        ))
        .unwrap();
    // Targets run a scalar, non-spawning function and bindings contain only
    // constructed metadata (no actual monitor fanout). No other home needs
    // this owner's service to finish; wait under the original work deadline.
    let Command::BeginTeardown(teardown) = receive(&commands, deadline) else {
        panic!("teardown phase")
    };
    loop {
        match receive(&commands, teardown) {
            Command::Clear => {
                assert_eq!(owner, 0);
                assert!(Instant::now() < teardown);
                scheduler
                    .kernel
                    .state_mut()
                    .clear_pending_distribution_incarnation();
                for binding in all_retained.iter() {
                    binding.assert_absent(&scheduler);
                }
                reports.send(Report::Cleared).unwrap();
            }
            Command::Retire => {
                for binding in all_retained.iter() {
                    binding.assert_absent(&scheduler);
                }
                let helpers: Vec<_> = background.iter().map(|(_, pid)| pid.clone()).collect();
                for (name, pid) in background.drain(..) {
                    assert!(Instant::now() < teardown, "background retirement deadline");
                    retire_helper(&mut scheduler, &pid);
                    assert!(scheduler.kernel.state().whereis_name(&name).is_none());
                }
                for pid in &helpers {
                    assert_retired(&scheduler, pid);
                }
                assert_quiescent(&mut scheduler);
                reports.send(Report::Retired(owner)).unwrap();
            }
            Command::Stop => break,
            _ => panic!("one preparation and work command per owner"),
        }
    }
    drop(retained);
    drop(all_retained);
    drop(scheduler);
}

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let work = match read("DREAM_NAME_EXIT_WORK").as_str() {
        "exit" => Work::Exit,
        "demonitor" => Work::Demonitor,
        "peer" => Work::Peer,
        _ => panic!("unknown selected-exit workload"),
    };
    let input = Input {
        work,
        retained: read("DREAM_NAME_EXIT_RETAINED").parse().unwrap(),
        prefill: read("DREAM_NAME_EXIT_PREFILL").parse().unwrap(),
        target_keys: read("DREAM_NAME_EXIT_TARGET_KEYS").parse().unwrap(),
        total: read("DREAM_NAME_EXIT_TOTAL").parse().unwrap(),
    };
    let cpus: Vec<usize> = read("DREAM_NAME_EXIT_CPUS")
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let homes = cpus.len();
    assert!(matches!(homes, 1 | 4));
    assert!(matches!(input.total, 4 | 1024) && input.total.is_multiple_of(homes));
    assert!(input.retained <= input.prefill && input.prefill <= 65536);
    assert!(matches!(input.target_keys, 0 | 1 | 64));
    assert!(input.work == Work::Exit || input.target_keys == 0);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let environment = primary.arc_environment();
    let domain = primary.vm_identity_domain().clone();
    let directory = primary.kernel.state().pid_directory_handle();
    let live = primary.kernel.state().live_set_handle();
    let schedulers = crate::SchedulerSet::build(primary, homes).into_schedulers();
    // No syscall or distribution transport is exercised. The entered original
    // runtime handle supplies ordinary scheduler assembly/destruction context.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (reports, events) = mpsc::channel();
    let totals = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (owner, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            assert!(Arc::ptr_eq(&scheduler.arc_environment(), &environment));
            assert!(scheduler.vm_identity_domain().same_vm(&domain));
            assert!(Arc::ptr_eq(
                &scheduler.kernel.state().pid_directory_handle(),
                &directory
            ));
            assert!(Arc::ptr_eq(
                &scheduler.kernel.state().live_set_handle(),
                &live
            ));
            let (send, receive) = mpsc::channel();
            commands.push(send);
            let reports = reports.clone();
            let runtime = &runtime;
            workers.push(
                std::thread::Builder::new()
                    .name(format!("selected-exit-{owner}"))
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let _entered = runtime.handle().enter();
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            worker(scheduler, owner, homes, cpu, input, receive, &reports)
                        }));
                        if let Err(incident) = result {
                            let _ = reports.send(Report::Failed(owner));
                            std::panic::resume_unwind(incident);
                        }
                    })
                    .unwrap(),
            );
        }
        drop(reports);
        let ready = Instant::now() + PREPARE;
        let mut seen = vec![false; homes];
        for _ in 0..homes {
            let Report::Ready(owner) = report(&events, ready) else {
                panic!("ready receipt")
            };
            assert!(!std::mem::replace(&mut seen[owner], true));
        }
        let prepare = Instant::now() + PREPARE;
        for command in &commands {
            command.send(Command::Prepare(prepare)).unwrap();
        }
        seen.fill(false);
        let mut all = Vec::new();
        let mut target_owners = 0;
        let mut retained_targets = 0;
        for _ in 0..homes {
            let Report::Prepared(owner, retained, targets, elapsed) = report(&events, prepare)
            else {
                panic!("prepared receipt")
            };
            assert!(!std::mem::replace(&mut seen[owner], true));
            assert_eq!(
                retained.len(),
                (owner..input.retained).step_by(homes).count()
            );
            println!(
                "preparation_owner={owner} setup_elapsed_ms={elapsed} retained_bindings={} named_targets={targets}",
                retained.len()
            );
            all.extend(retained);
            target_owners += usize::from(targets > 0);
            retained_targets += targets;
        }
        assert_eq!(all.len(), input.retained);
        let all = Arc::new(all);
        let work = Instant::now() + WORK;
        for command in &commands {
            command.send(Command::Run(work, Arc::clone(&all))).unwrap();
        }
        seen.fill(false);
        let mut total = 0;
        let mut all_numbers = HashSet::new();
        let mut key_total = 0;
        let mut slot_total = 0;
        for _ in 0..homes {
            let Report::Done(owner, numbers, keys, slots, backgrounds) = report(&events, work)
            else {
                panic!("done receipt")
            };
            assert!(!std::mem::replace(&mut seen[owner], true));
            assert_eq!(numbers.len(), input.total / homes);
            assert_eq!(
                backgrounds,
                (owner..input.prefill.min(64)).step_by(homes).count()
            );
            total += numbers.len();
            key_total += keys;
            slot_total += slots;
            for number in numbers {
                assert!(
                    all_numbers.insert(number),
                    "no target numeric identity is reused across homes"
                );
            }
        }
        assert_eq!(total, input.total);
        assert_eq!(all_numbers.len(), total);
        let expected_keys = match input.work {
            Work::Exit => input.target_keys,
            Work::Demonitor => 1,
            Work::Peer => 2,
        } * total;
        assert_eq!(key_total, expected_keys);
        let teardown = Instant::now() + TEARDOWN;
        for command in &commands {
            command.send(Command::BeginTeardown(teardown)).unwrap();
        }
        commands[0].send(Command::Clear).unwrap();
        assert!(matches!(report(&events, teardown), Report::Cleared));
        for command in &commands {
            command.send(Command::Retire).unwrap();
        }
        seen.fill(false);
        for _ in 0..homes {
            let Report::Retired(owner) = report(&events, teardown) else {
                panic!("retirement receipt")
            };
            assert!(!std::mem::replace(&mut seen[owner], true));
        }
        for command in commands {
            command.send(Command::Stop).unwrap();
        }
        for worker in workers {
            worker.join().unwrap();
        }
        (
            total,
            key_total,
            slot_total,
            retained_targets,
            target_owners,
        )
    });
    println!(
        "ordinary_library=true observers=false test=false shared_vm=true shared_environment=true shared_directory=true shared_liveset=true homes={homes} home_ids={} input_total={} retained_bindings={} prefill_bindings={} background_named_targets={} background_owner_count={} target_key_slots={} work={:?} physical_retired={} pending_empty=true slots={} stack_bytes={} work_digest={}:{}:{}",
        (1..=homes)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(":"),
        input.total,
        input.retained,
        input.prefill,
        totals.3,
        totals.4,
        input.target_keys,
        input.work,
        totals.0,
        totals.2,
        crate::BEAM_INTERP_STACK_SIZE,
        totals.0,
        totals.1,
        input.retained
    );
}
