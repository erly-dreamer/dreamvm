//! A Rust service an OTP application's supervisor starts reports its exits as
//! a `proc_lib` process does.
//!
//! The committed `native_crash_report_app` bytecode is a real application: its
//! supervisor starts the Rust policy below with `dreamvm:spawn_native/3`, and
//! its checks capture the reports with their own logger handler. Each check
//! runs first under pinned `erl`, where a stock gen_server stands in for the
//! policy, then on DREAM.

#![cfg(feature = "beam")]

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{
    CompiledNativeChildRegistration, EvalError, HandleCall, NoMessage, ServiceContext, ServiceSpec,
    ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig, prepare_registered_service,
};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, Request};

const APPLICATION: &str = "native_crash_report_app";
const TIMEOUT: Duration = Duration::from_secs(20);

#[dreamvm_nif::beam_module("native_crash_report_app")]
mod app {
    /// `{self(), group_leader(), get('$ancestors'), get('$initial_call')}`.
    #[import(process)]
    pub fn identity() -> OwnedTerm;

    /// `process_info(self(), Items)`.
    #[import(process)]
    pub fn self_view(items: OwnedTerm) -> OwnedTerm;

    /// Links a neighbour that waits in a receive, and returns its pid.
    #[import(process)]
    pub fn spawn_neighbour() -> OwnedTerm;

    /// Waits in a receive that never matches.
    #[import(process)]
    pub fn wait() -> OwnedTerm;
}

/// What the application's checks ask the policy.
#[derive(Decode, Encode, Request)]
#[reply(OwnedTerm)]
enum PolicyRequest {
    #[term(rename = "identity")]
    Identity,
    /// `{self_view, Items}`: what the policy sees of itself.
    #[term(rename = "self_view")]
    SelfView(OwnedTerm),
    #[term(rename = "neighbour")]
    Neighbour,
    #[term(rename = "wait")]
    Wait,
    /// `{stop, Reason}`: stop with `Reason`, as `{stop, Reason, State}` does.
    #[term(rename = "stop")]
    Stop(OwnedTerm),
}

/// Policies started and dropped: each instance, crashed or replaced, is
/// dropped once. The counts are shared by this binary's tests, which take
/// `ONE_VM` to run one VM at a time.
static STARTED: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static ONE_VM: Mutex<()> = Mutex::new(());

struct Policy;

impl Policy {
    fn start() -> Self {
        STARTED.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

impl TypedGenServer for Policy {
    type Calls = PolicyRequest;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<PolicyRequest> for Policy {
    fn handle_call(
        &mut self,
        request: PolicyRequest,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        let import = match request {
            PolicyRequest::Identity => app::identity_prepare(context),
            PolicyRequest::SelfView(items) => app::self_view_prepare(context, items),
            PolicyRequest::Neighbour => app::spawn_neighbour_prepare(context),
            PolicyRequest::Wait => app::wait_prepare(context),
            PolicyRequest::Stop(reason) => return TypedCallReply::stop_noreply(reason),
        };
        TypedCallReply::import(import.expect("prepare the import"), |_, reply, _| {
            TypedCallReply::Reply(reply.expect("the import returns"))
        })
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "crash_report_policy",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation,
                |_: &OwnedTerm| ServiceSpec::typed(Policy::start),
            )
        },
    }
}

/// A library directory holding the application's `ebin`.
fn application_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("scratch library directory");
    let ebin = dir.path().join(format!("{APPLICATION}-1/ebin"));
    std::fs::create_dir_all(&ebin).expect("create ebin");
    std::fs::write(
        ebin.join(format!("{APPLICATION}.beam")),
        dreamvm_test_fixtures::fixture_bytes(APPLICATION),
    )
    .expect("write the application module");
    std::fs::write(
        ebin.join(format!("{APPLICATION}.app")),
        format!(
            "{{application,{APPLICATION},[{{vsn,\"1\"}},{{modules,[{APPLICATION}]}},\
             {{registered,[native_crash_sup,crash_report_policy]}},\
             {{applications,[kernel,stdlib]}},{{mod,{{{APPLICATION},[]}}}}]}}."
        ),
    )
    .expect("write the application resource file");
    dir
}

