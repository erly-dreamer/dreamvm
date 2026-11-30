//! Differential tests for `gen_udp` / `gen_tcp` `controlling_process/2`, driving
//! the real bytecode dispatch path in `dreamvm escript` and byte-comparing against
//! The pinned OTP.
//!
//! OTP `inet:controlling_process(Socket, NewOwner)` has three observable legs:
//!
//!   (a) only the CURRENT owner may call it; a non-owner gets
//!       `{error, not_owner}` (`inet.erl` `tcp_controlling_process/2` /
//!       `udp_controlling_process/2`);
//!   (b) on success, ownership transfers AND any socket messages already queued
//!       in the OLD owner's mailbox are FORWARDED to the new owner, in order,
//!       before new messages flow (`tcp_sync_input/3` / `udp_sync_input/2`);
//!   (c) the transfer returns `ok`.
//!
//! The default composition uses a stateless inet BIF to retarget the registry
//! and an interpreter-owned synchronous mailbox sweep. The selected
//! composition quiesces and pauses provider delivery, forwards through the
//! bounded exact-current scheduler transaction, and commits through a target
//! grant. This test drives the public wrapper path in either composition and
//! compares its observable result with OTP.
//!
//! The flush leg is driven deterministically: the owner queues a synthetic
//! active-mode socket message (`{udp, S, IP, Port, Data}` / `{tcp, S, Data}`)
//! into its OWN mailbox. The predicate matches by socket-term identity rather
//! than a live datagram. It also queues an unrelated message that must stay put.
//! After the transfer the new owner must receive the queued socket message; the
//! old owner must keep the unrelated one. No network timing is involved, so the
//! comparison is exact on any box.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{
    TempFile, assert_result_lines_match, dream_bin, executable_tempfile, otp_root, result_lines,
    run_dream_escript, run_otp_escript, tool_bin,
};

/// Probe exercising both `controlling_process/2` paths.
///
/// For UDP and TCP in turn:
///   - a non-owner attempts the transfer -> `{error, not_owner}` (`*_not_owner`);
///   - the owner queues a synthetic socket message plus an unrelated one, then
///     transfers control to a child; the child must receive the forwarded socket
///     message (`*_forwarded`), the parent must keep the unrelated one
///     (`*_kept`), and the transfer itself returns `ok` (`*_cp`).
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% --- UDP not_owner leg ---
    {ok, U} = gen_udp:open(0, [binary, {active, true}]),
    Self = self(),
    _ = spawn(fun() ->
        Self ! {udp_notowner, gen_udp:controlling_process(U, self())}
    end),
    UNotOwner = receive {udp_notowner, R0} -> R0 after 2000 -> timeout end,
    io:format("udp_not_owner=~p~n", [UNotOwner]),

    %% --- UDP flush leg ---
    self() ! {udp, U, {127,0,0,1}, 4242, <<"queued">>},
    self() ! {unrelated, keep_me},
    Parent = self(),
    Child = spawn(fun() ->
        Parent ! child_ready,
        receive go -> ok end,
        Got = receive {udp, U, _IP, _P, D} -> {forwarded, D} after 2000 -> no_forward end,
        Parent ! {child_got, Got}
    end),
    receive child_ready -> ok end,
    CP = gen_udp:controlling_process(U, Child),
    io:format("udp_cp=~p~n", [CP]),
    Child ! go,
    ChildGot = receive {child_got, G} -> G after 2000 -> timeout end,
    io:format("udp_forwarded=~p~n", [ChildGot]),
    Kept = receive {unrelated, K} -> {kept, K} after 0 -> not_kept end,
    io:format("udp_kept=~p~n", [Kept]),
    gen_udp:close(U),

    %% --- TCP not_owner leg ---
    {ok, L} = gen_tcp:listen(0, [binary, {active, true}]),
    Self2 = self(),
    _ = spawn(fun() ->
        Self2 ! {tcp_notowner, gen_tcp:controlling_process(L, self())}
    end),
    TNotOwner = receive {tcp_notowner, R1} -> R1 after 2000 -> timeout end,
    io:format("tcp_not_owner=~p~n", [TNotOwner]),

    %% --- TCP flush leg ---
    self() ! {tcp, L, <<"tq">>},
    self() ! {unrelated_tcp, keep_me_tcp},
    P2 = self(),
    C2 = spawn(fun() ->
        P2 ! c2_ready,
        receive go -> ok end,
        TG = receive {tcp, L, D2} -> {forwarded, D2} after 2000 -> no_forward end,
        P2 ! {c2_got, TG}
    end),
    receive c2_ready -> ok end,
    TCP = gen_tcp:controlling_process(L, C2),
    io:format("tcp_cp=~p~n", [TCP]),
    C2 ! go,
    TcpGot = receive {c2_got, TG2} -> TG2 after 2000 -> timeout end,
    io:format("tcp_forwarded=~p~n", [TcpGot]),
    TKept = receive {unrelated_tcp, TK} -> {kept, TK} after 0 -> not_kept end,
    io:format("tcp_kept=~p~n", [TKept]),
    gen_tcp:close(L),
    halt(0).
