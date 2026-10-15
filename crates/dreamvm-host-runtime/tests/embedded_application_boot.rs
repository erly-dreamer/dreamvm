//! Public embedding coverage for OTP application startup.

#![cfg(feature = "beam")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    ApplicationBundle, BeamBootStage, BootError, RuntimeBundle, ShutdownOutcome, Vm, VmConfig,
};
use dreamvm_nif::OwnedTerm;
use dreamvm_sched::BootExecError;
use erly_symbols::Atom;

/// Resolve the pinned OTP root through the one sanctioned resolver.
///
/// Absent is skippable; wrong-version or DREAM-resolved-as-OTP is not, which is
/// why this panics rather than returning `None` on a non-absent failure.
fn otp_root() -> Option<PathBuf> {
    match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => Some(otp.root().to_path_buf()),
        Err(error) if error.is_absent() => None,
        Err(error) => panic!("{error}"),
    }
}

/// Resolve the Elixir `lib` directory through the same resolver.
fn elixir_libs() -> Option<PathBuf> {
    let elixir = dreamvm_test_toolchain::ElixirInstallation::discover().ok()?;
    Some(elixir.root().join("lib"))
}

fn library_dirs() -> Option<[PathBuf; 2]> {
    let (Some(otp), Some(elixir)) = (otp_root(), elixir_libs()) else {
        return None;
    };
    Some([otp.join("lib"), elixir])
}

fn runtime_archive(path: &str) -> Vec<u8> {
    runtime_archive_with(path, b"profile marker")
}

fn runtime_archive_with(path: &str, contents: &[u8]) -> Vec<u8> {
    use std::io::{Cursor, Write};

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        zip.start_file(path, zip::write::FileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
        zip.finish().unwrap();
    }
    archive
}

#[test]
fn application_boot_preserves_the_executor_and_beam_failure_reason() {
    // The ordinary kernel I/O preamble uses lists:keystore/4 and the
    // erlang spawn wrappers before it reaches application_controller:start/1.
    // Include those genuine wrappers while deliberately omitting the controller.
    let kernel_app = br#"{application,kernel,
                 [{description,"test kernel"},
                  {vsn,"1"},
                  {modules,[]},
                  {registered,[]},
                  {applications,[]},
                  {env,[]}]}.
"#;
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned erlang wrapper");
    let lists =
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("committed pinned lists wrapper");
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut archive));
        for (path, bytes) in [
            ("lib/erts-1/ebin/erlang.beam", erlang),
            ("lib/kernel-1/ebin/kernel.app", kernel_app.as_slice()),
            ("lib/stdlib-1/ebin/lists.beam", lists),
        ] {
            zip.start_file(path, zip::write::FileOptions::default())
                .expect("minimal OTP entry starts");
            zip.write_all(bytes).expect("minimal OTP entry is written");
        }
        zip.finish().expect("minimal OTP archive is finished");
    }
    let runtime = RuntimeBundle::otp(archive, ApplicationBundle::empty()).unwrap();

    let error = match Vm::start_blocking(VmConfig::new().runtime_bundle(runtime)) {
        Ok(vm) => {
            let _ = vm.stop_blocking();
            panic!("an OTP profile without application_controller.beam must fail");
        }
        Err(error) => error,
    };
    let BootError::Beam(source) = error else {
        panic!("expected a typed kernel-process boot failure, got {error:?}");
    };
    let Some(BootExecError::KernelProcess {
        module,
        function,
        reason,
        ..
    }) = source.as_application_boot_source()
    else {
        panic!("expected a typed kernel-process boot failure, got {source:?}");
    };
    assert_eq!(module, "application_controller");
    assert_eq!(function, "start");

    let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(reason.clone())
        .expect("caught exception remains structurally decodable")
    else {
        panic!("caught exception is a tuple");
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], erly_etf::Term::Atom(Atom::known("error")));
    assert_eq!(fields[1], erly_etf::Term::Atom(Atom::known("undef")));
    assert!(match &fields[2] {
        erly_etf::Term::List { tail, .. } => **tail == erly_etf::Term::Nil,
        erly_etf::Term::Nil => true,
        _ => false,
    });
}

