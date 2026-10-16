//! Interpreter-based same-pid apply from an async Rust home.
#![cfg(feature = "beam")]
#![recursion_limit = "256"]
mod common;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use erly_symbols::Atom;
use std::{sync::Arc, time::Duration};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

fn runtime() -> SchedulerRuntime {
    runtime_with_code_path(None)
}

fn runtime_with_code_path(path: Option<std::path::PathBuf>) -> SchedulerRuntime {
    runtime_with_loaded_modules(
        &[
            "convergence_apply_identity",
            "convergence_apply_mailbox",
            "convergence_apply_pdict",
            "convergence_apply_exception",
            "convergence_mixed_target",
        ],
        &["lists", "erlang"],
        path,
    )
}

fn runtime_with_loaded_modules(
    local: &[&str],
    otp: &[&str],
    path: Option<std::path::PathBuf>,
) -> SchedulerRuntime {
    SchedulerRuntime::spawn(scheduler_with_loaded_modules(local, otp, path)).unwrap()
}

fn scheduler_with_loaded_modules(
    local: &[&str],
    otp: &[&str],
    path: Option<std::path::PathBuf>,
) -> dreamvm_sched::Scheduler {
    let mut scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("async-apply@host"),
    );
    for name in local {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(activated);
    }
    for name in otp {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::otp_fixture_bytes(name).unwrap())
                .unwrap();
        let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(activated);
    }
    if let Some(path) = path {
        scheduler.code_path_mut().add_pathz(path);
    }
    scheduler
}

#[test]
fn async_apply_uses_the_original_pid_and_returns_to_its_rust_body() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            let result = dreamvm_etf::owned_to_etf(result).unwrap();
            assert_eq!(result, erly_etf::Term::Pid(context.self_pid().to_erly()));
            context.send(context.self_pid(), 17_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(17))
            ));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("same-pid apply returns to its original body");
    let _ = process;
}

fn small(value: i64) -> dreamvm_nif::OwnedTerm {
    dreamvm_nif::OwnedTerm::portable_small(value).unwrap()
}
fn name(value: &str) -> dreamvm_nif::OwnedTerm {
    dreamvm_nif::OwnedTerm::portable_atom(atom(value))
}

#[test]
fn async_apply_preserves_dictionary_group_leader_mailbox_and_parent_roots() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let leader = context.apply(atom("convergence_apply_identity"), atom("target_gl"), vec![]).await.unwrap();
        let leader = dreamvm_etf::owned_to_etf(leader).unwrap();
        let previous = context.apply(atom("convergence_apply_pdict"), atom("write"), vec![name("retained_key"), name("retained_value")]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(previous).unwrap(), erly_etf::Term::Atom(atom("undefined")));
        context.send(context.self_pid(), (atom("left"), 1_u64)).unwrap();
        context.send(context.self_pid(), (atom("chosen"), 2_u64)).unwrap();
        context.send(context.self_pid(), (atom("left"), 3_u64)).unwrap();
        let queued = context.apply(atom("convergence_apply_mailbox"), atom("queue_len"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(queued).unwrap(), erly_etf::Term::SmallInteger(3));
        let selected = context.apply(atom("convergence_apply_mailbox"), atom("take"), vec![name("chosen")]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(selected).unwrap(), erly_etf::Term::SmallInteger(2));
        // The owned value retained on the Rust stack is independently rooted.
        let retained = context.apply(atom("convergence_apply_pdict"), atom("read"), vec![name("retained_key")]).await.unwrap();
        for function in ["yield_then_self", "gc_then_self"] {
            let result = context.apply_caught(atom("convergence_mixed_target"), atom(function), vec![]).await.unwrap_or_else(|error| match error { dreamvm_host_runtime::ProcessApplyError::Exception { class, reason, stacktrace } => panic!("{function}: {class:?} {:?} {:?}", dreamvm_etf::owned_to_etf(reason), dreamvm_etf::owned_to_etf(stacktrace)), error => panic!("{function}: {error:?}") });
            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Pid(context.self_pid().to_erly()));
        }
        assert_eq!(dreamvm_etf::owned_to_etf(retained).unwrap(), erly_etf::Term::Atom(atom("retained_value")));
        let read = context.apply(atom("convergence_apply_pdict"), atom("read"), vec![name("retained_key")]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(read).unwrap(), erly_etf::Term::Atom(atom("retained_value")));
        let after = context.apply(atom("convergence_apply_identity"), atom("target_gl"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(after).unwrap(), leader);
        for expected in [1, 3] {
            assert!(matches!(context.recv::<(Atom, u64)>().await, Some(dreamvm_messaging::Delivery::Info((tag, value))) if tag == atom("left") && value == expected));
        }
        let _ = context.apply(atom("convergence_apply_mailbox"), atom("post_send"), vec![]).await.unwrap();
        assert!(matches!(context.recv::<(Atom, u64)>().await, Some(dreamvm_messaging::Delivery::Info((tag, 42))) if tag == atom("post")));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("mailbox and state survive same-pid transitions");
}

#[test]
fn same_pid_apply_preserves_priority_mail_and_trace_takeover() {
    use dreamvm_nif::SelectedEncodeSource;
    use erly_etf::Term;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The same controller and child execute under pinned OTP. Only the outer
    // worker body is replaced by the real Rust process below.
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("convergence_apply_mailbox.beam"),
        dreamvm_test_fixtures::fixture_bytes("convergence_apply_mailbox"),
    )
    .unwrap();
    let oracle = std::process::Command::new("timeout")
        .args(["15", "mise", "exec", "--", "erl", "+S", "2:2", "-noshell", "-pa"])
        .arg(fixture.path())
        .args([
            "-eval",
            r#"ok = convergence_apply_mailbox:run_priority_trace_handoff(), io:format("HANDOFF=ok~n"), halt()."#,
        ])
        .output()
        .expect("run the pinned OTP trace takeover consumer");
    assert!(oracle.status.success(), "OTP handoff failed: {oracle:?}");
    assert_eq!(oracle.stdout, b"HANDOFF=ok\n");

    let runtime = runtime_with_loaded_modules(
        &["convergence_apply_mailbox", "convergence_apply_pdict"],
        &["lists", "erlang", "erts_internal"],
        None,
    );
    let node = runtime.node();
    let (start, controller) = tokio::sync::oneshot::channel();
    let (done, received) = std::sync::mpsc::channel();
    let resumed = Arc::new(AtomicUsize::new(0));
    let body_resumed = Arc::clone(&resumed);
    let target = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let controller = controller.await.expect("original controller admitted");
            let previous = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![name("handoff_dictionary"), name("retained")],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(previous).unwrap(),
                Term::Atom(atom("undefined"))
            );
            context
                .send(context.self_pid(), atom("handoff_unread"))
                .unwrap();
            let result = context
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("priority_trace_wait"),
                    vec![controller],
                )
                .await
                .unwrap();
            assert_eq!(body_resumed.fetch_add(1, Ordering::SeqCst), 0);
            let expected = Term::Tuple(vec![
                Term::Pid(context.self_pid().to_erly()),
                Term::Atom(atom("retained")),
                Term::Atom(atom("true")),
            ]);
            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), expected);
            let readback = context
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("priority_trace_readback"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(readback).unwrap(), expected);
            for message in [
                "handoff_before_enable",
                "handoff_priority",
                "handoff_unread",
                "handoff_before",
                "handoff_after",
            ] {
                assert!(matches!(context.recv::<Atom>().await,
                    Some(dreamvm_messaging::Delivery::Info(actual)) if actual == atom(message)));
            }
            let control = context
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("priority_trace_control_result"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(control).unwrap(),
                Term::Atom(atom("ok"))
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    let admitted = node
        .eval_selected_sources_blocking(
            "convergence_apply_mailbox",
            "start_priority_trace_control",
            vec![SelectedEncodeSource::from_owned(target.pid().clone())],
            Duration::from_secs(5),
        )
        .unwrap();
    start
        .send(admitted)
        .expect("original body awaits controller");
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("original native process completes trace takeover and priority receive");
    assert_eq!(resumed.load(Ordering::SeqCst), 1);
}

#[test]
fn async_caught_apply_preserves_exception_class_reason_stack_and_live_parent() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            for (function, class_name, reason_name) in [
                ("raise_error", "error", "boom"),
                ("raise_throw", "throw", "thrown"),
                ("raise_exit", "exit", "exited"),
            ] {
                let error = context
                    .apply_caught(atom("convergence_apply_exception"), atom(function), vec![])
                    .await
                    .unwrap_err();
                let dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                } = error
                else {
                    panic!("expected caught BEAM exception")
                };
                assert_eq!(class, atom(class_name));
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reason).unwrap(),
                    erly_etf::Term::Atom(atom(reason_name))
                );
                assert_stack_top(stacktrace, "convergence_apply_exception", function, 0);
                let result = context
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("target_self"),
                        vec![],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(result).unwrap(),
                    erly_etf::Term::Pid(context.self_pid().to_erly())
                );
            }
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("caught exception resumes original Rust body");
}

#[test]
fn canceling_an_active_apply_revokes_context_and_terminates_its_original_pid() {
    let runtime = runtime();
    let (started, started_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let (done, received) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        context.ready();
        started.send(()).unwrap();
        tokio::select! {
            _ = context.apply(atom("convergence_mixed_target"), atom("recv_then_reply"), vec![small(60_000)]) => panic!("receiving child cannot finish without mail"),
            _ = release_rx => {}
        }
        assert!(matches!(context.send(context.self_pid(), 7_u64), Err(dreamvm_messaging::ProcessEffectError::ProcessGone)));
        assert!(context.recv::<u64>().await.is_none());
        assert!(matches!(context.link(context.self_pid()).await, Err(dreamvm_messaging::ProcessEffectError::ProcessGone)));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child never entered receive: {summary:?}"
        );
        std::thread::yield_now();
    }
    release.send(()).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("cancel revokes context before next effect");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.summary_blocking().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "abandoned apply never retired its original resident"
        );
        std::thread::yield_now();
    }
}

#[test]
fn missing_targets_follow_exact_undef_and_only_exported_mfas_enter() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            for (module, function, arguments) in [
                ("convergence_missing", "missing", vec![]),
                ("convergence_apply_exception", "caught", vec![small(1)]),
            ] {
                let failure = context
                    .apply_caught(atom(module), atom(function), arguments)
                    .await
                    .unwrap_err();
                let dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                } = failure
                else {
                    panic!("ordinary missing-target exception")
                };
                assert_eq!(class, atom("error"));
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reason).unwrap(),
                    erly_etf::Term::Atom(atom("undef"))
                );
                let stack = dreamvm_etf::owned_to_etf(stacktrace).unwrap();
                let erly_etf::Term::List { elements, .. } = &stack else {
                    panic!("undef stack list")
                };
                let erly_etf::Term::Tuple(frame) = &elements[0] else {
                    panic!("undef frame tuple")
                };
                assert_eq!(frame[0], erly_etf::Term::Atom(atom(module)));
                assert_eq!(frame[1], erly_etf::Term::Atom(atom(function)));
                assert_eq!(
                    frame[2],
                    if module == "convergence_missing" {
                        erly_etf::Term::Nil
                    } else {
                        erly_etf::Term::List {
                            elements: vec![erly_etf::Term::SmallInteger(1)],
                            tail: Box::new(erly_etf::Term::Nil),
                        }
                    }
                );
            }
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            context.send(context.self_pid(), 23_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(23))
            ));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("caught undef retains native context");
}