"#;

/// Real-socket lifecycle probe for the cutoff and future-owner legs.
///
/// The first probe pins the exact mailbox grammar with deterministic synthetic
/// messages. This companion keeps real TCP and UDP readers active across the
/// transfer, so a post-cutoff message must be delivered through the retargeted
/// registry. It also covers the terminal cases that do not need timing races.
const LIFECYCLE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    emit(udp_transfer, udp_transfer()),
    emit(udp_once, udp_mode(once)),
    emit(udp_multi, udp_mode(2)),
    emit(tcp_transfer, tcp_transfer()),
    halt(0).

udp_transfer() ->
    {ok, U} = gen_udp:open(0, [binary, {active, true}, {ip, {127,0,0,1}}]),
    {ok, {{127,0,0,1}, Port}} = inet:sockname(U),
    {ok, Sender} = gen_udp:open(0, [binary]),
    SelfResult = gen_udp:controlling_process(U, self()),
    Parent = self(),
    Child = spawn(fun() ->
        receive start -> ok end,
        Prefix = receive {udp, U, _, _, <<"prefix">>} -> prefix after 2000 -> missing_prefix end,
        Closed = receive {udp_closed, U} -> closed after 2000 -> missing_closed end,
        Continue = receive {udp, U, _, _, <<"continuation">>} -> continuation after 2000 -> missing_continuation end,
        Suffix = receive {udp, U, _, _, <<"suffix">>} -> suffix after 2000 -> missing_suffix end,
        gen_udp:close(U),
        Parent ! {udp_transfer_result, Prefix, Closed, Continue, Suffix}
    end),
    self() ! {udp, U, {127,0,0,1}, 4001, <<"prefix">>},
    self() ! {unrelated_udp, keep},
    self() ! {udp_closed, U},
    self() ! {udp, U, {127,0,0,1}, 4002, <<"continuation">>},
    Transfer = gen_udp:controlling_process(U, Child),
    Child ! start,
    ok = gen_udp:send(Sender, {127,0,0,1}, Port, <<"suffix">>),
    Forwarded = receive
        {udp_transfer_result, P, C, N, S} -> {P, C, N, S}
    after 3000 -> timeout
    end,
    Kept = receive {unrelated_udp, keep} -> kept after 0 -> missing end,
    gen_udp:close(Sender),
    {SelfResult, Transfer, Forwarded, Kept}.

udp_mode(Mode) ->
    {ok, U} = gen_udp:open(0, [binary, {active, Mode}, {ip, {127,0,0,1}}]),
    {ok, {{127,0,0,1}, Port}} = inet:sockname(U),
    {ok, Sender} = gen_udp:open(0, [binary]),
    Parent = self(),
    Child = spawn(fun() ->
        receive start -> ok end,
        First = receive {udp, U, _, _, <<"one">>} -> one after 2000 -> missing_one end,
        Second = receive {udp, U, _, _, <<"two">>} -> two after 200 -> none end,
        Passive = receive {udp_passive, U} -> passive after 200 -> none end,
        gen_udp:close(U),
        Parent ! {udp_mode_result, First, Second, Passive}
    end),
    Transfer = gen_udp:controlling_process(U, Child),
    Child ! start,
    ok = gen_udp:send(Sender, {127,0,0,1}, Port, <<"one">>),
    ok = gen_udp:send(Sender, {127,0,0,1}, Port, <<"two">>),
    Result = receive
        {udp_mode_result, First, Second, Passive} -> {First, Second, Passive}
    after 3000 -> timeout
    end,
    gen_udp:close(Sender),
    {Transfer, Result}.

