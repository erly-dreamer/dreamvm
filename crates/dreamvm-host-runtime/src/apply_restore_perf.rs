//! Real process-aware callback admission through committed mixed-runtime bytecode.
//! Built as a private release binary so package test dependencies cannot enable observers.
//! The external runner bounds the whole command, including setup/completion barriers.
//! Native owners share one real SchedulerSet and one runtime shutdown owner.
use crate::{Node, ProcessSpec, SchedulerRuntime, SchedulerRuntimeService};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_messaging::Delivery;
use erly_etf::Term;
use erly_symbols::Atom;
use std::cell::Cell;
use std::sync::{Arc, OnceLock};

static DEPTH: OnceLock<usize> = OnceLock::new();
std::thread_local! {
    // One actual producer per scheduler. This controls which real MFA is
    // invoked; it never constructs or mutates an interpreter caller frame.
    static ACTIVE_DEPTH: Cell<usize> = const { Cell::new(0) };
}

fn atom(value: &str) -> Atom {
    Atom::from_utf8(value.as_bytes()).unwrap()
}

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let original_thread = std::thread::current().id();
    let previous = ACTIVE_DEPTH.with(Cell::get);
    let current = previous + 1;
    assert!(current <= *DEPTH.get().unwrap());
    ACTIVE_DEPTH.with(|depth| depth.set(current));
    let entry = if current < *DEPTH.get().unwrap() {
        "nested_outer"
    } else {
        "nested_inner"
    };
    process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom(entry),
            vec![],
            move |result| {
                assert_eq!(std::thread::current().id(), original_thread);
                ACTIVE_DEPTH.with(|depth| {
                    assert_eq!(depth.get(), current);
                    depth.set(previous);
                });
                dreamvm_error::resume::return_owned(result.expect("actual nested callback returns"))
            },
        )
        .expect("the original process admits its callback")
}

fn scheduler() -> dreamvm_sched::Scheduler {
    let mut scheduler =
        dreamvm_sched::Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/convergence_mixed_target.beam")
            .as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/convergence_apply_pdict.beam")
            .as_slice(),
    ] {
        let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
        let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
    }
    scheduler
}

fn integer(value: usize) -> Term {
    if value < 256 {
        Term::SmallInteger(value as u8)
    } else {
        Term::Integer(value as i32)
    }
}

fn validate(
    value: dreamvm_term::OwnedTerm,
    pid: &dreamvm_term::Pid,
    depth: usize,
    retained: &Term,
) {
    let result = dreamvm_etf::owned_to_etf(value).unwrap();
    let mut current = &result;
    let expected_pid = Term::Pid(pid.to_erly());
    let graph = Term::Tuple(vec![
        Term::Atom(atom("outer_root")),
        Term::List {
            elements: (1..=256).map(integer).collect(),
            tail: Box::new(Term::Nil),
        },
    ]);
    for _ in 0..depth {
        let Term::Tuple(fields) = current else {
            panic!("each actual outer call returns a tuple")
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], expected_pid);
        assert_eq!(fields[2], Term::Atom(atom("after_inner")));
        assert_eq!(fields[3], graph);
        current = &fields[1];
    }
    assert_eq!(current, &Term::Tuple(vec![expected_pid, retained.clone()]));
}

fn entry(depth: usize) -> Atom {
    atom(if depth == 0 {
        "nested_inner"
    } else {
        "nested_outer"
    })
}

fn retained_marker() -> dreamvm_term::OwnedTerm {
    dreamvm_term::OwnedTerm::portable_atom(atom("retained_owner"))
}
fn retained_key() -> dreamvm_term::OwnedTerm {
    dreamvm_term::OwnedTerm::portable_atom(atom("retained_key"))
}

