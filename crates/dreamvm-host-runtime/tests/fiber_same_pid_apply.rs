//! Actual same-process interpreted application from a coroutine home.
#![cfg(feature = "beam")]
#![recursion_limit = "256"]
mod common;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessApplyError, ProcessSpec, SchedulerRuntime};
use dreamvm_messaging::Delivery;
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}
fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).unwrap()
}
fn name(value: &str) -> OwnedTerm {
    OwnedTerm::portable_atom(atom(value))
}
fn etf(value: OwnedTerm) -> erly_etf::Term {
    dreamvm_etf::owned_to_etf(value).unwrap()
}

fn runtime() -> SchedulerRuntime {
    let mut scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("fiber-apply@host"),
    );
    for module in [
        "convergence_apply_identity",
        "convergence_apply_mailbox",
        "convergence_apply_pdict",
        "convergence_apply_exception",
        "convergence_mixed_target",
    ] {
        let source =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(module)).unwrap();
        let module = dreamvm_ir::lower(&source, &BifTable::new()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(module);
    }
    for module in ["lists", "erlang"] {
        let source =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::otp_fixture_bytes(module).unwrap())
                .unwrap();
        let module = dreamvm_ir::lower(&source, &BifTable::new()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(module);
    }
    SchedulerRuntime::spawn(scheduler).unwrap()
}

#[test]
fn fiber_apply_restores_original_thread_dictionary_mail_and_owned_fun() {
    let runtime = runtime();
    let (done, received) = mpsc::channel();
    runtime.node().spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let thread = std::thread::current().id();
        // Application during initialization must retain the original startup
        // witness as well as the actual coroutine and boot task.
        let applied = etf(fiber.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).unwrap());
        let pid = fiber.self_pid();
        assert_eq!(applied, erly_etf::Term::Pid(pid.to_erly()));
        let previous = fiber.apply(atom("convergence_apply_pdict"), atom("write"), vec![name("retained_key"), name("fiber_value")]).unwrap();
        assert_eq!(etf(previous), erly_etf::Term::Atom(atom("undefined")));
        fiber.send(pid.clone(), (atom("left"), 1_u64)).unwrap();
        fiber.send(pid.clone(), (atom("chosen"), 2_u64)).unwrap();
        fiber.send(pid.clone(), (atom("left"), 3_u64)).unwrap();
        let selected = etf(fiber.apply(atom("convergence_apply_mailbox"), atom("take"), vec![name("chosen")]).unwrap());
        assert_eq!(selected, erly_etf::Term::SmallInteger(2));
        let capture = fiber.apply(atom("lists"), atom("seq"), vec![small(300), small(330)]).unwrap();
        let fun = fiber.apply(atom("convergence_apply_identity"), atom("captured_fun"), vec![capture]).unwrap();
        let gc_pid = etf(fiber.apply(atom("convergence_mixed_target"), atom("gc_then_self"), vec![]).unwrap());
        assert_eq!(gc_pid, erly_etf::Term::Pid(pid.to_erly()));
        let yielded = etf(fiber.apply(atom("convergence_mixed_target"), atom("yield_then_self"), vec![]).unwrap());
        assert_eq!(yielded, erly_etf::Term::Pid(pid.to_erly()));
        let result = etf(fiber.apply_fun(fun, vec![small(37)]).unwrap());
        assert_eq!(result, erly_etf::Term::Tuple(vec![
            erly_etf::Term::Pid(pid.to_erly()),
            erly_etf::Term::List {elements: (300..=330).map(erly_etf::Term::Integer).collect(), tail: Box::new(erly_etf::Term::Nil)},
            erly_etf::Term::SmallInteger(37), erly_etf::Term::Atom(atom("fiber_value")),
        ]));
        let ProcessApplyError::Exception {class, reason, ..} = fiber.apply_fun_caught(name("not_a_fun"), vec![]).unwrap_err() else {panic!("caught fun error")};
        assert_eq!(class, atom("error"));
        assert_eq!(etf(reason), erly_etf::Term::Tuple(vec![erly_etf::Term::Atom(atom("badfun")), erly_etf::Term::Atom(atom("not_a_fun"))]));
        let ProcessApplyError::Exception {class, reason, ..} = fiber.apply_caught(atom("convergence_apply_exception"), atom("raise_error"), vec![]).unwrap_err() else {panic!("caught MFA error")};
        assert_eq!(class, atom("error"));
        assert_eq!(etf(reason), erly_etf::Term::Atom(atom("boom")));
        for value in [1, 3] {
            assert!(matches!(fiber.recv::<(Atom,u64)>(), Delivery::Info((tag, actual)) if tag == atom("left") && actual == value));
        }
        assert_eq!(std::thread::current().id(), thread);
        let value = etf(fiber.apply(atom("convergence_apply_pdict"), atom("read"), vec![name("retained_key")]).unwrap());
        assert_eq!(value, erly_etf::Term::Atom(atom("fiber_value")));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("original fiber resumes after real interpreted calls");
}