#[test]
fn uncaught_apply_exception_retires_original_pid_without_normal_return() {
    let runtime = runtime();
    let (started, started_rx) = std::sync::mpsc::channel();
    let (returned, returned_rx) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            started.send(()).unwrap();
            if context
                .apply(
                    atom("convergence_apply_exception"),
                    atom("raise_error"),
                    vec![],
                )
                .await
                .is_ok()
            {
                returned.send(()).unwrap();
            }
            Ok(())
        }))
        .unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.summary_blocking().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "uncaught exception did not retire original pid"
        );
        std::thread::yield_now();
    }
    assert!(
        returned_rx.try_recv().is_err(),
        "uncaught call returned normally"
    );
}

#[test]
fn vm_shutdown_retires_original_host_while_same_pid_apply_is_waiting() {
    let runtime = runtime();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let _ = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("recv_then_reply"),
                    vec![small(60_000)],
                )
                .await;
            Ok(())
        }))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied child never waited"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}

#[test]
fn beam_introspection_reads_dictionary_and_label_while_rust_owns_the_home() {
    use dreamvm_nif::SelectedEncodeSource;
    let runtime = runtime();
    let node = runtime.node();
    let value = node
        .eval_selected_sources_blocking(
            "lists",
            "seq",
            vec![
                SelectedEncodeSource::from_owned(1_i64),
                SelectedEncodeSource::from_owned(64_i64),
            ],
            Duration::from_secs(5),
        )
        .unwrap();
    let expected = dreamvm_etf::owned_to_etf(value.clone()).unwrap();
    let (parked, parked_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let process = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let _ = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![name("retained_key"), value],
                )
                .await
                .unwrap();
            let _ = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![name("$process_label"), name("native_label")],
                )
                .await
                .unwrap();
            let _ = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("gc_then_self"),
                    vec![],
                )
                .await
                .unwrap();
            parked.send(()).unwrap();
            let _ = release_rx.await;
            Ok(())
        }))
        .unwrap();
    parked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Rust continuation owns the home again");
    let pid = process.pid().clone();
    let lookup = node
        .eval_selected_sources_blocking(
            "erlang",
            "process_info",
            vec![
                SelectedEncodeSource::from_owned(pid.clone()),
                SelectedEncodeSource::from_owned((atom("dictionary"), atom("retained_key"))),
            ],
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(lookup).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(atom("dictionary")),
                erly_etf::Term::Atom(atom("retained_key"))
            ]),
            expected
        ])
    );
    let label = node
        .eval_selected_sources_blocking(
            "erlang",
            "process_info",
            vec![
                SelectedEncodeSource::from_owned(pid),
                SelectedEncodeSource::from_owned(atom("label")),
            ],
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(label).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("label")),
            erly_etf::Term::Atom(atom("native_label"))
        ])
    );
    release.send(()).unwrap();
}

static LIVE_APPLY_OWNER_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct ApplyOwnerProbe {
    down: std::sync::mpsc::Sender<dreamvm_term::Pid>,
    drops: Arc<std::sync::atomic::AtomicUsize>,
}

impl dreamvm_resources::NifResource for ApplyOwnerProbe {
    const RESOURCE_NAME: &'static str = "async_apply_owner_probe";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &LIVE_APPLY_OWNER_PROBES
    }
}

impl dreamvm_resources::OnOwnerDown for ApplyOwnerProbe {
    fn on_owner_down(&self, owner: &dreamvm_term::Pid) {
        self.down.send(owner.clone()).unwrap();
    }
}

impl Drop for ApplyOwnerProbe {
    fn drop(&mut self) {
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn active_apply_shutdown_revokes_resources_once_and_reclaims_original_host() {
    use dreamvm_resources::{Resource, ResourceOwnerError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let (created, created_rx) = std::sync::mpsc::channel();
    let (down, down_rx) = std::sync::mpsc::channel();
    let drops = Arc::new(AtomicUsize::new(0));
    let probe_drops = Arc::clone(&drops);
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let owner = context.resource_owner().clone();
            let resource = Resource::new_owned(
                ApplyOwnerProbe {
                    down,
                    drops: probe_drops,
                },
                &owner,
            )
            .unwrap();
            context.ready();
            created.send((resource, owner)).unwrap();
            let _ = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("recv_then_reply"),
                    vec![small(60_000)],
                )
                .await;
            Ok(())
        }))
        .unwrap();
    let (resource, owner) = created_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if process.summary_blocking().unwrap().unwrap().status == "waiting" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied child never waited"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert_eq!(
        down_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        process.pid().clone()
    );
    assert!(
        down_rx.try_recv().is_err(),
        "original owner fires one down callback"
    );
    assert_eq!(
        resource.track_owner(&owner),
        Err(ResourceOwnerError::VmStopped)
    );
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(resource);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(LIVE_APPLY_OWNER_PROBES.load(Ordering::Relaxed), 0);
}

#[test]
fn long_same_pid_apply_yields_to_a_scheduler_runnable_beam_sibling() {
    let runtime = runtime();
    let (finished, finished_rx) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("work_with_beam_sibling"),
                    vec![small(300)],
                )
                .await
                .unwrap();
            finished
                .send(dreamvm_etf::owned_to_etf(result).unwrap())
                .unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        finished_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("sibling_progress")),
            erly_etf::Term::Integer(150_150_000)
        ])
    );
}

static LINKED_IDENTITY_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "linked_identity",
    arity = 1,
    cost = 1
)]
fn linked_identity<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    LINKED_IDENTITY_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    call.return_argument(args, 0)
        .expect("application helper returns its original lexical argument")
}

#[test]
fn same_pid_apply_runs_an_application_linked_rust_helper_amid_beam_transitions() {
    LINKED_IDENTITY_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
    for use_fun in [false, true] {
        let runtime = runtime();
        let (done, received) = std::sync::mpsc::channel();
        runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let _ = context.apply(atom("convergence_apply_pdict"), atom("write"), vec![name("retained_key"), name("rust_parent_value")]).await.unwrap();
        context.send(context.self_pid(), (atom("left"), 1_u64)).unwrap();
        context.send(context.self_pid(), (atom("linked_selected"), 2_u64)).unwrap();
        context.send(context.self_pid(), (atom("left"), 3_u64)).unwrap();
        let result = if use_fun {
            let fun = context.apply(atom("convergence_apply_identity"), atom("mixed_fun"), vec![]).await.unwrap();
            context.apply_fun(fun, vec![]).await.unwrap()
        } else {
            context.apply(atom("convergence_mixed_target"), atom("mixed_linked"), vec![]).await.unwrap()
        };
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Pid(context.self_pid().to_erly()), erly_etf::Term::SmallInteger(2),
            erly_etf::Term::Atom(atom("rust_parent_value")), erly_etf::Term::Atom(atom("mixed_failure")),
        ]));
        for expected in [1, 3] {
            assert!(matches!(context.recv::<(Atom,u64)>().await, Some(dreamvm_messaging::Delivery::Info((tag,value))) if tag == atom("left") && value == expected));
        }
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("mixed original-home call returns after linked Rust dispatch");
        assert_eq!(
            LINKED_IDENTITY_CALLS.load(std::sync::atomic::Ordering::Relaxed),
            if use_fun { 4 } else { 2 }
        );
    }
}

#[test]
fn async_fun_apply_preserves_captured_roots_after_original_heap_collection() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let _ = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![name("retained_key"), name("native_dictionary")],
                )
                .await
                .unwrap();
            let capture = context
                .apply(atom("lists"), atom("seq"), vec![small(300), small(330)])
                .await
                .unwrap();
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("captured_fun"),
                    vec![capture],
                )
                .await
                .unwrap();
            let _ = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("gc_then_self"),
                    vec![],
                )
                .await
                .unwrap();
            let result = context.apply_fun(fun, vec![small(37)]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Pid(context.self_pid().to_erly()),
                    erly_etf::Term::List {
                        elements: (300..=330).map(erly_etf::Term::Integer).collect(),
                        tail: Box::new(erly_etf::Term::Nil)
                    },
                    erly_etf::Term::SmallInteger(37),
                    erly_etf::Term::Atom(atom("native_dictionary")),
                ])
            );
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("external_fun"),
                    vec![],
                )
                .await
                .unwrap();
            let result = context.apply_fun(fun, vec![]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("captured and external funs resume original Rust body");
}

fn assert_stack_top(stacktrace: dreamvm_term::OwnedTerm, module: &str, function: &str, arity: u8) {
    let stack = dreamvm_etf::owned_to_etf(stacktrace).unwrap();
    let erly_etf::Term::List { elements, .. } = &stack else {
        panic!("stack list")
    };
    let erly_etf::Term::Tuple(frame) = &elements[0] else {
        panic!("frame tuple")
    };
    assert_eq!(frame[0], erly_etf::Term::Atom(atom(module)));
    assert_eq!(frame[1], erly_etf::Term::Atom(atom(function)));
    assert_eq!(frame[2], erly_etf::Term::SmallInteger(arity));
}

#[test]
fn async_fun_apply_catches_badfun_and_badarity_without_retiring_its_caller() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let failure = context.apply_fun_caught(name("not_a_fun"), vec![]).await.unwrap_err();
        let dreamvm_host_runtime::ProcessApplyError::Exception {class, reason, stacktrace} = failure else {
            panic!("ordinary badfun exception");
        };
        assert_eq!(class, atom("error"));
        assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("badfun")), erly_etf::Term::Atom(atom("not_a_fun"))]));
        assert_stack_top(stacktrace, "dreamvm_native_apply", "apply", 2);
        let fun = context.apply(atom("convergence_apply_identity"), atom("external_fun"), vec![]).await.unwrap();
        let failure = context.apply_fun_caught(fun, vec![small(17)]).await.unwrap_err();
        let dreamvm_host_runtime::ProcessApplyError::Exception {class, reason, stacktrace} = failure else {
            panic!("ordinary badarity exception");
        };
        assert_eq!(class, atom("error"));
        let reason = dreamvm_etf::owned_to_etf(reason).unwrap();
        let erly_etf::Term::Tuple(parts) = &reason else {panic!("badarity tuple")};
        assert_eq!(parts[0], erly_etf::Term::Atom(atom("badarity")));
        let erly_etf::Term::Tuple(details) = &parts[1] else {panic!("fun and argument details")};
        assert!(matches!(&details[0], erly_etf::Term::Export(export)
            if export.module == atom("convergence_apply_identity") && export.function == atom("target_self") && export.arity == 0));
        assert_eq!(details[1], erly_etf::Term::List { elements: vec![erly_etf::Term::SmallInteger(17)], tail: Box::new(erly_etf::Term::Nil) });
        assert_stack_top(stacktrace, "dreamvm_native_apply", "apply", 2);
        let fun = context.apply(atom("convergence_apply_identity"), atom("error_fun"), vec![]).await.unwrap();
        let failure = context.apply_fun_caught(fun, vec![name("bridge_boom")]).await.unwrap_err();
        let dreamvm_host_runtime::ProcessApplyError::Exception {reason, stacktrace, ..} = failure else {panic!("accepted callee error")};
        assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), erly_etf::Term::Atom(atom("bridge_boom")));
        let stack = dreamvm_etf::owned_to_etf(stacktrace).unwrap();
        if let erly_etf::Term::List {elements, ..} = &stack {
            assert!(elements.iter().all(|frame| !matches!(frame, erly_etf::Term::Tuple(fields)
                if fields[0] == erly_etf::Term::Atom(atom("dreamvm_native_apply")))));
        } else {assert_eq!(stack, erly_etf::Term::Nil);}
        for (arity, info) in [(2, "none"), (3, "tail_cause")] {
            let result = context.apply(atom("convergence_apply_exception"), atom("dynamic_raise_frame"), vec![small(arity)]).await.unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(atom("convergence_apply_exception")),
                erly_etf::Term::Atom(atom("dynamic_raise_frame")),
                erly_etf::Term::List {elements: vec![erly_etf::Term::Atom(atom("shown"))], tail: Box::new(erly_etf::Term::Nil)},
                erly_etf::Term::Atom(atom(info)),
            ]));
        }
        let result = context.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Pid(context.self_pid().to_erly()));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("caught fun errors preserve original caller");
}

