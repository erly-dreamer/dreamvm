//! Differential regression for the gen_tcp sustained-load stall (task #32).
//!
//! DREAM's `gen_tcp` traps (`send`/`recv`/`accept`/`connect`) run through the
//! boot-eval driver (`dreamvm-sched` `controllers::boot_executor::drive_until_exit`)
//! when they are issued from an `escript` `main/1` (or `dreamvm erl -noshell
//! -eval/-run/-s`). On a multi-core host the node boots `+S N` (N>1), and on
//! `Drained` that driver used to take a blind `std::thread::sleep(10 ms)` poll
//! that was deaf to the `socket_delivery_notify` / trap-completion wake `trap_io`
//! fires. So EVERY socket trap resumed only on the next 10 ms poll -- a per-op
//! ~10 ms latency tax that, under a sustained one-directional stream, compounds
//! into a multi-second stall that reads as a deadlock (the subsystem-baselines
//! run doc's networking parity finding #1: "stalls at the 52nd packet").
//!
//! The bug is NOT in the socket layer (`socket_recv_framed` frames + refills
//! correctly), NOT in `park_for_io` (the daemon serving path and `dreamvm run`
//! wake promptly), and NOT a hang -- it is the boot-eval idle poll ignoring the
//! wake. OTP streams the same workload in milliseconds.
//!
//! This test streams a bounded one-directional `{packet, 4}` flow in-VM (a
//! spawned client -> a `gen_tcp:recv` server) under a short internal guard, then
//! prints `{ok, Crc}` on success or `stall` if the guard fires first. It runs
//! the SAME escript under OTP 29.0.1 (`escript`) and under `dreamvm escript`, and
//! asserts the two agree. Under the bug DREAM prints `stall` (the stream did not
//! finish within the guard) while OTP prints `{ok, Crc}` -- so the assert fails
//! loudly on regression and the crc double-checks byte-fidelity when it passes.

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// The in-VM one-directional `{packet, 4}` streaming escript. `Count` 64-byte
/// frames flow from a spawned client to a `gen_tcp:recv` server; the server
/// folds a running crc32 and reports it. `main/1` prints `{ok, Crc}` when the
/// whole stream completes within `GuardMs`, or `stall` if the guard fires first
/// (the bug shape: the stream crawls at the per-op poll interval and never
/// finishes in time). One clean result line, no per-packet noise.
fn streaming_escript(count: u32, guard_ms: u32) -> String {
    format!(
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   Count = {count},\n\
         \x20   Parent = self(),\n\
         \x20   {{ok, LSock}} = gen_tcp:listen(0, [binary, {{active, false}},\n\
         \x20                                     {{packet, 4}}, {{reuseaddr, true}}]),\n\
         \x20   {{ok, Port}} = inet:port(LSock),\n\
         \x20   Server = spawn_link(fun() -> server(Parent, LSock, Count) end),\n\
         \x20   _ = spawn_link(fun() -> client(Port, Count) end),\n\
         \x20   R = receive\n\
         \x20           {{Server, done, Crc}} -> {{ok, Crc}}\n\
         \x20       after {guard_ms} -> stall\n\
         \x20       end,\n\
         \x20   gen_tcp:close(LSock),\n\
         \x20   io:format(\"~p~n\", [R]),\n\
         \x20   halt(0).\n\
         server(Parent, LSock, Count) ->\n\
         \x20   {{ok, Sock}} = gen_tcp:accept(LSock),\n\
         \x20   Crc = recv_loop(Sock, Count, 0),\n\
         \x20   gen_tcp:close(Sock),\n\
         \x20   Parent ! {{self(), done, Crc}}.\n\
         recv_loop(_S, 0, Crc) -> Crc;\n\
         recv_loop(S, N, Crc) ->\n\
         \x20   {{ok, D}} = gen_tcp:recv(S, 0),\n\
         \x20   recv_loop(S, N - 1, erlang:crc32(Crc, D)).\n\
         client(Port, Count) ->\n\
         \x20   {{ok, S}} = gen_tcp:connect(\"127.0.0.1\", Port,\n\
         \x20                              [binary, {{active, false}}, {{packet, 4}}]),\n\
         \x20   [ ok = gen_tcp:send(S, binary:copy(<<(I band 255)>>, 64))\n\
         \x20     || I <- lists:seq(1, Count) ],\n\
         \x20   gen_tcp:close(S).\n"
    )
}

fn write_escript(body: &str, tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-gentcp-{tag}-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Run `escript script` under `bin`, returning the single result line
/// (`{ok, Crc}` or `stall`). Filters to lines that look like the result term so
/// escript's own compile warnings (which start with `%`) are dropped.
fn run_result(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn streaming escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|l| *l == "stall" || l.starts_with("{ok,"))
        .unwrap_or("<no result line>")
        .to_string()
}

/// A sustained one-directional `{packet, 4}` stream completes on DREAM within
/// the same short guard OTP clears it in, and yields the identical crc.
///
/// `Count = 600` 64-byte frames is well past the ~52-frame stall threshold the
/// finding names, and `guard = 3500 ms` is generous for the healthy path (OTP
/// runs it in ~150 ms; a fixed DREAM in well under a second) yet far below the
/// ~7 s a 10 ms-per-op poll would need for 600 frames -- so a regression to the
/// blind-poll driver makes DREAM print `stall` and this assert fails loudly.
#[test]
#[ignore = "OTP-oracle subprocess + timing-sensitive; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_gentcp_sustained_stream_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_gentcp_sustained_stream requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript(&streaming_escript(600, 3500), "stream");

    // Sanity gate: OTP 29.0.1 clears the stream well within the guard.
    let otp_result = run_result(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_result.starts_with("{ok,"),
        "sanity: OTP 29.0.1 did not complete the stream in time (got {otp_result:?}); \
         the guard is too tight for the oracle itself"
    );

    // The contract: DREAM completes the same stream in time and folds the same
    // crc. Under the boot-eval blind-poll bug DREAM prints `stall` here.
    let dream_result = run_result(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_result, otp_result,
        "DREAM gen_tcp stream diverged from OTP 29.0.1: expected {otp_result:?}, got \
         {dream_result:?}. `stall` means the one-directional stream did not finish within \
         the guard -- the gen_tcp sustained-load stall (task #32) regressed."
    );
}
