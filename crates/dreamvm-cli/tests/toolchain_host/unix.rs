//! The application and its tests, on Unix, where the toolchain API runs.

use crate::support;

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::config::MixBuild;
use dreamvm_runner::toolchain::{self, MixOutput};

/// Selects what the host does when this executable is started as the host.
const MODE: &str = "DREAMVM_TOOLCHAIN_HOST_MODE";

/// Long enough for a first `deps.get` or `compile` of the fixture, including
/// its rebar3 dependency, on a loaded debug build (about 15 seconds idle).
const BUILD_DEADLINE: Duration = Duration::from_secs(90);

const TESTS: &[(&str, fn())] = &[
    ("host_flags_reach_the_host", host_flags_reach_the_host),
    (
        "compile_mix_project_builds_a_rebar3_dependency_offline",
        compile_mix_project_builds_a_rebar3_dependency_offline,
    ),
    (
        "a_failed_task_reports_its_name_and_output",
        a_failed_task_reports_its_name_and_output,
    ),
    (
        "peer_started_from_a_mix_task_runs_in_the_host",
        peer_started_from_a_mix_task_runs_in_the_host,
    ),
];

pub(crate) fn main() -> ExitCode {
    if let Some(exit) = toolchain::dispatch() {
        return exit;
    }
    if let Some(mode) = std::env::var_os(MODE) {
        return host(&mode.to_string_lossy());
    }
    harness()
}

// ---------------------------------------------------------------------------
// The host
// ---------------------------------------------------------------------------

fn dev_build() -> MixBuild {
    MixBuild {
        env: "dev".to_owned(),
        build_path: None,
    }
}

