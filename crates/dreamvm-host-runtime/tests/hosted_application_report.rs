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
        let function = match request.as_str() {
            "probe" => "probe",
            "crash" => "nested_error_outer",
            _ => panic!("the application sends a defined policy request"),
        };
        let module = if function == "probe" {
            "convergence_hosted_application"
        } else {
            "convergence_mixed_target"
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
            move |result| {
                drop(capture);
                let Err(dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                }) = result
                else {
                    panic!("the real child raises its BEAM error")
                };
                assert_eq!(class, Atom::known("error"));
                let layout = dreamvm_error::OwnedExceptionTermLayout::new(
                    false, false, false, false, false, true,
                )
                .unwrap();
                dreamvm_error::resume::raise_owned(
                    dreamvm_error::OwnedException::from_term_cohort(
                        dreamvm_error::Class::Error,
                        dreamvm_error::ExceptionFlags::new(),
                        dreamvm_error::StackTrace::empty(),
                        true,
                        layout,
                        dreamvm_term::OwnedTermCohort::new(vec![reason, stacktrace]).unwrap(),
                    )
                    .unwrap(),
                )
            },
        )
        .unwrap()
}

#[test]
fn application_owned_native_failure_reports_original_startup_identity() {
    POLICY_DROPS.store(0, Ordering::SeqCst);
    CALLBACK_DROPS.store(0, Ordering::SeqCst);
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
    let oracle = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-no_dot_erlang", "-pa"])
        .arg(&ebin)
        .args(["-eval", r#"{ok,_}=application:ensure_all_started(convergence_hosted_application), io:format("HOSTED=~w~n",[convergence_hosted_application:run()]), halt()."#])
        .output().expect("run pinned OTP application and logger control");
    assert!(
        oracle.status.success(),
        "OTP application oracle failed: stdout={} stderr={}",
        String::from_utf8_lossy(&oracle.stdout),
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert!(
        String::from_utf8_lossy(&oracle.stdout)
            .lines()
            .any(|line| line == "HOSTED={true,true,true}"),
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
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs([otp.root().join("lib"), scratch.path().to_path_buf()])
            .start_application("convergence_hosted_application"),
    )
    .expect("actual OTP application starts its compiled Rust child");
    let result: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "convergence_hosted_application",
            "run",
            Vec::new(),
            Duration::from_secs(20),
        )
        .expect("actual application probe completes with its diagnostic observation");
    let result = dreamvm_etf::owned_to_etf(result).unwrap();
    assert_eq!(CALLBACK_DROPS.load(Ordering::SeqCst), 1);
    let application_policy_drops = POLICY_DROPS.load(Ordering::SeqCst);
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert_eq!(application_policy_drops, 2);
    assert_eq!(
        result,
        Term::Tuple(vec![
            Term::Atom(Atom::known("true")),
            Term::Atom(Atom::known("true")),
            Term::Atom(Atom::known("true"))
        ])
    );
}