fn run_beam(rounds: usize, depth: usize) -> usize {
    // Construct before first drive; every spawn/slot and final Store Drop stays
    // on the original runtime thread. A claimed Scheduler cannot move homes.
    let mut runtime = SchedulerRuntime::try_spawn_with_thread_ceiling_and_service(
        scheduler(),
        16,
        move |scheduler, _| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
            let module = scheduler
                .atom_table()
                .intern("convergence_mixed_target")
                .unwrap();
            let activated = scheduler.acquire_current_dispatch_module(&module).unwrap();
            for _ in 0..rounds {
                let pid = scheduler.spawn_activated_module(
                    Arc::clone(&activated),
                    dreamvm_sched::EntryPoint {
                        function: scheduler
                            .atom_table()
                            .intern(if depth == 0 {
                                "nested_inner"
                            } else {
                                "nested_outer"
                            })
                            .unwrap(),
                        args: vec![],
                    },
                    dreamvm_sched::SpawnOpts::default(),
                );
                loop {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "shared BEAM control work deadline"
                    );
                    match scheduler.run_one() {
                        dreamvm_sched::RunResult::Exited(
                            completed,
                            dreamvm_sched::SchedulerExitReason::Normal,
                            result,
                        ) => {
                            assert_eq!(completed, pid, "original control normal PID");
                            validate(result, &pid, depth, &Term::Atom(atom("undefined")));
                            break;
                        }
                        dreamvm_sched::RunResult::Yielded(_)
                        | dreamvm_sched::RunResult::Waiting(_) => {}
                        dreamvm_sched::RunResult::Drained
                        | dreamvm_sched::RunResult::ResidentActionWait(_) => {
                            scheduler.park_for_io_public(1);
                        }
                        other => panic!("ordinary BEAM control failed: {other:?}"),
                    }
                }
                assert!(!scheduler.has_task(&pid) && !scheduler.is_alive(&pid));
            }
            Ok::<_, std::convert::Infallible>(None)
        },
    )
    .unwrap();
    assert_eq!(
        runtime.shutdown_with_timeout(Some(std::time::Duration::from_secs(600))),
        crate::ShutdownOutcome::Drained
    );
    rounds
}

fn small(value: usize) -> dreamvm_term::OwnedTerm {
    dreamvm_term::OwnedTerm::portable_small(value as i64).unwrap()
}
fn retained_expected(population: usize) -> Term {
    if population == 0 {
        Term::Atom(atom("retained_owner"))
    } else {
        Term::List {
            elements: (1..=population).map(integer).collect(),
            tail: Box::new(Term::Nil),
        }
    }
}

