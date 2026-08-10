//! Differential: what a *closed* connected TCP socket owes a receive already
//! parked on it, DREAM vs the pinned OTP 29.
//!
//! `gen_tcp:close/1` must end every `gen_tcp:recv/2,3` parked on the socket.
//! OTP wakes each of them with `{error, closed}`; DREAM left them parked
//! forever, because the receive clones the socket `Arc` out of the resource
//! before awaiting. That clone keeps the descriptor open on its own, so
//! removing the resource entry does not end the receive: it sits on an fd no
//! BEAM process can reach again.
//!
//! This is the last member of a family. `gen_tcp:accept/1,2`,
//! `ssl:transport_accept/1,2` and the `gen_udp` / `gen_sctp` receives all
//! carried the same defect on their own side of the same seam, and all were
//! fixed with the same two-part signal: a broadcast every waiter observes,
//! paired with a durable closed flag for a waiter that arrives after the
//! broadcast fired. A connected socket has no listener cell to empty -- its
//! halves live behind async mutexes a synchronous `close/1` must not take -- so
//! the durable half is an explicit `SocketInner::closed`.
//!
//! ## Why the `shutdown(S, read)` case is not evidence
//!
//! `gen_tcp:shutdown/2` already matched OTP, and it proves nothing about this:
//! `shutdown(2)` makes the kernel return EOF, so the read completes on its own
//! and the wakeup path never runs. Only a `close/1` from another process
//! reaches it.
//!
//! ## Shapes
//!
//! 1. **close-then-recv** -- the easy half, which already matched.
//! 2. **recv-then-close, infinite** -- the receive is ALREADY parked when the
//!    close lands. The one that hung.
//! 3. **recv-then-close, finite timeout** -- the same race under a timeout
//!    longer than the close. It does not hang, which is why it matters: it
//!    turns the defect into a wrong *value*, `{error, timeout}` for
//!    `{error, closed}`, which a caller distinguishing the two acts on.
//! 4. **owner closes** vs **a third process closes** -- OTP wakes the receive
//!    either way.
//! 5. **`inet:close/1`** -- the same wake through the other public entry point.
//!
//! A sixth shape, two receives parked on one socket, is asserted rather than
//! compared: see [`TWO_RECVS_TAG`].
//!
//! A wall bound is mandatory: the regression is a hang, so an unbounded test
//! would trade a fast failure for a stuck CI job.

mod support;

use support::{executable_tempfile, otp_root};

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Generous next to the ~10s the probe needs on either engine, and far under
/// nextest's slow-timeout, so a parked receive reports as a test failure naming
/// the shape rather than as an aborted run.
const WALL: Duration = Duration::from_secs(120);

/// The verdict tags compared between the two engines, in order.
const TAGS: [&str; 5] = [
    "tcp_close_wakes_recv",
    "tcp_close_wakes_recv_timeout",
    "tcp_recv_after_close",
    "tcp_owner_close_wakes_recv",
    "tcp_inet_close_wakes_recv",
];

/// Two receives parked on ONE socket, then closed.
///
/// Pinned rather than compared, because it straddles a second and unrelated
/// divergence. OTP's inet driver holds one async operation per descriptor
/// (`INET_MAX_ASYNC 1` in `erts/emulator/drivers/common/inet_drv.c`), so the
/// second concurrent passive receive never parks at all and is refused with
/// `{error, ealready}`. DREAM serializes concurrent passive receivers on the
/// socket's async mutex instead, so both park and both must be woken.
///
/// The same gap is recorded on the datagram side by
/// `dream_inet_close_recv_diff`; it belongs to the shared descriptor's
/// async-operation model rather than to either close path.
///
/// The shape stays here because it is what proves this wakeup is a *broadcast*:
/// with a single-waiter wakeup one of the two receives would still hang.
const TWO_RECVS_TAG: &str = "tcp_close_wakes_two_recvs";

/// The probe. Each shape prints exactly one `tag -> verdict` line.
///
/// `safe/1` normalises every outcome -- value, error tuple, or raised exception
/// -- into a comparable term, so "DREAM raised where OTP returned" shows up as
/// a verdict difference rather than as a crashed run.
const PROBE_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    tcp_close_wakes_recv(),
    tcp_close_wakes_recv_timeout(),
    tcp_recv_after_close(),
    tcp_owner_close_wakes_recv(),
    tcp_inet_close_wakes_recv(),
    tcp_close_wakes_two_recvs(),
    halt(0).

safe(F) ->
    try F() of
        Other -> Other
    catch
        C:E -> {raised, C, E}
    end.

%% A connected passive pair on the loopback, with the listener already gone so
%% only the two connected descriptors remain. Nothing is ever sent, so a recv
%% on either end parks until something ends it.
pair() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect("127.0.0.1", Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    ok = gen_tcp:close(L),
    {C, A}.

%% 1. A recv ALREADY parked, closed by a third process. Infinite timeout, so a
%%    hang is a hang rather than a masked timeout.
tcp_close_wakes_recv() ->
    {C, _A} = pair(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_tcp:recv(C, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_tcp:close(C) end) end),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("tcp_close_wakes_recv -> ~p~n", [R]).

%% 2. The same race under a timeout longer than the close: a wrong answer here
%%    is a wrong VALUE rather than a hang.
tcp_close_wakes_recv_timeout() ->
    {C, _A} = pair(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_tcp:recv(C, 0, 3000) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_tcp:close(C) end) end),
    R = receive {r, X} -> X after 8000 -> parked_forever end,
    io:format("tcp_close_wakes_recv_timeout -> ~p~n", [R]).

