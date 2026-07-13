//! Differential regression for the eval-path sustained-stream wedge (task #48).
//!
//! The gen_tcp sustained-load fix (task #32) cured the ~10 ms per-op idle poll,
//! but a residual **pipeline-depth deadlock** stalled a sustained one-directional
//! stream on the `dreamvm erl -noshell -eval` / `-run` / `-s` front door: past a few
//! dozen frames one `gen_tcp:recv` and one `gen_tcp:send` trap stranded forever
//! and the boot driver spun its 30 s retry budget to a wedge. The SAME workload
//! streamed fine via `dreamvm escript`.
//!
//! Root cause was NOT the boot pump and NOT the socket layer: it was `trap_io`
//! handing the scheduler a `tokio::JoinHandle`-backed trap future. The scheduler
//! polls `pending_trap` futures with a `noop` waker (`resume_completed_traps`); a
//! `JoinHandle` first polled while its task is still running latches
//! `Poll::Pending` forever -- it never re-reports completion even after the task
//! finishes. escript merely dodged the race via the extra process layer of
//! `escript:start`. The fix makes trap completion explicit: the spawned task
//! stores its result in a slot BEFORE firing the wake, and the trap future
//! resolves off that slot. See `docs/perf/runs/eval-path-wedge-fix-2026-07-10.md`.
//!
//! This test streams a bounded one-directional `{packet, 4}` flow in-VM (a
//! spawned client -> a `gen_tcp:recv` server) through BOTH front doors -- the
//! `-eval` boot-eval path AND `dreamvm escript` -- and asserts each agrees with
//! OTP 29.0.1's crc. The two legs pin the asymmetry: under the bug the `-eval`
//! leg wedges (no result within the wall-clock guard) while the escript leg
//! passes; after the fix both fold OTP's crc.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The streaming module. `run/1` spawns a `gen_tcp:recv` server and a
/// pipelining client, folds a running crc32 over `Count` 64-byte `{packet, 4}`
/// frames, prints `{ok, Crc}`, and halts -- one clean result line, no per-packet
/// noise. Structurally identical to the perf rig's `subsys_socket` row (the
/// original wedge repro), reduced to one arity for the test.
const STREAM_MODULE_SRC: &str = r#"-module(evalwedge).
-export([run/1]).

run(Count) ->
    Parent = self(),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {packet, 4}, {reuseaddr, true}]),
    {ok, Port} = inet:port(LSock),
    Server = spawn_link(fun() -> server(Parent, LSock, Count) end),
    _ = spawn_link(fun() -> client(Port, Count) end),
    Crc = receive {Server, done, C} -> C end,
    gen_tcp:close(LSock),
    io:format("~p~n", [{ok, Crc}]),
    halt(0).

server(Parent, LSock, Count) ->
    {ok, Sock} = gen_tcp:accept(LSock),
    Crc = recv_loop(Sock, Count, 0),
    gen_tcp:close(Sock),
    Parent ! {self(), done, Crc}.

recv_loop(_S, 0, Crc) -> Crc;
recv_loop(S, N, Crc) ->
    {ok, D} = gen_tcp:recv(S, 0),
    recv_loop(S, N - 1, erlang:crc32(Crc, D)).

client(Port, Count) ->
    {ok, S} = gen_tcp:connect("127.0.0.1", Port,
                              [binary, {active, false}, {packet, 4}]),
    [ ok = gen_tcp:send(S, binary:copy(<<(I band 255)>>, 64))
      || I <- lists:seq(1, Count) ],
    gen_tcp:close(S).
"#;

/// Compile `evalwedge.erl` with the pinned OTP `erlc` into a fresh temp dir and
/// return the ebin dir holding `evalwedge.beam`. The compiled module is what both
/// front doors load off the code path.
fn compile_stream_module(otp_root: &Path, tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "dream-evalwedge-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("mk temp ebin");
    let src = dir.join("evalwedge.erl");
    let mut f = std::fs::File::create(&src).expect("write evalwedge.erl");
    f.write_all(STREAM_MODULE_SRC.as_bytes())
        .expect("write src");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(&dir)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed to compile evalwedge.erl");
    dir
}

