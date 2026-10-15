//! Fixed real registered writes through the committed apply_sequence fixture.
//! Counters include input/result publication, scheduler execution, verification
//! and resource cleanup. Independent VM controls and one-VM shared-buffer
//! controls declare their topology separately.

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use dreamvm_code_server::ActivatedExecutionModule;
    use dreamvm_resources::prim_buffer::PrimBufferResource;
    use dreamvm_sched::{EntryPoint, Scheduler};
    use dreamvm_term::{OwnedBinaryBytes, OwnedTerm, PreparedTermBuildPlan};
    use erly_symbols::Atom;

    const ALIAS: &str = "dream_prim_buffer_native";
    const REPEAT: usize = 32;
    const DEADLINE: Duration = Duration::from_secs(30);

    #[derive(Clone, Copy, Debug)]
    enum Case {
        Small,
        Flush,
        Below,
        Seeded,
        Direct,
        Large,
        LargeCohort,
        Partial,
    }

    impl Case {
        fn shape(self) -> (usize, usize) {
            match self {
                Self::Small => (1, 8),
                Self::Flush => (1, 700),
                Self::Below => (1, 1023),
                Self::Seeded => (1, 1024),
                Self::Direct => (1, 2048),
                Self::Large => (1, 65_536),
                Self::LargeCohort => (64, 65_536),
                Self::Partial => (65, 8),
            }
        }
    }

    fn owned(scheduler: &Scheduler, plan: PreparedTermBuildPlan) -> OwnedTerm {
        dreamvm_sched::prim_buffer_write_benchmark_argument(scheduler, plan)
    }

    fn arguments(
        scheduler: &Scheduler,
        buffer: &Arc<PrimBufferResource>,
        count: usize,
        len: usize,
        byte: u8,
    ) -> OwnedTerm {
        let resource = Arc::clone(buffer).into_resource_ref();
        owned(
            scheduler,
            PreparedTermBuildPlan::build(0, move |builder, _| {
                let buffer = builder.resource(resource)?;
                let mut binaries = builder.nil()?;
                for index in (0..count).rev() {
                    let byte = byte.wrapping_add(index as u8);
                    let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![byte; len]))?;
                    binaries = builder.cons(binary, binaries)?;
                }
                let nil = builder.nil()?;
                let tail = builder.cons(binaries, nil)?;
                let args = builder.cons(buffer, tail)?;
                builder.select_result(args)
            })
            .unwrap(),
        )
    }

    fn pin(cpu: usize) {
        let mut affinity = rustix::thread::CpuSet::new();
        affinity.set(cpu);
        rustix::thread::sched_setaffinity(None, &affinity).unwrap();
        assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
    }

    fn new_scheduler() -> Scheduler {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        let original = *bifs
            .entry(bifs.lookup("prim_buffer", "write", 2).unwrap())
            .unwrap();
        bifs.extend_entries([dreamvm_bif_traits::BifRegistration {
            module: ALIAS,
            ..original
        }]);
        bifs.extend_process_bif_resolver();
        Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap()
    }

    fn activate_fixture(scheduler: &mut Scheduler) -> Arc<ActivatedExecutionModule> {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test"))
                .unwrap();
        let lowered =
            dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .unwrap();
        scheduler
            .activate_portable_module(Arc::new(lowered))
            .unwrap()
    }

    fn apply_sequence(
        scheduler: &mut Scheduler,
        module: &Arc<ActivatedExecutionModule>,
        callable: &OwnedTerm,
        arguments: &OwnedTerm,
        repeat: usize,
    ) {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(module),
            EntryPoint {
                function: scheduler.atom_table().intern("apply_sequence").unwrap(),
                args: vec![
                    callable.clone(),
                    arguments.clone(),
                    OwnedTerm::portable_small(repeat as i64).unwrap(),
                ],
            },
            dreamvm_process::SpawnOpts::default(),
        );
        let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
        let erly_etf::Term::List { elements, tail } = &result else {
            panic!("wrong result: {result:?}")
        };
        assert_eq!(elements.len(), repeat);
        assert!(matches!(tail.as_ref(), erly_etf::Term::Nil));
        assert!(
            elements
                .iter()
                .all(|value| matches!(value, erly_etf::Term::Atom(atom) if atom.as_str() == "ok"))
        );
    }

    fn worker(
        case: Case,
        rounds: usize,
        repeat: usize,
        cpu: usize,
        events: mpsc::Sender<bool>,
        control: mpsc::Receiver<()>,
    ) -> (usize, usize, u64) {
        pin(cpu);
        let mut scheduler = new_scheduler();
        let module = activate_fixture(&mut scheduler);

        let buffer = PrimBufferResource::new();
        let callable = owned(
            &scheduler,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let callable = builder.external_fun(Atom::known(ALIAS), Atom::known("write"), 2)?;
                builder.select_result(callable)
            })
            .unwrap(),
        );
        let (count, len) = case.shape();
        // These are off-VM owned roots, not loans from any retired execution bank.
        // Each new process receives its own clone; these owners span all batches.
        let input = arguments(&scheduler, &buffer, count, len, 7);
        let seed_queue = arguments(&scheduler, &buffer, 1, 4096, 3);
        let seed_accumulator = arguments(&scheduler, &buffer, 1, 1024, 4);
        events.send(true).unwrap();
        control.recv_timeout(DEADLINE).unwrap();
        let mut fingerprint = 0u64;
        let mut generation = 0u64;
        for _ in 0..rounds {
            let seeded = matches!(case, Case::Seeded);
            if seeded {
                apply_sequence(&mut scheduler, &module, &callable, &seed_queue, 1);
                apply_sequence(&mut scheduler, &module, &callable, &seed_accumulator, 1);
                generation += 2;
                let state = buffer.selected.lock().unwrap();
                assert_eq!(
                    (state.queue.len(), state.accumulator.len(), state.len),
                    (1, 1024, 5120)
                );
            }
            apply_sequence(&mut scheduler, &module, &callable, &input, repeat);
            // All shapes contain nonempty binaries: each full64 prefix and final
            // nonempty suffix commits once. Work-only yields commit nothing.
            generation += (repeat * count.div_ceil(64)) as u64;
            let prefix = if seeded { 5120 } else { 0 };
            let expected_len = prefix + repeat * count * len;
            let mut state = buffer.selected.lock().unwrap();
            assert_eq!((state.len, state.generation), (expected_len, generation));
            let mut offset = 0;
            let mut segment = 0;
            while let Some(bytes) = state.segment(segment) {
                for &byte in bytes {
                    let expected = if seeded && offset < 4096 {
                        3
                    } else if seeded && offset < prefix {
                        4
                    } else {
                        7u8.wrapping_add((((offset - prefix) / len) % count) as u8)
                    };
                    assert_eq!(byte, expected, "FIFO offset {offset}");
                    fingerprint = fingerprint.wrapping_mul(31).wrapping_add(u64::from(byte));
                    offset += 1;
                }
                segment += 1;
            }
            assert_eq!(offset, expected_len);
            // The original owner primitive changes only queue offsets/bytes. Its
            // generation is preserved; no BIF read/skip cost is attributed here.
            state.discard_prefix(expected_len);
            assert_eq!((state.len, state.generation), (0, generation));
            assert!(state.queue.is_empty() && state.accumulator.is_empty());
        }
        events.send(true).unwrap();
        control.recv_timeout(DEADLINE).unwrap();
        (rounds * repeat, rounds * repeat * count * len, fingerprint)
    }

    fn shared(case: Case, rounds: usize, cpus: &[usize]) {
        assert_eq!(cpus.len(), 4);
        assert!(matches!(case, Case::Direct | Case::Large));
        let (_, len) = case.shape();
        let expected_calls = rounds * REPEAT;
        let expected_bytes = expected_calls
            .checked_mul(len)
            .expect("shared FIFO byte extent");
        assert!(
            expected_bytes <= 64 * 1024 * 1024,
            "shared FIFO retention cap"
        );
        let primary = new_scheduler();
        let root_environment = primary.arc_environment();
        let root_domain = primary.vm_identity_domain().clone();
        let schedulers = dreamvm_sched::SchedulerSet::build(primary, cpus.len()).into_schedulers();
        let buffer = PrimBufferResource::new();
        let (events, phases) = mpsc::channel();
        let (results, fingerprint) = std::thread::scope(|scope| {
            let mut commands = Vec::new();
            let mut workers = Vec::new();
            let mut publishers = Vec::new();
            let mut modules = Vec::new();
            for _ in cpus {
                let (publisher, module) = mpsc::channel();
                publishers.push(publisher);
                modules.push(module);
            }
            let mut publishers = Some(publishers);
            for (index, ((scheduler, &cpu), module)) in
                schedulers.into_iter().zip(cpus).zip(modules).enumerate()
            {
                let (command, control) = mpsc::channel();
                commands.push(command);
                let publishers = if index == 0 { publishers.take() } else { None };
                let events = events.clone();
                let buffer = Arc::clone(&buffer);
                let environment = Arc::clone(&root_environment);
                let domain = root_domain.clone();
                let owner_rounds = rounds / cpus.len();
                workers.push(
                    std::thread::Builder::new()
                        .name(format!("shared-buffer-write-{cpu}"))
                        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                        .spawn_scoped(scope, move || {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let mut scheduler = scheduler;
                                    pin(cpu);
                                    let home_id = scheduler.scheduler_id().0;
                                    assert_eq!(home_id, u32::try_from(index + 1).unwrap());
                                    assert!(scheduler.vm_identity_domain().same_vm(&domain));
                                    assert!(Arc::ptr_eq(
                                        &scheduler.arc_environment(),
                                        &environment
                                    ));
                                    // Claim this real home only after the scheduler reaches its final
                                    // thread. Fixture activation also occurs on that claimed leader home.
                                    let initial = scheduler.run_one();
                                    assert!(
                                        matches!(initial, dreamvm_sched::RunResult::Drained),
                                        "unexpected initial work: {initial:?}"
                                    );
                                    if let Some(publishers) = publishers {
                                        let activated = activate_fixture(&mut scheduler);
                                        for publisher in publishers {
                                            publisher.send(Arc::clone(&activated)).unwrap();
                                        }
                                    }
                                    let module = module.recv_timeout(DEADLINE).unwrap();
                                    let callable = owned(
                                        &scheduler,
                                        PreparedTermBuildPlan::build(0, |builder, _| {
                                            let callable = builder.external_fun(
                                                Atom::known(ALIAS),
                                                Atom::known("write"),
                                                2,
                                            )?;
                                            builder.select_result(callable)
                                        })
                                        .unwrap(),
                                    );
                                    let input = arguments(&scheduler, &buffer, 1, len, 7);
                                    events.send(true).unwrap();
                                    control.recv_timeout(DEADLINE).unwrap();
                                    for _ in 0..owner_rounds {
                                        apply_sequence(
                                            &mut scheduler,
                                            &module,
                                            &callable,
                                            &input,
                                            REPEAT,
                                        );
                                    }
                                    events.send(true).unwrap();
                                    // Retain original input and activated owners until the parent has
                                    // verified the complete shared FIFO with every writer stopped.
                                    control.recv_timeout(DEADLINE).unwrap();
                                    (home_id, owner_rounds * REPEAT, owner_rounds * REPEAT * len)
                                }));
                            match result {
                                Ok(value) => value,
                                Err(error) => {
                                    let _ = events.send(false);
                                    std::panic::resume_unwind(error)
                                }
                            }
                        })
                        .unwrap(),
                );
            }
            drop(events);
            for _ in &commands {
                assert!(phases.recv_timeout(DEADLINE).unwrap());
            }
            for command in &commands {
                command.send(()).unwrap();
            }
            for _ in &commands {
                assert!(phases.recv_timeout(DEADLINE).unwrap());
            }
            let fingerprint = {
                let mut state = buffer.selected.lock().unwrap();
                assert_eq!(
                    (state.len, state.generation),
                    (expected_bytes, expected_calls as u64)
                );
                assert!(state.accumulator.is_empty());
                let mut fingerprint = 0u64;
                let mut offset = 0;
                let mut index = 0;
                while let Some(bytes) = state.segment(index) {
                    for &byte in bytes {
                        assert_eq!(byte, 7, "shared FIFO offset {offset}");
                        fingerprint = fingerprint.wrapping_mul(31).wrapping_add(u64::from(byte));
                        offset += 1;
                    }
                    index += 1;
                }
                assert_eq!(offset, expected_bytes);
                state.discard_prefix(expected_bytes);
                assert_eq!((state.len, state.generation), (0, expected_calls as u64));
                assert!(state.queue.is_empty());
                fingerprint
            };
            for command in commands {
                command.send(()).unwrap();
            }
            let results = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>();
            (results, fingerprint)
        });
        let home_ids: Vec<_> = results.iter().map(|result| result.0).collect();
        assert_eq!(home_ids, [1, 2, 3, 4]);
        let home_ids = home_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(":");
        let calls: usize = results.iter().map(|result| result.1).sum();
        let bytes: usize = results.iter().map(|result| result.2).sum();
        assert_eq!((calls, bytes), (expected_calls, expected_bytes));
        println!(
            "topology=shared vm_count=1 home_count=4 home_ids={home_ids} same_vm=true shared_environment=true case={case:?} rounds={rounds} owned_chunks={} worker_stack_bytes={} results={results:?} work_digest={calls}:{bytes}:{fingerprint}",
            cfg!(feature = "prim-buffer-owned-chunks"),
            dreamvm_sched::BEAM_INTERP_STACK_SIZE
        );
    }

    pub(super) fn run() {
        let read = |key| std::env::var(key).unwrap();
        let case = match read("DREAM_BUFFER_CASE").as_str() {
            "small" => Case::Small,
            "flush" => Case::Flush,
            "below" => Case::Below,
            "seeded" => Case::Seeded,
            "direct" => Case::Direct,
            "large" => Case::Large,
            "large-cohort" => Case::LargeCohort,
            "partial" => Case::Partial,
            _ => panic!("invalid case"),
        };
        let rounds: usize = read("DREAM_BUFFER_ROUNDS").parse().unwrap();
        let repeat: usize =
            std::env::var("DREAM_BUFFER_REPEAT").map_or(REPEAT, |value| value.parse().unwrap());
        assert!(matches!(repeat, 1 | REPEAT));
        assert_eq!(
            repeat,
            if matches!(case, Case::LargeCohort) {
                1
            } else {
                REPEAT
            }
        );
        let cpus: Vec<usize> = read("DREAM_BUFFER_CPUS")
            .split(',')
            .map(|cpu| cpu.parse().unwrap())
            .collect();
        assert!(matches!(cpus.len(), 1 | 4));
        assert!(rounds > 0 && rounds <= 65_536 && rounds.is_multiple_of(cpus.len()));
        let allowed = rustix::thread::sched_getaffinity(None).unwrap();
        for (index, &cpu) in cpus.iter().enumerate() {
            assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
            assert!(!cpus[..index].contains(&cpu));
        }
        match read("DREAM_BUFFER_TOPOLOGY").as_str() {
            "shared" => {
                shared(case, rounds, &cpus);
                return;
            }
            "independent" => {}
            _ => panic!("invalid topology"),
        }
        let owners = cpus.len();
        let (events, phases) = mpsc::channel();
        let results = std::thread::scope(|scope| {
            let mut commands = Vec::new();
            let mut workers = Vec::new();
            for &cpu in &cpus {
                let (command, control) = mpsc::channel();
                commands.push(command);
                let events = events.clone();
                workers.push(
                    std::thread::Builder::new()
                        .name(format!("buffer-write-{cpu}"))
                        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                        .spawn_scoped(scope, move || {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    worker(
                                        case,
                                        rounds / owners,
                                        repeat,
                                        cpu,
                                        events.clone(),
                                        control,
                                    )
                                }));
                            match result {
                                Ok(value) => value,
                                Err(error) => {
                                    let _ = events.send(false);
                                    std::panic::resume_unwind(error)
                                }
                            }
                        })
                        .unwrap(),
                );
            }
            drop(events);
            for _ in &commands {
                assert!(phases.recv_timeout(DEADLINE).unwrap());
            }
            for command in &commands {
                command.send(()).unwrap();
            }
            for _ in &commands {
                assert!(phases.recv_timeout(DEADLINE).unwrap());
            }
            for command in commands {
                command.send(()).unwrap();
            }
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        let calls: usize = results.iter().map(|result| result.0).sum();
        let bytes: usize = results.iter().map(|result| result.1).sum();
        let fingerprints = results
            .iter()
            .map(|result| result.2.to_string())
            .collect::<Vec<_>>()
            .join(":");
        println!(
            "topology=independent independent_vms={} case={case:?} rounds={rounds} repeat={repeat} owned_chunks={} worker_stack_bytes={} results={results:?} work_digest={calls}:{bytes}:{fingerprints}",
            cpus.len(),
            cfg!(feature = "prim-buffer-owned-chunks"),
            dreamvm_sched::BEAM_INTERP_STACK_SIZE
        );
    }
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("prim_buffer fixed work requires Linux");
}