#[test]
fn configured_missing_application_refuses_to_publish_a_vm() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: application startup needs pinned OTP");
        return;
    };
    let result = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.join("lib"))
            .start_application("embedded_missing_application"),
    );
    let error = match result {
        Ok(vm) => {
            let _ = vm.stop_blocking();
            panic!("configured application failure must not publish a usable VM");
        }
        Err(error) => error,
    };
    let BootError::Beam(source) = error else {
        panic!("expected a typed application startup failure, got {error:?}");
    };
    assert_eq!(source.stage(), BeamBootStage::ApplicationBoot);
    let Some(BootExecError::ApplyFailed {
        module,
        function,
        reason,
        ..
    }) = source.as_application_boot_source()
    else {
        panic!("configured startup preserves its apply failure: {source:?}");
    };
    assert_eq!(module, "dreamvm_boot_driver");
    assert_eq!(function, "ensure_application_started");
    let erly_etf::Term::Tuple(ref exception) = dreamvm_etf::owned_to_etf(reason.clone())
        .expect("startup exception remains structurally decodable")
    else {
        panic!("startup failure retains class, reason and stack");
    };
    assert_eq!(exception[0], erly_etf::Term::Atom(Atom::known("error")));
    let erly_etf::Term::Tuple(application_error) = &exception[1] else {
        panic!("startup failure retains its application identity");
    };
    assert_eq!(
        application_error[0],
        erly_etf::Term::Atom(Atom::known("embedded_missing_application"))
    );
}

fn embedded_otp_profile(root: &Path) -> RuntimeBundle {
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut archive));
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut applications = std::fs::read_dir(root.join("lib"))
            .expect("OTP lib directory is readable")
            .map(|entry| entry.expect("OTP application entry is readable").path())
            .collect::<Vec<_>>();
        applications.sort();

        for application in applications {
            let ebin = application.join("ebin");
            if !ebin.is_dir() {
                continue;
            }
            let mut files = std::fs::read_dir(ebin)
                .expect("OTP ebin directory is readable")
                .map(|entry| entry.expect("OTP ebin entry is readable").path())
                .filter(|path| path.is_file())
                .collect::<Vec<_>>();
            files.sort();
            for file in files {
                let archive_path = file
                    .strip_prefix(root)
                    .expect("OTP ebin file is below its runtime root")
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                zip.start_file(archive_path, options)
                    .expect("OTP archive entry starts");
                let bytes = std::fs::read(file).expect("OTP ebin file is readable");
                zip.write_all(&bytes).expect("OTP archive entry is written");
            }
        }
        zip.finish().expect("OTP archive is finished");
    }

    RuntimeBundle::otp(archive, ApplicationBundle::empty())
        .expect("installed OTP ebin files form an OTP runtime profile")
}

fn elixir_profile() -> RuntimeBundle {
    RuntimeBundle::elixir(
        runtime_archive("lib/dream_profile_otp/ebin/profile.marker"),
        runtime_archive("lib/dream_profile_elixir/ebin/profile.marker"),
        ApplicationBundle::empty(),
    )
    .unwrap()
}

/// How long a compile inside an embedded-profile VM may take.
///
/// This is not headroom over a fast operation; it is sized from the operation.
/// Instrumented on an idle host in a debug build -- the profile the default
/// sweep runs -- the two [`SHUTDOWN_ORDER_PROBE`] compiles below measured 45.4s
/// and 47.6s. The 10s budget they used to carry was therefore not tight, it was
/// unreachable, and the test failed deterministically rather than flakily:
/// three runs out of three at load average 15, three more at load 9, always at
/// the first compile with `Eval { stage: "compile:forms/2", source: Timeout }`.
///
/// The same constant covers [`compile_probe`], which is the Elixir side of the
/// same operation. Ten seconds is enough for it on a quiet host and demonstrably
/// not enough on a busy one: once the shutdown test above stopped failing fast
/// and started running its full length beside it,
/// `elixir_profile_boot_is_isolated_per_vm` began failing on its own compile
/// instead. Every test in this file holds one or two live embedded VMs, so they
/// are each other's load; `.config/nextest.toml` also gives this binary a
/// serial test group so they stop competing in the first place.
///
/// 120s is about 2.5x the measured cost, which is the spread this workspace's
/// differentials show between an idle host and a saturated whole-workspace
/// sweep. It is deliberately a flat constant rather than a build-scaled one:
/// the ratio between this build and the shipped one is not a build ratio at
/// all, and assuming one would invent the number this comment exists to report.
/// The scoped `slow-timeout` in `.config/nextest.toml` keeps the whole test
/// bounded either way.
///
/// These measurements predate the production heap cutover. The old standalone
/// feature composition selected a snapshot collector whose deep copies made
/// nested compiler terms expensive. That collector and its feature selector
/// are retired; the historical attribution remains in
/// `docs/perf/runs/erlang-compile-forms-attribution-2026-08-19.md`.
/// Current timeout diagnosis must use the current runtime composition.
const EMBEDDED_COMPILE_TIMEOUT: Duration = Duration::from_secs(120);

const SHUTDOWN_ORDER_PROBE: &str = r#"
-module(dreamvm_shutdown_order_probe).
-behaviour(application).
-export([setup/1, setup_blocking/1, shutdown/1, start/2, stop/1, loop/0]).