#[test]
fn async_fun_apply_autoloads_its_initial_callable_target() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("convergence_fun_identity.beam"),
        dreamvm_test_fixtures::fixture_bytes("convergence_fun_identity"),
    )
    .unwrap();
    let runtime = runtime_with_code_path(Some(directory.path().to_path_buf()));
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("unloaded_external_fun"),
                    vec![],
                )
                .await
                .unwrap();
            let result = context.apply_fun_caught(fun, vec![]).await.unwrap();
            assert!(matches!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(_)
            ));
            let exported = context
                .apply(
                    atom("convergence_fun_identity"),
                    atom("exported"),
                    vec![small(13)],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(exported).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(atom("external_result")),
                    erly_etf::Term::SmallInteger(13),
                ])
            );
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("initial fun target loads and preserves caller");
}

#[test]
fn async_initial_mfa_autoload_preserves_original_pid_and_queued_mail() {
    let directory = tempfile::tempdir().unwrap();
    for module in ["convergence_apply_identity", "convergence_apply_mailbox"] {
        std::fs::write(
            directory.path().join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(module),
        )
        .unwrap();
    }
    let runtime =
        runtime_with_loaded_modules(&[], &["erlang"], Some(directory.path().to_path_buf()));
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context
                .send(context.self_pid(), (atom("chosen"), 73_u64))
                .unwrap();
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            let mail = context
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("take"),
                    vec![name("chosen")],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(mail).unwrap(),
                erly_etf::Term::SmallInteger(73)
            );
            let failure = context
                .apply_caught(
                    atom("no_such_initial_target"),
                    atom("missing"),
                    vec![small(19)],
                )
                .await
                .unwrap_err();
            let dreamvm_host_runtime::ProcessApplyError::Exception { class, reason, .. } = failure
            else {
                panic!("ordinary initial-target undef")
            };
            assert_eq!(class, atom("error"));
            assert_eq!(
                dreamvm_etf::owned_to_etf(reason).unwrap(),
                erly_etf::Term::Atom(atom("undef"))
            );
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("initial targets load under original caller");
}

#[test]
fn thread_initial_mfa_autoload_preserves_thread_pid_and_mail() {
    let directory = tempfile::tempdir().unwrap();
    for module in ["convergence_apply_identity", "convergence_apply_mailbox"] {
        std::fs::write(
            directory.path().join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(module),
        )
        .unwrap();
    }
    let runtime =
        runtime_with_loaded_modules(&[], &["erlang"], Some(directory.path().to_path_buf()));
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let original_thread = std::thread::current().id();
            context
                .send(context.self_pid(), (atom("chosen"), 74_u64))
                .unwrap();
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            let mail = context
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("take"),
                    vec![name("chosen")],
                )
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(mail).unwrap(),
                erly_etf::Term::SmallInteger(74)
            );
            assert_eq!(std::thread::current().id(), original_thread);
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("initial targets load on original thread home");
}

#[test]
fn fiber_initial_mfa_autoload_preserves_scheduler_thread_pid_and_mail() {
    let directory = tempfile::tempdir().unwrap();
    for module in ["convergence_apply_identity", "convergence_apply_mailbox"] {
        std::fs::write(
            directory.path().join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(module),
        )
        .unwrap();
    }
    let runtime =
        runtime_with_loaded_modules(&[], &["erlang"], Some(directory.path().to_path_buf()));
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let original_thread = std::thread::current().id();
            let original_pid = fiber.self_pid();
            fiber
                .send(original_pid.clone(), (atom("chosen"), 75_u64))
                .unwrap();
            let result = fiber
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(original_pid.to_erly())
            );
            let mail = fiber
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("take"),
                    vec![name("chosen")],
                )
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(mail).unwrap(),
                erly_etf::Term::SmallInteger(75)
            );
            assert_eq!(std::thread::current().id(), original_thread);
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("initial targets load on original fiber home");
}

#[test]
fn initial_target_custom_error_handler_runs_before_available_code_loading() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("convergence_fun_identity.beam"),
        dreamvm_test_fixtures::fixture_bytes("convergence_fun_identity"),
    )
    .unwrap();
    let runtime = runtime_with_loaded_modules(
        &["convergence_apply_identity", "error_handler_flag"],
        &["erlang"],
        Some(directory.path().to_path_buf()),
    );
    let (done, received) = std::sync::mpsc::channel();
    runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let old = context.apply(atom("erlang"), atom("process_flag"), vec![name("error_handler"), name("error_handler_flag")]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(old).unwrap(), erly_etf::Term::Atom(atom("error_handler")));
        let fun = context.apply(atom("convergence_apply_identity"), atom("unloaded_external_fun"), vec![]).await.unwrap();
        let first = context.apply_caught(atom("convergence_fun_identity"), atom("exported"), vec![small(19)]).await.unwrap_err();
        let second = context.apply_fun_caught(fun, vec![]).await.unwrap_err();
        for failure in [first, second] {
            let dreamvm_host_runtime::ProcessApplyError::Exception {class, reason, ..} = failure else {panic!("custom handler exit")};
            assert_eq!(class, atom("exit"));
            assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), erly_etf::Term::Atom(atom("undef")));
        }
        for (function, arguments) in [("exported", vec![19_u64]), ("run", vec![])] {
            assert!(matches!(context.recv::<(Atom, Atom, Atom, Vec<u64>)>().await,
                Some(dreamvm_messaging::Delivery::Info((tag, module, observed_function, observed_arguments)))
                if tag == atom("undefined_function_called") && module == atom("convergence_fun_identity")
                    && observed_function == atom(function) && observed_arguments == arguments));
        }
        let old = context.apply(atom("erlang"), atom("process_flag"), vec![name("error_handler"), name("error_handler")]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(old).unwrap(), erly_etf::Term::Atom(atom("error_handler_flag")));
        let result = context.apply(atom("convergence_fun_identity"), atom("exported"), vec![small(20)]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("external_result")), erly_etf::Term::SmallInteger(20),
        ]));
        done.send(()).unwrap();
        Ok(())
    }).registered(atom("receive_runner"))).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("initial targets honor original custom handler");
}

#[test]
fn embedded_initial_target_refuses_autoload_and_preserves_caught_caller() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("convergence_apply_identity.beam"),
        dreamvm_test_fixtures::fixture_bytes("convergence_apply_identity"),
    )
    .unwrap();
    let scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("embedded-apply@host"),
    );
    scheduler.set_boot_mode(dreamvm_config::BootMode::Embedded);
    scheduler
        .code_path_mut()
        .add_pathz(directory.path().to_path_buf());
    let runtime = SchedulerRuntime::spawn(scheduler).unwrap();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let failure = context
                .apply_caught(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap_err();
            let dreamvm_host_runtime::ProcessApplyError::Exception { class, reason, .. } = failure
            else {
                panic!("embedded initial target undef")
            };
            assert_eq!(class, atom("error"));
            assert_eq!(
                dreamvm_etf::owned_to_etf(reason).unwrap(),
                erly_etf::Term::Atom(atom("undef"))
            );
            // A builtin needs no disk module, even when the runtime is embedded.
            let result = context
                .apply(atom("erlang"), atom("self"), vec![])
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("embedded mode keeps explicit code policy");
}

fn wait_until_applied_fun_receives(process: &dreamvm_host_runtime::ProcessHandle) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        // Only the actual applied closure publishes this self-message. An
        // idle Rust home cannot satisfy the combined start and wait witness.
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fun never entered receive: {summary:?}"
        );
        std::thread::yield_now();
    }
}

#[test]
fn canceling_active_fun_apply_revokes_context_and_retires_original_pid() {
    let runtime = runtime();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let (done, received) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let fun = context.apply(atom("convergence_apply_identity"), atom("receiving_fun"), vec![]).await.unwrap();
        tokio::select! {
            _ = context.apply_fun(fun, vec![]) => panic!("actual receiving fun cannot finish without release mail"),
            _ = release_rx => {}
        }
        assert!(matches!(context.send(context.self_pid(), 7_u64), Err(dreamvm_messaging::ProcessEffectError::ProcessGone)));
        assert!(context.recv::<u64>().await.is_none());
        assert!(matches!(context.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).await,
            Err(dreamvm_host_runtime::ProcessApplyError::Closed)));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    wait_until_applied_fun_receives(&process);
    release.send(()).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("fun abandonment revokes original context");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.summary_blocking().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "abandoned fun caller remained live"
        );
        std::thread::yield_now();
    }
}

#[test]
fn vm_shutdown_retires_original_host_while_applied_fun_is_receiving() {
    let runtime = runtime();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("receiving_fun"),
                    vec![],
                )
                .await
                .unwrap();
            let _ = context.apply_fun(fun, vec![]).await;
            Ok(())
        }))
        .unwrap();
    wait_until_applied_fun_receives(&process);
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}

async fn load_fun_generation(context: &mut dreamvm_host_runtime::AsyncCtx, fixture: &str) {
    context
        .send(
            context.self_pid(),
            dreamvm_nif::Bytes::copy_from_slice(dreamvm_test_fixtures::fixture_bytes(fixture)),
        )
        .unwrap();
    let binary = context
        .apply(
            atom("convergence_apply_identity"),
            atom("binary_from_mail"),
            vec![],
        )
        .await
        .unwrap();
    let result = context
        .apply(
            atom("convergence_apply_identity"),
            atom("load_fun_generation"),
            vec![binary],
        )
        .await
        .unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(result).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("module")),
            erly_etf::Term::Atom(atom("convergence_fun_gen"))
        ])
    );
}