%% 3. recv on an ALREADY-closed socket: the easy half.
tcp_recv_after_close() ->
    {C, _A} = pair(),
    _ = gen_tcp:close(C),
    R = safe(fun() -> gen_tcp:recv(C, 0, 2000) end),
    io:format("tcp_recv_after_close -> ~p~n", [R]).

%% 4. Parked recv, closed by the socket's OWNER rather than a third process.
tcp_owner_close_wakes_recv() ->
    {C, _A} = pair(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_tcp:recv(C, 0) end)} end),
    timer:sleep(500),
    _ = gen_tcp:close(C),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("tcp_owner_close_wakes_recv -> ~p~n", [R]).

%% 5. The same wake requested through inet:close/1.
tcp_inet_close_wakes_recv() ->
    {C, _A} = pair(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_tcp:recv(C, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> inet:close(C) end) end),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("tcp_inet_close_wakes_recv -> ~p~n", [R]).

%% 6. TWO receives on ONE socket. Pinned, not compared -- see TWO_RECVS_TAG.
tcp_close_wakes_two_recvs() ->
    {C, _A} = pair(),
    Self = self(),
    _ = spawn(fun() -> Self ! {ra, safe(fun() -> gen_tcp:recv(C, 0) end)} end),
    _ = spawn(fun() -> Self ! {rb, safe(fun() -> gen_tcp:recv(C, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_tcp:close(C) end) end),
    A1 = receive {ra, X1} -> X1 after 5000 -> parked_forever end,
    B1 = receive {rb, X2} -> X2 after 5000 -> parked_forever end,
    io:format("tcp_close_wakes_two_recvs -> ~p~n", [{A1, B1}]).
"#;

struct Run {
    text: String,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect probe");
    Run {
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        timed_out,
        elapsed: started.elapsed(),
    }
}

/// Keep only the compared verdict lines, matched by leading tag so no logging
/// line can be mistaken for one.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            TAGS.iter()
                .any(|tag| line.starts_with(&format!("{tag} ->")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The single verdict line for one tag, for a shape asserted rather than
/// compared.
fn verdict(text: &str, tag: &str) -> String {
    let prefix = format!("{tag} -> ");
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
        .unwrap_or_else(|| panic!("probe printed no `{tag}` verdict:\n{text}"))
}

fn escript_command(script: &Path, dream: bool, otp_root: &Path) -> Command {
    let mut command = if dream {
        let mut c = Command::new(support::dream_bin());
        c.arg("escript");
        c
    } else {
        Command::new(otp_root.join("bin").join("escript"))
    };
    command
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn closing_a_tcp_socket_ends_its_receives_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    // Bound to a local: a `TempFile` deletes its path when it drops.
    let script = executable_tempfile("tcp-close-recv-probe", ".escript", PROBE_SRC);

    let oracle = run_bounded(escript_command(&script, false, &otp_root));
    assert!(
        !oracle.timed_out,
        "the OTP oracle must not hang (took {:?}):\n{}",
        oracle.elapsed, oracle.text
    );

    // State the oracle's claim explicitly. Without this, a future OTP that
    // stopped answering `closed` would leave the comparison below passing while
    // silently testing something else.
    let oracle_verdicts = verdicts(&oracle.text);
    for tag in TAGS {
        let expected = format!("{tag} -> {{error,closed}}");
        assert!(
            oracle_verdicts.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream = run_bounded(escript_command(&script, true, &otp_root));
    assert!(
        !dream.timed_out,
        "DREAM hung closing a connected TCP socket (ran {:?} before the {WALL:?} \
         bound). Output so far:\n{}",
        dream.elapsed, dream.text
    );
    assert_eq!(
        verdicts(&dream.text),
        oracle_verdicts,
        "a closed TCP socket must answer a parked receive exactly as OTP's does\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.text,
        oracle.text
    );

    // The two-waiter shape, pinned rather than compared. Both halves matter:
    // DREAM must wake BOTH receives, and the one place it still differs from
    // OTP here is the `ealready` gap, which belongs to the shared descriptor.
    assert_eq!(
        verdict(&oracle.text, TWO_RECVS_TAG),
        "{{error,closed},{error,ealready}}",
        "OTP oracle drifted: the inet driver holds one async op per descriptor, \
         so the SECOND concurrent passive recv must be refused outright"
    );
    assert_eq!(
        verdict(&dream.text, TWO_RECVS_TAG),
        "{{error,closed},{error,closed}}",
        "closing a socket must wake EVERY receive parked on it, not just one; \
         DREAM serializes concurrent passive receivers instead of refusing the \
         second with `ealready` (see docs/reference/otp-parity-gaps.md), so both \
         park and both must be woken"
    );
}