setup(Path) when is_binary(Path) ->
    ok = application:set_env(kernel, dreamvm_probe_path, Path),
    ok = application:set_env(kernel, shutdown_func,
                             {dreamvm_shutdown_order_probe, shutdown}),
    ok = load(shutdown_first, first, Path),
    ok = load(shutdown_second, second, Path),
    ok = application:start(shutdown_first),
    ok = application:start(shutdown_second),
    ok.

setup_blocking(Path) when is_binary(Path) ->
    ok = application:set_env(kernel, dreamvm_probe_path, Path),
    ok = application:set_env(kernel, shutdown_func,
                             {dreamvm_shutdown_order_probe, shutdown}),
    ok = load(shutdown_blocking, blocking, Path),
    ok = application:start(shutdown_blocking),
    ok.

load(App, Label, Path) ->
    application:load(
      {application, App,
       [{description, "shutdown order probe"},
        {vsn, "1"},
        {modules, [dreamvm_shutdown_order_probe]},
        {registered, []},
        {applications, [kernel, stdlib]},
        {mod, {dreamvm_shutdown_order_probe, {Label, Path}}}]}).

start(_Type, State) ->
    {ok, spawn_link(dreamvm_shutdown_order_probe, loop, []), State}.

loop() ->
    receive
        _ -> loop()
    end.

shutdown(_Reason) ->
    {ok, Path} = application:get_env(kernel, dreamvm_probe_path),
    append(Path, hook).

stop({second, Path}) ->
    receive after 100 -> ok end,
    append(Path, second);
stop({first, Path}) ->
    append(Path, first);
stop({blocking, Path}) ->
    append(Path, blocking_started),
    receive after 5000 -> ok end,
    append(Path, blocking_finished).

append(Path, Label) ->
    file:write_file(Path, [atom_to_list(Label), "\n"], [append]).
"#;

#[test]
fn otp_profile_reports_a_missing_kernel_application_at_boot() {
    let runtime = RuntimeBundle::otp(
        runtime_archive("lib/incomplete_otp/ebin/profile.marker"),
        ApplicationBundle::empty(),
    )
    .unwrap();

    let error = match Vm::start_blocking(VmConfig::new().runtime_bundle(runtime)) {
        Ok(vm) => {
            let _ = vm.stop_blocking();
            panic!("an OTP profile without kernel.app must not report a usable VM");
        }
        Err(error) => error,
    };
    assert!(matches!(
        error,
        BootError::Beam(ref source) if source.stage() == BeamBootStage::KernelApplication
    ));
    assert!(
        error.to_string().contains("kernel.app"),
        "the error should explain the missing runtime prerequisite: {error}"
    );
}

fn compile_probe(vm: &Vm, module: &str, value: i64) {
    let source = format!("defmodule {module} do\n  def answer, do: {value}\nend");
    let _: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "Elixir.Code",
            "compile_string",
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(source)],
            EMBEDDED_COMPILE_TIMEOUT,
        )
        .expect("Code.compile_string/1 runs with the Elixir application started");
}