#[test]
fn native_fun_apply_follows_reload_and_purge_without_a_dormant_binding() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        load_fun_generation(&mut context, "convergence_fun_gen_v1").await;
        let local = context.apply(atom("convergence_fun_gen"), atom("make_local"), vec![]).await.unwrap();
        let external = context.apply(atom("convergence_fun_gen"), atom("make_external"), vec![]).await.unwrap();
        // Repeated byte-identical loading must not invalidate the dormant fun.
        load_fun_generation(&mut context, "convergence_fun_gen_v1").await;
        let result = context.apply_fun(local, vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("local_from_generation")), erly_etf::Term::SmallInteger(1)]));
        let _ = context.apply(atom("convergence_apply_identity"), atom("purge_fun_generation"), vec![]).await.unwrap();
        // Obtain a fresh generation-1 local fun, then replace its current code.
        let local = context.apply(atom("convergence_fun_gen"), atom("make_local"), vec![]).await.unwrap();
        let old_call = context.apply(atom("convergence_fun_gen"), atom("make_local"), vec![]).await.unwrap();
        load_fun_generation(&mut context, "convergence_fun_gen_v2").await;
        let result = context.apply_fun(old_call, vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("local_from_generation")), erly_etf::Term::SmallInteger(1)]));
        let result = context.apply_fun(external, vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::SmallInteger(2));
        // A dormant Rust-owned fun is not execution inside the old generation.
        let result = context.apply(atom("convergence_apply_identity"), atom("soft_purge_fun_generation"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Atom(atom("true")));
        let failure = context.apply_fun_caught(local, vec![]).await.unwrap_err();
        let dreamvm_host_runtime::ProcessApplyError::Exception {class, reason, ..} = failure else {
            panic!("purged local fun exception");
        };
        assert_eq!(class, atom("error"));
        let reason = dreamvm_etf::owned_to_etf(reason).unwrap();
        assert!(matches!(&reason, erly_etf::Term::Tuple(parts) if parts[0] == erly_etf::Term::Atom(atom("badfun"))));
        let current_local = context.apply(atom("convergence_fun_gen"), atom("make_local"), vec![]).await.unwrap();
        let current_external = context.apply(atom("convergence_fun_gen"), atom("make_external"), vec![]).await.unwrap();
        let result = context.apply(atom("convergence_apply_identity"), atom("delete_fun_generation"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Atom(atom("true")));
        let result = context.apply_fun(current_local, vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(atom("local_from_generation")), erly_etf::Term::SmallInteger(2)]));
        let failure = context.apply_fun_caught(current_external, vec![]).await.unwrap_err();
        let dreamvm_host_runtime::ProcessApplyError::Exception {class, reason, ..} = failure else {
            panic!("external fun after code deletion");
        };
        assert_eq!(class, atom("error"));
        assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), erly_etf::Term::Atom(atom("undef")));
        let result = context.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).await.unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Pid(context.self_pid().to_erly()));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("actual loaded fun generation and purge routes finish");
}

#[test]
fn native_fun_entry_needs_only_the_actual_loaded_target_in_a_minimal_runtime() {
    let runtime = runtime_with_loaded_modules(&["convergence_apply_identity"], &[], None);
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("captured_fun"),
                    vec![small(17)],
                )
                .await
                .unwrap();
            let result = context.apply_fun(fun, vec![small(37)]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Pid(context.self_pid().to_erly()),
                    erly_etf::Term::SmallInteger(17),
                    erly_etf::Term::SmallInteger(37),
                    erly_etf::Term::Atom(atom("undefined")),
                ])
            );
            let fun = context
                .apply(atom("convergence_apply_identity"), atom("bif_fun"), vec![])
                .await
                .unwrap();
            let result = context.apply_fun(fun, vec![]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("local and builtin fun entry requires no OTP erlang module");
}

#[test]
fn native_fun_apply_rejects_foreign_owned_source_and_preserves_its_caller() {
    let source_runtime = runtime();
    let (source, source_rx) = std::sync::mpsc::channel();
    source_runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let fun = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("captured_fun"),
                    vec![small(17)],
                )
                .await
                .unwrap();
            source.send(fun).unwrap();
            Ok(())
        }))
        .unwrap();
    let fun = source_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let target_runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    target_runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            assert!(matches!(
                context.apply_fun_caught(fun, vec![small(37)]).await,
                Err(dreamvm_host_runtime::ProcessApplyError::Arguments)
            ));
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("foreign direct owner refuses without closing caller");
}

async fn decode_wire_fun(
    context: &mut dreamvm_host_runtime::AsyncCtx,
    bytes: &[u8],
) -> dreamvm_term::OwnedTerm {
    context
        .send(
            context.self_pid(),
            dreamvm_nif::Bytes::copy_from_slice(bytes),
        )
        .unwrap();
    let binary = context
        .apply(
            atom("convergence_apply_identity"),
            atom("binary_from_mail"),
            vec![],
        )
        .await
        .unwrap();
    context
        .apply(atom("erlang"), atom("binary_to_term"), vec![binary])
        .await
        .unwrap()
}

#[test]
fn wire_fun_apply_resolves_receiver_generations_after_foreign_owner_refusal() {
    let source_runtime = runtime();
    let (source, source_rx) = std::sync::mpsc::channel();
    source_runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            load_fun_generation(&mut context, "convergence_fun_gen_v1").await;
            let direct = context
                .apply(atom("convergence_fun_gen"), atom("make_local"), vec![])
                .await
                .unwrap();
            let local = context
                .apply(atom("convergence_fun_gen"), atom("make_local"), vec![])
                .await
                .unwrap();
            let external = context
                .apply(atom("convergence_fun_gen"), atom("make_external"), vec![])
                .await
                .unwrap();
            let local_bytes =
                erly_etf::encode_with_prefix(&dreamvm_etf::owned_to_etf(local).unwrap());
            let external_bytes =
                erly_etf::encode_with_prefix(&dreamvm_etf::owned_to_etf(external).unwrap());
            source.send((direct, local_bytes, external_bytes)).unwrap();
            Ok(())
        }))
        .unwrap();
    let (direct, local_bytes, external_bytes) =
        source_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let target_runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    target_runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            load_fun_generation(&mut context, "convergence_fun_gen_v1").await;
            load_fun_generation(&mut context, "convergence_fun_gen_v2").await;
            context.send(context.self_pid(), atom("unread_wire_mail")).unwrap();
            let _ = context.apply(atom("convergence_apply_pdict"), atom("write"),
                vec![name("wire_caller"), small(73)]).await.unwrap();
            assert!(matches!(
                context.apply_fun_caught(direct, vec![]).await,
                Err(dreamvm_host_runtime::ProcessApplyError::Arguments)
            ));
            let local = decode_wire_fun(&mut context, &local_bytes).await;
            let result = context.apply_fun(local, vec![]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(atom("local_from_generation")),
                    erly_etf::Term::SmallInteger(1),
                ])
            );
            let external = decode_wire_fun(&mut context, &external_bytes).await;
            let result = context.apply_fun(external, vec![]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::SmallInteger(2)
            );
            let purged = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("soft_purge_fun_generation"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(purged).unwrap(),
                erly_etf::Term::Atom(atom("true"))
            );
            let local = decode_wire_fun(&mut context, &local_bytes).await;
            let failure = context.apply_fun_caught(local, vec![]).await.unwrap_err();
            let dreamvm_host_runtime::ProcessApplyError::Exception { class, reason, .. } = failure
            else {
                panic!("wire local fun retains its purged generation identity");
            };
            assert_eq!(class, atom("error"));
            assert!(matches!(dreamvm_etf::owned_to_etf(reason).unwrap(),
                erly_etf::Term::Tuple(ref parts) if parts[0] == erly_etf::Term::Atom(atom("badfun"))));
            let external = decode_wire_fun(&mut context, &external_bytes).await;
            let result = context.apply_fun(external, vec![]).await.unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::SmallInteger(2)
            );
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
            let dictionary = context.apply(atom("convergence_apply_pdict"), atom("read"),
                vec![name("wire_caller")]).await.unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(dictionary).unwrap(), erly_etf::Term::SmallInteger(73));
            assert!(matches!(context.recv::<Atom>().await,
                Some(dreamvm_messaging::Delivery::Info(message)) if message == atom("unread_wire_mail")));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("receiver resolves wire funs independently of foreign direct ownership");
}

// Keep the actual caller receipt unconsumed after Ready. An interpreted exit
// must not overtake the caller's acceptance of that same startup terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_apply_waits_for_original_ready_claim_before_uncaught_exit() {
    let runtime = runtime();
    let (attempted, attempt) = tokio::sync::oneshot::channel();
    let (finished, mut finish) = tokio::sync::oneshot::channel();
    let spec = ProcessSpec::async_task(move |mut context| async move {
        use std::future::Future;
        context.ready();
        let mut call = Box::pin(context.apply(
            atom("convergence_apply_exception"),
            atom("raise_error"),
            vec![],
        ));
        let mut attempted = Some(attempted);
        let result = std::future::poll_fn(|cx| {
            let result = call.as_mut().poll(cx);
            if let Some(attempted) = attempted.take() {
                let _ = attempted.send(());
            }
            result
        })
        .await;
        let _ = finished.send(result.is_ok());
        Ok(())
    });
    let receipt =
        <dreamvm_host_runtime::home::AsyncTask as dreamvm_host_runtime::ProcessHome>::spawn_leased(
            runtime.node(),
            spec,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), attempt)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut finish)
            .await
            .is_err(),
        "uncaught apply finishes while its caller still owns unaccepted Ready"
    );
    let claim = receipt.finish_ready_claim().await.unwrap();
    claim.consume().unwrap();
    assert!(
        !tokio::time::timeout(Duration::from_secs(5), finish)
            .await
            .unwrap()
            .unwrap(),
        "uncaught application does not return a normal result"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_apply_waits_for_original_ready_claim_before_uncaught_exit() {
    let runtime = runtime();
    let (attempted, attempt) = tokio::sync::oneshot::channel();
    let (finished, mut finish) = tokio::sync::oneshot::channel();
    let spec = ProcessSpec::thread(move |mut context| {
        context.ready();
        let _ = attempted.send(());
        let result = context.apply(
            atom("convergence_apply_exception"),
            atom("raise_error"),
            vec![],
        );
        let _ = finished.send(result.is_ok());
        Ok(())
    });
    let receipt =
        <dreamvm_host_runtime::home::Thread as dreamvm_host_runtime::ProcessHome>::spawn_leased(
            runtime.node(),
            spec,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), attempt)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut finish)
            .await
            .is_err(),
        "uncaught apply finishes while its caller still owns unaccepted Ready"
    );
    let claim = receipt.finish_ready_claim().await.unwrap();
    claim.consume().unwrap();
    assert!(
        !tokio::time::timeout(Duration::from_secs(5), finish)
            .await
            .unwrap()
            .unwrap(),
        "uncaught application does not return a normal result"
    );
}

static NESTED_CALLBACK_RETURNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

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
    process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom("nested_inner"),
            vec![],
            move |result| {
                assert_eq!(std::thread::current().id(), original_thread);
                NESTED_CALLBACK_RETURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                dreamvm_error::resume::return_owned(result.expect("nested BEAM call returns"))
            },
        )
        .expect("one owned process-aware call is admitted")
}

