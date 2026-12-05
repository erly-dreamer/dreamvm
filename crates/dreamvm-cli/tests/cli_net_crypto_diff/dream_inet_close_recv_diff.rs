//! Differential: what a *closed* datagram socket owes a receive already parked
//! on it, DREAM vs the pinned OTP 29.
//!
//! `gen_udp:close/1` and `gen_sctp:close/1` must end every `gen_udp:recv/2,3`
//! and `gen_sctp:recv/1,2` parked on the socket. OTP wakes each of them with
//! `{error, closed}`; DREAM left them parked forever, because both receive
//! paths clone the socket `Arc` out of the resource before awaiting. That clone
//! keeps the descriptor open on its own, so closing the socket does not end the
//! receive: it sits on an fd no BEAM process can reach again.
//!
//! It is the same defect `gen_tcp:accept/1,2` and `ssl:transport_accept/1,2`
//! carried on their listen sockets, on the other side of the same seam. A
//! datagram socket has no listener cell to empty, so the durable "this is
//! closed" state a late waiter reads is an explicit flag on the socket's shared
//! state (`UdpInner::closed`) rather than an emptied cell.
//!
//! Shapes, because the interesting one is easy to miss:
//!
//! 1. **close-then-recv** -- the easy half, which already matched.
//! 2. **recv-then-close, infinite** -- the receive is ALREADY parked when the
//!    close lands. The one that hung. Uses the infinite-timeout arity, so a
//!    hang is a real hang rather than a masked timeout.
//! 3. **recv-then-close, finite timeout** -- the same race with a timeout
//!    longer than the close. This one does not hang, which is why it matters:
//!    it turns the defect into a wrong *value* (`{error, timeout}` for
//!    `{error, closed}`) that a caller distinguishing the two acts on.
//! 4. **owner closes** vs **a third process closes**: OTP wakes the parked
//!    receive either way, and DREAM's close plumbing runs from both.
//! 5. **`inet:close/1`** rather than `gen_udp:close/1` -- the same wake through
//!    the other public entry point.
//!
//! A sixth shape checks the one accepted receive and refused second caller
//! on the same descriptor: see [`TWO_RECVS_TAG`].
//!
//! Shapes 1-4 run over both `gen_udp` and `gen_sctp`; the `inet:close/1`
//! variant and the two-receiver shape are UDP-only. Only the UDP half is
//! unconditional; see [`SCTP_TAGS`] for when the SCTP half is compared and
//! what makes it drop out.
//!
//! A wall bound is mandatory: the regression is a hang, so an unbounded test
//! would trade a fast failure for a stuck CI job.

#[allow(unused_imports)]
use crate::support;

use support::{executable_tempfile, otp_root};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Generous next to the ~15s the probe needs on either engine, and far under
/// nextest's slow-timeout, so a parked receive fails the test inside the bound
/// with the captured output: each verdict prints only after its case returns,
/// so the first shape missing a verdict in that output names the case that
/// hung.
const WALL: Duration = Duration::from_secs(120);

/// The datagram verdict tags compared between the two engines, in order.
/// Output is compared on these lines alone so incidental banner or logging
/// differences cannot fail the comparison.
const UDP_TAGS: [&str; 5] = [
    "udp_close_wakes_recv",
    "udp_close_wakes_recv_timeout",
    "udp_recv_after_close",
    "udp_owner_close_wakes_recv",
    "udp_inet_close_wakes_recv",
];

/// The same shapes over `gen_sctp`, compared only when the oracle can run them.
///
/// `gen_sctp` reaches the CLASSIC inet driver, whose SCTP support is decided at
/// configure time by whether `netinet/sctp.h` was present. A pinned OTP built
/// on a host without `lksctp-tools` answers `{error, eprotonosupport}` to every
/// open regardless of what the running kernel supports, so these four shapes
/// print no verdict at all on that oracle while the five above are unaffected.
const SCTP_TAGS: [&str; 4] = [
    "sctp_close_wakes_recv",
    "sctp_close_wakes_recv_timeout",
    "sctp_recv_after_close",
    "sctp_owner_close_wakes_recv",
];

/// One accepted receive and a refused concurrent caller, then close.
///
/// OTP's descriptor has one asynchronous operation slot. The original caller
/// receives closed; the later caller receives ealready without parking. The
/// roles are ordered by observing the first caller's actual waiting status.
const TWO_RECVS_TAG: &str = "udp_close_wakes_two_recvs";