struct OwnerWork<'a> {
    home: &'a str,
    home_id: usize,
    rounds: usize,
    depth: usize,
    population: usize,
    prepare_deadline: std::time::Instant,
    outer_deadline: std::time::Instant,
}
fn run_owner(
    node: Node,
    work: OwnerWork<'_>,
    events: std::sync::mpsc::Sender<Event>,
    commands: std::sync::mpsc::Receiver<Command>,
    watch: Arc<Watch>,
) -> usize {
    let OwnerWork {
        home,
        home_id,
        rounds,
        depth,
        population,
        prepare_deadline,
        outer_deadline,
    } = work;
    let (ready, prepared) = std::sync::mpsc::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let handle = match home {
        "async" => node
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                let pid = context.self_pid();
                let retained = if population == 0 { retained_marker() } else {
                    context.apply(atom("lists"), atom("seq"), vec![small(1), small(population)]).await.unwrap()
                };
                let initial = context
                    .apply(
                        atom("convergence_apply_pdict"),
                        atom("write"),
                        vec![retained_key(), retained],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(initial).unwrap(),
                    Term::Atom(atom("undefined"))
                );
                ready.send(pid.clone()).unwrap();
                assert!(matches!(context.recv::<Atom>().await, Some(Delivery::Info(tag)) if tag == atom("go")));
                for _ in 0..rounds {
                    let value = context
                        .apply(atom("convergence_mixed_target"), entry(depth), vec![])
                        .await
                        .unwrap();
                    validate(value, &pid, depth, &retained_expected(population));
                    assert_eq!(context.self_pid(), pid);
                }
                let final_value = context
                    .apply(
                        atom("convergence_apply_pdict"),
                        atom("read"),
                        vec![retained_key()],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(final_value).unwrap(),
                    retained_expected(population)
                );
                done.send((pid, rounds)).unwrap();
                assert!(matches!(context.recv::<Atom>().await, Some(Delivery::Info(tag)) if tag == atom("finish")));
                Ok(())
            }))
            .unwrap(),
        "fiber" => node
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let pid = fiber.self_pid();
                let thread = std::thread::current().id();
                let retained = if population == 0 { retained_marker() } else {
                    fiber.apply(atom("lists"), atom("seq"), vec![small(1), small(population)]).unwrap()
                };
                let initial = fiber
                    .apply(
                        atom("convergence_apply_pdict"),
                        atom("write"),
                        vec![retained_key(), retained],
                    )
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(initial).unwrap(),
                    Term::Atom(atom("undefined"))
                );
                ready.send(pid.clone()).unwrap();
                assert!(matches!(fiber.recv::<Atom>(), Delivery::Info(tag) if tag == atom("go")));
                for _ in 0..rounds {
                    let value = fiber
                        .apply(atom("convergence_mixed_target"), entry(depth), vec![])
                        .unwrap();
                    validate(value, &pid, depth, &retained_expected(population));
                    assert_eq!(fiber.self_pid(), pid);
                    assert_eq!(std::thread::current().id(), thread);
                }
                let final_value = fiber
                    .apply(
                        atom("convergence_apply_pdict"),
                        atom("read"),
                        vec![retained_key()],
                    )
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(final_value).unwrap(),
                    retained_expected(population)
                );
                done.send((pid, rounds)).unwrap();
                assert!(matches!(fiber.recv::<Atom>(), Delivery::Info(tag) if tag == atom("finish")));
                Ok(())
            }))
            .unwrap(),
        _ => unreachable!("validated owner kind"),
    };
    let pid = prepared
        .recv_timeout(remaining(prepare_deadline))
        .expect("original owner setup");
    assert_eq!(handle.pid(), &pid);
    {
        let mut held = watch.pid.lock().unwrap();
        assert!(held.is_none());
        *held = Some(pid.clone());
        while !watch.observed.load(std::sync::atomic::Ordering::Acquire) {
            let (next, _) = watch
                .ready
                .wait_timeout(held, remaining(prepare_deadline))
                .unwrap();
            held = next;
        }
    }
    events.send(Event::Ready(home_id, pid.clone())).unwrap();
    let Command::Go(work_deadline) = commands
        .recv_timeout(remaining(outer_deadline))
        .expect("shared Go")
    else {
        panic!("Go phase")
    };
    let observer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    observer
        .block_on(handle.send(atom("go")))
        .expect("original owner Go");
    let (completed_pid, count) = completed
        .recv_timeout(remaining(work_deadline))
        .expect("full fixed work");
    assert_eq!(completed_pid, pid);
    assert_eq!(count, rounds);
    events.send(Event::Work(home_id)).unwrap();
    let Command::Teardown(teardown_deadline) = commands
        .recv_timeout(remaining(outer_deadline))
        .expect("shared teardown")
    else {
        panic!("teardown phase")
    };
    // A process handle observes monitor semantics, not a retained join reason.
    // Poll wait first: its Wait operation and finish send enter the same FIFO.
    // The original body cannot exit before taking the checked finish message.
    let (reason, sent) = observer.block_on(futures_util::future::join(
        handle.wait_timeout(remaining(teardown_deadline)),
        handle.send(atom("finish")),
    ));
    sent.expect("release the monitored original process");
    let reason = reason.expect("original native process exits normally");
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        Term::Atom(atom("normal"))
    );
    events.send(Event::Done(home_id)).unwrap();
    assert!(matches!(
        commands.recv_timeout(remaining(outer_deadline)),
        Ok(Command::Release)
    ));
    count
}

fn remaining(deadline: std::time::Instant) -> std::time::Duration {
    deadline
        .checked_duration_since(std::time::Instant::now())
        .expect("shared absolute phase deadline")
}
#[derive(Debug)]
enum Event {
    Ready(usize, dreamvm_term::Pid),
    Work(usize),
    Done(usize),
}
#[derive(Debug)]
enum Command {
    Go(std::time::Instant),
    Teardown(std::time::Instant),
    Release,
}