#[test]
fn linked_process_callback_reenters_beam_on_the_original_async_process() {
    NESTED_CALLBACK_RETURNS.store(0, std::sync::atomic::Ordering::Relaxed);
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let _ = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![name("retained_key"), name("rust_parent")],
                )
                .await
                .unwrap();
            context.send(context.self_pid(), 73_u64).unwrap();
            let result = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("nested_outer"),
                    vec![],
                )
                .await
                .unwrap();
            let pid = erly_etf::Term::Pid(context.self_pid().to_erly());
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    pid.clone(),
                    erly_etf::Term::Tuple(vec![pid, erly_etf::Term::Atom(atom("rust_parent"))]),
                    erly_etf::Term::Atom(atom("after_inner")),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(atom("outer_root")),
                        erly_etf::Term::List {
                            elements: (1..=256)
                                .map(|value| if value < 256 {
                                    erly_etf::Term::SmallInteger(value as u8)
                                } else {
                                    erly_etf::Term::Integer(value)
                                })
                                .collect(),
                            tail: Box::new(erly_etf::Term::Nil)
                        }
                    ]),
                ])
            );
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(73))
            ));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("nested callback restores every original caller");
    assert_eq!(
        NESTED_CALLBACK_RETURNS.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_error_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_error_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom("nested_error_inner"),
            vec![],
            |result| {
                let Err(dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                }) = result
                else {
                    panic!("the child raises its ordinary error")
                };
                assert_eq!(class, atom("error"));
                let stack = dreamvm_etf::owned_to_etf(stacktrace).unwrap();
                let erly_etf::Term::List { ref elements, .. } = stack else {
                    panic!("BEAM stacktrace list")
                };
                let erly_etf::Term::Tuple(frame) = &elements[0] else {
                    panic!("BEAM stacktrace frame")
                };
                assert_eq!(
                    frame[0],
                    erly_etf::Term::Atom(atom("convergence_mixed_target"))
                );
                assert_eq!(frame[1], erly_etf::Term::Atom(atom("nested_error_inner")));
                dreamvm_error::resume::return_owned(reason)
            },
        )
        .expect("one owned caught child is admitted")
}

#[test]
fn linked_process_callback_receives_the_exact_caught_child_exception() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("nested_error_outer"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Pid(context.self_pid().to_erly()),
                    erly_etf::Term::Atom(atom("nested_error")),
                    erly_etf::Term::Atom(atom("error_child"))
                ])
            );
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("caught child restores its caller and dictionary");
}

static CALLBACK_FAULT_MODE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static CALLBACK_CAPTURE_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static CALLBACK_FAULT_RESUMES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static CALLBACK_FORBIDDEN_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static CALLBACK_INCIDENT_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

static CALLBACK_FUTURE_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static CALLBACK_FUTURE_POLLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct CallbackFutureCapture;
impl Drop for CallbackFutureCapture {
    fn drop(&mut self) {
        CALLBACK_FUTURE_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("rejected native future retirement");
    }
}

struct CallbackCapture;
impl Drop for CallbackCapture {
    fn drop(&mut self) {
        CALLBACK_CAPTURE_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("owned callback capture retirement");
    }
}
struct CallbackIncident;
impl Drop for CallbackIncident {
    fn drop(&mut self) {
        CALLBACK_INCIDENT_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_forbidden",
    arity = 0,
    cost = 1
)]
fn nested_forbidden<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    CALLBACK_FORBIDDEN_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    call.return_bool(args, true).unwrap()
}

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_rejected_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_rejected_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = CallbackCapture;
    let _outcome = process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom("nested_forbidden"),
            vec![],
            move |result| {
                CALLBACK_FAULT_RESUMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(capture);
                dreamvm_error::resume::return_owned(result.unwrap())
            },
        )
        .unwrap();
    if CALLBACK_FAULT_MODE.load(std::sync::atomic::Ordering::Relaxed) == 1 {
        std::panic::panic_any(CallbackIncident);
    }
    if CALLBACK_FAULT_MODE.load(std::sync::atomic::Ordering::Relaxed) == 2 {
        let capture = CallbackFutureCapture;
        return dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
            CALLBACK_FUTURE_POLLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            drop(capture);
            dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_owned(
                dreamvm_term::OwnedTerm::portable_nil(),
            ))
        }));
    }
    dreamvm_bif_traits::NativeOutcome::NotHandled
}

#[test]
fn rejected_owned_callback_effect_retires_outside_the_lease_without_reentry() {
    for mode in [0, 1, 2] {
        CALLBACK_FAULT_MODE.store(mode, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_CAPTURE_DROPS.store(0, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_FAULT_RESUMES.store(0, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_FORBIDDEN_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_INCIDENT_DROPS.store(0, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_FUTURE_DROPS.store(0, std::sync::atomic::Ordering::Relaxed);
        CALLBACK_FUTURE_POLLS.store(0, std::sync::atomic::Ordering::Relaxed);
        let runtime = runtime();
        let (done, received) = std::sync::mpsc::channel();
        let process = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                assert!(matches!(
                    context
                        .apply_caught(
                            atom("convergence_mixed_target"),
                            atom("nested_rejected_outer"),
                            vec![]
                        )
                        .await,
                    Err(dreamvm_host_runtime::ProcessApplyError::Closed)
                ));
                done.send(()).unwrap();
                Ok(())
            }))
            .unwrap();
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("rejected callback settles its original process");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while process.summary_blocking().unwrap().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "rejected callback retained its original pid"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            CALLBACK_CAPTURE_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            CALLBACK_FAULT_RESUMES.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            CALLBACK_FORBIDDEN_CALLS.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            CALLBACK_INCIDENT_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            usize::from(mode == 1)
        );
        assert_eq!(
            CALLBACK_FUTURE_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            usize::from(mode == 2)
        );
        assert_eq!(
            CALLBACK_FUTURE_POLLS.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        let (live, live_rx) = std::sync::mpsc::channel();
        runtime
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                let pid = context
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("target_self"),
                        vec![],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(pid).unwrap(),
                    erly_etf::Term::Pid(context.self_pid().to_erly())
                );
                live.send(()).unwrap();
                Ok(())
            }))
            .unwrap();
        live_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("contained capture panic leaves the scheduler usable");
    }
}

static NESTED_WAIT_DROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static NESTED_WAIT_RESUMES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static NESTED_WAIT_WRONG_THREAD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static NESTED_WAIT_PANIC_DROP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

static NESTED_FIBER_HOME_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static NESTED_FIBER_HOME_WRONG_THREAD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct NestedFiberHomeDrop {
    thread: std::thread::ThreadId,
    _local: std::rc::Rc<()>,
}
impl Drop for NestedFiberHomeDrop {
    fn drop(&mut self) {
        NESTED_FIBER_HOME_WRONG_THREAD.store(
            std::thread::current().id() != self.thread,
            std::sync::atomic::Ordering::Relaxed,
        );
        NESTED_FIBER_HOME_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

struct NestedWaitCapture(std::thread::ThreadId);
impl Drop for NestedWaitCapture {
    fn drop(&mut self) {
        NESTED_WAIT_WRONG_THREAD.store(
            std::thread::current().id() != self.0,
            std::sync::atomic::Ordering::Relaxed,
        );
        NESTED_WAIT_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if NESTED_WAIT_PANIC_DROP.load(std::sync::atomic::Ordering::Relaxed) {
            panic!("unused callback completion capture");
        }
    }
}

#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_wait_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_wait_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = NestedWaitCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            atom("convergence_apply_mailbox"),
            atom("take_wait"),
            vec![name("nested_release")],
            move |result| {
                NESTED_WAIT_RESUMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(capture);
                dreamvm_error::resume::return_owned(result.unwrap())
            },
        )
        .unwrap()
}

fn reset_nested_wait(panic_drop: bool) {
    NESTED_WAIT_DROPS.store(0, std::sync::atomic::Ordering::Relaxed);
    NESTED_WAIT_RESUMES.store(0, std::sync::atomic::Ordering::Relaxed);
    NESTED_WAIT_WRONG_THREAD.store(false, std::sync::atomic::Ordering::Relaxed);
    NESTED_WAIT_PANIC_DROP.store(panic_drop, std::sync::atomic::Ordering::Relaxed);
}

fn assert_nested_wait_retired() {
    assert_eq!(
        NESTED_WAIT_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        NESTED_WAIT_RESUMES.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(!NESTED_WAIT_WRONG_THREAD.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn abandoning_nested_callback_apply_revokes_the_original_async_home() {
    reset_nested_wait(false);
    let runtime = runtime();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let (done, received) = std::sync::mpsc::channel();
    let process=runtime.node().spawn_process_blocking(ProcessSpec::async_task(move|mut context|async move {
        tokio::select! {
            _=context.apply(atom("convergence_mixed_target"),atom("nested_wait_outer"),vec![])=>panic!("receiving child cannot return without release mail"),
            _=release_rx=>{}
        }
        assert!(matches!(context.send(context.self_pid(),7_u64),Err(dreamvm_messaging::ProcessEffectError::ProcessGone)));
        assert!(context.recv::<u64>().await.is_none());
        assert!(matches!(context.apply(atom("convergence_apply_identity"),atom("target_self"),vec![]).await,Err(dreamvm_host_runtime::ProcessApplyError::Closed)));
        done.send(()).unwrap();
        Ok(())
    })).unwrap();
    wait_until_applied_fun_receives(&process);
    release.send(()).unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("nested abandonment revokes the original context");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.summary_blocking().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "nested abandoned process remained live"
        );
        std::thread::yield_now();
    }
    assert_nested_wait_retired();
}

#[test]
fn vm_close_retires_nested_fiber_callback_capture_on_the_original_thread() {
    for panic_drop in [false, true] {
        reset_nested_wait(panic_drop);
        NESTED_FIBER_HOME_DROPS.store(0, std::sync::atomic::Ordering::Relaxed);
        NESTED_FIBER_HOME_WRONG_THREAD.store(false, std::sync::atomic::Ordering::Relaxed);
        let runtime = runtime();
        let process = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let _original = NestedFiberHomeDrop {
                    thread: std::thread::current().id(),
                    _local: std::rc::Rc::new(()),
                };
                // Fiber startup is acknowledged by its first receive. Complete
                // that existing handshake before entering a blocking child.
                assert!(fiber.try_recv::<u8>().is_none());
                let _ = fiber.apply(
                    atom("convergence_mixed_target"),
                    atom("nested_wait_outer"),
                    vec![],
                );
                panic!("VM close must not resume the original coroutine");
            }))
            .unwrap();
        wait_until_applied_fun_receives(&process);
        assert_eq!(
            runtime.shutdown(),
            if panic_drop {
                dreamvm_host_runtime::ShutdownOutcome::SchedulerPanicked
            } else {
                dreamvm_host_runtime::ShutdownOutcome::Drained
            }
        );
        assert_nested_wait_retired();
        assert_eq!(
            NESTED_FIBER_HOME_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert!(!NESTED_FIBER_HOME_WRONG_THREAD.load(std::sync::atomic::Ordering::Relaxed));
    }
}

