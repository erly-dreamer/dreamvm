//! A real OTP application owns a compiled Rust service and its diagnostics.
#![cfg(all(feature = "beam", unix))]

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use dreamvm_host_runtime::{
    NoMessage, ServiceContext, ServiceSpec, TypedCallReply, TypedGenServer, Vm, VmConfig,
};
use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession, OwnedTerm};
use dreamvm_term::Pid;
use erly_etf::Term;
use erly_symbols::Atom;

static POLICY_DROPS: AtomicUsize = AtomicUsize::new(0);
static CALLBACK_DROPS: AtomicUsize = AtomicUsize::new(0);
static SIGNAL_RESUMES: AtomicUsize = AtomicUsize::new(0);
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn request_atom(source: OwnedTerm) -> Atom {
    let mut session = OwnedDecodeSession::<Atom>::new(source);
    loop {
        session = match session.resume(16) {
            OwnedDecodeProgress::Ready { value, .. } => return value,
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve request cursor")),
            _ => panic!("the application sends a defined policy atom"),
        };
    }
}

struct Policy;
impl Drop for Policy {
    fn drop(&mut self) {
        POLICY_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
impl TypedGenServer for Policy {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
    fn handle_foreign_call(
        &mut self,
        request: OwnedTerm,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        assert_eq!(context.resource_owner().pid(), *context.self_pid());
        let request = request_atom(request);
        let (module, function) = match request.as_str() {
            "probe" => ("convergence_hosted_application", "probe"),
            "crash" => ("convergence_mixed_target", "nested_error_outer"),
            "crash_neighbours" => ("convergence_hosted_application", "crash_with_neighbour"),
            "crash_cross_home_neighbours" => (
                "convergence_hosted_application",
                "crash_with_cross_home_neighbour",
            ),
            "crash_neighbour_chain" => (
                "convergence_hosted_application",
                "crash_with_neighbour_chain",
            ),
            "crash_neighbour_metadata" => (
                "convergence_hosted_application",
                "crash_with_neighbour_metadata",
            ),
            "uncaught_throw" => ("convergence_hosted_application", "throw_outer"),
            "forced_signal" => ("convergence_hosted_application", "signal_outer"),
            "abnormal_exit" | "normal_exit" | "shutdown_exit" | "shutdown_tuple_exit" => {
                ("convergence_hosted_application", request.as_str())
            }
            _ => panic!("the application sends a defined policy request"),
        };
        TypedCallReply::apply(
            Atom::known(module),
            Atom::known(function),
            vec![],
            |_, result, _| {
                TypedCallReply::Reply(
                    result.expect("only a normal policy result resumes the service"),
                )
            },
        )
    }
}

fn prepare_policy(
    arguments: OwnedTerm,
    name: Atom,
    runtime: &tokio::runtime::Handle,
) -> Result<dreamvm_host_runtime::PlannedChild, dreamvm_sched::SelectedNativeChildFactoryRefusal> {
    drop(arguments);
    Ok(ServiceSpec::typed_async(|context| {
        Box::pin(async move {
            assert_eq!(context.resource_owner().pid(), *context.self_pid());
            Policy
        })
    })
    .registered(name)
    .start(runtime))
}
inventory::submit! {
    dreamvm_host_runtime::CompiledNativeChildRegistration {
        name: "hosted_report_policy",
        prepare: prepare_policy,
    }
}

struct CallbackCapture(std::thread::ThreadId);
impl Drop for CallbackCapture {
    fn drop(&mut self) {
        assert_eq!(self.0, std::thread::current().id());
        CALLBACK_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_error_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_error_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = CallbackCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            Atom::known("convergence_mixed_target"),
            Atom::known("nested_error_inner"),
            vec![],
            move |result| raise_original(result, dreamvm_error::Class::Error, capture),
        )
        .unwrap()
}

#[dreamvm_bif_macro::bif(
    module = "convergence_hosted_application",
    name = "nested_exit_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_exit_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = CallbackCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            Atom::known("convergence_hosted_application"),
            Atom::known("exit_inner"),
            vec![],
            move |result| raise_original(result, dreamvm_error::Class::Exit, capture),
        )
        .unwrap()
}

#[dreamvm_bif_macro::bif(
    module = "convergence_hosted_application",
    name = "nested_throw_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_throw_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = CallbackCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            Atom::known("convergence_hosted_application"),
            Atom::known("throw_inner"),
            vec![],
            move |result| raise_original(result, dreamvm_error::Class::Throw, capture),
        )
        .unwrap()
}

#[dreamvm_bif_macro::bif(
    module = "convergence_hosted_application",
    name = "nested_signal_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn nested_signal_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = CallbackCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            Atom::known("convergence_hosted_application"),
            Atom::known("signal_wait"),
            vec![],
            move |result| {
                SIGNAL_RESUMES.fetch_add(1, Ordering::SeqCst);
                drop(capture);
                dreamvm_error::resume::return_owned(
                    result.expect("a killed callback cannot resume"),
                )
            },
        )
        .unwrap()
}

fn raise_original(
    result: Result<OwnedTerm, dreamvm_host_runtime::ProcessApplyError>,
    expected_class: dreamvm_error::Class,
    capture: CallbackCapture,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    drop(capture);
    let Err(dreamvm_host_runtime::ProcessApplyError::Exception {
        class,
        reason,
        stacktrace,
    }) = result
    else {
        panic!("the real child raises its original BEAM exception")
    };
    assert_eq!(
        class,
        Atom::known(match expected_class {
            dreamvm_error::Class::Error => "error",
            dreamvm_error::Class::Exit => "exit",
            dreamvm_error::Class::Throw => "throw",
        })
    );
    let layout = dreamvm_error::OwnedExceptionTermLayout {
        provided_stacktrace: true,
        ..Default::default()
    }
    .validated()
    .unwrap();
    dreamvm_error::resume::raise_owned(
        dreamvm_error::OwnedException::from_term_cohort(
            expected_class,
            dreamvm_error::ExceptionFlags::new(),
            dreamvm_error::StackTrace::empty(),
            true,
            layout,
            dreamvm_term::OwnedTermCohort::new(vec![reason, stacktrace]).unwrap(),
        )
        .unwrap(),
    )
}