tcp_transfer() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {ip, {127,0,0,1}}, {reuseaddr, true}]),
    {ok, {{127,0,0,1}, Port}} = inet:sockname(L),
    Parent = self(),
    Connector = spawn(fun() ->
        {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
        Parent ! connector_ready,
        tcp_connector(C)
    end),
    {ok, S} = gen_tcp:accept(L),
    receive connector_ready -> ok after 2000 -> exit(connector_timeout) end,
    ok = inet:setopts(S, [{active, true}]),
    Connector ! {send, <<"prefix">>},
    ok = wait_for_message({tcp, S, <<"prefix">>}, 400),
    self() ! {unrelated_tcp_live, keep},
    Child = spawn(fun() ->
        receive start -> ok end,
        Prefix = receive {tcp, S, <<"prefix">>} -> prefix after 2000 -> missing_prefix end,
        Suffix = receive {tcp, S, <<"suffix">>} -> suffix after 2000 -> missing_suffix end,
        gen_tcp:close(S),
        Parent ! {tcp_transfer_result, Prefix, Suffix}
    end),
    Transfer = gen_tcp:controlling_process(S, Child),
    Child ! start,
    Connector ! {send, <<"suffix">>},
    Forwarded = receive
        {tcp_transfer_result, P, Suffix} -> {P, Suffix}
    after 3000 -> timeout
    end,
    Kept = receive {unrelated_tcp_live, keep} -> kept after 0 -> missing end,
    Connector ! stop,
    gen_tcp:close(L),
    {Transfer, Forwarded, Kept}.

tcp_connector(C) ->
    receive
        {send, Data} ->
            ok = gen_tcp:send(C, Data),
            tcp_connector(C);
        stop ->
            gen_tcp:close(C)
    end.

wait_for_message(_Message, 0) -> timeout;
wait_for_message(Message, Remaining) ->
    {messages, Messages} = process_info(self(), messages),
    case lists:member(Message, Messages) of
        true -> ok;
        false ->
            timer:sleep(5),
            wait_for_message(Message, Remaining - 1)
    end.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

/// Exact OTP edge semantics owned by loaded gen_tcp/gen_udp/inet bytecode.
const EDGE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    emit(dead_target, dead_target()),
    emit(tcp_closed_later, tcp_closed_later()),
    emit(udp_sctp, udp_sctp()),
    emit(cross_protocol, cross_protocol()),
    emit(closed_udp, closed_udp()),
    emit(closed_tcp_connected, closed_tcp_connected()),
    emit(closed_tcp_listener, closed_tcp_listener()),
    emit(malformed_socket, malformed_socket()),
    emit(malformed_owner, malformed_owner()),
    halt(0).

dead_target() ->
    {ok, U} = gen_udp:open(0, [binary, {active, true}]),
    Dead = spawn(fun() -> ok end),
    Ref = monitor(process, Dead),
    receive {'DOWN', Ref, process, Dead, _} -> ok after 2000 -> exit(dead_target_timeout) end,
    self() ! {udp, U, {127,0,0,1}, 5001, <<"drop">>},
    self() ! {unrelated_dead, keep},
    Result = gen_udp:controlling_process(U, Dead),
    Matching = receive {udp, U, _, _, _} -> remained after 0 -> gone end,
    Unrelated = receive {unrelated_dead, keep} -> kept after 0 -> missing end,
    {ok, [{active, Active}]} = inet:getopts(U, [active]),
    Owner = case erlang:port_info(U, connected) of
        {connected, Pid} when Pid =:= self() -> old_owner;
        _ -> changed_owner
    end,
    gen_udp:close(U),
    {Result, Matching, Unrelated, Active, Owner}.

tcp_closed_later() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, true}]),
    Parent = self(),
    Child = spawn(fun() ->
        First = receive {tcp_closed, L} -> tcp_closed after 2000 -> missing_closed end,
        Second = receive {tcp, L, <<"later">>} -> tcp after 2000 -> missing_later end,
        Parent ! {tcp_closed_seen, [First, Second]}
    end),
    self() ! {tcp_closed, L},
    self() ! {tcp, L, <<"later">>},
    self() ! {unrelated_closed, keep},
    Result = gen_tcp:controlling_process(L, Child),
    Seen = receive {tcp_closed_seen, Values} -> Values after 3000 -> timeout end,
    kept = receive {unrelated_closed, keep} -> kept after 0 -> missing end,
    Owner = case erlang:port_info(L, connected) of
        {connected, Pid} when Pid =:= self() -> old_owner;
        _ -> changed_owner
    end,
    gen_tcp:close(L),
    {Result, Seen, Owner}.