#[test]
fn vm_close_retires_callback_captures_without_a_native_parent() {
    for panic_drop in [false, true] {
        reset_nested_wait(panic_drop);
        let mut scheduler = scheduler_with_loaded_modules(
            &["convergence_apply_mailbox"],
            &["lists", "erlang"],
            None,
        );
        let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "convergence_mixed_target",
        ))
        .unwrap();
        let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
        let function = scheduler.atom_table().intern("nested_wait_outer").unwrap();
        let pid = scheduler
            .try_spawn(
                module,
                dreamvm_sched::EntryPoint {
                    function,
                    args: vec![],
                },
                Default::default(),
            )
            .unwrap();
        let runtime = SchedulerRuntime::spawn(scheduler).unwrap();
        let process = runtime.node().try_assume_pid_scope(pid.to_erly()).unwrap();
        wait_until_applied_fun_receives(&process);
        assert_eq!(
            runtime.shutdown(),
            if panic_drop {
                dreamvm_host_runtime::ShutdownOutcome::SchedulerPanicked
            } else {
                dreamvm_host_runtime::ShutdownOutcome::Drained
            }
        );
        assert_nested_wait_retired();
    }
}

#[test]
fn old_parent_code_remains_live_while_nested_child_runs_another_module() {
    reset_nested_wait(false);
    let runtime = runtime_with_loaded_modules(
        &[
            "convergence_apply_identity",
            "convergence_apply_mailbox",
            "convergence_mixed_target",
        ],
        &["lists", "erlang", "erts_internal"],
        None,
    );
    let (finished, finished_rx) = std::sync::mpsc::channel();
    let parent = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_mixed_target"),
                    atom("nested_wait_outer"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Pid(context.self_pid().to_erly()),
                    erly_etf::Term::SmallInteger(42),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(atom("waiting_parent")),
                        erly_etf::Term::List {
                            elements: vec![
                                erly_etf::Term::Integer(300),
                                erly_etf::Term::Integer(301),
                                erly_etf::Term::Integer(302)
                            ],
                            tail: Box::new(erly_etf::Term::Nil)
                        }
                    ]),
                ])
            );
            finished.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    wait_until_applied_fun_receives(&parent);
    let target = parent.pid().clone();
    let (checked, checked_rx) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context
                .send(
                    context.self_pid(),
                    dreamvm_nif::Bytes::copy_from_slice(dreamvm_test_fixtures::fixture_bytes(
                        "convergence_mixed_target",
                    )),
                )
                .unwrap();
            let binary = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("binary_from_mail"),
                    vec![],
                )
                .await
                .unwrap();
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_load_binary"),
                    vec![binary],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(atom("module")),
                    erly_etf::Term::Atom(atom("convergence_mixed_target"))
                ])
            );
            context.send(context.self_pid(), target.clone()).unwrap();
            let active = context
                .apply_caught(
                    atom("convergence_apply_identity"),
                    atom("nested_check_process_code"),
                    vec![],
                )
                .await
                .unwrap_or_else(|error| match error {
                    dreamvm_host_runtime::ProcessApplyError::Exception {
                        class,
                        reason,
                        stacktrace,
                    } => panic!(
                        "old parent code query: {class:?} {:?} {:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace)
                    ),
                    error => panic!("old parent code query: {error:?}"),
                });
            assert_eq!(
                dreamvm_etf::owned_to_etf(active).unwrap(),
                erly_etf::Term::Atom(atom("true"))
            );
            let purged = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_soft_purge"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(purged).unwrap(),
                erly_etf::Term::Atom(atom("false"))
            );
            context
                .send(target, (atom("nested_release"), 42_u64))
                .unwrap();
            checked.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    checked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old parked caller prevents purge while current child belongs to another module");
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old caller returns after nested child release");
    assert_eq!(
        NESTED_WAIT_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        NESTED_WAIT_RESUMES.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert!(!NESTED_WAIT_WRONG_THREAD.load(std::sync::atomic::Ordering::Relaxed));
    let (purged, purged_rx) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_soft_purge"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(result).unwrap(),
                erly_etf::Term::Atom(atom("true"))
            );
            purged.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    purged_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("returned callback retains no completed code binding");
}

