//! `erlang:halt/N` scheduling and flush semantics, differential against pinned OTP.
//!
//! Two properties, and they pull in opposite directions -- which is how DREAM
//! ended up violating one while defending the other.
//!
//! 1. A halt stops the VM. Other processes do not keep running afterwards.
//!    OTP's `erts_halt` flags every run queue `ERTS_RUNQ_FLG_HALTING` and from
//!    that point "no processes will be scheduled, only ports"
//!    (`erts/emulator/beam/erl_process.c`, the `erts_halt` header comment).
//!
//! 2. Output handed over before the halt still reaches the terminal. This is
//!    what `{flush, true}` buys, and its contract in
//!    `erts/preloaded/src/erlang.erl` is a closed list: flush output, send
//!    ports exit signals and wait, wait for async threads, run NIF on-halt
//!    callbacks, run atexit handlers. Scheduling more Erlang is not on it.
//!
//! DREAM used to satisfy (2) by violating (1): `erlang:halt` armed a drain
//! that kept slotting other processes until the run queue emptied or a 100k
//! slot backstop expired, so a busy process outlived the halt by seconds.
//! Property (2) never needed that -- `io:format` is synchronous, so the output
//! is already handed over by the time `halt` runs.
//!
//! Both probes run unchanged under both runtimes and report a semantic
//! predicate rather than timings, so the comparison stays deterministic.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;
use support::{dream_bin, tempfile, tool_bin, toolchain_path};

/// A process burning CPU when another process halts the VM must stop there.
///
/// The burner reports its own progress against a monotonic baseline. The main
/// process sleeps past the burner's first checkpoints, halts, and the report is
/// simply how far the burner got. Under a correct runtime it never reaches the
/// post-halt checkpoint, so `LATE` never appears.
const BUSY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

main(_) ->
    T0 = erlang:monotonic_time(millisecond),
    Me = self(),
    spawn(fun() -> Me ! ready, burn(T0) end),
    receive ready -> ok end,
    timer:sleep(300),
    io:format("HALTING~n"),
    halt(0).

burn(T0) ->
    Now = erlang:monotonic_time(millisecond) - T0,
    case Now > 4000 of
        true ->
            io:format("LATE~n");
        false ->
            burn(T0)
    end.
"#;

/// Output written immediately before a default `halt/0` must survive it.
const FLUSH_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

main(_) ->
    io:format("OUT_ONE~n"),
    io:format("OUT_TWO~n"),
    io:format(standard_error, "ERR_ONE~n", []),
    halt(0).
"#;

/// Option parsing precedes status parsing, including the 64-bit Uint32 cast.
const OPTION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

main(_) ->
    Probe = fun(Tag, Options) ->
        try erlang:halt(bad, Options)
        catch error:Reason:Stack ->
            [{erlang, halt, [bad, Options], Info} | _] = Stack,
            Cause = case Info of
                [{error_info, #{cause := badopt}}] -> badopt;
                [{error_info, _}] -> plain
            end,
            io:format("~p=~p:~p~n", [Tag, Reason, Cause])
        end
    end,
    Probe(unknown, [{wat, true}]),
    Probe(infinity, [{flush_timeout, infinity}]),
    Probe(wrapped, [{flush_timeout, 4294967296}]),
    halt(0).
"#;

/// A validated nonflushing halt exits at its site with the masked status.
const STATUS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

main(_) ->
    erlang:halt(9, [{flush, false}]).
"#;

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Generous relative to the work: the busy probe halts 300ms in, and every
/// remaining second is DREAM's debug-build escript startup. Its only job is to
/// fail a hung probe rather than hang the differential.
const PROBE_TIMEOUT: Duration = Duration::from_secs(90);

fn run(mut command: Command) -> Run {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn halt-semantics probe");
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("could not poll halt-semantics probe: {error}");
            }
        }
    }
    let output = child
        .wait_with_output()
        .expect("reap and collect halt-semantics probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

impl Run {
    fn assert_success(&self, runtime: &str) {
        assert!(
            !self.timed_out,
            "{runtime} halt-semantics probe timed out after {}s\nstdout:\n{}\nstderr:\n{}",
            PROBE_TIMEOUT.as_secs(),
            self.stdout,
            self.stderr
        );
        assert!(
            self.status.success(),
            "{runtime} halt-semantics probe failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            self.status,
            self.stdout,
            self.stderr
        );
    }

    /// The probe's observable behaviour, reduced to the lines it emitted.
    fn markers(&self) -> Vec<&str> {
        self.stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect()
    }
}

fn required_otp_root() -> PathBuf {
    let installation = if let Some(root) = std::env::var_os("DREAM_OTP_ROOT") {
        OtpInstallation::from_root(root)
    } else {
        let erl = std::env::var_os("PATH")
            .and_then(|path| {
                std::env::split_paths(&path)
                    .map(|directory| directory.join("erl"))
                    .find(|candidate| candidate.is_file())
            })
            .unwrap_or_else(|| {
                panic!(
                    "halt-semantics coverage requires the mise.toml-pinned OTP \
                     `erl` on PATH or a valid DREAM_OTP_ROOT; run `mise install`"
                )
            });
        let mut command = Command::new(erl);
        command
            .args([
                "-noshell",
                "-eval",
                "io:put_chars(code:root_dir()), halt().",
            ])
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_ZFLAGS")
            .env("LANG", "C.UTF-8");
        let discovery = run(command);
        discovery.assert_success("OTP root discovery");
        OtpInstallation::from_root(discovery.stdout.trim())
    }
    .unwrap_or_else(|error| {
        panic!(
            "halt-semantics coverage requires the mise.toml-pinned OTP \
             installation; run `mise install` or set a valid DREAM_OTP_ROOT: \
             {error}"
        )
    });
    installation.root().to_path_buf()
}

fn run_otp(otp_root: &Path, script: &Path) -> Run {
    let mut command = Command::new(tool_bin(otp_root, "escript"));
    command
        .arg(script)
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    run(command)
}

fn run_dream(otp_root: &Path, script: &Path) -> Run {
    let mut command = Command::new(dream_bin());
    command
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root))
        .env("RUST_LOG", "off");
    run(command)
}

