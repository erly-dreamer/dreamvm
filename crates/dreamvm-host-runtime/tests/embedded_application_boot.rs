//! Public embedding coverage for OTP application startup.

#![cfg(feature = "beam")]

use std::path::PathBuf;
use std::time::Duration;

use dreamvm_host_runtime::{
    ApplicationBundle, BootError, Dream, DreamConfig, RuntimeBundle, ShutdownOutcome,
};
use dreamvm_nif::OwnedTerm;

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
    use std::io::{Cursor, Write};

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        zip.start_file(path, zip::write::FileOptions::default())
            .unwrap();
        zip.write_all(b"profile marker").unwrap();
        zip.finish().unwrap();
    }
    archive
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
-export([setup/1, start/2, stop/1, loop/0]).

setup(Path) when is_binary(Path) ->
    ok = load(shutdown_first, first, Path),
    ok = load(shutdown_second, second, Path),
    ok = application:start(shutdown_first),
    ok = application:start(shutdown_second),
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

stop({second, Path}) ->
    receive after 100 -> ok end,
    append(Path, second);
stop({first, Path}) ->
    append(Path, first).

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

    let error = match Dream::start_blocking(DreamConfig::new().runtime_bundle(runtime)) {
        Ok(dream) => {
            let _ = dream.stop_blocking();
            panic!("an OTP profile without kernel.app must not report a usable VM");
        }
        Err(error) => error,
    };
    assert!(matches!(error, BootError::ApplicationBoot { .. }));
    assert!(
        error.to_string().contains("kernel.app"),
        "the error should explain the missing runtime prerequisite: {error}"
    );
}

fn compile_probe(dream: &Dream, module: &str, value: i64) {
    let source = format!("defmodule {module} do\n  def answer, do: {value}\nend");
    let _: OwnedTerm = dream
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

    let dream = Dream::start_blocking(
        DreamConfig::new()
            .library_dirs(library_dirs)
            .start_application("elixir"),
    )
    .expect("embedded DREAM boots OTP and Elixir applications");

    compile_probe(&dream, "EmbeddedProfileProbe", 42);
    let answer: i64 = dream
        .node()
        .eval_blocking(
            "Elixir.EmbeddedProfileProbe",
            "answer",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("the compiled Elixir module is loaded");
    assert_eq!(answer, 42);

    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn elixir_profile_boot_is_isolated_per_vm() {
    let Some(library_dirs) = library_dirs() else {
        eprintln!("SKIP: embedded Elixir boot needs OTP and Elixir");
        return;
    };
    let runtime = elixir_profile();
    let alpha = Dream::start_blocking(
        DreamConfig::new()
            .library_dirs(library_dirs.clone())
            .runtime_bundle(runtime.clone()),
    )
    .expect("the first Elixir profile boots");
    let beta = Dream::start_blocking(
        DreamConfig::new()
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
fn application_shutdown_waits_for_each_master_in_controller_order() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: application shutdown order needs OTP");
        return;
    };
    let mut path = std::env::temp_dir();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    path.push(format!(
        "dreamvm-shutdown-order-{}-{nonce}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);

    let dream = Dream::start_blocking(
        DreamConfig::new()
            .library_dir(otp.join("lib"))
            .start_application("stdlib"),
    )
    .expect("embedded DREAM boots the OTP application controller");
    dream
        .node()
        .compile_and_load_blocking(SHUTDOWN_ORDER_PROBE, Duration::from_secs(10))
        .expect("shutdown-order application callback compiles");
    let path_arg = path.to_string_lossy().into_owned();
    let _: OwnedTerm = dream
        .node()
        .eval_blocking(
            "dreamvm_shutdown_order_probe",
            "setup",
            &[path_arg],
            Duration::from_secs(10),
        )
        .expect("both probe applications start");
    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
    let observed = std::fs::read_to_string(&path).expect("both stop callbacks write their order");
    let _ = std::fs::remove_file(path);
    assert_eq!(
        observed, "second\nfirst\n",
        "OTP stops the most recently started application completely before the previous one"
    );
}