#[test]
fn application_owned_native_failure_reports_original_startup_identity() {
    application_report_probe("run", 3, 2, 1);
}

#[test]
fn application_uncaught_throw_reports_raw_class_and_normalizes_original_terminal() {
    application_report_probe("run_throw", 3, 2, 1);
}

#[test]
fn application_native_failure_reports_linked_waiting_neighbour() {
    application_report_probe("run_neighbours", 3, 2, 0);
}

#[test]
fn application_native_failure_reports_neighbour_on_another_home() {
    application_report_probe("run_cross_home_neighbours", 3, 2, 0);
}

#[test]
fn application_native_failure_bounds_and_orders_real_linked_neighbours() {
    application_report_probe("run_neighbour_bound", 3, 2, 0);
}

#[test]
fn application_native_neighbour_retains_opaque_initial_call_metadata() {
    application_report_probe("run_neighbour_metadata", 3, 2, 0);
}

#[test]
fn application_native_exit_report_preserves_proc_lib_suppression() {
    application_report_probe("run_exit_reports", 4, 6, 4);
}

#[test]
fn application_forced_kill_retires_nested_callback_without_proc_lib_report() {
    application_report_probe("run_forced_signal", 3, 2, 1);
}

fn application_report_probe(
    function: &str,
    fields: usize,
    policy_drops: usize,
    callback_drops: usize,
) {
    // Each real VM owns its factories, while these drop witnesses are shared
    // by this test executable. Keep consumers independently executable.
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    POLICY_DROPS.store(0, Ordering::SeqCst);
    CALLBACK_DROPS.store(0, Ordering::SeqCst);
    SIGNAL_RESUMES.store(0, Ordering::SeqCst);
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
    let scratch = tempfile::tempdir().unwrap();
    let ebin = scratch.path().join("convergence_hosted_application-1/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    for name in ["convergence_hosted_application", "convergence_mixed_target"] {
        std::fs::write(
            ebin.join(format!("{name}.beam")),
            dreamvm_test_fixtures::fixture_bytes(name),
        )
        .unwrap();
    }
    std::fs::write(ebin.join("convergence_hosted_application.app"), b"{application,convergence_hosted_application,[{vsn,\"1\"},{modules,[convergence_hosted_application,convergence_mixed_target]},{applications,[kernel,stdlib]},{mod,{convergence_hosted_application,[]}}]}.").unwrap();
    // An uncaught Apply action propagates its BEAM child exception to the
    // original process root, unlike gen_server's lexical callback throw catch.
    let stock_startup = if function == "run_throw" {
        "ok=application:set_env(convergence_hosted_application,uncaught_entry,true), "
    } else {
        ""
    };
    let oracle = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-no_dot_erlang", "-pa"])
        .arg(&ebin)
        .arg("-eval")
        .arg(format!(r#"{stock_startup}{{ok,_}}=application:ensure_all_started(convergence_hosted_application), io:format("HOSTED=~w~n",[convergence_hosted_application:{function}()]), halt()."#))
        .output().expect("run pinned OTP application and logger control");
    assert!(
        oracle.status.success(),
        "OTP application oracle failed: stdout={} stderr={}",
        String::from_utf8_lossy(&oracle.stdout),
        String::from_utf8_lossy(&oracle.stderr)
    );
    let expected_oracle = format!("HOSTED={{{}}}", vec!["true"; fields].join(","));
    assert!(
        String::from_utf8_lossy(&oracle.stdout)
            .lines()
            .any(|line| line == expected_oracle),
        "OTP application contract: stdout={} stderr={}",
        String::from_utf8_lossy(&oracle.stdout),
        String::from_utf8_lossy(&oracle.stderr)
    );
    eprintln!(
        "{}",
        String::from_utf8_lossy(&oracle.stdout)
            .lines()
            .find(|line| line.starts_with("HOSTED="))
            .unwrap()
    );
    let topology = if function == "run_cross_home_neighbours" {
        dreamvm_host_runtime::SchedulerTopology::new(2).expect("two physical homes")
    } else {
        dreamvm_host_runtime::SchedulerTopology::single()
    };
    let vm = Vm::start_blocking(
        VmConfig::new()
            .scheduler_topology(topology)
            .library_dirs([otp.root().join("lib"), scratch.path().to_path_buf()])
            .start_application("convergence_hosted_application"),
    )
    .expect("actual OTP application starts its compiled Rust child");
    let result: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "convergence_hosted_application",
            function,
            Vec::new(),
            Duration::from_secs(20),
        )
        .unwrap_or_else(|error| panic!("actual application diagnostic observation: {error}"));
    let result = dreamvm_etf::owned_to_etf(result).unwrap();
    assert_eq!(CALLBACK_DROPS.load(Ordering::SeqCst), callback_drops);
    assert_eq!(SIGNAL_RESUMES.load(Ordering::SeqCst), 0);
    let application_policy_drops = POLICY_DROPS.load(Ordering::SeqCst);
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert_eq!(application_policy_drops, policy_drops);
    assert_eq!(
        result,
        Term::Tuple(vec![Term::Atom(Atom::known("true")); fields])
    );
}