#[test]
fn halt_stops_a_busy_process_like_pinned_otp() {
    let otp_root = required_otp_root();
    let script = tempfile("halt-semantics-busy", ".escript", BUSY_PROBE);

    let otp = run_otp(&otp_root, &script);
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.markers(),
        vec!["HALTING"],
        "pinned OTP halt behaviour drifted: a process burning CPU when another \
         process calls halt/0 must not run past the halt"
    );

    let dream = run_dream(&otp_root, &script);
    dream.assert_success("DREAM");
    assert_eq!(
        dream.markers(),
        otp.markers(),
        "DREAM let a busy process run past a halt. A `LATE` marker means the \
         burner was still being scheduled seconds after the VM was told to \
         stop -- OTP flags the run queues ERTS_RUNQ_FLG_HALTING and schedules \
         only ports from the halt site onward"
    );
}

#[test]
fn halt_flushes_pending_output_like_pinned_otp() {
    let otp_root = required_otp_root();
    let script = tempfile("halt-semantics-flush", ".escript", FLUSH_PROBE);

    let otp = run_otp(&otp_root, &script);
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.markers(),
        vec!["OUT_ONE", "OUT_TWO"],
        "pinned OTP flush behaviour drifted before the DREAM comparison ran"
    );
    assert!(
        otp.stderr.contains("ERR_ONE"),
        "pinned OTP must flush stderr written before halt/0"
    );

    let dream = run_dream(&otp_root, &script);
    dream.assert_success("DREAM");
    assert_eq!(
        dream.markers(),
        otp.markers(),
        "DREAM dropped stdout written immediately before halt/0. Stopping the \
         scheduler at the halt site must not cost the flush: io:format has \
         already handed the data over by then"
    );
    assert!(
        dream.stderr.contains("ERR_ONE"),
        "DREAM dropped stderr written immediately before halt/0\nstderr:\n{}",
        dream.stderr
    );
}

#[test]
fn halt_status_and_option_order_match_pinned_otp() {
    let otp_root = required_otp_root();
    let option_script = tempfile("halt-options", ".escript", OPTION_PROBE);
    let otp_options = run_otp(&otp_root, &option_script);
    otp_options.assert_success("pinned OTP options");
    assert_eq!(
        otp_options.markers(),
        vec![
            "unknown=badarg:badopt",
            "infinity=badarg:badopt",
            "wrapped=badarg:plain",
        ],
    );
    let dream_options = run_dream(&otp_root, &option_script);
    dream_options.assert_success("DREAM options");
    assert_eq!(dream_options.markers(), otp_options.markers());

    let status_script = tempfile("halt-status", ".escript", STATUS_PROBE);
    let otp_status = run_otp(&otp_root, &status_script);
    assert!(!otp_status.timed_out, "pinned OTP status probe timed out");
    assert_eq!(otp_status.status.code(), Some(9));
    let dream_status = run_dream(&otp_root, &status_script);
    assert!(!dream_status.timed_out, "DREAM status probe timed out");
    assert_eq!(dream_status.status.code(), otp_status.status.code());
}
