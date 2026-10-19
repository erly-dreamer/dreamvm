//! Fixed real-BEAM call-profile admission workload.
//!
//! Every row drives the same allocating `work/2` recursion through ordinary
//! scheduler dispatch. Session setup, profile inspection, destruction, worker
//! stop/reap, and scheduler drain remain inside the command. The threaded row
//! uses DREAM's selected `spawn_opt/4` scheduler option to place one worker on
//! each of four `SchedulerSet` homes and checks each worker's reported home. It
//! is a controlled registry-contention input, not an application-throughput
//! claim.

#![allow(missing_docs)]

const _: () = assert!(!cfg!(feature = "test-observability"));

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashSet;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Duration;

    use dreamvm_code_server::ActivatedExecutionModule;
    use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
    use dreamvm_term::OwnedTerm;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    const ITERATIONS: usize = 4_096;
    const DEADLINE: Duration = Duration::from_secs(30);
    const ROWS: &str = "off,count,unassociated,time,memory,mixed,threaded-mixed";

    #[derive(Clone, Copy)]
    struct Row {
        name: &'static str,
        mode: &'static str,
        workers: usize,
    }

    impl Row {
        fn parse(name: &str) -> Self {
            match name {
                "off" => Self {
                    name: "off",
                    mode: "off",
                    workers: 1,
                },
                "count" => Self {
                    name: "count",
                    mode: "count",
                    workers: 1,
                },
                "unassociated" => Self {
                    name: "unassociated",
                    mode: "unassociated",
                    workers: 1,
                },
                "time" => Self {
                    name: "time",
                    mode: "time",
                    workers: 1,
                },
                "memory" => Self {
                    name: "memory",
                    mode: "memory",
                    workers: 1,
                },
                "mixed" => Self {
                    name: "mixed",
                    mode: "mixed",
                    workers: 1,
                },
                "threaded-mixed" => Self {
                    name: "threaded-mixed",
                    mode: "threaded_mixed",
                    workers: 4,
                },
                _ => usage(),
            }
        }

        fn session_counts(self) -> (usize, usize, usize) {
            match self.name {
                "off" => (0, 0, 0),
                "count" => (1, 0, 0),
                "unassociated" => (0, 1, 1),
                "time" => (0, 1, 0),
                "memory" => (0, 0, 1),
                "mixed" => (1, 1, 1),
                "threaded-mixed" => (4, 4, 4),
                _ => unreachable!("row parser admits only fixed names"),
            }
        }
    }

    fn pin(cpu: usize) {
        let mut affinity = rustix::thread::CpuSet::new();
        affinity.set(cpu);
        rustix::thread::sched_setaffinity(None, &affinity).expect("pin benchmark thread");
        assert_eq!(
            rustix::thread::sched_getaffinity(None).expect("read benchmark affinity"),
            affinity,
            "each driver stays on its declared CPU"
        );
    }

    fn cpus(row: Row) -> Vec<usize> {
        let raw = std::env::var("DREAM_PROFILE_CPUS").unwrap_or_else(|_| usage());
        let cpus = raw
            .split(',')
            .map(|value| value.parse::<usize>().unwrap_or_else(|_| usage()))
            .collect::<Vec<_>>();
        assert_eq!(cpus.len(), row.workers, "one CPU per scheduler driver");
        let allowed = rustix::thread::sched_getaffinity(None).expect("read allowed CPUs");
        for (index, &cpu) in cpus.iter().enumerate() {
            assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
            assert!(!cpus[..index].contains(&cpu), "scheduler CPUs are distinct");
        }
        cpus
    }

    fn new_scheduler() -> Scheduler {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
            .expect("qualified benchmark VM clock")
    }

    fn activate_fixture(scheduler: &mut Scheduler) -> Arc<ActivatedExecutionModule> {
        let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "profile_admission_probe",
        ))
        .expect("parse fixed call-profile fixture");
        let lowered =
            dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .expect("lower fixed call-profile fixture");
        scheduler
            .activate_portable_module(Arc::new(lowered))
            .expect("activate fixed call-profile fixture")
    }

    fn entry(
        scheduler: &mut Scheduler,
        module: &Arc<ActivatedExecutionModule>,
        row: Row,
    ) -> EtfTerm {
        let args = vec![
            OwnedTerm::portable_atom(Atom::known(row.mode)),
            OwnedTerm::portable_small(ITERATIONS as i64).expect("fixed iteration count is small"),
            OwnedTerm::portable_small(row.workers as i64).expect("worker count is small"),
        ];
        let entry = EntryPoint {
            function: scheduler
                .atom_table()
                .intern("run")
                .expect("fixture entry name"),
            args,
        };
        let pid = scheduler.spawn_activated_module(
            Arc::clone(module),
            entry,
            dreamvm_sched::SpawnOpts::default(),
        );
        dreamvm_etf::owned_to_etf(
            scheduler
                .run_entry(&pid)
                .unwrap_or_else(|error| panic!("profile fixture failed: {error:?}")),
        )
        .expect("project checked profile receipt")
    }

    fn run_single(row: Row, cpu: usize) -> EtfTerm {
        pin(cpu);
        let mut scheduler = new_scheduler();
        let module = activate_fixture(&mut scheduler);
        let result = entry(&mut scheduler, &module, row);
        require_final_drain(&mut scheduler, "single scheduler");
        result
    }

    fn run_threaded(row: Row, cpus: &[usize]) -> EtfTerm {
        assert_eq!(row.workers, 4);
        assert_eq!(cpus.len(), 4);
        pin(cpus[0]);
        let primary = new_scheduler();
        let schedulers = SchedulerSet::build(primary, cpus.len()).into_schedulers();
        let mut schedulers = schedulers.into_iter();
        let mut primary = schedulers.next().expect("SchedulerSet primary");
        assert!(matches!(primary.run_one(), RunResult::Drained));

        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let drivers = schedulers
            .enumerate()
            .map(|(index, mut scheduler)| {
                let cpu = cpus[index + 1];
                let stop = Arc::clone(&stop);
                let ready = ready_tx.clone();
                std::thread::Builder::new()
                    .name(format!("call-profile-scheduler-{cpu}"))
                    .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                    .spawn(move || {
                        pin(cpu);
                        let id = scheduler.scheduler_id().get();
                        assert!(matches!(scheduler.run_one(), RunResult::Drained));
                        ready.send(id).expect("report sibling readiness");
                        while !stop.load(Ordering::Acquire) {
                            if matches!(scheduler.run_one(), RunResult::Drained) {
                                scheduler.park_for_io_public(1);
                            }
                        }
                        require_final_drain(&mut scheduler, &format!("scheduler {id}"));
                        id
                    })
                    .expect("spawn SchedulerSet driver")
            })
            .collect::<Vec<_>>();
        drop(ready_tx);
        let mut sibling_ids = (0..cpus.len() - 1)
            .map(|_| {
                ready_rx
                    .recv_timeout(DEADLINE)
                    .expect("sibling scheduler ready")
            })
            .collect::<Vec<_>>();
        sibling_ids.sort_unstable();
        assert_eq!(sibling_ids, [2, 3, 4]);

        let module = activate_fixture(&mut primary);
        let result = entry(&mut primary, &module, row);
        stop.store(true, Ordering::Release);
        let mut final_ids = drivers
            .into_iter()
            .map(|driver| driver.join().expect("scheduler driver completes"))
            .collect::<Vec<_>>();
        final_ids.sort_unstable();
        assert_eq!(final_ids, [2, 3, 4]);
        require_final_drain(&mut primary, "SchedulerSet primary");
        result
    }

    fn require_final_drain(scheduler: &mut Scheduler, context: &str) {
        match scheduler.run_one() {
            RunResult::Drained => assert_eq!(
                scheduler.process_count(),
                0,
                "{context}: scheduler drained with live BEAM tasks"
            ),
            RunResult::Exited(pid, reason, _) => {
                panic!("{context}: unexpected exit after fixture completion: {pid:?} {reason:?}")
            }
            RunResult::Exception(pid, error) => {
                panic!(
                    "{context}: unexpected exception after fixture completion: {pid:?} {error:?}"
                )
            }
            other => panic!("{context}: expected a clean final drain, got {other:?}"),
        }
    }

    fn expect_atom(term: &EtfTerm, expected: &str, context: &str) {
        assert!(
            matches!(term, EtfTerm::Atom(atom) if atom.as_str() == expected),
            "{context}: expected atom {expected}, got {term:?}"
        );
    }

    fn integer(term: &EtfTerm, context: &str) -> i64 {
        match term {
            EtfTerm::SmallInteger(value) => i64::from(*value),
            EtfTerm::Integer(value) => i64::from(*value),
            other => panic!("{context}: expected integer, got {other:?}"),
        }
    }

    fn proper_list<'a>(term: &'a EtfTerm, context: &str) -> &'a [EtfTerm] {
        match term {
            EtfTerm::Nil => &[],
            EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
            other => panic!("{context}: expected proper list, got {other:?}"),
        }
    }

    fn integer_list(term: &EtfTerm, expected: &[i64], context: &str) -> Vec<i64> {
        let values = proper_list(term, context)
            .iter()
            .map(|value| integer(value, context))
            .collect::<Vec<_>>();
        assert_eq!(values, expected, "{context}");
        values
    }

    fn boolean_list(term: &EtfTerm, expected: &[bool], context: &str) -> Vec<bool> {
        let values = proper_list(term, context)
            .iter()
            .map(|value| match value {
                EtfTerm::Atom(atom) if atom.as_str() == "true" => true,
                EtfTerm::Atom(atom) if atom.as_str() == "false" => false,
                other => panic!("{context}: expected boolean atom, got {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(values, expected, "{context}");
        values
    }

    fn repeated(count: usize, value: i64) -> Vec<i64> {
        vec![value; count]
    }

    fn expected_profiles(row: Row) -> (Vec<i64>, Vec<i64>, Vec<i64>, Vec<bool>, usize) {
        let (count_sessions, time_sessions, memory_sessions) = row.session_counts();
        let calls_per_worker = i64::try_from(ITERATIONS + 1).expect("fixed calls fit i64");
        let total_calls = calls_per_worker * i64::try_from(row.workers).unwrap();
        let count = repeated(count_sessions, total_calls);
        let time_value = if row.name == "unassociated" {
            0
        } else {
            calls_per_worker
        };
        let memory_value = if row.name == "unassociated" {
            0
        } else {
            calls_per_worker
        };
        let time = repeated(time_sessions, time_value);
        let memory = repeated(memory_sessions, memory_value);
        let memory_positive = vec![row.name != "unassociated"; memory_sessions];
        (
            count,
            time,
            memory,
            memory_positive,
            count_sessions + time_sessions + memory_sessions,
        )
    }

    /// Per-worker counts, times, memory and positivity, plus the session total.
    type Validated = (Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>, Vec<bool>, usize);

    fn validate(result: EtfTerm, row: Row) -> Validated {
        let EtfTerm::Tuple(fields) = &result else {
            panic!("profile fixture must return a tuple, got {result:?}");
        };
        assert_eq!(fields.len(), 11, "profile receipt tuple arity");
        expect_atom(&fields[0], "profile_admission", "receipt tag");
        expect_atom(&fields[1], row.mode, "receipt mode");
        assert_eq!(integer(&fields[2], "iterations"), ITERATIONS as i64);
        assert_eq!(integer(&fields[3], "worker count"), row.workers as i64);

        let results = proper_list(&fields[4], "worker results");
        assert_eq!(results.len(), row.workers, "one result per worker");
        let mut worker_pids = HashSet::with_capacity(row.workers);
        let mut homes = Vec::with_capacity(row.workers);
        for (index, term) in results.iter().enumerate() {
            let EtfTerm::Tuple(values) = term else {
                panic!("worker result must be a tuple, got {term:?}");
            };
            assert_eq!(values.len(), 4, "worker result tuple arity");
            assert_eq!(integer(&values[0], "worker index"), (index + 1) as i64);
            let EtfTerm::Pid(pid) = &values[1] else {
                panic!("worker identity must be a PID, got {:?}", values[1]);
            };
            assert!(worker_pids.insert(pid.clone()), "each worker PID is unique");
            let home = integer(&values[2], "worker scheduler home");
            assert_eq!(
                home,
                (index + 1) as i64,
                "each worker executes on its requested SchedulerSet home"
            );
            homes.push(home);
            assert_eq!(integer(&values[3], "worker result"), ITERATIONS as i64);
        }

        let (expected_count, expected_time, expected_memory, expected_positive, destroyed) =
            expected_profiles(row);
        let count = integer_list(&fields[5], &expected_count, "call_count observations");
        let time = integer_list(&fields[6], &expected_time, "call_time observations");
        let memory = integer_list(&fields[7], &expected_memory, "call_memory observations");
        let memory_positive = boolean_list(
            &fields[8],
            &expected_positive,
            "call_memory allocated words",
        );
        assert_eq!(integer(&fields[9], "destroyed sessions"), destroyed as i64);
        expect_atom(&fields[10], "true", "normal worker exits");
        assert_eq!(results.len(), row.workers, "completed workers");
        (homes, count, time, memory, memory_positive, destroyed)
    }

    fn list_values(values: &[i64]) -> String {
        if values.is_empty() {
            return "none".to_owned();
        }
        values
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    fn list_bools(values: &[bool]) -> String {
        if values.is_empty() {
            return "none".to_owned();
        }
        values
            .iter()
            .map(|value| if *value { "true" } else { "false" })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(super) fn run() {
        let mut args = std::env::args().skip(1);
        let Some(name) = args.next() else {
            usage();
        };
        if args.next().is_some() || !ROWS.split(',').any(|row| row == name.as_str()) {
            usage();
        }
        let row = Row::parse(&name);
        let cpus = cpus(row);
        let result = if row.workers == 1 {
            run_single(row, cpus[0])
        } else {
            run_threaded(row, &cpus)
        };
        let (homes, count, time, memory, memory_positive, destroyed) = validate(result, row);
        let work_calls = row.workers * (ITERATIONS + 1);
        let completed = row.workers;
        let count_text = list_values(&count);
        let time_text = list_values(&time);
        let memory_text = list_values(&memory);
        let positive_text = list_bools(&memory_positive);
        println!(
            "schema=dreamvm-perf-v1 workload=selected-call-profile-admission row={} iterations={} workers={} completed={} worker_homes={} work_calls={} count_calls={} time_calls={} memory_calls={} memory_positive={} sessions_destroyed={} normal_exits={} scheduler_threads={}",
            row.name,
            ITERATIONS,
            row.workers,
            completed,
            list_values(&homes),
            work_calls,
            count_text,
            time_text,
            memory_text,
            positive_text,
            destroyed,
            completed,
            row.workers,
        );
        println!(
            "work_digest=selected-call-profile-admission:{}:{}:{}:{}:{}:{}:{}:{}",
            row.name,
            ITERATIONS,
            row.workers,
            work_calls,
            count.iter().sum::<i64>(),
            time.iter().sum::<i64>(),
            memory.iter().sum::<i64>(),
            destroyed,
        );
    }

    fn usage() -> ! {
        eprintln!(
            "usage: selected_call_profile_admission ROW\nrows: {ROWS}\nDREAM_PROFILE_CPUS must name one CPU per scheduler driver"
        );
        std::process::exit(2);
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    linux::run();
    #[cfg(not(target_os = "linux"))]
    panic!("selected_call_profile_admission requires Linux CPU affinity");
}