/// The application side. Arguments after the program name belong to it.
fn host(mode: &str) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match mode {
        "echo" => {
            println!("host args: {args:?}");
            ExitCode::SUCCESS
        }
        "compile" => match toolchain::compile_mix_project(
            Path::new(&args[0]),
            &dev_build(),
            MixOutput::Capture,
        ) {
            Ok(()) => {
                println!("compiled");
                ExitCode::SUCCESS
            }
            Err(error) => {
                println!("compile failed: {error}");
                ExitCode::FAILURE
            }
        },
        "mix" => {
            let mut command = match toolchain::mix(Path::new(&args[0]), &dev_build()) {
                Ok(command) => command,
                Err(error) => {
                    println!("mix failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match command.args(&args[1..]).status() {
                Ok(status) if status.success() => ExitCode::SUCCESS,
                Ok(status) => {
                    println!("mix exited with {status}");
                    ExitCode::FAILURE
                }
                Err(error) => {
                    println!("cannot start mix: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        other => {
            println!("unknown host mode {other:?}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

fn harness() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ignored = args.iter().any(|arg| arg == "--ignored");
    if args.iter().any(|arg| arg == "--list") {
        if !ignored {
            for (name, _) in TESTS {
                println!("{name}: test");
            }
        }
        return ExitCode::SUCCESS;
    }
    if ignored {
        return ExitCode::SUCCESS;
    }
    let exact = args.iter().any(|arg| arg == "--exact");
    let mut filters = Vec::new();
    let mut skips = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--skip" => skips.extend(rest.next()),
            // libtest options whose value is the next argument.
            "--test-threads" | "--format" | "--color" | "--logfile" | "-Z" => {
                rest.next();
            }
            option if option.starts_with('-') => {}
            filter => filters.push(filter),
        }
    }
    let matches = |name: &str, filter: &str| {
        if exact {
            name == filter
        } else {
            name.contains(filter)
        }
    };
    let selected = TESTS.iter().filter(|(name, _)| {
        (filters.is_empty() || filters.iter().any(|filter| matches(name, filter)))
            && !skips.iter().any(|skip| matches(name, skip))
    });
    let mut failed = Vec::new();
    for (name, test) in selected {
        println!("test {name} ...");
        if std::panic::catch_unwind(test).is_err() {
            failed.push(*name);
            println!("test {name} ... FAILED");
        } else {
            println!("test {name} ... ok");
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        println!("failed: {failed:?}");
        ExitCode::FAILURE
    }
}

/// This executable started as the host in `mode`.
fn host_command(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("current executable"));
    command.env(MODE, mode);
    command
}

/// The host with no Erlang, Elixir, or rebar3 on `PATH` and Hex offline, so
/// every tool it runs is its own.
fn isolated_host_command(mode: &str, empty_path: &Path) -> Command {
    let mut command = host_command(mode);
    command
        .env("PATH", empty_path)
        .env("HEX_OFFLINE", "1")
        .env_remove("MIX_ENV")
        .env_remove("MIX_BUILD_PATH")
        .env_remove("MIX_BUILD_ROOT")
        .env_remove("DREAMVM_CONFIG")
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("ERL_LIBS");
    command
}

fn text(output: &std::process::Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The Hex package the fixture depends on: a rebar3 project, so compiling it
/// exercises Mix's rebar3 path as well as Hex.
const TELEMETRY_LOCK: &str = r#"%{
  "telemetry": {:hex, :telemetry, "1.4.3", "d0333fa869361e6833d6ff8e806ff4d8553fe1332fcce0af86c7381951a1dc2f", [:rebar3], [], "hexpm", "17a63581cf2e832a238287f5fe6811e8ca1f333249f1376ad653164a3c4770d4"},
}
"#;

/// Whether the offline Hex cache holds the fixture's dependency. The CLI's
/// Mix differentials resolve Hex packages from the same cache.
fn hex_cache_has_telemetry() -> bool {
    let hex_home = std::env::var_os("HEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".hex")));
    hex_home.is_some_and(|home| home.join("packages/hexpm/telemetry-1.4.3.tar").is_file())
}

/// A Mix project, depending on `telemetry` when `with_telemetry` is set, with
/// a task that starts a `peer` node and reports what runs it.
fn write_fixture(dir: &Path, with_telemetry: bool) {
    std::fs::create_dir_all(dir.join("lib/mix/tasks")).expect("fixture lib dir");
    let deps = if with_telemetry {
        r#"[{:telemetry, "1.4.3"}]"#
    } else {
        "[]"
    };
    std::fs::write(
        dir.join("mix.exs"),
        format!(
            r#"defmodule ToolchainFixture.MixProject do
  use Mix.Project

  def project do
    [app: :toolchain_fixture, version: "0.1.0", deps: {deps}]
  end

  def application, do: [extra_applications: [:logger]]
end
"#
        ),
    )
    .expect("write mix.exs");
    if with_telemetry {
        std::fs::write(dir.join("mix.lock"), TELEMETRY_LOCK).expect("write mix.lock");
    }
    std::fs::write(
        dir.join("lib/toolchain_fixture.ex"),
        r#"defmodule ToolchainFixture do
  def telemetry_loaded?, do: Code.ensure_loaded?(:telemetry)
end
"#,
    )
    .expect("write fixture module");
    std::fs::write(
        dir.join("lib/mix/tasks/peer_probe.ex"),
        r#"defmodule Mix.Tasks.PeerProbe do
  use Mix.Task

  def run(_args) do
    {:ok, peer, node} =
      :peer.start_link(%{
        name: :peer.random_name(:toolchain_host),
        connection: :standard_io
      })
    try do
      progname = :peer.call(peer, :init, :get_argument, [:progname])
      dreamvm = is_map(:peer.call(peer, :dreamvm, :build_info, []))
      IO.puts("PEER node=#{node} progname=#{inspect(progname)} dreamvm=#{dreamvm}")
    after
      :peer.stop(peer)
    end
  end
end
"#,
    )
    .expect("write peer_probe task");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Under its own name (or a suffixed name such as `mix.dev`), `dispatch()`
/// returns `None` and the host receives its flags untouched, including flags
/// that start with `-` or `+` or name a BEAM tool.
fn host_flags_reach_the_host() {
    for argv0 in ["my-host", "mix.dev"] {
        let mut command = host_command("echo");
        command
            .arg0(argv0)
            .args(["-noshell", "+sbt", "erl", "--help"]);
        let output = support::output_bounded(&mut command, Duration::from_secs(30));
        assert!(output.status.success(), "{argv0}: {}", text(&output));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            r#"host args: ["-noshell", "+sbt", "erl", "--help"]"#,
            "{argv0}"
        );
    }
}

/// Fetching dependencies explicitly with `mix` and compiling with
/// `compile_mix_project` builds a project with a rebar3 Hex dependency using
/// only the host executable, and a subsequent `compile_mix_project` finds
/// nothing to recompile.
fn compile_mix_project_builds_a_rebar3_dependency_offline() {
    assert!(
        hex_cache_has_telemetry(),
        "the offline Hex cache has no telemetry 1.4.3; seed it with \
         `mise exec -- bash scripts/seed-hex-fixtures.sh`"
    );
    let empty_path = support::tempdir("toolchain-empty-path");
    let project = support::tempdir("toolchain-compile");
    write_fixture(&project, true);

    // Fetch deps explicitly via `toolchain::mix`, since `compile_mix_project`
    // runs `mix compile` only.
    let mut fetch = isolated_host_command("mix", &empty_path);
    fetch.arg(&*project).arg("deps.get");
    let fetch_out = support::output_bounded(&mut fetch, BUILD_DEADLINE);
    assert!(fetch_out.status.success(), "{}", text(&fetch_out));

    let mut command = isolated_host_command("compile", &empty_path);
    command.arg(&*project);
    let output = support::output_bounded(&mut command, BUILD_DEADLINE);
    assert!(output.status.success(), "{}", text(&output));
    let lib = project.join("_build/dev/lib");
    assert!(
        lib.join("telemetry/ebin/telemetry.beam").is_file(),
        "telemetry was not compiled into {}:\n{}",
        lib.display(),
        text(&output)
    );
    assert!(
        lib.join("toolchain_fixture/ebin/Elixir.ToolchainFixture.beam")
            .is_file(),
        "{}",
        text(&output)
    );

    let beams = [
        lib.join("telemetry/ebin/telemetry.beam"),
        lib.join("toolchain_fixture/ebin/Elixir.ToolchainFixture.beam"),
    ];
    let modified = || {
        beams
            .iter()
            .map(|beam| {
                std::fs::metadata(beam)
                    .and_then(|metadata| metadata.modified())
                    .expect("compiled module")
            })
            .collect::<Vec<_>>()
    };
    let before = modified();

    let started = Instant::now();
    let mut again = isolated_host_command("compile", &empty_path);
    again.arg(&*project);
    let output = support::output_bounded(&mut again, BUILD_DEADLINE);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        modified(),
        before,
        "an unchanged project must not be recompiled:\n{}",
        text(&output)
    );
    eprintln!("unchanged project checked in {:?}", started.elapsed());
}

/// With captured output, a failed `compile_mix_project` reports `mix compile`
/// and what Mix printed.
fn a_failed_task_reports_its_name_and_output() {
    let empty_path = support::tempdir("toolchain-empty-path");
    let project = support::tempdir("toolchain-broken");
    std::fs::create_dir_all(project.join("lib")).expect("lib dir");
    std::fs::write(
        project.join("mix.exs"),
        "defmodule Broken.MixProject do\n  use Mix.Project\n  def project, do: [app: :broken, version: \"0.1.0\"]\nend\n",
    )
    .expect("write mix.exs");
    std::fs::write(
        project.join("lib/broken.ex"),
        "defmodule Broken do\n  def oops, do: undefined_call_in_fixture()\nend\n",
    )
    .expect("write broken module");

    let mut command = isolated_host_command("compile", &empty_path);
    command.arg(&*project);
    let output = support::output_bounded(&mut command, BUILD_DEADLINE);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(stdout.contains("`mix compile`"), "{}", text(&output));
    assert!(
        stdout.contains("undefined_call_in_fixture"),
        "the failure must carry Mix's output:\n{}",
        text(&output)
    );
}

/// A `peer` node started from a Mix task is the host executable running
/// DREAM, found through `erl` even when `PROGNAME=mix` is inherited in the
/// parent environment.
fn peer_started_from_a_mix_task_runs_in_the_host() {
    let empty_path = support::tempdir("toolchain-empty-path");
    let project = support::tempdir("toolchain-peer");
    write_fixture(&project, false);

    let mut command = isolated_host_command("mix", &empty_path);
    command
        .env("PROGNAME", "mix")
        .arg(&*project)
        .arg("peer_probe");
    let output = support::output_bounded(&mut command, BUILD_DEADLINE);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("progname={:ok, [[~c\"erl\"]]} dreamvm=true"),
        "{}",
        text(&output)
    );
}