static LIVE_CACHED_POLICIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[derive(Default)]
struct CachedPolicyWitness {
    entered: std::sync::atomic::AtomicUsize,
    resumed: std::sync::atomic::AtomicUsize,
    captures_dropped: std::sync::atomic::AtomicUsize,
    resources_dropped: std::sync::atomic::AtomicUsize,
    fiber_home_drops: std::sync::atomic::AtomicUsize,
    fiber_home_resumes: std::sync::atomic::AtomicUsize,
    wrong_thread: std::sync::atomic::AtomicBool,
    callback_thread: std::sync::Mutex<Option<std::thread::ThreadId>>,
    dropped_in_callback: std::sync::atomic::AtomicBool,
}
std::thread_local! {
    static IN_CACHED_POLICY_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
struct CachedPolicyCallback;
impl CachedPolicyCallback {
    fn enter() -> Self {
        IN_CACHED_POLICY_CALLBACK.with(|active| assert!(!active.replace(true)));
        Self
    }
}
impl Drop for CachedPolicyCallback {
    fn drop(&mut self) {
        IN_CACHED_POLICY_CALLBACK.with(|active| active.set(false));
    }
}
struct CachedPolicy {
    fun: std::sync::Mutex<Option<dreamvm_term::OwnedTerm>>,
    witness: Arc<CachedPolicyWitness>,
    down: std::sync::mpsc::Sender<dreamvm_term::Pid>,
    dropped: std::sync::mpsc::Sender<()>,
    refusal: Option<CachedPolicyRefusal>,
}
impl dreamvm_resources::NifResource for CachedPolicy {
    const RESOURCE_NAME: &'static str = "cached_nested_policy";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &LIVE_CACHED_POLICIES
    }
}
impl dreamvm_resources::OnOwnerDown for CachedPolicy {
    fn on_owner_down(&self, owner: &dreamvm_term::Pid) {
        self.down.send(owner.clone()).unwrap();
    }
}
impl Drop for CachedPolicy {
    fn drop(&mut self) {
        self.witness
            .resources_dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.dropped.send(()).unwrap();
    }
}
struct CachedPolicyFiberCapture {
    thread: std::thread::ThreadId,
    witness: Arc<CachedPolicyWitness>,
    local: std::rc::Rc<Vec<u64>>,
}
impl Drop for CachedPolicyFiberCapture {
    fn drop(&mut self) {
        if self.thread != std::thread::current().id()
            || *self.witness.callback_thread.lock().unwrap() != Some(self.thread)
        {
            self.witness
                .wrong_thread
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.witness
            .fiber_home_drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

struct CachedPolicyFrame {
    resource: dreamvm_resources::Resource<CachedPolicy>,
    witness: Arc<CachedPolicyWitness>,
    thread: std::thread::ThreadId,
}
impl CachedPolicyFrame {
    fn from_arguments(args: dreamvm_bif_traits::BifArgs<'_>) -> Self {
        let resource = args
            .with_term_ref(0, |term| term.retain_resource().unwrap().unwrap())
            .unwrap();
        let resource =
            dreamvm_resources::Resource::<CachedPolicy>::from_resource_ref(&resource).unwrap();
        let witness = resource
            .with_value(|state| Arc::clone(&state.witness))
            .unwrap();
        let thread = std::thread::current().id();
        {
            let mut original = witness.callback_thread.lock().unwrap();
            if original.is_some_and(|original| original != thread) {
                witness
                    .wrong_thread
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            original.get_or_insert(thread);
        }
        witness
            .entered
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            resource,
            witness,
            thread: std::thread::current().id(),
        }
    }
    fn finish(
        self,
        result: dreamvm_messaging::ProcessApplyResult,
    ) -> Box<dyn dreamvm_error::ResumeRecipe> {
        self.witness
            .resumed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        dreamvm_error::resume::return_owned(
            result.expect("cached policy child returns under its original caller"),
        )
    }
}
impl Drop for CachedPolicyFrame {
    fn drop(&mut self) {
        if IN_CACHED_POLICY_CALLBACK.with(std::cell::Cell::get) {
            self.witness
                .dropped_in_callback
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if self.thread != std::thread::current().id() {
            self.witness
                .wrong_thread
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.witness
            .captures_dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_fun_bridge",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn nested_fun_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let _callback = CachedPolicyCallback::enter();
    let frame = CachedPolicyFrame::from_arguments(args);
    let fun = frame
        .resource
        .with_value(|state| state.fun.lock().unwrap().take().unwrap())
        .unwrap();
    let refusal = frame.resource.with_value(|state| state.refusal).unwrap();
    if let Some(refusal) = refusal {
        return refuse_cached_policy(call, args, process, fun, frame, refusal);
    }
    process
        .apply_fun(call, args, fun, vec![], move |result| frame.finish(result))
        .expect("one cached owned fun application")
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_fun_second_bridge",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn nested_fun_second_bridge<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let _callback = CachedPolicyCallback::enter();
    let frame = CachedPolicyFrame::from_arguments(args);
    process
        .apply(
            call,
            args,
            atom("convergence_apply_mailbox"),
            atom("take_wait_started"),
            vec![name("nested_fun_release")],
            move |result| frame.finish(result),
        )
        .expect("second nested callback enters its own BEAM child")
}
#[derive(Clone, Copy)]
enum CachedPolicyFinish {
    Return,
    Cancel,
    VmClose,
    HardPurge,
}

fn assert_cached_policy_result(result: dreamvm_term::OwnedTerm, pid: &dreamvm_term::Pid) {
    let integer = |value: i32| {
        if value < 256 {
            erly_etf::Term::SmallInteger(value as u8)
        } else {
            erly_etf::Term::Integer(value)
        }
    };
    let pid = erly_etf::Term::Pid(pid.to_erly());
    assert_eq!(
        dreamvm_etf::owned_to_etf(result).unwrap(),
        erly_etf::Term::Tuple(vec![
            pid.clone(),
            erly_etf::Term::Tuple(vec![
                pid,
                erly_etf::Term::SmallInteger(42),
                erly_etf::Term::Atom(atom("after_second")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(atom("fun_capture")),
                    erly_etf::Term::List {
                        elements: (1..=256).map(integer).collect(),
                        tail: Box::new(erly_etf::Term::Nil)
                    }
                ])
            ]),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(atom("outer_fun_root")),
                erly_etf::Term::List {
                    elements: (300..=302).map(integer).collect(),
                    tail: Box::new(erly_etf::Term::Nil)
                }
            ])
        ])
    );
}

#[derive(Clone, Copy)]
enum CachedPolicyHome {
    Async,
    Fiber,
}

fn assert_cached_policy_lifecycle(finish: CachedPolicyFinish, distinct_generation: bool) {
    assert_cached_policy_home_lifecycle(CachedPolicyHome::Async, finish, distinct_generation);
}

fn assert_cached_policy_home_lifecycle(
    home: CachedPolicyHome,
    finish: CachedPolicyFinish,
    distinct_generation: bool,
) {
    use std::sync::atomic::Ordering;
    let runtime = runtime_with_loaded_modules(
        &[
            "convergence_apply_identity",
            "convergence_apply_mailbox",
            "convergence_mixed_target",
        ],
        &["lists", "erlang", "erts_internal"],
        None,
    );
    let node = runtime.node().clone();
    let witness = Arc::new(CachedPolicyWitness::default());
    let body_witness = Arc::clone(&witness);
    let (created, created_rx) = std::sync::mpsc::channel();
    let (dropped, dropped_rx) = std::sync::mpsc::channel();
    let (down, down_rx) = std::sync::mpsc::channel();
    let (cancel, cancelled) = tokio::sync::oneshot::channel();
    let (finished, finished_rx) = std::sync::mpsc::channel();
    let parent = match home {
        CachedPolicyHome::Fiber => node
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let thread = std::thread::current().id();
                let capture = CachedPolicyFiberCapture {
                    thread,
                    witness: body_witness.clone(),
                    local: std::rc::Rc::new(vec![7_u64, 11, 13]),
                };
                let fun = fiber
                    .apply(atom("convergence_mixed_target"), atom("cached_policy_fun"), vec![])
                    .unwrap();
                let owner = fiber.resource_owner().clone();
                let resource = dreamvm_resources::Resource::new_owned(
                    CachedPolicy {
                        fun: std::sync::Mutex::new(Some(fun)),
                        witness: body_witness.clone(),
                        down,
                        dropped,
                        refusal: None,
                    },
                    &owner,
                ).unwrap();
                created.send((resource.clone(), owner)).unwrap();
                assert!(matches!(fiber.recv::<Atom>(),
                    dreamvm_messaging::Delivery::Info(tag)
                        if tag == atom("invoke_cached_policy")));
                let original = fiber.self_pid();
                fiber.send(original.clone(), atom("unread_before_policy")).unwrap();
                fiber.send(original.clone(), (atom("cached_policy"), resource)).unwrap();
                let result = fiber.apply(
                    atom("convergence_mixed_target"), atom("nested_fun_outer"), vec![],
                );
                body_witness.fiber_home_resumes.fetch_add(1, Ordering::Relaxed);
                assert!(matches!(finish, CachedPolicyFinish::Return),
                    "terminal cleanup cannot resume the original Fiber continuation");
                assert_cached_policy_result(result.unwrap(), &original);
                assert!(matches!(fiber.recv::<Atom>(),
                    dreamvm_messaging::Delivery::Info(tag)
                        if tag == atom("unread_before_policy")));
                assert!(matches!(fiber.recv::<(Atom, Atom)>(),
                    dreamvm_messaging::Delivery::Info((tag, name))
                        if tag == atom("started") && name == atom("nested_fun_release")));
                assert_eq!(std::thread::current().id(), thread);
                assert_eq!(*body_witness.callback_thread.lock().unwrap(), Some(thread));
                assert_eq!(capture.local.as_slice(), &[7, 11, 13]);
                finished.send(()).unwrap();
                Ok(())
            }))
            .unwrap(),
        CachedPolicyHome::Async => node.spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let fun = context.apply(atom("convergence_mixed_target"), atom("cached_policy_fun"), vec![]).await.unwrap();
        let owner = context.resource_owner().clone();
        let resource = dreamvm_resources::Resource::new_owned(CachedPolicy {
            fun: std::sync::Mutex::new(Some(fun)), witness: body_witness, down, dropped, refusal: None,
        }, &owner).unwrap();
        created.send((resource.clone(), owner)).unwrap();
        assert!(matches!(context.recv::<Atom>().await, Some(dreamvm_messaging::Delivery::Info(tag)) if tag == atom("invoke_cached_policy")));
        context.send(context.self_pid(), atom("unread_before_policy")).unwrap();
        context.send(context.self_pid(), (atom("cached_policy"), resource)).unwrap();
        tokio::select! {
            result = context.apply(atom("convergence_mixed_target"), atom("nested_fun_outer"), vec![]) => {
                if matches!(finish, CachedPolicyFinish::Return) {
                    assert_cached_policy_result(result.unwrap(), &context.self_pid());
                    assert!(matches!(context.recv::<Atom>().await, Some(dreamvm_messaging::Delivery::Info(tag)) if tag == atom("unread_before_policy")));
                    assert!(matches!(context.recv::<(Atom, Atom)>().await, Some(dreamvm_messaging::Delivery::Info((tag, name))) if tag == atom("started") && name == atom("nested_fun_release")));
                } else { assert!(result.is_err(), "closed callback cannot return normally"); }
            }
            _ = cancelled => {
                assert!(matches!(finish, CachedPolicyFinish::Cancel));
                assert_eq!(context.send(context.self_pid(), atom("after_abandonment")), Err(dreamvm_messaging::ProcessEffectError::ProcessGone));
            }
        }
        finished.send(()).unwrap();
        Ok(())
    })).unwrap(),
    };
    let (resource, owner) = created_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor
        .block_on(node.with_process(async |controller| {
            // Install a distinct generation while the resource holds the old fun.
            controller
                .send(
                    controller.self_pid(),
                    dreamvm_nif::Bytes::copy_from_slice(dreamvm_test_fixtures::fixture_bytes(
                        if distinct_generation {
                            "convergence_mixed_target_v2"
                        } else {
                            "convergence_mixed_target"
                        },
                    )),
                )
                .unwrap();
            let bytes = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("binary_from_mail"),
                    vec![],
                )
                .await
                .unwrap();
            let loaded = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_load_binary"),
                    vec![bytes],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(loaded).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(atom("module")),
                    erly_etf::Term::Atom(atom("convergence_mixed_target"))
                ])
            );
            controller
                .send(parent.pid().clone(), atom("invoke_cached_policy"))
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let summary = parent.summary().await.unwrap().unwrap();
                    if summary.status == "waiting"
                        && summary.message_queue_len == 2
                        && witness.entered.load(Ordering::Relaxed) == 2
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("both callback parents reach the original receiving child");
            controller
                .send(controller.self_pid(), parent.pid().clone())
                .unwrap();
            let old = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_check_process_code"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(old).unwrap(),
                erly_etf::Term::Atom(atom(if distinct_generation { "true" } else { "false" }))
            );
            let purge = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_soft_purge"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(purge).unwrap(),
                erly_etf::Term::Atom(atom(if distinct_generation { "false" } else { "true" }))
            );
        }))
        .unwrap();
    assert_eq!(witness.resumed.load(Ordering::Relaxed), 0);
    assert_eq!(witness.captures_dropped.load(Ordering::Relaxed), 0);
    match finish {
        CachedPolicyFinish::Return => {
            parent
                .send_blocking((atom("nested_fun_release"), 42_u64))
                .unwrap();
            finished_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("cached old fun and every original parent return");
        }
        CachedPolicyFinish::Cancel => match home {
            CachedPolicyHome::Async => {
                cancel.send(()).unwrap();
                finished_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("original home observes cancelled context");
            }
            CachedPolicyHome::Fiber => {
                executor
                    .block_on(node.with_process(async |controller| {
                        tokio::time::timeout(Duration::from_secs(5), async {
                            let _monitor = controller.monitor(parent.pid().clone()).await.unwrap();
                            controller
                                .exit(parent.pid().clone(), atom("kill"))
                                .await
                                .unwrap();
                            let Some(dreamvm_messaging::Delivery::Down { reason, .. }) =
                                controller.recv::<Atom>().await
                            else {
                                panic!("the original Fiber monitor observes its terminal");
                            };
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(reason).unwrap(),
                                erly_etf::Term::Atom(atom("killed"))
                            );
                        })
                        .await
                        .expect("the monitored original Fiber kill completes");
                    }))
                    .unwrap();
            }
        },
        CachedPolicyFinish::VmClose => {
            assert_eq!(
                runtime.shutdown(),
                dreamvm_host_runtime::ShutdownOutcome::Drained
            );
        }
        CachedPolicyFinish::HardPurge => {
            executor
                .block_on(node.with_process(async |controller| {
                    tokio::time::timeout(Duration::from_secs(5), async {
                        let _monitor = controller.monitor(parent.pid().clone()).await.unwrap();
                        let purged = controller
                            .apply(
                                atom("convergence_apply_identity"),
                                atom("nested_purge"),
                                vec![],
                            )
                            .await
                            .unwrap();
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(purged).unwrap(),
                            erly_etf::Term::Atom(atom("true"))
                        );
                        let Some(dreamvm_messaging::Delivery::Down { reason, .. }) =
                            controller.recv::<Atom>().await
                        else {
                            panic!("the original Fiber monitor observes its hard-purge terminal");
                        };
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).unwrap(),
                            erly_etf::Term::Atom(atom("killed"))
                        );
                    })
                    .await
                    .expect("hard purge discovers, kills and retires the old-code Fiber");
                }))
                .unwrap();
        }
    }
    assert_eq!(
        down_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        *parent.pid()
    );
    assert!(down_rx.try_recv().is_err());
    assert_eq!(witness.captures_dropped.load(Ordering::Relaxed), 2);
    assert_eq!(
        witness.resumed.load(Ordering::Relaxed),
        if matches!(finish, CachedPolicyFinish::Return) {
            2
        } else {
            0
        }
    );
    assert_eq!(
        witness.fiber_home_drops.load(Ordering::Relaxed),
        usize::from(matches!(home, CachedPolicyHome::Fiber))
    );
    assert_eq!(
        witness.fiber_home_resumes.load(Ordering::Relaxed),
        usize::from(
            matches!(home, CachedPolicyHome::Fiber) && matches!(finish, CachedPolicyFinish::Return)
        )
    );
    if matches!(home, CachedPolicyHome::Fiber) && !matches!(finish, CachedPolicyFinish::Return) {
        assert!(matches!(
            finished_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }
    assert!(!witness.wrong_thread.load(Ordering::Relaxed));
    assert!(!witness.dropped_in_callback.load(Ordering::Relaxed));
    assert_eq!(
        resource.track_owner(&owner),
        Err(if matches!(finish, CachedPolicyFinish::VmClose) {
            dreamvm_resources::ResourceOwnerError::VmStopped
        } else {
            dreamvm_resources::ResourceOwnerError::OwnerExited
        })
    );
    assert_eq!(witness.resources_dropped.load(Ordering::Relaxed), 0);
    drop(resource);
    dropped_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("final original resource owner retires");
    assert!(dropped_rx.try_recv().is_err());
    assert_eq!(witness.resources_dropped.load(Ordering::Relaxed), 1);
    if !matches!(finish, CachedPolicyFinish::VmClose) {
        executor
            .block_on(node.with_process(async |controller| {
                let purge = controller
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("nested_soft_purge"),
                        vec![],
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(purge).unwrap(),
                    erly_etf::Term::Atom(atom("true"))
                );
            }))
            .unwrap();
    }
}
#[test]
fn cached_owned_fun_reenters_rust_with_old_generation_and_complete_parent_roots() {
    assert_cached_policy_lifecycle(CachedPolicyFinish::Return, true);
}
#[test]
fn cached_owned_fun_restores_original_fiber_after_nested_old_generation_execution() {
    assert_cached_policy_home_lifecycle(CachedPolicyHome::Fiber, CachedPolicyFinish::Return, true);
}

#[test]
fn killing_cached_owned_fun_retires_original_fiber_and_both_callback_captures() {
    assert_cached_policy_home_lifecycle(CachedPolicyHome::Fiber, CachedPolicyFinish::Cancel, true);
}

#[test]
fn vm_close_retires_cached_owned_fun_and_original_fiber_capture() {
    assert_cached_policy_home_lifecycle(CachedPolicyHome::Fiber, CachedPolicyFinish::VmClose, true);
}