/// The probe. Each shape prints exactly one `tag -> verdict` line.
///
/// `safe/1` normalises every outcome -- value, error tuple, or raised exception
/// -- into a comparable term, so "DREAM raised where OTP returned" shows up as a
/// verdict difference rather than as a crashed run.
const PROBE_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    udp_close_wakes_recv(),
    udp_close_wakes_recv_timeout(),
    udp_recv_after_close(),
    udp_owner_close_wakes_recv(),
    udp_inet_close_wakes_recv(),
    udp_close_wakes_two_recvs(),
    sctp_close_wakes_recv(),
    sctp_close_wakes_recv_timeout(),
    sctp_recv_after_close(),
    sctp_owner_close_wakes_recv(),
    halt(0).

safe(F) ->
    try F() of
        Other -> Other
    catch
        C:E -> {raised, C, E}
    end.

udp() ->
    {ok, S} = gen_udp:open(0, [binary, {active, false}]),
    S.

sctp() ->
    {ok, S} = gen_sctp:open(0, [binary, {active, false}]),
    ok = gen_sctp:listen(S, true),
    S.

%% 1. A recv ALREADY parked, closed by a third process. Infinite timeout, so a
%%    hang is a hang.
udp_close_wakes_recv() ->
    S = udp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_udp:recv(S, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_udp:close(S) end) end),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("udp_close_wakes_recv -> ~p~n", [R]).

%% 2. The same race under a timeout longer than the close: a wrong answer here
%%    is a wrong VALUE rather than a hang.
udp_close_wakes_recv_timeout() ->
    S = udp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_udp:recv(S, 0, 3000) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_udp:close(S) end) end),
    R = receive {r, X} -> X after 8000 -> parked_forever end,
    io:format("udp_close_wakes_recv_timeout -> ~p~n", [R]).

%% 3. recv on an ALREADY-closed socket: the easy half.
udp_recv_after_close() ->
    S = udp(),
    _ = gen_udp:close(S),
    R = safe(fun() -> gen_udp:recv(S, 0, 2000) end),
    io:format("udp_recv_after_close -> ~p~n", [R]).

%% 4. Parked recv, closed by the socket's OWNER rather than a third process.
udp_owner_close_wakes_recv() ->
    S = udp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_udp:recv(S, 0) end)} end),
    timer:sleep(500),
    _ = gen_udp:close(S),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("udp_owner_close_wakes_recv -> ~p~n", [R]).

%% 5. The same wake requested through inet:close/1.
udp_inet_close_wakes_recv() ->
    S = udp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_udp:recv(S, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> inet:close(S) end) end),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("udp_inet_close_wakes_recv -> ~p~n", [R]).

%% 6. Only the first receive owns this descriptor when close lands.
udp_close_wakes_two_recvs() ->
    S = udp(),
    Self = self(),
    First = spawn(fun() -> Self ! {ra, safe(fun() -> gen_udp:recv(S, 0) end)} end),
    wait_first_receiver(First, 1000),
    _ = spawn(fun() -> Self ! {rb, safe(fun() -> gen_udp:recv(S, 0) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_udp:close(S) end) end),
    A = receive {ra, X1} -> X1 after 5000 -> parked_forever end,
    B = receive {rb, X2} -> X2 after 5000 -> parked_forever end,
    io:format("udp_close_wakes_two_recvs -> ~p~n", [{A, B}]).

%% `waiting` shows only that the process is blocked, not on which operation.
%% The `{{error,closed},{error,ealready}}` verdict is what confirms the first
%% receive held the descriptor when the second one arrived.
wait_first_receiver(P, 0) -> erlang:error({not_parked,P});
wait_first_receiver(P, N) ->
    case process_info(P, status) of
        {status,waiting} -> ok;
        _ -> timer:sleep(1), wait_first_receiver(P, N-1)
    end.

sctp_close_wakes_recv() ->
    S = sctp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_sctp:recv(S) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_sctp:close(S) end) end),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("sctp_close_wakes_recv -> ~p~n", [R]).

sctp_close_wakes_recv_timeout() ->
    S = sctp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_sctp:recv(S, 3000) end)} end),
    timer:sleep(500),
    _ = spawn(fun() -> safe(fun() -> gen_sctp:close(S) end) end),
    R = receive {r, X} -> X after 8000 -> parked_forever end,
    io:format("sctp_close_wakes_recv_timeout -> ~p~n", [R]).

sctp_recv_after_close() ->
    S = sctp(),
    _ = gen_sctp:close(S),
    R = safe(fun() -> gen_sctp:recv(S, 2000) end),
    io:format("sctp_recv_after_close -> ~p~n", [R]).