struct OriginalThreadDrop {
    original: std::thread::ThreadId,
    retired: mpsc::Sender<(std::thread::ThreadId, std::thread::ThreadId)>,
}

impl Drop for OriginalThreadDrop {
    fn drop(&mut self) {
        self.retired
            .send((self.original, std::thread::current().id()))
            .unwrap();
    }
}

#[test]
fn shutdown_drops_parked_applied_fiber_on_its_original_thread() {
    let runtime = runtime();
    let (retired, received) = mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _original = OriginalThreadDrop {
                original: std::thread::current().id(),
                retired,
            };
            // Acknowledge startup through the ordinary public receive path.
            let _ = fiber.try_recv::<u64>();
            let fun = fiber
                .apply(
                    atom("convergence_apply_identity"),
                    atom("receiving_fun"),
                    vec![],
                )
                .unwrap();
            let _ = fiber.apply_fun(fun, vec![]);
            panic!("closed applied Fiber cannot resume its original body");
        }))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        // Only the actual closure publishes fun_started before receiving.
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied fun did not start: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    let (original, destroyed) = received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(original, destroyed);
    assert!(matches!(
        received.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn panic_after_preack_apply_retires_original_fiber_on_its_thread() {
    let runtime = runtime();
    let (retired, received) = mpsc::channel();
    let result = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _original = OriginalThreadDrop {
                original: std::thread::current().id(),
                retired,
            };
            let _ = fiber
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .unwrap();
            panic!("panic after original Fiber restoration");
        }));
    assert!(matches!(
        result,
        Err(dreamvm_host_runtime::SpawnError::InitFailed { .. })
    ));
    let (original, destroyed) = received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(original, destroyed);
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}

#[dreamvm_nif::beam_module("convergence_mixed_target")]
mod imported_gc {
    #[import(process)]
    pub(super) fn gc_then_self() -> dreamvm_term::Pid;
}

struct BorrowedNumbers<'a>(&'a std::rc::Rc<Vec<u64>>);
impl dreamvm_nif::Encode for BorrowedNumbers<'_> {
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_nif::__private::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
    {
        dreamvm_nif::Encode::encode_selected(self.0.as_ref(), context)
    }
}

#[dreamvm_nif::beam_module("convergence_apply_pdict")]
mod imported_dictionary {
    #[import(process)]
    pub(super) fn write(key: Atom, value: BorrowedNumbers<'_>) -> Atom;
    #[import(process)]
    pub(super) fn read(key: Atom) -> Vec<u64>;
}

#[dreamvm_nif::beam_module("convergence_apply_exception")]
mod imported_error {
    #[import(process)]
    pub(super) fn raise_error();
}

#[test]
fn generated_fiber_import_retains_borrowed_inputs_roots_and_original_thread() {
    let runtime = runtime();
    let (done, received) = mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let thread = std::thread::current().id();
        let original = fiber.self_pid();
        let values = std::rc::Rc::new((1..=256).collect::<Vec<u64>>());
        fiber.send(original.clone(), (atom("unread_import"), 7_u64)).unwrap();
        assert_eq!(imported_dictionary::write_fiber(fiber, atom("import_values"), BorrowedNumbers(&values)).unwrap(), atom("undefined"));
        assert_eq!(imported_gc::gc_then_self_fiber(fiber).unwrap(), original);
        assert_eq!(imported_dictionary::read_fiber(fiber, atom("import_values")).unwrap(), *values);
        let Err(dreamvm_nif::ImportError::Raised(exception)) = imported_error::raise_error_fiber(fiber) else { panic!("caught declared exception") };
        assert_eq!(exception.class, dreamvm_nif::ExceptionClass::Error);
        assert_eq!(etf(exception.reason), erly_etf::Term::Atom(atom("boom")));
        assert!(matches!(fiber.recv::<(Atom,u64)>(), Delivery::Info((tag,7)) if tag == atom("unread_import")));
        assert_eq!(std::thread::current().id(), thread);
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)).unwrap(),
        *process.pid()
    );
}

#[dreamvm_nif::beam_module("convergence_apply_mailbox")]
mod imported_wait {
    #[import(process)]
    pub(super) fn take_wait_started(tag: Atom) -> u64;
}

#[test]
fn shutdown_drops_generated_fiber_import_on_its_original_thread() {
    let runtime = runtime();
    let (retired, received) = mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _original = OriginalThreadDrop {
                original: std::thread::current().id(),
                retired,
            };
            assert!(fiber.try_recv::<u64>().is_none());
            let _ = imported_wait::take_wait_started_fiber(fiber, atom("release_import"));
            panic!("shutdown must not resume the active imported continuation")
        }))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "generated target never reached its real receive: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    let (original, destroyed) = received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(original, destroyed);
    assert!(matches!(
        received.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}