udp_sctp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    Parent = self(),
    Child = spawn(fun() ->
        Seen = receive {sctp, U, _, _, _} -> sctp after 2000 -> missing end,
        %% inet:udp_sync_input forwards before port_connect completes.
        receive udp_transfer_complete -> ok end,
        Owner = case erlang:port_info(U, connected) of
            {connected, Pid} when Pid =:= self() -> new_owner;
            _ -> wrong_owner
        end,
        Parent ! {udp_sctp_seen, Seen, Owner},
        %% OTP io.c:erts_deliver_port_exit closes on the connected owner's
        %% normal exit, so retain that owner until restoration completes.
        receive stop -> ok end
    end),
    self() ! {sctp, U, {127,0,0,1}, 5002, payload},
    Result = gen_udp:controlling_process(U, Child),
    Child ! udp_transfer_complete,
    {Seen, Owner} = receive {udp_sctp_seen, Value, Who} -> {Value, Who}
                    after 3000 -> {timeout, timeout} end,
    Child ! stop,
    {Result, Seen, Owner}.

cross_protocol() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    TcpOnUdp = gen_tcp:controlling_process(U, self()),
    UdpOnTcp = gen_udp:controlling_process(L, self()),
    gen_udp:close(U),
    gen_tcp:close(L),
    {TcpOnUdp, UdpOnTcp}.

closed_udp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    gen_udp:close(U),
    capture(fun() -> gen_udp:controlling_process(U, self()) end).

closed_tcp_connected() ->
    {L, S, Connector} = tcp_pair(),
    gen_tcp:close(S),
    Result = capture(fun() -> gen_tcp:controlling_process(S, self()) end),
    Connector ! stop,
    gen_tcp:close(L),
    Result.

closed_tcp_listener() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    gen_tcp:close(L),
    capture(fun() -> gen_tcp:controlling_process(L, self()) end).

malformed_socket() ->
    {capture(fun() -> gen_tcp:controlling_process(not_a_socket, self()) end),
     capture(fun() -> gen_udp:controlling_process(not_a_socket, self()) end)}.

malformed_owner() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    Tcp = capture(fun() -> gen_tcp:controlling_process(L, not_a_pid) end),
    Udp = capture(fun() -> gen_udp:controlling_process(U, not_a_pid) end),
    gen_udp:close(U),
    gen_tcp:close(L),
    {Tcp, Udp}.

