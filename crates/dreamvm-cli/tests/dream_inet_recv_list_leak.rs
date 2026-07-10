//! Regression for the P0 list-mode trap-result leak (task #47).
//!
//! Under the C4 copying-collector flip (`unsafe-arena`, the default release
//! build) a cons cell's `Drop` is a total no-op: cons cells are reclaimed ONLY
//! by the Cheney GC when they live inside a process's young `Region`. A cons
//! spine built with NO process arena installed -- on a tokio worker inside a
//! socket trap future, or by the resume-side `copy_into(Arena::off_heap())` --
//! takes the immortal `Box`-RAII fallback and is NEVER reclaimed. A binary
//! payload is `Arc`-boxed and freed on drop, so it is the flat control; only the
//! CONS spine of a `{mode, list}` recv leaks.
//!
//! So a program that loops `gen_tcp:recv` on a `{mode, list}` socket, discarding
//! each payload and `erlang:garbage_collect()`-ing every round, LEAKS its whole
//! payload per round: `VmRSS` climbs without bound even though no term stays
//! reachable. In binary mode the same loop is flat. Every real consumer
//! (ranch/cowboy/Phoenix/ssh) uses binary mode, which is why this stayed latent.
//!
//! This test drives `dream escript` looping a `{mode, list}` recv, samples
//! `VmRSS` at a mid-run checkpoint and at the end, and asserts the WITHIN-RUN
//! growth between the two is bounded (a small multiple of one payload). Under
//! the leak the growth is ~`rounds/2 * 2 * payload` (hundreds of MiB); fixed, it
//! is roughly flat. The slope check is robust to base RSS and needs no OTP
//! oracle -- it is a pure DREAM allocator invariant. The binary-mode control is
//! reported alongside for the run doc.
//!
//! Run with `cargo test -- --ignored` (spawns a subprocess, allocates a few
//! hundred MiB under the bug) or via `just acceptance`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The recv-loop escript. `Mode` (`list` | `binary`) sets the accepted socket's
/// `{mode, _}`; a feeder hoses `Rounds` payloads of `PayloadKiB` KiB under
/// `{packet, 4}`; the receiver recvs them one at a time, discarding each and
/// `garbage_collect`-ing every round. It samples its own `VmRSS`
/// (`/proc/self/status`) after warmup, at the midpoint, and at the end, and
/// prints one line: `RESULT <Mode> <RssWarmupKb> <RssMidKb> <RssEndKb>`.
fn recv_loop_escript() -> String {
    // NB: kept as a plain string (not format!) so the Erlang `{...}` braces need
    // no escaping; args carry Mode / Rounds / PayloadKiB.
    r#"#!/usr/bin/env escript
%%! -noshell
main([ModeA, RoundsA, KiBA]) ->
    Mode = list_to_atom(ModeA),
    Rounds = list_to_integer(RoundsA),
    KiB = list_to_integer(KiBA),
    Payload = binary:copy(<<$x>>, KiB * 1024),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {packet, 4}, {reuseaddr, true}]),
    {ok, Port} = inet:port(LSock),
    _ = spawn_link(fun() -> feeder(Port, Rounds, Payload) end),
    {ok, Sock} = gen_tcp:accept(LSock),
    ok = inet:setopts(Sock, [{mode, Mode}]),
    Warm = rss_kb(),
    Mid = recv_loop(Sock, Rounds, Rounds div 2),
    End = rss_kb(),
    gen_tcp:close(Sock),
    gen_tcp:close(LSock),
    io:format("RESULT ~s ~w ~w ~w~n", [Mode, Warm, Mid, End]),
    halt(0).

%% Recv `N` framed payloads, GC each round, discard the payload. Return the
%% VmRSS sampled once, at the `MidAt`-th remaining round (the midpoint).
recv_loop(_S, 0, _MidAt) -> 0;
recv_loop(S, N, MidAt) ->
    erlang:garbage_collect(),
    {ok, _} = gen_tcp:recv(S, 0),
    Mid = case N of MidAt -> rss_kb(); _ -> 0 end,
    Rest = recv_loop(S, N - 1, MidAt),
    case Mid of 0 -> Rest; _ -> Mid end.

feeder(Port, Rounds, Payload) ->
    {ok, S} = gen_tcp:connect("127.0.0.1", Port,
                              [binary, {active, false}, {packet, 4}]),
    [ ok = gen_tcp:send(S, Payload) || _ <- lists:seq(1, Rounds) ],
    %% Hold the connection open until the receiver has drained everything.
    timer:sleep(60000),
    gen_tcp:close(S).