sctp_owner_close_wakes_recv() ->
    S = sctp(),
    Self = self(),
    _ = spawn(fun() -> Self ! {r, safe(fun() -> gen_sctp:recv(S) end)} end),
    timer:sleep(500),
    _ = gen_sctp:close(S),
    R = receive {r, X} -> X after 5000 -> parked_forever end,
    io:format("sctp_owner_close_wakes_recv -> ~p~n", [R]).
"#;

/// Keep only the compared verdict lines, matched by leading tag so no compiler
/// or logging line can be mistaken for one.
fn verdicts(text: &str, tags: &[&str]) -> String {
    let prefixes: Vec<String> = tags.iter().map(|tag| format!("{tag} ->")).collect();
    text.lines()
        .map(str::trim)
        .filter(|line| prefixes.iter().any(|prefix| line.starts_with(prefix)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the probe printed a verdict for `tag` at all.
///
/// Distinct from [`verdict`], which panics: an absent tag is a question here,
/// not yet a failure.
fn has_verdict(text: &str, tag: &str) -> bool {
    let prefix = format!("{tag} -> ");
    text.lines().map(str::trim).any(|l| l.starts_with(&prefix))
}

/// The single verdict line for one tag, for a shape asserted rather than
/// compared. Panics unless the probe printed exactly one.
fn verdict(text: &str, tag: &str) -> String {
    let prefix = format!("{tag} -> ");
    let mut values = text
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix(&prefix));
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_owned(),
        (None, _) => panic!("probe printed no `{tag}` verdict:\n{text}"),
        (Some(_), Some(_)) => panic!("probe printed more than one `{tag}` verdict:\n{text}"),
    }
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
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn closing_a_datagram_socket_ends_its_receives_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    // Bound to a local: a `TempFile` deletes its path when it drops.
    let script = executable_tempfile("udp-sctp-close-recv-probe", ".escript", PROBE_SRC);

    let oracle = support::run_bounded(escript_command(&script, false, &otp_root), WALL);
    assert!(
        !oracle.timed_out,
        "the OTP oracle must not hang (took {:?}):\n{}",
        oracle.elapsed,
        oracle.combined()
    );

    // Compare the shapes this oracle can run. SCTP requires both a capable
    // pinned OTP build and kernel support; missing verdicts leave that coverage
    // unqualified. The five UDP shapes remain compared either way.
    let oracle_text = oracle.combined();
    let mut compared: Vec<&str> = UDP_TAGS.to_vec();
    let missing_sctp: Vec<&str> = SCTP_TAGS
        .iter()
        .copied()
        .filter(|tag| !has_verdict(&oracle_text, tag))
        .collect();
    if missing_sctp.is_empty() {
        compared.extend_from_slice(&SCTP_TAGS);
    } else {
        eprintln!(
            "NOTE: the pinned OTP printed no verdict for {missing_sctp:?}, so all \
             SCTP shapes were dropped from this comparison and the UDP shapes \
             still ran. Full coverage requires both kernel SCTP support and a \
             pinned OTP built with SCTP headers and libraries."
        );
    }

    // State the oracle's claim explicitly. Without this, a future OTP that
    // stopped answering `closed` would leave the comparison below passing while
    // silently testing something else.
    let oracle_verdicts = verdicts(&oracle_text, &compared);
    for tag in &compared {
        assert_eq!(
            verdict(&oracle_text, tag),
            "{error,closed}",
            "OTP oracle drifted for {tag}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream = support::run_bounded(escript_command(&script, true, &otp_root), WALL);
    assert!(
        !dream.timed_out,
        "DREAM hung closing a datagram socket (ran {:?} before the {WALL:?} bound). \
         Output so far:\n{}",
        dream.elapsed,
        dream.combined()
    );
    assert_eq!(
        verdicts(&dream.combined(), &compared),
        oracle_verdicts,
        "a closed datagram socket must answer a parked receive exactly as OTP's does\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.combined(),
        oracle.combined()
    );

    // Both answers belong to the same original descriptor operation boundary.
    let expected = "{{error,closed},{error,ealready}}";
    assert_eq!(
        verdict(&oracle_text, TWO_RECVS_TAG),
        expected,
        "{oracle_text}"
    );
    assert_eq!(
        verdict(&dream.combined(), TWO_RECVS_TAG),
        expected,
        "DREAM: {}\nOTP: {}",
        dream.combined(),
        oracle.combined()
    );
}

/// A receive owns the original descriptor's single asynchronous operation.
/// Refusing another caller must preserve the first result and later reuse.
const RECEIVE_SLOT_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L} = gen_tcp:listen(0, [binary,{active,false},{reuseaddr,true}]),
    {ok,P} = inet:port(L),
    {ok,C} = gen_tcp:connect({127,0,0,1}, P, [binary,{active,false}], 3000),
    {ok,S} = gen_tcp:accept(L, 3000),
    exercise(tcp, fun(O) -> gen_tcp:controlling_process(S, O) end, fun(T) -> gen_tcp:recv(S, 0, T) end,
             fun(B) -> gen_tcp:send(C, B) end),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L),
    U = udp(),
    {ok,UP} = inet:port(U),
    {ok,UC} = gen_udp:open(0, [binary,{active,false}]),
    exercise(udp, fun(O) -> gen_udp:controlling_process(U, O) end, fun(T) ->
        case gen_udp:recv(U, 0, T) of
            {ok,{_,_,B}} -> {ok,B};
            E -> E
        end
    end, fun(B) -> gen_udp:send(UC, {127,0,0,1}, UP, B) end),
    gen_udp:close(U), gen_udp:close(UC),
    sctp_slot(),
    concurrent_accepts(),
    halt(0).
udp() ->
    {ok,S} = gen_udp:open(0, [binary,{active,false}]), S.
waiting(P, 0) -> erlang:error({not_parked,P});
waiting(P, N) ->
    case process_info(P, status) of
        {status,waiting} -> ok;
        _ -> timer:sleep(1), waiting(P, N-1)
    end.
exercise(Tag, Transfer, Recv, Send) ->
    Parent = self(),
    First = spawn(fun() -> Parent ! {first,Recv(infinity)} end),
    waiting(First, 1000),
    Busy = Recv(100),
    ok = Send(<<"first">>),
    Original = receive {first,V} -> V after 3000 -> no_original end,
    Timeout = Recv(0),
    ok = Send(<<"next">>),
    Reuse = Recv(3000),
    io:format("~p_slot -> ~0p~n", [Tag,{Busy,Original,Timeout,Reuse}]),
    Dead = spawn(fun() -> Recv(infinity) end),
    waiting(Dead, 1000),
    DeadRef = monitor(process, Dead),
    exit(Dead, kill),
    receive {'DOWN',DeadRef,process,Dead,killed} -> ok after 3000 -> error(no_down) end,
    OrphanBusy = Recv(100),
    ok = Send(<<"orphan">>),
    timer:sleep(100),
    Discarded = Recv(100),
    io:format("~p_orphan -> ~0p~n", [Tag,{OrphanBusy,Discarded}]),
    Owner = spawn(fun() -> receive stop -> ok end end),
    OwnerRef = monitor(process, Owner),
    ok = Transfer(Owner),
    Last = spawn(fun() -> Parent ! {last,Recv(infinity)} end),
    waiting(Last, 1000),
    exit(Owner, kill),
    receive {'DOWN',OwnerRef,process,Owner,killed} -> ok after 3000 -> error(no_owner_down) end,
    Closed = receive {last,V2} -> V2 after 3000 -> no_close end,
    io:format("~p_owner_close -> ~0p~n", [Tag,Closed]).
concurrent_accepts() ->
    {ok,L} = gen_tcp:listen(0, [binary,{active,false},{reuseaddr,true}]),
    {ok,P} = inet:port(L),
    Parent = self(),
    Accept = fun(Tag) ->
        Result = case gen_tcp:accept(L, 3000) of
            {ok,S} -> gen_tcp:close(S), ok;
            E -> E
        end,
        Parent ! {Tag,Result}
    end,
    First = spawn(fun() -> Accept(accept_first) end),
    waiting(First, 1000),
    Second = spawn(fun() -> Accept(accept_second) end),
    waiting(Second, 1000),
    {ok,C1} = gen_tcp:connect({127,0,0,1}, P, [binary,{active,false}], 3000),
    {ok,C2} = gen_tcp:connect({127,0,0,1}, P, [binary,{active,false}], 3000),
    A = receive {accept_first,R1} -> R1 after 3000 -> no_first end,
    B = receive {accept_second,R2} -> R2 after 3000 -> no_second end,
    gen_tcp:close(C1), gen_tcp:close(C2), gen_tcp:close(L),
    io:format("accept_queue -> ~0p~n", [{A,B}]).

sctp_slot() ->
    case gen_sctp:open(0, [binary,{active,false}]) of
        {ok,S} ->
            ok = gen_sctp:listen(S, true),
            Parent = self(),
            First = spawn(fun() -> Parent ! {sctp_first,gen_sctp:recv(S)} end),
            waiting(First, 1000),
            Busy = gen_sctp:recv(S, 100),
            gen_sctp:close(S),
            Original = receive {sctp_first,V} -> V after 3000 -> no_close end,
            io:format("sctp_slot -> ~0p~n", [{Busy,Original}]);
        {error,E} when E =:= eprotonosupport; E =:= esocktnosupport ->
            io:format("sctp_slot -> unsupported~n")
    end.
"#;

#[test]
fn passive_receive_slot_preserves_original_completion_and_reuse() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = executable_tempfile("passive-receive-slot", ".escript", RECEIVE_SLOT_SRC);
    let oracle = support::run_bounded(
        escript_command(&script, false, &otp_root),
        Duration::from_secs(30),
    );
    assert!(
        !oracle.timed_out,
        "OTP receive slot stalled: {}",
        oracle.combined()
    );
    let expected = "{{error,ealready},{ok,<<\"first\">>},{error,timeout},{ok,<<\"next\">>}}";
    for tag in ["tcp_slot", "udp_slot"] {
        assert_eq!(
            verdict(&oracle.combined(), tag),
            expected,
            "{}",
            oracle.combined()
        );
    }
    for tag in ["tcp_orphan", "udp_orphan"] {
        assert_eq!(
            verdict(&oracle.combined(), tag),
            "{{error,ealready},{error,timeout}}",
            "{}",
            oracle.combined()
        );
    }
    for tag in ["tcp_owner_close", "udp_owner_close"] {
        assert_eq!(
            verdict(&oracle.combined(), tag),
            "{error,closed}",
            "{}",
            oracle.combined()
        );
    }
    assert_eq!(
        verdict(&oracle.combined(), "accept_queue"),
        "{ok,ok}",
        "{}",
        oracle.combined()
    );
    let sctp = verdict(&oracle.combined(), "sctp_slot");
    assert!(
        sctp == "unsupported" || sctp == "{{error,ealready},{error,closed}}",
        "{}",
        oracle.combined()
    );
    let dream = support::run_bounded(
        escript_command(&script, true, &otp_root),
        Duration::from_secs(30),
    );
    assert!(
        !dream.timed_out,
        "DREAM receive slot stalled: {}",
        dream.combined()
    );
    for tag in ["tcp_slot", "udp_slot"] {
        assert_eq!(
            verdict(&dream.combined(), tag),
            expected,
            "DREAM: {}\nOTP: {}",
            dream.combined(),
            oracle.combined()
        );
    }
    for tag in [
        "tcp_orphan",
        "udp_orphan",
        "tcp_owner_close",
        "udp_owner_close",
        "accept_queue",
    ] {
        assert_eq!(
            verdict(&dream.combined(), tag),
            verdict(&oracle.combined(), tag),
            "DREAM: {}\nOTP: {}",
            dream.combined(),
            oracle.combined()
        );
    }
    if sctp != "unsupported" {
        assert_eq!(
            verdict(&dream.combined(), "sctp_slot"),
            sctp,
            "DREAM: {}\nOTP: {}",
            dream.combined(),
            oracle.combined()
        );
    } else {
        eprintln!("Pinned OTP lacks classic SCTP support; TCP and UDP remain paired");
    }
}