/// Run `cmd` with a wall-clock guard; return its stdout result line
/// (`{ok, Crc}`), or `TIMEOUT`/`NORESULT` markers. A wall-clock guard is required
/// because under the bug the wedged front door does not hang forever -- it burns
/// a 30 s (+S1) or 600 s (+S N) budget -- so an unbounded wait would either take
/// 30 s or stall the whole suite. The guard kills the child and reports TIMEOUT.
fn run_guarded(mut cmd: Command, guard: Duration) -> String {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().expect("spawn front-door");
    let start = Instant::now();
    loop {
        if let Some(_status) = child.try_wait().expect("try_wait") {
            let out = child.wait_with_output().expect("collect output");
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("{ok,"))
                .unwrap_or("NORESULT")
                .to_string();
        }
        if start.elapsed() > guard {
            let _ = child.kill();
            let _ = child.wait();
            return "TIMEOUT".to_string();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `-eval` (boot-eval) front door: `erl +S1 -noshell -pa <ebin> -eval
/// 'evalwedge:run(Count).'`. `+S1` bounds the wedge budget (30 s) so the pre-fix
/// failure surfaces deterministically rather than on the 600 s multi-scheduler
/// budget.
fn eval_cmd(bin: &Path, prefix: &[&str], ebin: &Path, count: u32, otp_root: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .args(["+S1", "-noshell", "-pa"])
        .arg(ebin)
        .arg("-eval")
        .arg(format!("evalwedge:run({count})."))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    cmd
}

/// `escript` front door: an escript that adds the ebin to the path and calls the
/// SAME `evalwedge:run/1`. Under the bug this leg passes where `-eval` wedges;
/// encoding both pins the front-door asymmetry.
fn escript_cmd(bin: &Path, prefix: &[&str], ebin: &Path, count: u32, otp_root: &Path) -> Command {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let script = std::env::temp_dir().join(format!(
        "dream-evalwedge-{}-{nanos}.escript",
        std::process::id()
    ));
    let body = format!(
        "#!/usr/bin/env escript\n%%! -noshell +S1\n\
         main(_) -> code:add_pathz(\"{}\"), evalwedge:run({count}).\n",
        ebin.display()
    );
    std::fs::write(&script, body).expect("write escript");
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .arg(&script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    cmd
}

/// A sustained one-directional `{packet, 4}` stream folds the SAME crc on DREAM
/// as on OTP 29.0.1 through BOTH the `-eval` boot-eval front door AND `dream
/// escript`.
///
/// `Count = 500` 64-byte frames is well past the ~60-frame wedge threshold. Under
/// the eval-path wedge the `-eval` leg returns `TIMEOUT` (the stream stalls and
/// the boot driver burns its 30 s budget) while the escript leg returns the crc,
/// so the `assert_eq!` on the eval leg fails loudly on regression; the crc
/// double-checks byte fidelity when it passes.
#[test]
#[ignore = "OTP-oracle subprocess + timing-sensitive; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_eval_path_stream_matches_otp_both_front_doors() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_eval_path_stream requires mise OTP 29.0.1");
        return;
    };
    const COUNT: u32 = 500;
    // Generous for the healthy path (OTP + fixed DREAM run in well under a
    // second even in a debug build); far below the pre-fix wedge budget so a
    // regression reads as TIMEOUT rather than a slow pass.
    let guard = Duration::from_secs(40);

    let ebin = compile_stream_module(&otp_root, "diff");

    // Sanity gate: OTP 29.0.1 clears the stream through both front doors.
    let otp_eval = run_guarded(
        eval_cmd(&otp_bin(&otp_root, "erl"), &[], &ebin, COUNT, &otp_root),
        guard,
    );
    assert!(
        otp_eval.starts_with("{ok,"),
        "sanity: OTP 29.0.1 -eval did not complete the stream (got {otp_eval:?}); \
         the guard is too tight for the oracle itself"
    );
    let otp_escript = run_guarded(
        escript_cmd(&otp_bin(&otp_root, "escript"), &[], &ebin, COUNT, &otp_root),
        guard,
    );
    assert_eq!(
        otp_escript, otp_eval,
        "sanity: OTP escript and -eval must fold the same crc"
    );

    // The contract: DREAM matches OTP through BOTH front doors. Under the wedge
    // the `-eval` leg returns TIMEOUT here while the escript leg passes.
    let dream_escript = run_guarded(
        escript_cmd(&dream_bin(), &["escript"], &ebin, COUNT, &otp_root),
        guard,
    );
    assert_eq!(
        dream_escript, otp_escript,
        "DREAM escript front door diverged from OTP 29.0.1"
    );
    let dream_eval = run_guarded(
        eval_cmd(&dream_bin(), &["erl"], &ebin, COUNT, &otp_root),
        guard,
    );
    let _ = std::fs::remove_dir_all(&ebin);
    assert_eq!(
        dream_eval, otp_eval,
        "DREAM -eval front door diverged from OTP 29.0.1: expected {otp_eval:?}, got \
         {dream_eval:?}. `TIMEOUT` means the sustained stream wedged on the boot-eval path -- \
         the eval-path stream wedge (task #48) regressed."
    );
}