rss_kb() ->
    {ok, Bin} = file:read_file("/proc/self/status"),
    scan(binary:split(Bin, <<"\n">>, [global])).

scan([<<"VmRSS:", Rest/binary>> | _]) -> digits(Rest, []);
scan([_ | T]) -> scan(T);
scan([]) -> 0.

digits(<<C, T/binary>>, Acc) when C >= $0, C =< $9 -> digits(T, [C | Acc]);
digits(<<_, T/binary>>, []) -> digits(T, []);
digits(_, Acc) -> list_to_integer(lists:reverse(Acc)).
"#
    .to_string()
}

/// The ACTIVE-mode analogue: the accepted socket is `{active, true}` + `{mode,
/// Mode}` and the receiver drains `{tcp, S, Data}` messages from its mailbox
/// (GC each round). The active-mode reader task builds the payload off-slot, so
/// under the bug a `{mode, list}` stream leaks the same way passive recv does
/// (task #47, the `drain_active` / `FramedList` path). Same `RESULT` line.
fn active_recv_loop_escript() -> String {
    r#"#!/usr/bin/env escript
%%! -noshell
main([ModeA, RoundsA, KiBA]) ->
    Mode = list_to_atom(ModeA),
    Rounds = list_to_integer(RoundsA),
    KiB = list_to_integer(KiBA),
    Payload = binary:copy(<<$x>>, KiB * 1024),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {packet, 4}, {reuseaddr, true}]),
    {ok, Port} = inet:port(LSock),
    _ = spawn_link(fun() -> feeder(Port, Rounds, Payload) end),
    {ok, Sock} = gen_tcp:accept(LSock),
    ok = inet:setopts(Sock, [{mode, Mode}, {active, true}]),
    Warm = rss_kb(),
    Mid = active_loop(Sock, Rounds, Rounds div 2),
    End = rss_kb(),
    gen_tcp:close(Sock),
    gen_tcp:close(LSock),
    io:format("RESULT ~s ~w ~w ~w~n", [Mode, Warm, Mid, End]),
    halt(0).

active_loop(_S, 0, _MidAt) -> 0;
active_loop(S, N, MidAt) ->
    erlang:garbage_collect(),
    receive {tcp, S, _} -> ok end,
    Mid = case N of MidAt -> rss_kb(); _ -> 0 end,
    Rest = active_loop(S, N - 1, MidAt),
    case Mid of 0 -> Rest; _ -> Mid end.

feeder(Port, Rounds, Payload) ->
    {ok, S} = gen_tcp:connect("127.0.0.1", Port,
                              [binary, {active, false}, {packet, 4}]),
    [ ok = gen_tcp:send(S, Payload) || _ <- lists:seq(1, Rounds) ],
    timer:sleep(60000),
    gen_tcp:close(S).

rss_kb() ->
    {ok, Bin} = file:read_file("/proc/self/status"),
    scan(binary:split(Bin, <<"\n">>, [global])).
scan([<<"VmRSS:", Rest/binary>> | _]) -> digits(Rest, []);
scan([_ | T]) -> scan(T);
scan([]) -> 0.
digits(<<C, T/binary>>, Acc) when C >= $0, C =< $9 -> digits(T, [C | Acc]);
digits(<<_, T/binary>>, []) -> digits(T, []);
digits(_, Acc) -> list_to_integer(lists:reverse(Acc)).
"#
    .to_string()
}

