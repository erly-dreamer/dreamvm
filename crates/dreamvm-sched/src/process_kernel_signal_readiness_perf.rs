//! Ordinary Scheduler work with genuinely published, retained mailbox prefixes.
//! Setup, synchronous publication, fixed work, result checks and retirement are all
//! included in whole-command measurements; this does not isolate signal_iter.
use super::*;
use erly_etf::Term;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);
const PREPARATION_DEADLINE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Ordinary,
    System,
    Kill,
    Idle,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Prepared,
    Done,
    Failed,
}

fn pin(cpu: usize) {
    let mut mask = rustix::thread::CpuSet::new();
    mask.set(cpu);
    rustix::thread::sched_setaffinity(None, &mask).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), mask);
}

fn activate(scheduler: &mut crate::Scheduler, bytes: &[u8]) {
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
}

fn spawn(
    scheduler: &mut crate::Scheduler,
    module: &str,
    function: &str,
    arguments: &[Term],
) -> DreamPid {
    let module = scheduler.atom_table().intern(module).unwrap();
    let owner = scheduler
        .env
        .modules
        .acquire_current_dispatch(&module)
        .unwrap();
    let function = scheduler.atom_table().intern(function).unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, arguments)
        .unwrap();
    scheduler.spawn_activated_module(owner, entry, SpawnOpts {
        scheduler_binding: core::num::NonZeroUsize::new(scheduler.scheduler_id().get() as usize),
        ..SpawnOpts::default()
    })
}

fn publish_prefix(
    scheduler: &mut crate::Scheduler,
    target: &DreamPid,
    prefix: usize,
    deadline: Instant,
) {
    // Reuse the ordinary mailbox-await publisher and source identity. Each
    // envelope synchronously enters the stopped destination's complete root
    // inventory; this does not enqueue an arrival for the later Service drain.
    for ordinal in 0..prefix {
        assert!(Instant::now() < deadline, "prefix preparation deadline");
        let message = Term::Integer(i32::try_from(ordinal).unwrap());
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &message,
            scheduler.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(4096, 1024 * 1024),
        )
        .unwrap();
        let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
            recipe,
            dreamvm_resources::StagedToken::Reset,
            false,
            dreamvm_resources::SelectedMessageFrom::Process(target.clone()),
        );
        assert!(
            scheduler
                .kernel
                .publish_selected_message_envelope(target, envelope, true)
                .unwrap()
                .is_some()
        );
    }
    // Preserve the production stopped-resident Service drain. With no arrival
    // claim it returns without another import; it executes no fixture instructions.
    assert!(matches!(
        scheduler
            .kernel
            .drain_selected_resident_staging_with_intent(
                target,
                Some(&mut scheduler.io.port_table),
                ResidentStagedDrainIntent::Service,
                None,
                None,
            ),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false
        }
    ));
    assert!(!scheduler.kernel.resident_has_staged_ingress(target));
    assert_eq!(
        scheduler.kernel.with_resident(target, |process| {
            (process.inbox.message_len(), process.inbox.signal_len())
        }),
        Some((prefix, 0)),
        "all accepted prefix messages are synchronously published before fixed work"
    );
    assert!(Instant::now() < deadline, "prefix preparation deadline");
}