#[test]
fn embedded_elixir_code_can_compile_a_module() {
    let Some(library_dirs) = library_dirs() else {
        eprintln!("SKIP: embedded Elixir boot needs OTP and Elixir");
        return;
    };

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs(library_dirs)
            .start_application("elixir"),
    )
    .expect("embedded DREAM boots OTP and Elixir applications");

    compile_probe(&vm, "EmbeddedProfileProbe", 42);
    let answer: i64 = vm
        .node()
        .eval_blocking(
            "Elixir.EmbeddedProfileProbe",
            "answer",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("the compiled Elixir module is loaded");
    assert_eq!(answer, 42);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn elixir_profile_boot_is_isolated_per_vm() {
    let Some(library_dirs) = library_dirs() else {
        eprintln!("SKIP: embedded Elixir boot needs OTP and Elixir");
        return;
    };
    let runtime = elixir_profile();
    let alpha = Vm::start_blocking(
        VmConfig::new()
            .library_dirs(library_dirs.clone())
            .runtime_bundle(runtime.clone()),
    )
    .expect("the first Elixir profile boots");
    let beta = Vm::start_blocking(
        VmConfig::new()
            .library_dirs(library_dirs)
            .runtime_bundle(runtime),
    )
    .expect("the second Elixir profile boots independently");

    compile_probe(&alpha, "EmbeddedProfileIsolation", 11);
    compile_probe(&beta, "EmbeddedProfileIsolation", 22);
    let alpha_answer: i64 = alpha
        .node()
        .eval_blocking(
            "Elixir.EmbeddedProfileIsolation",
            "answer",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .unwrap();
    let beta_answer: i64 = beta
        .node()
        .eval_blocking(
            "Elixir.EmbeddedProfileIsolation",
            "answer",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(alpha_answer, 11);
    assert_eq!(beta_answer, 22);

    assert_eq!(alpha.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(beta.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn otp_profile_shutdown_runs_the_hook_once_before_ordered_callbacks_and_is_bounded() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: embedded OTP shutdown acceptance needs OTP");
        return;
    };
    let runtime = embedded_otp_profile(&otp);
    let ordered_log = tempfile::NamedTempFile::new().expect("ordered shutdown log is created");
    let ordered_path = ordered_log.path().to_string_lossy().into_owned();

    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime.clone()))
        .expect("DREAM boots the application controller from embedded OTP bytes");
    vm.node()
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, EMBEDDED_COMPILE_TIMEOUT)
        .expect("shutdown-order application callback compiles");
    let _: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "dreamvm_shutdown_order_probe",
            "setup",
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(ordered_path)],
            Duration::from_secs(10),
        )
        .expect("both probe applications start");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    let observed = std::fs::read_to_string(ordered_log.path())
        .expect("the hook and both stop callbacks write their order");
    assert_eq!(
        observed, "hook\nsecond\nfirst\n",
        "OTP runs shutdown_func once, then stops applications completely in controller order"
    );

    let bounded_log = tempfile::NamedTempFile::new().expect("bounded shutdown log is created");
    let bounded_path = bounded_log.path().to_string_lossy().into_owned();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .runtime_bundle(runtime)
            .shutdown_timeout(Duration::from_millis(100)),
    )
    .expect("a second embedded OTP VM boots independently");
    vm.node()
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, EMBEDDED_COMPILE_TIMEOUT)
        .expect("blocking shutdown application callback compiles");
    let _: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "dreamvm_shutdown_order_probe",
            "setup_blocking",
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(bounded_path)],
            Duration::from_secs(10),
        )
        .expect("the blocking probe application starts");
    let started = Instant::now();
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the host deadline must not wait for the five-second callback"
    );
    let observed = std::fs::read_to_string(bounded_log.path())
        .expect("the hook and blocking callback write their progress");
    // The same deadline bounds the entire transaction, including the hook
    // and controller work. Expiry guarantees no minimum callback progress;
    // any completed lines must still be an exact prefix of the ordered work.
    assert!(
        matches!(
            observed.as_str(),
            "" | "hook\n" | "hook\nblocking_started\n"
        ),
        "timed-out shutdown preserves completed callback order: {observed:?}"
    );
}

#[test]
fn otp_profile_init_stop_runs_ordered_callbacks_without_a_host_stop_request() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: embedded OTP init-stop acceptance needs OTP");
        return;
    };
    let log = tempfile::NamedTempFile::new().expect("autonomous shutdown log is created");
    let path = log.path().to_string_lossy().into_owned();
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(embedded_otp_profile(&otp)))
        .expect("DREAM boots the application controller from embedded OTP bytes");
    vm.node()
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, EMBEDDED_COMPILE_TIMEOUT)
        .expect("shutdown-order application callback compiles");
    let _: OwnedTerm = vm
        .node()
        .eval_selected_sources_blocking(
            "dreamvm_shutdown_order_probe",
            "setup",
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(path)],
            Duration::from_secs(10),
        )
        .expect("both probe applications start");

    // The stop transaction can close the eval endpoint before its reply arrives.
    // Only the complete callback log below proves that the actual stop ran.
    let requested = vm.node().eval_selected_sources_blocking(
        "init",
        "stop",
        vec![dreamvm_nif::SelectedEncodeSource::from_owned(3_i64)],
        Duration::from_secs(10),
    );
    let raised = match &requested {
        Err(dreamvm_host_runtime::EvalError::Raised(exception)) => Some((
            dreamvm_etf::owned_to_etf(exception.reason.clone()),
            dreamvm_etf::owned_to_etf(exception.stacktrace.clone()),
        )),
        _ => None,
    };
    assert!(
        matches!(
            &requested,
            Ok(_) | Err(dreamvm_host_runtime::EvalError::VmStopped)
        ),
        "init:stop(3) must run or close its already-dispatched eval: {requested:?}; raised={raised:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let observed = std::fs::read_to_string(log.path())
            .expect("the shutdown callback log remains readable");
        if observed == "hook\nsecond\nfirst\n" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "autonomous init-stop must complete ordered callbacks before any host stop request: {observed:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Join only after the autonomous transaction has produced its full verdict.
    // The worker may already have exited, or may still be finishing that drain.
    assert!(matches!(
        vm.stop_blocking(),
        ShutdownOutcome::Drained | ShutdownOutcome::SchedulerStopped
    ));
    assert_eq!(
        std::fs::read_to_string(log.path()).expect("the final shutdown log is readable"),
        "hook\nsecond\nfirst\n",
        "cleanup must not run the hook or callbacks a second time"
    );
}
