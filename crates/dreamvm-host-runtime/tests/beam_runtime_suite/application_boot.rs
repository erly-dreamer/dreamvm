//! `VmConfig::start_application` boots OTP applications while the VM starts.

use std::path::Path;
use std::time::Duration;

use dreamvm_host_runtime::{BeamBootStage, BootError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(30);

fn otp_lib() -> std::path::PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP")
        .root()
        .join("lib")
}

#[test]
fn elixir_starts_and_compiles_a_module() {
    let Ok(elixir) = dreamvm_test_toolchain::ElixirInstallation::discover() else {
        panic!("the pinned Elixir is a release prerequisite");
    };
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib())
            .library_dir(elixir.root().join("lib"))
            .start_application("elixir"),
    )
    .expect("the elixir application starts at boot");
    let node = vm.node();
    let source = OwnedTerm::encode(&"defmodule BootProbe do\n  def go, do: :ok\nend".to_owned())
        .expect("source binary");
    let _: OwnedTerm = node
        .eval_blocking("Elixir.Code", "compile_string", &[source], TIMEOUT)
        .expect("Code.compile_string defines the module");
    let answer: Atom = node
        .eval_blocking::<OwnedTerm, Atom>("Elixir.BootProbe", "go", &[], TIMEOUT)
        .expect("the compiled module runs");
    assert_eq!(answer, atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_refused_start_is_a_typed_boot_error_with_the_otp_reason() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let error = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib())
            .library_dir(fixtures)
            .start_application("boot_refusing_app"),
    )
    .err()
    .expect("the application refuses to start");
    let BootError::Beam(beam) = &error else {
        panic!("expected a BEAM boot error, got {error:?}");
    };
    assert_eq!(beam.stage(), BeamBootStage::ApplicationBoot);
    let Some(dreamvm_host_runtime::BootExecError::ApplyFailed { reason, .. }) =
        beam.as_application_boot_source()
    else {
        panic!("expected an application apply failure, got {beam:?}");
    };
    // application:ensure_all_started/1 fails with {App, {Reason, {Mod, start, Args}}},
    // where Reason is what start/2 returned inside {error, Reason} and Args is
    // the full callback argument list `[Type, Args]` reported by
    // application_master's start_supervisor/3.
    type Failure = (Atom, ((Atom, Atom), (Atom, Atom, Vec<OwnedTerm>)));
    let (app, ((refused, why), (module, function, args))): Failure = reason
        .decode()
        .expect("OTP's application start failure shape");
    assert_eq!(app, atom("boot_refusing_app"));
    assert_eq!((refused, why), (atom("refused"), atom("by_design")));
    assert_eq!(
        (module, function),
        (atom("boot_refusing_app"), atom("start"))
    );
    let [start_type, start_args] = args.as_slice() else {
        panic!("expected OTP's [Type, Args] callback argument list, got {args:?}");
    };
    assert_eq!(
        start_type.decode::<Atom>().expect("start type"),
        atom("normal")
    );
    let start_args: Vec<OwnedTerm> = start_args.decode().expect("start args list");
    assert!(
        start_args.is_empty(),
        "the descriptor supplies no application argument, got {start_args:?}"
    );
}

/// An application that started before another one refused is stopped through
/// its own `stop/1` callback, as a graceful stop would, rather than dropped.
#[test]
fn a_refused_start_stops_the_applications_that_started_before_it() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let work = tempfile::tempdir().expect("tempdir");
    let ebin = work.path().join("lib/boot_stop_probe_app-1/ebin");
    std::fs::create_dir_all(&ebin).expect("ebin");
    let marker = work.path().join("stopped");
    std::fs::write(
        ebin.join("boot_stop_probe_app.erl"),
        "-module(boot_stop_probe_app).\n\
         -behaviour(application).\n\
         -export([start/2, stop/1]).\n\
         start(_Type, _Args) -> {ok, spawn_link(fun() -> receive never -> ok end end)}.\n\
         stop(_State) ->\n\
             {ok, Marker} = application:get_env(boot_stop_probe_app, marker),\n\
             ok = file:write_file(Marker, <<\"stopped\">>).\n",
    )
    .expect("source");
    std::fs::write(
        ebin.join("boot_stop_probe_app.app"),
        format!(
            "{{application, boot_stop_probe_app,\n \
             [{{description, \"Records its own stop\"}},\n  {{vsn, \"1\"}},\n  \
             {{modules, [boot_stop_probe_app]}},\n  {{registered, []}},\n  \
             {{applications, [kernel, stdlib]}},\n  \
             {{env, [{{marker, {marker:?}}}]}},\n  \
             {{mod, {{boot_stop_probe_app, []}}}}]}}.\n"
        ),
    )
    .expect("app file");
    let compiled = std::process::Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&ebin)
        .arg(ebin.join("boot_stop_probe_app.erl"))
        .status()
        .expect("erlc");
    assert!(compiled.success(), "erlc compiles the probe application");

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let error = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib())
            .library_dir(work.path().join("lib"))
            .library_dir(fixtures)
            .start_application("boot_stop_probe_app")
            .start_application("boot_refusing_app"),
    )
    .err()
    .expect("the second application refuses to start");
    assert!(matches!(error, BootError::Beam(_)), "{error:?}");
    assert_eq!(
        std::fs::read(&marker).expect("the first application ran its stop callback"),
        b"stopped"
    );
}