fn drive(
    scheduler: &mut crate::Scheduler,
    target: Option<&DreamPid>,
    work: Work,
    prefix: usize,
    count: usize,
    deadline: Instant,
) -> (u64, usize) {
    let start_slot = scheduler.logical_slot_clock;
    if work == Work::Idle {
        for _ in 0..count {
            assert!(
                Instant::now() < deadline,
                "real idle consumer completion deadline"
            );
            assert!(matches!(scheduler.run_one(), crate::RunResult::Drained));
        }
        return (scheduler.logical_slot_clock - start_slot, 0);
    }
    let target = target.unwrap();
    let control = match work {
        Work::System | Work::Kill => Some(spawn(
            scheduler,
            "dreamvm_native_get_state_mailbox",
            if work == Work::System {
                "gc_requester"
            } else {
                "kill_monitored"
            },
            &[Term::Pid(target.to_erly())],
        )),
        _ => None,
    };
    let mut target_done = false;
    let mut target_exit_seen = false;
    let mut control_done = control.is_none();
    let live = scheduler.kernel.state().live_set_handle();
    while !target_done || !control_done {
        assert!(
            Instant::now() < deadline,
            "real signal consumer completion deadline"
        );
        if !target_done {
            match scheduler
                .kernel
                .with_resident(target, |process| process.inbox.message_len())
            {
                Some(messages) => assert_eq!(
                    messages, prefix,
                    "the real computation never consumes its unmatched prefix"
                ),
                None => {
                    assert_eq!(
                        work,
                        Work::Kill,
                        "only the monitored kill control permits retirement before an active completion"
                    );
                    assert!(
                        scheduler.kernel.resident_has_pending_owner_exit(target)
                            || (!scheduler.kernel.contains_resident(target)
                                && !live.contains(target)),
                        "an absent kill target must retain its exact terminal purpose or be physically retired"
                    );
                }
            }
        }
        std::hint::black_box(&mut *scheduler);
        match scheduler.run_one() {
            crate::RunResult::Exited(pid, reason, value) if &pid == target => {
                assert!(!target_done && !target_exit_seen);
                target_exit_seen = true;
                if work == Work::Kill {
                    let crate::SchedulerExitReason::Abnormal(reason) = reason else {
                        panic!("direct kill must retire the original target abnormally")
                    };
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(reason).unwrap(),
                        Term::Atom(erly_symbols::Atom::known("killed"))
                    );
                } else {
                    assert!(matches!(reason, crate::SchedulerExitReason::Normal));
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Integer(i32::try_from(count).unwrap())
                    );
                    target_done = true;
                }
            }
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                if control.as_ref() == Some(&pid) =>
            {
                assert!(!control_done);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).unwrap(),
                    Term::Atom(erly_symbols::Atom::known(if work == Work::System {
                        "ok"
                    } else {
                        "true"
                    }))
                );
                control_done = true;
            }
            crate::RunResult::Exited(pid, reason, _) => {
                panic!("unexpected exit {pid:?}: {reason:?}")
            }
            crate::RunResult::Exception(pid, error) => {
                panic!("fixture exception {pid:?}: {error:?}")
            }
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("fixture stopped VM")
            }
            _ => {}
        }
        // An unselected target can close without an active RunResult. Only
        // the real monitor's exact Ref/Pid/killed receipt, certified by the
        // control's true return, may finish this kill control. DOWN may precede
        // final physical close, so keep driving the same absolute work budget.
        if work == Work::Kill
            && control_done
            && scheduler.kernel.with_resident(target, |_| ()).is_none()
            && !scheduler.kernel.contains_resident(target)
            && !live.contains(target)
        {
            target_done = true;
        }
    }
    assert!(scheduler.kernel.resident_pid(target).is_none());
    assert!(!live.contains(target));
    if let Some(control) = control {
        assert!(scheduler.kernel.resident_pid(&control).is_none());
        assert!(!live.contains(&control));
    }
    assert!(!scheduler.kernel.has_beam_tasks());
    let slots = scheduler.logical_slot_clock - start_slot;
    if matches!(work, Work::Ordinary | Work::System) {
        assert!(
            slots > 64,
            "the real computation must span repeated ordinary slots"
        );
    }
    (slots, 1 + usize::from(work != Work::Ordinary))
}

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let name = read("DREAM_SIGNAL_ITER_WORK");
    let work = match name.as_str() {
        "ordinary" => Work::Ordinary,
        "system" => Work::System,
        "kill" => Work::Kill,
        "idle" => Work::Idle,
        _ => panic!("unknown signal consumer"),
    };
    let prefix: usize = read("DREAM_SIGNAL_ITER_PREFIX").parse().unwrap();
    let total: usize = read("DREAM_SIGNAL_ITER_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_SIGNAL_ITER_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    let owners = cpus.len();
    assert!(matches!(owners, 1 | 4));
    assert!(matches!(prefix, 0 | 1 | 1024 | 100000));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(owners));
    assert!(work == Work::Idle || total / owners >= 1_048_576);
    assert!(work != Work::Idle || prefix == 0);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let environment = primary.arc_environment();
    let domain = primary.vm_identity_domain().clone();
    let live = primary.kernel.state().live_set_handle();
    let directory = primary.kernel.state().pid_directory_handle();
    let schedulers = crate::SchedulerSet::build(primary, owners).into_schedulers();
    let (report, events) = mpsc::channel();
    let receipts = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (owner, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, command) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let environment = Arc::clone(&environment);
            let domain = domain.clone();
            let live = Arc::clone(&live);
            let directory = Arc::clone(&directory);
            workers.push(std::thread::Builder::new()
                .name(format!("signal-readiness-{owner}"))
                .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        pin(cpu);
                        scheduler.kernel.claim_resident_home().unwrap();
                        assert_eq!(scheduler.scheduler_id().get() as usize, owner + 1);
                        assert!(scheduler.vm_identity_domain().same_vm(&domain));
                        assert!(Arc::ptr_eq(&scheduler.arc_environment(), &environment));
                        assert!(Arc::ptr_eq(&scheduler.kernel.state().live_set_handle(), &live));
                        assert!(Arc::ptr_eq(&scheduler.kernel.state().pid_directory_handle(), &directory));
                        if owner == 0 {
                            for bytes in [
                                include_bytes!("../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam").as_slice(),
                                include_bytes!("../../dreamvm-test-fixtures/fixtures/dreamvm_native_get_state_mailbox.beam").as_slice(),
                                include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
                                include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
                            ] { activate(&mut scheduler, bytes); }
                        }
                        report.send((Phase::Ready, owner)).unwrap();
                        let preparation_deadline = command.recv_timeout(DEADLINE).unwrap();
                        let preparation_started = Instant::now();
                        let target = (work != Work::Idle).then(|| spawn(&mut scheduler,
                            "jit_tailchain", "run", &[Term::Integer(i32::try_from(total / owners).unwrap())]));
                        if let Some(target) = &target { publish_prefix(&mut scheduler, target, prefix, preparation_deadline); }
                        let preparation_elapsed_ns = preparation_started.elapsed().as_nanos();
                        report.send((Phase::Prepared, owner)).unwrap();
                        // A fast home must retain its target while slower homes
                        // finish the same globally bounded preparation phase.
                        let work_deadline = command.recv_timeout(preparation_deadline.saturating_duration_since(Instant::now())).unwrap();
                        let (slots, completions) = drive(&mut scheduler, target.as_ref(), work, prefix, total / owners, work_deadline);
                        report.send((Phase::Done, owner)).unwrap();
                        command.recv_timeout(DEADLINE).unwrap();
                        (owner, slots, completions, preparation_elapsed_ns)
                    }));
                    match result {
                        Ok(result) => result,
                        Err(panic) => {
                            let _ = report.send((Phase::Failed, owner));
                            std::panic::resume_unwind(panic)
                        }
                    }
                }).unwrap());
        }
        let mut phase_deadline = Instant::now() + DEADLINE;
        for phase in [Phase::Ready, Phase::Prepared, Phase::Done] {
            let mut seen = vec![false; owners];
            for _ in 0..owners {
                let (actual, owner) = events
                    .recv_timeout(phase_deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                assert_eq!(actual, phase);
                assert!(!std::mem::replace(&mut seen[owner], true));
            }
            phase_deadline = Instant::now()
                + if phase == Phase::Ready {
                    PREPARATION_DEADLINE
                } else {
                    DEADLINE
                };
            for command in &commands {
                command.send(phase_deadline).unwrap();
            }
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (owner, slots, completions, preparation_elapsed_ns) in receipts {
        assert_eq!(
            completions,
            match work {
                Work::Idle => 0,
                Work::Ordinary => 1,
                _ => 2,
            }
        );
        println!(
            "owner={owner} home={} prefix_per_home_before_work={prefix} initial_signals=0 logical_slots={slots} completions={completions} original_retired=true preparation_elapsed_ns={preparation_elapsed_ns}",
            owner + 1
        );
    }
    println!(
        "ordinary_library=true test=false observers=false topology=shared-vm-scheduler-set owners={owners} stack_bytes={} work={name} prefix_per_home={prefix} input_total={total} cpus={cpus:?} whole_command_setup_teardown=true",
        crate::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={name}:{prefix}:{total}:{owners}");
}
