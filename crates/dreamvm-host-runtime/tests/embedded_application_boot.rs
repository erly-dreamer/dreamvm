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

fn otp_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let root = PathBuf::from(root);
        if root.join("lib").is_dir() {
            return Some(root);
        }
    }

    let output = std::process::Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .ok()?;
    output.status.success().then(|| {
        PathBuf::from(
            String::from_utf8(output.stdout)
                .expect("OTP root is UTF-8")
                .trim(),
        )
    })
}

fn elixir_libs() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_ELIXIR_ROOT") {
        let libs = PathBuf::from(root).join("lib");
        if libs.join("elixir").join("ebin").is_dir() {
            return Some(libs);
        }
    }

    let output = std::process::Command::new("elixir")
        .args(["-e", "IO.puts(:code.lib_dir(:elixir))"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    PathBuf::from(
        String::from_utf8(output.stdout)
            .expect("Elixir library path is UTF-8")
            .trim(),
    )
    .parent()
    .map(PathBuf::from)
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
    let runtime = RuntimeBundle::otp(
        runtime_archive_with(
            "lib/kernel-1/ebin/kernel.app",
            br#"{application,kernel,
                 [{description,"test kernel"},
                  {vsn,"1"},
                  {modules,[]},
                  {registered,[]},
                  {applications,[]},
                  {env,[]}]}.
"#,
        ),
        ApplicationBundle::empty(),
    )
    .unwrap();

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

    let (class, exception, _stack): (Atom, Atom, Vec<OwnedTerm>) = reason
        .decode()
        .expect("the caught BEAM exception remains structurally decodable");
    assert_eq!(class.as_str(), "error");
    assert_eq!(exception.as_str(), "undef");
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
        .eval_blocking(
            "Elixir.Code",
            "compile_string",
            &[source],
            Duration::from_secs(10),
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
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, Duration::from_secs(10))
        .expect("shutdown-order application callback compiles");
    let _: OwnedTerm = vm
        .node()
        .eval_blocking(
            "dreamvm_shutdown_order_probe",
            "setup",
            &[ordered_path],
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
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, Duration::from_secs(10))
        .expect("blocking shutdown application callback compiles");
    let _: OwnedTerm = vm
        .node()
        .eval_blocking(
            "dreamvm_shutdown_order_probe",
            "setup_blocking",
            &[bounded_path],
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
    assert_eq!(
        observed, "hook\nblocking_started\n",
        "the same deadline bounds controller-owned application shutdown"
    );
}