tcp_pair() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {{127,0,0,1}, Port}} = inet:sockname(L),
    Parent = self(),
    Connector = spawn(fun() ->
        {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
        Parent ! pair_ready,
        receive stop -> gen_tcp:close(C) end
    end),
    {ok, S} = gen_tcp:accept(L),
    receive pair_ready -> ok after 2000 -> exit(pair_timeout) end,
    {L, S, Connector}.

capture(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason:Stack -> {exception, Class, Reason, top_frame(Stack)}
    end.

top_frame([{Module, Function, Args, _} | _]) when is_list(Args) ->
    {Module, Function, length(Args)};
top_frame([{Module, Function, Arity, _} | _]) ->
    {Module, Function, Arity}.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` under both OTP `escript` and `dreamvm escript`, returning
/// `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// `controlling_process/2` for both `gen_udp` and `gen_tcp` must match OTP
/// 29.0.5 byte-for-byte across all three legs: the non-owner rejection, the
/// `ok` transfer, the mailbox flush to the new owner, and the unrelated message
/// staying with the old owner.
///
/// Before the UDP flush wiring landed, DREAM printed `udp_forwarded=timeout`
/// (the queued `{udp, S, ...}` was stranded in the old owner's mailbox) where
/// OTP forwards it to the new owner.
#[test]
fn controlling_process_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe("inet-cp-flush", PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);

    let labels = [
        "udp_not_owner",
        "udp_cp",
        "udp_forwarded",
        "udp_kept",
        "tcp_not_owner",
        "tcp_cp",
        "tcp_forwarded",
        "tcp_kept",
    ];

    // Sanity: pin the pinned OTP baseline so a future OTP change is loud.
    let expected = [
        ("udp_not_owner", "udp_not_owner={error,not_owner}"),
        ("udp_cp", "udp_cp=ok"),
        ("udp_forwarded", "udp_forwarded={forwarded,<<\"queued\">>}"),
        ("udp_kept", "udp_kept={kept,keep_me}"),
        ("tcp_not_owner", "tcp_not_owner={error,not_owner}"),
        ("tcp_cp", "tcp_cp=ok"),
        ("tcp_forwarded", "tcp_forwarded={forwarded,<<\"tq\">>}"),
        ("tcp_kept", "tcp_kept={kept,keep_me_tcp}"),
    ];
    for (label, want) in expected {
        assert_eq!(
            result_line(&otp_stdout, label),
            Some(want),
            "sanity: pinned OTP controlling_process baseline changed for {label}:\n{otp_stdout}"
        );
    }

    for label in labels {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "controlling_process/2 diverged from the pinned OTP for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (only the current owner may transfer -> {{error,not_owner}}; on \
              success the old owner's queued socket messages forward to the new \
              owner in order while unrelated messages stay put)"
        );
    }
}

#[test]
fn controlling_process_cutoff_and_future_owner_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe("inet-cp-lifecycle", LIFECYCLE_PROBE);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    let actual = result_lines(&dream);

    let pinned = [
        "udp_transfer|{ok,ok,{prefix,closed,continuation,suffix},kept}",
        "udp_once|{ok,{one,none,none}}",
        "udp_multi|{ok,{one,two,passive}}",
        "tcp_transfer|{ok,{prefix,suffix},kept}",
    ];
    assert_eq!(
        expected, pinned,
        "OTP inet lifecycle baseline changed:\n{otp}"
    );
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "inet controlling_process cutoff and future owner",
    );
}

#[test]
fn controlling_process_edge_semantics_pin_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe("inet-cp-edges", EDGE_PROBE);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    let pinned = [
        "dead_target|{{error,badarg},gone,kept,false,old_owner}",
        "tcp_closed_later|{ok,[tcp_closed,tcp],old_owner}",
        "udp_sctp|{ok,sctp,new_owner}",
        "cross_protocol|{ok,ok}",
        "closed_udp|{exception,error,{badmatch,{error,einval}},{inet,udp_controlling_process,2}}",
        "closed_tcp_connected|{return,{error,closed}}",
        "closed_tcp_listener|{return,{error,closed}}",
        "malformed_socket|{{exception,error,function_clause,{inet_db,lookup_socket,1}},{exception,error,function_clause,{inet,udp_controlling_process,2}}}",
        "malformed_owner|{{exception,error,function_clause,{inet,tcp_controlling_process,2}},{exception,error,function_clause,{inet,udp_controlling_process,2}}}",
    ];
    assert_eq!(
        expected, pinned,
        "OTP inet ownership edge baseline changed:\n{otp}"
    );

    {
        let dream = run_dream_escript(&otp_root, &script, &[]);
        let actual = result_lines(&dream);
        assert_result_lines_match(
            &actual,
            &expected,
            &dream,
            "selected inet controlling_process edge semantics",
        );
    }
}