fn write_escript(body: &str, tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-recvleak-{tag}-{}-{nanos}.escript",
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

/// `(warmup_kb, mid_kb, end_kb)` for one `dream escript` recv-loop run. Wrapped
/// in `timeout` so a stalled stream fails the test loudly instead of hanging.
fn run_recv_loop(script: &Path, mode: &str, rounds: u32, payload_kib: u32) -> (u64, u64, u64) {
    let out = Command::new("timeout")
        .arg("120")
        .arg(dream_bin())
        .arg("escript")
        .arg(script)
        .arg(mode)
        .arg(rounds.to_string())
        .arg(payload_kib.to_string())
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn recv-loop escript");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("RESULT "))
        .unwrap_or_else(|| {
            panic!(
                "no RESULT line from `dream escript {mode}`:\nstdout:\n{stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
    let f: Vec<&str> = line.split_whitespace().collect();
    // RESULT <mode> <warm> <mid> <end>
    assert_eq!(f.len(), 5, "malformed RESULT line: {line:?}");
    (
        f[2].parse().expect("warm kb"),
        f[3].parse().expect("mid kb"),
        f[4].parse().expect("end kb"),
    )
}

/// A `{mode, list}` recv loop that discards every payload and GCs each round
/// must not grow `VmRSS` without bound: the within-run growth from the midpoint
/// to the end is bounded by a small multiple of ONE payload, not the
/// `rounds/2 * payload` an unbounded per-round leak produces.
///
/// `Rounds = 24` of a `128 KiB` `{mode, list}` payload: under the leak each round
/// strands ~2 immortal charlist copies (~64 B per payload byte -> ~8 MiB/round),
/// so mid->end (12 rounds) grows ~100 MiB; fixed it is roughly flat. The bound
/// `24 MiB` (~1.5 payloads worth of cons at ~64 B/byte, generous) sits far below
/// the leak's ~100 MiB and comfortably above fixed-build jitter.
#[test]
#[ignore = "spawns a subprocess and allocates hundreds of MiB under the bug; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_recv_list_mode_does_not_leak_across_rounds() {
    const ROUNDS: u32 = 24;
    const PAYLOAD_KIB: u32 = 128;
    const MAX_GROWTH_KB: u64 = 24 * 1024; // 24 MiB

    let script = write_escript(&recv_loop_escript(), "list");

    let (l_warm, l_mid, l_end) = run_recv_loop(&script, "list", ROUNDS, PAYLOAD_KIB);
    // Binary-mode control: the flat yardstick for the run doc.
    let (b_warm, b_mid, b_end) = run_recv_loop(&script, "binary", ROUNDS, PAYLOAD_KIB);
    let _ = std::fs::remove_file(&script);

    let list_growth = l_end.saturating_sub(l_mid);
    let bin_growth = b_end.saturating_sub(b_mid);
    eprintln!(
        "recv-loop VmRSS (kB): list warm={l_warm} mid={l_mid} end={l_end} (growth {list_growth}); \
         binary warm={b_warm} mid={b_mid} end={b_end} (growth {bin_growth})"
    );

    assert!(
        list_growth < MAX_GROWTH_KB,
        "list-mode recv leaked: VmRSS grew {list_growth} kB from mid ({l_mid}) to end ({l_end}) \
         over {} rounds -- above the {MAX_GROWTH_KB} kB bound. Off-slot / off-heap charlist cons \
         cells are never reclaimed by the Cheney GC (task #47). Binary-mode control grew \
         {bin_growth} kB.",
        ROUNDS / 2
    );
}

/// The ACTIVE-mode analogue: an `{active, true}` + `{mode, list}` socket whose
/// `{tcp, S, Data}` messages are drained and discarded (GC each round) must not
/// grow `VmRSS` without bound. The active-mode reader builds the payload
/// off-slot on a tokio task, so under the bug it strands an immortal charlist
/// per frame just like passive recv (task #47, the `FramedList` path). Same
/// bound and cadence as the passive test.
#[test]
#[ignore = "spawns a subprocess and allocates hundreds of MiB under the bug; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_active_list_mode_does_not_leak_across_rounds() {
    const ROUNDS: u32 = 24;
    const PAYLOAD_KIB: u32 = 128;
    const MAX_GROWTH_KB: u64 = 24 * 1024; // 24 MiB

    let script = write_escript(&active_recv_loop_escript(), "active");

    let (l_warm, l_mid, l_end) = run_recv_loop(&script, "list", ROUNDS, PAYLOAD_KIB);
    let (b_warm, b_mid, b_end) = run_recv_loop(&script, "binary", ROUNDS, PAYLOAD_KIB);
    let _ = std::fs::remove_file(&script);

    let list_growth = l_end.saturating_sub(l_mid);
    let bin_growth = b_end.saturating_sub(b_mid);
    eprintln!(
        "active-loop VmRSS (kB): list warm={l_warm} mid={l_mid} end={l_end} (growth {list_growth}); \
         binary warm={b_warm} mid={b_mid} end={b_end} (growth {bin_growth})"
    );

    assert!(
        list_growth < MAX_GROWTH_KB,
        "active-mode list delivery leaked: VmRSS grew {list_growth} kB from mid ({l_mid}) to end \
         ({l_end}) over {} rounds -- above the {MAX_GROWTH_KB} kB bound. The active reader's \
         off-slot charlist cons cells are never reclaimed by the Cheney GC (task #47). Binary-mode \
         control grew {bin_growth} kB.",
        ROUNDS / 2
    );
}