#[derive(Default)]
struct Watch {
    pid: std::sync::Mutex<Option<dreamvm_term::Pid>>,
    observed: std::sync::atomic::AtomicBool,
    ready: std::sync::Condvar,
}
struct Shared {
    domain: dreamvm_term::VmIdentityDomain,
    environment: Arc<dreamvm_sched::Environment>,
    boot: std::sync::mpsc::Sender<(usize, Node)>,
    watches: Vec<Arc<Watch>>,
    finished: std::sync::atomic::AtomicUsize,
}
struct HomeService {
    shared: Arc<Shared>,
    published: bool,
}
impl SchedulerRuntimeService for HomeService {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        Some(Box::new(Self {
            shared: Arc::clone(&self.shared),
            published: false,
        }))
    }
    fn drive(
        &mut self,
        scheduler: &mut dreamvm_sched::Scheduler,
        runtime: &tokio::runtime::Handle,
    ) {
        let home = scheduler.scheduler_id().get() as usize;
        assert!((1..=self.shared.watches.len()).contains(&home));
        assert!(scheduler.vm_identity_domain().same_vm(&self.shared.domain));
        assert!(Arc::ptr_eq(
            &scheduler.arc_environment(),
            &self.shared.environment
        ));
        if !self.published {
            let node = Node::assemble(
                scheduler.eval_handle(),
                dreamvm_node_substrate::QueryHandle::new(scheduler.substrate_query_sender()),
                scheduler.spawn_child_sender(),
                scheduler.arc_atom_table(),
                crate::process_tier::ThreadTierPool::new(16),
                Some(runtime.clone()),
            );
            self.shared
                .boot
                .send((home, node))
                .unwrap_or_else(|_| panic!("original home receiver"));
            self.published = true;
        }
        let watch = &self.shared.watches[home - 1];
        let held = watch.pid.lock().unwrap();
        if let Some(pid) = held.as_ref() {
            if scheduler.is_alive(pid)
                && !watch
                    .observed
                    .swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                watch.ready.notify_all();
            }
        }
    }
    fn begin_shutdown(&mut self, _: &mut dreamvm_sched::Scheduler, _: &tokio::runtime::Handle) {}
    fn finish_shutdown(
        self: Box<Self>,
        scheduler: &mut dreamvm_sched::Scheduler,
        _: &tokio::runtime::Handle,
    ) {
        assert_eq!(scheduler.process_count(), 0);
        assert!(!scheduler.hosted_shutdown_pending());
        let home = scheduler.scheduler_id().get() as usize;
        let held = self.shared.watches[home - 1].pid.lock().unwrap();
        let pid = held.as_ref().expect("original observed process");
        assert!(!scheduler.is_alive(pid) && !scheduler.has_task(pid));
        // The mandatory runtime helper may remain here. The subsequent real
        // runtime join drops each scheduler and its whole Store; do not claim
        // this observation inspects raw Closing rows or pending queue lengths.
        self.shared
            .finished
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub(crate) fn run_from_env() {
    let kind = std::env::var("DREAM_RESTORE_KIND").unwrap();
    let depth: usize = std::env::var("DREAM_RESTORE_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    let total: usize = std::env::var("DREAM_RESTORE_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let homes: usize = std::env::var("DREAM_RESTORE_HOMES")
        .unwrap()
        .parse()
        .unwrap();
    let population: usize = std::env::var("DREAM_RESTORE_POPULATION")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(
        kind.as_str(),
        "beam" | "async" | "fiber" | "mixed"
    ));
    assert!(matches!(depth, 0 | 8) && matches!(homes, 1 | 4) && matches!(population, 0 | 4096));
    assert!(total > 0 && total <= 128 && total.is_multiple_of(homes));
    assert!(kind != "beam" || (homes == 1 && population == 0));
    assert!(kind != "mixed" || homes == 4);
    DEPTH.set(depth).unwrap();
    if kind == "beam" {
        let count = run_beam(total, depth);
        println!(
            "owner=0 scheduler_home=1 kind=beam rounds={count} graph_verified=true normal_terminal=true joined_store_owner_dropped=true"
        );
    } else {
        let prepare_deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        let outer_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2100);
        let scheduler = scheduler();
        let (boot, receive) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            domain: scheduler.vm_identity_domain().clone(),
            environment: scheduler.arc_environment(),
            boot,
            watches: (0..homes).map(|_| Arc::new(Watch::default())).collect(),
            finished: std::sync::atomic::AtomicUsize::new(0),
        });
        let service = Arc::clone(&shared);
        let mut runtime = SchedulerRuntime::try_spawn_with_topology_and_service(
            scheduler,
            crate::SchedulerTopology::new(homes).unwrap(),
            16,
            move |_, _| {
                Ok::<_, std::convert::Infallible>(Some(Box::new(HomeService {
                    shared: service,
                    published: false,
                })
                    as crate::scheduler_runtime::RuntimeService))
            },
        )
        .unwrap();
        let mut nodes = Vec::new();
        for _ in 0..homes {
            nodes.push(
                receive
                    .recv_timeout(
                        prepare_deadline
                            .checked_duration_since(std::time::Instant::now())
                            .expect("shared home preparation deadline"),
                    )
                    .expect("actual home service"),
            );
        }
        nodes.sort_by_key(|(home, _)| *home);
        assert_eq!(
            nodes.iter().map(|(home, _)| *home).collect::<Vec<_>>(),
            (1..=homes).collect::<Vec<_>>()
        );
        let (events, receive_events) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            let mut control = Vec::new();
            for (home, node) in nodes {
                let actual_kind = if kind == "mixed" {
                    if home % 2 == 1 { "async" } else { "fiber" }
                } else {
                    &kind
                };
                let watch = Arc::clone(&shared.watches[home - 1]);
                let events = events.clone();
                let (send, commands) = std::sync::mpsc::channel();
                control.push(send);
                workers.push(std::thread::Builder::new().stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE).spawn_scoped(scope, move || {
                    let work = OwnerWork { home: actual_kind, home_id: home, rounds: total / homes,
                        depth, population, prepare_deadline, outer_deadline };
                    let count = run_owner(node, work, events, commands, watch);
                    println!("owner={} scheduler_home={home} kind={actual_kind} rounds={count} graph_verified=true normal_terminal=true local_home_observed=true", home - 1);
                    count
                }).unwrap());
            }
            let mut births = Vec::new();
            let mut ready = std::collections::HashSet::new();
            for _ in 0..homes {
                let Event::Ready(home, pid) = receive_events
                    .recv_timeout(remaining(prepare_deadline))
                    .expect("all original owners prepared")
                else {
                    panic!("Ready phase")
                };
                assert!(
                    (1..=homes).contains(&home) && ready.insert(home) && !births.contains(&pid)
                );
                births.push(pid);
            }
            let work_deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
            for send in &control {
                send.send(Command::Go(work_deadline)).unwrap();
            }
            let mut worked = std::collections::HashSet::new();
            for _ in 0..homes {
                let Event::Work(home) = receive_events
                    .recv_timeout(remaining(work_deadline))
                    .expect("all fixed work complete")
                else {
                    panic!("Work phase")
                };
                assert!(ready.contains(&home) && worked.insert(home));
            }
            let teardown_deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
            for send in &control {
                send.send(Command::Teardown(teardown_deadline)).unwrap();
            }
            let mut done = std::collections::HashSet::new();
            for _ in 0..homes {
                let Event::Done(home) = receive_events
                    .recv_timeout(remaining(teardown_deadline))
                    .expect("all original normal exits")
                else {
                    panic!("Done phase")
                };
                assert!(worked.contains(&home) && done.insert(home));
            }
            for send in &control {
                send.send(Command::Release).unwrap();
            }
            assert_eq!(
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap())
                    .sum::<usize>(),
                total
            );
            assert_eq!(
                runtime.shutdown_with_timeout(Some(remaining(teardown_deadline))),
                crate::ShutdownOutcome::Drained
            );
        });
        assert_eq!(
            shared.finished.load(std::sync::atomic::Ordering::Acquire),
            homes
        );
    }
    println!(
        "ordinary_library=true test=false topology=shared-vm homes={homes} scheduler_stack_bytes={} retained_population={population} callback_depth={depth} full_result_graph=true canonical_runtime_shutdown=true joined_store_owner_dropped=true",
        dreamvm_sched::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={kind}:{depth}:{population}:{total}:{homes}");
}