#[test]
fn cached_owned_fun_identical_reload_preserves_original_fiber_generation_identity() {
    assert_cached_policy_home_lifecycle(CachedPolicyHome::Fiber, CachedPolicyFinish::Return, false);
}

#[test]
fn hard_purge_retires_cached_owned_fun_and_original_fiber_callback_ancestry() {
    assert_cached_policy_home_lifecycle(
        CachedPolicyHome::Fiber,
        CachedPolicyFinish::HardPurge,
        true,
    );
}

#[test]
fn abandoning_cached_owned_fun_retires_both_callback_captures_and_original_resource() {
    assert_cached_policy_lifecycle(CachedPolicyFinish::Cancel, true);
}
#[test]
fn vm_close_retires_cached_owned_fun_and_both_original_callback_captures() {
    assert_cached_policy_lifecycle(CachedPolicyFinish::VmClose, true);
}

#[test]
fn cached_owned_fun_identical_reload_matches_otp_generation_identity() {
    assert_cached_policy_lifecycle(CachedPolicyFinish::Return, false);
}

#[derive(Clone, Copy)]
enum CachedPolicyRefusal {
    Fun,
    Mfa,
    Yield,
    Terminal,
}

struct PanickingPolicyCapture(CachedPolicyFrame);
impl PanickingPolicyCapture {
    fn forbidden(
        self,
        _result: dreamvm_messaging::ProcessApplyResult,
    ) -> Box<dyn dreamvm_error::ResumeRecipe> {
        self.0
            .witness
            .resumed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("a refused producer must never invoke its continuation");
    }
}
impl Drop for PanickingPolicyCapture {
    fn drop(&mut self) {
        panic!("refused policy capture retirement");
    }
}

fn refuse_cached_policy<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    fun: dreamvm_term::OwnedTerm,
    frame: CachedPolicyFrame,
    refusal: CachedPolicyRefusal,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = PanickingPolicyCapture(frame);
    match refusal {
        CachedPolicyRefusal::Fun => {
            let first = process
                .apply_fun(call, args, fun, vec![], move |result| {
                    capture.forbidden(result)
                })
                .unwrap();
            let second = PanickingPolicyCapture(CachedPolicyFrame::from_arguments(args));
            assert!(
                process
                    .apply(
                        call,
                        args,
                        atom("convergence_mixed_target"),
                        atom("nested_forbidden"),
                        vec![],
                        move |result| second.forbidden(result)
                    )
                    .is_err()
            );
            first
        }
        CachedPolicyRefusal::Mfa => {
            let first = process
                .apply(
                    call,
                    args,
                    atom("convergence_mixed_target"),
                    atom("nested_forbidden"),
                    vec![],
                    move |result| capture.forbidden(result),
                )
                .unwrap();
            let second = PanickingPolicyCapture(CachedPolicyFrame::from_arguments(args));
            assert!(
                process
                    .apply_fun(call, args, fun, vec![], move |result| second
                        .forbidden(result))
                    .is_err()
            );
            first
        }
        CachedPolicyRefusal::Yield | CachedPolicyRefusal::Terminal => {
            if matches!(refusal, CachedPolicyRefusal::Yield) {
                process.select_yield().unwrap();
            }
            let first = call.return_atom(args, atom("original_terminal")).unwrap();
            assert!(
                process
                    .apply_fun(call, args, fun, vec![], move |result| capture
                        .forbidden(result))
                    .is_err()
            );
            first
        }
    }
}

fn assert_cached_policy_refusal(refusal: CachedPolicyRefusal) {
    use std::sync::atomic::Ordering;
    let runtime = runtime();
    let node = runtime.node().clone();
    let witness = Arc::new(CachedPolicyWitness::default());
    let body_witness = Arc::clone(&witness);
    let (created, created_rx) = std::sync::mpsc::channel();
    let (down, down_rx) = std::sync::mpsc::channel();
    let (dropped, dropped_rx) = std::sync::mpsc::channel();
    let parent = node.spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let fun = context.apply(atom("convergence_mixed_target"), atom("cached_policy_fun"), vec![]).await.unwrap();
        let owner = context.resource_owner().clone();
        let resource = dreamvm_resources::Resource::new_owned(CachedPolicy {
            fun: std::sync::Mutex::new(Some(fun)), witness: body_witness, down, dropped, refusal: Some(refusal),
        }, &owner).unwrap();
        created.send((resource.clone(), owner)).unwrap();
        assert!(matches!(context.recv::<Atom>().await, Some(dreamvm_messaging::Delivery::Info(tag)) if tag == atom("invoke_cached_policy")));
        context.send(context.self_pid(), (atom("cached_policy"), resource)).unwrap();
        assert!(context.apply(atom("convergence_mixed_target"), atom("nested_fun_outer"), vec![]).await.is_err());
        Ok(())
    })).unwrap();
    let (resource, owner) = created_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let reason = executor.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (reason, sent) =
                tokio::join!(parent.wait(), parent.send(atom("invoke_cached_policy")));
            sent.unwrap();
            dreamvm_etf::owned_to_etf(reason.unwrap()).unwrap()
        })
        .await
        .unwrap()
    });
    assert_eq!(reason, erly_etf::Term::Atom(atom("system_limit")));
    assert_eq!(
        down_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        *parent.pid()
    );
    assert!(down_rx.try_recv().is_err());
    let captures = if matches!(refusal, CachedPolicyRefusal::Fun | CachedPolicyRefusal::Mfa) {
        2
    } else {
        1
    };
    assert_eq!(witness.entered.load(Ordering::Relaxed), captures);
    assert_eq!(witness.captures_dropped.load(Ordering::Relaxed), captures);
    assert_eq!(witness.resumed.load(Ordering::Relaxed), 0);
    assert_eq!(CALLBACK_FORBIDDEN_CALLS.load(Ordering::Relaxed), 0);
    assert!(!witness.wrong_thread.load(Ordering::Relaxed));
    assert!(!witness.dropped_in_callback.load(Ordering::Relaxed));
    assert_eq!(
        resource.track_owner(&owner),
        Err(dreamvm_resources::ResourceOwnerError::OwnerExited)
    );
    drop(resource);
    dropped_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(witness.resources_dropped.load(Ordering::Relaxed), 1);
    executor
        .block_on(node.with_process(async |context| {
            let pid = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(pid).unwrap(),
                erly_etf::Term::Pid(context.self_pid().to_erly())
            );
        }))
        .unwrap();
}

#[test]
fn refusing_mfa_after_owned_fun_retires_both_panicking_captures() {
    assert_cached_policy_refusal(CachedPolicyRefusal::Fun);
}
#[test]
fn refusing_owned_fun_after_mfa_retires_both_panicking_captures() {
    assert_cached_policy_refusal(CachedPolicyRefusal::Mfa);
}
#[test]
fn refusing_owned_fun_after_other_effect_retires_panicking_capture() {
    assert_cached_policy_refusal(CachedPolicyRefusal::Yield);
}
#[test]
fn refusing_owned_fun_after_terminal_retires_panicking_capture() {
    assert_cached_policy_refusal(CachedPolicyRefusal::Terminal);
}

// OTP-29.0.5 erl_process.c initializes a plain spawn's dictionary to NULL;
// proc_lib:init_p alone installs $ancestors and $initial_call. Native process
// homes follow plain spawn semantics even when they execute BEAM in place.
#[test]
fn plain_native_homes_start_with_empty_dictionaries() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    let async_done = done.clone();
    let asynchronous = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let dictionary = context
                .apply(atom("erlang"), atom("get"), vec![])
                .await
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(dictionary).unwrap(),
                erly_etf::Term::Nil
            );
            async_done.send(context.self_pid()).unwrap();
            Ok(())
        }))
        .unwrap();
    let thread_done = done.clone();
    let threaded = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let dictionary = context.apply(atom("erlang"), atom("get"), vec![]).unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(dictionary).unwrap(),
                erly_etf::Term::Nil
            );
            thread_done.send(context.self_pid()).unwrap();
            Ok(())
        }))
        .unwrap();
    let fibered = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let dictionary = fiber.apply(atom("erlang"), atom("get"), vec![]).unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(dictionary).unwrap(),
                erly_etf::Term::Nil
            );
            done.send(fiber.self_pid()).unwrap();
            Ok(())
        }))
        .unwrap();
    let mut expected = vec![
        asynchronous.pid().clone(),
        threaded.pid().clone(),
        fibered.pid().clone(),
    ];
    for _ in 0..3 {
        let pid = received
            .recv_timeout(Duration::from_secs(5))
            .expect("plain native dictionary observation");
        let index = expected
            .iter()
            .position(|expected| *expected == pid)
            .expect("original native PID");
        expected.swap_remove(index);
    }
    assert!(expected.is_empty());
}

#[dreamvm_nif::beam_module("convergence_mixed_target")]
mod imported_gc {
    #[import(process)]
    pub(super) fn gc_then_self() -> dreamvm_term::Pid;
}

#[dreamvm_nif::beam_module("convergence_apply_pdict")]
mod imported_dictionary {
    #[import(process)]
    pub(super) fn write(key: Atom, value: Vec<u64>) -> Atom;

    #[import(process)]
    pub(super) fn read(key: Atom) -> Vec<u64>;
}

#[dreamvm_nif::beam_module("convergence_apply_exception")]
mod imported_raise {
    #[import(process)]
    pub(super) fn raise_error();
    #[import(process)]
    pub(super) fn raise_exit();
    #[import(process)]
    pub(super) fn raise_throw();
}

#[test]
fn generated_process_import_retains_compound_dictionary_and_mail_through_gc() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let original = context.self_pid();
            let values = (1..=256).collect::<Vec<u64>>();
            context
                .send(original.clone(), (atom("unread_import"), 7_u64))
                .unwrap();
            assert_eq!(
                imported_dictionary::write(&mut context, atom("import_values"), values.clone())
                    .await
                    .unwrap(),
                atom("undefined")
            );
            assert_eq!(
                imported_gc::gc_then_self(&mut context).await.unwrap(),
                original
            );
            assert_eq!(
                imported_dictionary::read(&mut context, atom("import_values"))
                    .await
                    .unwrap(),
                values
            );
            for (raised, expected, reason) in [
                (
                    imported_raise::raise_error(&mut context).await,
                    dreamvm_nif::ExceptionClass::Error,
                    "boom",
                ),
                (
                    imported_raise::raise_exit(&mut context).await,
                    dreamvm_nif::ExceptionClass::Exit,
                    "exited",
                ),
                (
                    imported_raise::raise_throw(&mut context).await,
                    dreamvm_nif::ExceptionClass::Throw,
                    "thrown",
                ),
            ] {
                let Err(dreamvm_nif::ImportError::Raised(exception)) = raised else {
                    panic!("the declared target must retain its caught exception");
                };
                assert_eq!(exception.class, expected);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(exception.reason).unwrap(),
                    erly_etf::Term::Atom(atom(reason))
                );
            }

            assert!(matches!(context.recv::<(Atom, u64)>().await,
                Some(dreamvm_messaging::Delivery::Info((tag, 7))) if tag == atom("unread_import")));
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)).unwrap(),
        *process.pid()
    );
}