/// What `check` returns under pinned `erl`, printed with `~0p`.
fn otp_reference(check: &str) -> String {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let dir = application_dir();
    let oracle = std::process::Command::new(otp.executable("erl").expect("pinned erl"))
        .args(["-noshell", "-pa"])
        .arg(dir.path().join(format!("{APPLICATION}-1/ebin")))
        .arg("-eval")
        .arg(format!(
            "ok = logger:remove_handler(default), \
             {{ok, _}} = application:ensure_all_started({APPLICATION}), \
             io:format(\"~0p\", [{APPLICATION}:{check}()]), halt()."
        ))
        .output()
        .expect("run the OTP reference");
    assert!(
        oracle.status.success(),
        "OTP reference failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    String::from_utf8(oracle.stdout).expect("UTF-8 output")
}

fn boot(otp_lib: &Path, application: &Path) -> Vm {
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib)
            .library_dir(application)
            .start_application(APPLICATION),
    )
    .unwrap_or_else(|error| panic!("the application starts its Rust policy: {error}"))
}

/// Runs `check`, which stops the policy, under pinned `erl` and on DREAM; both
/// must return `ok`, and the supervisor must have restarted the policy.
fn assert_reported_like_otp(check: &str) {
    assert_like_otp(check);
    assert!(
        STARTED.load(Ordering::SeqCst) > 1,
        "the supervisor restarted the policy"
    );
}

/// Runs `check` under pinned `erl` and on DREAM; both must return `ok`, and
/// every policy started must be dropped once.
fn assert_like_otp(check: &str) {
    assert_eq!(
        otp_reference(check),
        "ok",
        "the OTP reference passes {check}"
    );

    let _one_vm = ONE_VM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    STARTED.store(0, Ordering::SeqCst);
    DROPPED.store(0, Ordering::SeqCst);
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let dir = application_dir();
    let vm = boot(&otp.root().join("lib"), dir.path());
    let outcome: OwnedTerm =
        match vm
            .node()
            .eval_blocking(APPLICATION, check, &[] as &[i64], TIMEOUT)
        {
            Ok(outcome) => outcome,
            Err(EvalError::Raised { class, reason }) => {
                panic!("{check} raised {class:?}:{:?}", readable(&vm, reason))
            }
            Err(error) => panic!("{check} fails: {error:?}"),
        };
    if outcome.as_atom().is_none_or(|ok| ok.as_str() != "ok") {
        panic!("{check} on DREAM returned {:?}", readable(&vm, outcome));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        DROPPED.load(Ordering::SeqCst),
        STARTED.load(Ordering::SeqCst)
    );
}

/// `term` as an ETF value, for a failure message.
fn readable(vm: &Vm, term: OwnedTerm) -> erly_etf::Term {
    let node = vm.node();
    let binary: OwnedTerm = node
        .eval_blocking("erlang", "term_to_binary", &[term], TIMEOUT)
        .expect("term_to_binary/1");
    let bytes: Vec<u8> = node
        .eval_blocking("erlang", "binary_to_list", &[binary], TIMEOUT)
        .expect("binary_to_list/1");
    erly_etf::decode_with_prefix(&bytes).expect("external term format")
}

#[test]
fn an_abnormal_exit_reports_the_original_startup_identity() {
    assert_reported_like_otp("crash_report");
}

#[test]
fn the_report_names_a_linked_waiting_neighbour() {
    assert_reported_like_otp("neighbour_report");
}

#[test]
fn normal_and_shutdown_exits_are_not_reported() {
    assert_reported_like_otp("quiet_exits");
}

#[test]
fn a_stopped_policy_logs_the_gen_server_terminate_report_first() {
    assert_reported_like_otp("terminate_report");
}

#[test]
fn another_process_sees_the_policy_as_it_sees_itself() {
    assert_like_otp("foreign_view");
}

#[test]
fn a_kill_while_waiting_in_beam_code_is_not_reported() {
    assert_reported_like_otp("killed_quietly");
}