#[test]
fn synchronous_port_calls_never_report_waiting_status() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    const SYNC_PORT_STATUS_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, S} = gen_udp:open(0, [binary, {active, false}]),
    Worker = spawn(fun() -> spin(S) end),
    Samples = sample(Worker, 500, []),
    exit(Worker, kill),
    gen_udp:close(S),
    HasWaiting = lists:member(waiting, Samples),
    io:format("waiting_observed=~p~n", [HasWaiting]),
    halt(0).

spin(S) ->
    _ = prim_inet:getstatus(S),
    spin(S).

sample(_Worker, 0, Acc) -> Acc;
sample(Worker, N, Acc) ->
    Status = case process_info(Worker, status) of
        {status, St} -> St;
        _ -> undefined
    end,
    timer:sleep(1),
    sample(Worker, N - 1, [Status | Acc]).
"#;
    let script = executable_tempfile("sync-port-status-probe", ".escript", SYNC_PORT_STATUS_SRC);
    let oracle = support::run_bounded(
        escript_command(&script, false, &otp_root),
        Duration::from_secs(30),
    );
    assert!(!oracle.timed_out, "oracle timed out: {}", oracle.combined());
    assert_eq!(oracle.stdout.trim(), "waiting_observed=false");

    let actual = support::run_bounded(
        escript_command(&script, true, &otp_root),
        Duration::from_secs(30),
    );
    assert!(!actual.timed_out, "actual timed out: {}", actual.combined());
    assert_eq!(
        actual.stdout.trim(),
        "waiting_observed=false",
        "DREAM: {}\nOTP: {}",
        actual.combined(),
        oracle.combined()
    );
}
