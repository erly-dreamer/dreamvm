//! Differential: the `send` trace events an `erlang:send/2,3` to a PORT
//! produces, and where the intercept's own `call` event sits among them.
//!
//! OTP serves `Port ! Msg` and `erlang:send(Port, Msg)` from one routine,
//! `do_send`'s `port_common` branch, and that branch traces the send before it
//! hands the command to `erts_port_command`
//! (`erts/emulator/beam/bif.c`):
//!
//! ```text
//!       port_common:
//!         ...
//!         if (ERTS_IS_P_TRACED_FL(p, F_TRACE_SEND))
//!             trace_send(p, portid, msg);
//!         ...
//!         switch (erts_port_command(p, ps_flags, pt, msg, refp)) {
//! ```
//!
//! DREAM splits the two entry points: the `send` opcode runs its own emit, and
//! the BIF form is claimed by the interpreter's `erlang:send/2,3` intercept,
//! which reached the shared port write without passing that seam. So a
//! `send`-traced process writing through `erlang:send(Port, Msg)` produced NO
//! event at all, where OTP produces one -- silently, since the send itself
//! worked.
//!
//! ## Two things the port target settles
//!
//! `trace_send` is called with `portid`, not with `to`. For a REGISTERED name
//! resolving to a port, `do_send`'s atom branch assigns `portid = id` from the
//! `whereis` result and jumps into `port_common`, so the tracer sees the port,
//! not the name it was addressed by. (A registered name resolving to a PROCESS
//! is traced with the atom, in the branch above it. The asymmetry is OTP's.)
//!
//! And the emit sits INSIDE the body, after the export-entry breakpoint that
//! produced the `call` event. DREAM's ordered intercept chain only learns which
//! arm claimed an MFA by running it, so its default emit point for an
//! intercept's `call` event is the chain's closing seam -- after the body. That
//! is unobservable for an arm that delivers nothing, and inverted for this one.
//! The claiming arm therefore commits the event at its own claim point, which
//! is what the interleaving below pins: with the commit removed, every
//! `{call, erlang, send, _}` line moves after the `{send, command, port}` line
//! it should precede.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;

use support::{otp_root, tempfile};

/// Six entry forms, one port. Four reach the `erlang:send/2,3` intercept -- a
/// literal port, a registered name resolving to that port, `send/3`, and a
/// tail-position call -- and each must report its `call` event before its
/// `send` event. The last two are the `send` opcode, which produces no `call`
/// event because it never reaches an export entry: `Port ! Msg` is the control
/// that has always worked, and `RegisteredName ! Msg` is the form that used to
/// raise `badarg` here instead of commanding the port.
const ORDER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Parent = self(),
    T = spawn(fun() -> collect([]) end),
    W = spawn(fun() -> receive go -> ok end, work(Parent) end),
    erlang:trace_pattern({erlang, send, 2}, true, []),
    erlang:trace_pattern({erlang, send, 3}, true, []),
    erlang:trace(W, true, [call, send, {tracer, T}]),
    W ! go,
    receive done -> ok after 15000 -> io:format("TIMEOUT~n") end,
    Ref = erlang:trace_delivered(W),
    receive {trace_delivered, W, Ref} -> ok after 5000 -> ok end,
    T ! {dump, self()},
    Evs = receive {dump, L} -> L after 5000 -> timeout end,
    [io:format("ev ~p~n", [E]) || E <- Evs],
    io:format("done -> ok~n"),
    halt(0).

collect(Acc) ->
    receive
        {dump, P} -> P ! {dump, lists:reverse(Acc)};
        M -> collect([tag(M) | Acc])
    end.

tag({trace, _, call, {M, F, A}}) -> {call, M, F, length(A)};
tag({trace, _, send, Msg, To}) -> {send, shape(Msg), shape(To)};
tag(M) -> {other, M}.

shape({_, {command, B}}) when is_binary(B) -> command;
shape(T) when is_port(T) -> port;
shape(T) when is_pid(T) -> pid;
shape(T) -> T.

work(Parent) ->
    P = open_port({spawn, "cat > /dev/null"}, [use_stdio, binary, out]),
    true = register(theport, P),
    erlang:send(P, {self(), {command, <<"a">>}}),
    erlang:send(theport, {self(), {command, <<"b">>}}),
    erlang:send(P, {self(), {command, <<"c">>}}, []),
    tail(P),
    P ! {self(), {command, <<"e">>}},
    theport ! {self(), {command, <<"f">>}},
    port_close(P),
    Parent ! done.

tail(P) -> erlang:send(P, {self(), {command, <<"d">>}}).
"#;

/// One `trace_send` per `do_send` ATTEMPT, which is not the same as one per
/// command once a busy port starts refusing them.
///
/// Two details make the counts mean something. `out` mode: without it the port
/// also reads the child's stdout, the spawned shell's pipe reaches EOF part-way
/// through the flood, and the port exits `normal` -- and sends to a dead port
/// are silently dropped AND untraced (`do_send`'s `if (pt)` guard covers the
/// `trace_send` call). The child waits for the parent to observe an actual
/// busy-port notification before reading. This fills the pipe independently
/// of how long VM boot or the writer takes, without extending the flood's
/// original deadline.
const BUSY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Parent = self(),
    Gate = escript:script_name() ++ ".release",
    _ = file:delete(Gate),
    Deadline = erlang:monotonic_time(millisecond) + 60000,
    erlang:system_monitor(Parent, [busy_port]),
    T = spawn(fun() -> collect(0) end),
    W = spawn(fun() -> receive go -> ok end, writer(Parent, Gate) end),
    erlang:trace(W, true, [send, {tracer, T}]),
    W ! go,
    {Commands, Alive, Busy} = receive
        {monitor, _, busy_port, _} ->
            ok = file:write_file(Gate, <<>>),
            receive {done, N, A} -> {N, A, 1}
            after remaining(Deadline) -> {timeout, timeout, 1} end;
        {done, N, A} -> {N, A, 0}
    after remaining(Deadline) ->
        ok = file:write_file(Gate, <<>>),
        {timeout, timeout, 0}
    end,
    case Commands of timeout -> ok; _ -> file:delete(Gate) end,
    Ref = erlang:trace_delivered(W),
    receive {trace_delivered, W, Ref} -> ok after 10000 -> ok end,
    T ! {count, self()},
    Events = receive {count, C} -> C after 10000 -> timeout end,
    io:format("port_alive -> ~p~n", [Alive =/= undefined]),
    io:format("commands -> ~p~n", [Commands]),
    io:format("suspended_at_least_once -> ~p~n", [Busy + drain_busy(0) > 0]),
    io:format("events_minus_commands -> ~p~n", [Events - Commands]),
    io:format("done -> ok~n"),
    halt(0).

drain_busy(N) ->
    receive {monitor, _, busy_port, _} -> drain_busy(N + 1)
    after 0 -> N end.

collect(N) ->
    receive
        {trace, _, send, _, To} when is_port(To) -> collect(N + 1);
        {count, P} -> P ! {count, N};
        _ -> collect(N)
    end.

remaining(Deadline) -> max(0, Deadline - erlang:monotonic_time(millisecond)).

shell_quote(Text) ->
    "'" ++ lists:flatmap(fun(39) -> "'\\''"; (C) -> [C] end, Text) ++ "'".

writer(Parent, Gate) ->
    Command = "sh -c 'while [ ! -f \"$1\" ]; do sleep 0.01; done; "
              "exec cat > /dev/null' sh " ++ shell_quote(Gate),
    P = open_port({spawn, Command},
                  [use_stdio, binary, out, {busy_limits_port, {1024, 4096}}]),
    N = flood(P, 64, 0),
    Parent ! {done, N, erlang:port_info(P, connected)}.

flood(_, 0, Acc) -> Acc;
flood(P, N, Acc) ->
    P ! {self(), {command, <<0:65536>>}},
    flood(P, N - 1, Acc + 1).
"#;

// A surviving direct exit must not substitute a closed result for an unsent
// busy command. The request-position status query follows the real exit signal.
const BUSY_TRAPPED_EXIT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Gate = escript:script_name() ++ ".release",
    file:delete(Gate),
    try run(Gate)
    after file:write_file(Gate, <<>>) end,
    halt(0).
run(Gate) ->
    Parent = self(),
    Deadline = erlang:monotonic_time(millisecond) + 60000,
    erlang:system_monitor(Parent, [busy_port]),
    T = spawn(fun discard/0),
    {W, Watch} = spawn_monitor(fun() ->
        receive go -> ok end,
        process_flag(trap_exit, true),
        Command = "sh -c 'while [ ! -f \"$1\" ]; do sleep 0.01; done; exec cat > /dev/null' sh " ++ shell_quote(Gate),
        P = open_port({spawn, Command}, [use_stdio,binary,out,{busy_limits_port,{1024,4096}}]),
        flood(P,4),
        receive {'EXIT',Parent,busy_exit} -> ok
        after 5000 -> error(exit_not_received) end,
        Parent ! {done,self()}
    end),
    erlang:trace(W,true,[send,{tracer,T}]),
    W ! go,
    Status = receive
        {monitor,_,busy_port,_} ->
            true = exit(W,busy_exit),
            S = process_info(W,status),
            ok = file:write_file(Gate,<<>>),
            S;
        {'DOWN',Watch,process,W,Reason} -> error({before_busy,Reason})
    after remaining(Deadline) -> error(no_busy) end,
    Result = receive
        {done,W} -> ok;
        {'DOWN',Watch,process,W,Reason2} -> {exit,Reason2}
    after remaining(Deadline) -> timeout end,
    io:format("trapped_exit -> ~w~n",[{Status,Result}]).
flood(_,0) -> ok;
flood(P,N) ->
    M = {self(),{command,<<0:2097152>>}},
    M = P ! M,
    flood(P,N-1).
discard() -> receive _ -> discard() end.
remaining(D) -> max(0,D-erlang:monotonic_time(millisecond)).
shell_quote(Text) -> "'" ++ lists:flatmap(fun(39) -> "'\\''"; (C) -> [C] end,Text) ++ "'".
"#;

// Linux /proc lets the existing child fill its own stdin pipe to EAGAIN.
// It publishes readiness only after filling, then waits for the original gate.
// This leaves exactly the watermark's framed bytes queued without relying on
// the relative speed of the driver writer and the command producer.
#[cfg(target_os = "linux")]
const BUSY_VALIDATION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Mode,Python]) -> run(list_to_atom(Mode),Python),halt(0).
run(Mode,Python) ->
    process_flag(scheduler,1),Parent=self(), Gate=escript:script_name()++atom_to_list(Mode)++".release",
    Capacity=Gate++".capacity",file:delete(Gate),file:delete(Capacity),
    try
        D=erlang:monotonic_time(millisecond)+60000,
        erlang:system_monitor(Parent,[busy_port]),
        T=spawn(fun discard/0),
        {W,Watch}=spawn_opt(fun() ->
            receive go -> ok end,process_flag(trap_exit,true),
            Code="import fcntl,os,sys,time\ng=sys.argv[1]\nc=fcntl.fcntl(0,fcntl.F_GETPIPE_SZ)\nw=os.open('/proc/self/fd/0',os.O_WRONLY|os.O_NONBLOCK)\ntry:\n while True: os.write(w,bytes(4096))\nexcept BlockingIOError: pass\nos.close(w)\nwith open(g+'.capacity.tmp','w') as f: f.write(str(c))\nos.replace(g+'.capacity.tmp',g+'.capacity')\nwhile not os.path.exists(g): time.sleep(.01)\nwhile os.read(0,65536): pass\n",
            Opts=[{args,["-c",Code,Gate]},use_stdio,binary,out,{busy_limits_port,{1024,4096}}]++case Mode of wide_packet -> [{packet,1}]; _ -> [] end,
            P=open_port({spawn_executable,Python},Opts),
            C=capacity(Capacity,D),true=(C>0),
            case Mode of
                bad_iolist -> send_exact(P,binary:copy(<<0>>,4096));
                wide_packet -> 0=C rem 256,flood(P,4096 div 256,binary:copy(<<0>>,255))
            end,
            Parent!{ready,self(),P},receive go_bad->ok after remaining(D)->error(no_go_bad) end,
            Data=case Mode of bad_iolist->[bad];wide_packet->binary:copy(<<1>>,256) end,
            send_exact(P,Data),Parent!{sent,self()},
            receive {'EXIT',P,R}->Parent!{port_exit,self(),R} after remaining(D)->error(no_port_exit) end
        end,[monitor,{scheduler,erlang:system_info(schedulers)}]),
        erlang:trace(W,true,[send,{tracer,T}]),W!go,
        P=receive {ready,W,P0}->P0;{'DOWN',Watch,process,W,R0}->error({before_ready,R0}) after remaining(D)->error(no_ready) end,
        drain_busy(),W!go_bad,
        {State,Early}=receive
            {monitor,W,busy_port,P}->{process_info(W,status),none};
            {sent,W}->{not_suspended,sent};
            {'DOWN',Watch,process,W,R1}->error({before_busy,R1})
        after remaining(D)->error(no_busy) end,
        ok=file:write_file(Gate,<<>>),
        case Early of none->receive {sent,W}->ok;{'DOWN',Watch,process,W,R2}->error({before_send,R2}) after remaining(D)->error(no_send) end;sent->ok end,
        Reason=receive {port_exit,W,R3}->R3;{'DOWN',Watch,process,W,R4}->error({before_exit,R4}) after remaining(D)->error(no_exit) end,
        io:format("ordering -> ~w~n",[{Mode,State,Early,Reason}])
    after file:write_file(Gate,<<>>) end.
capacity(F,D)->case file:read_file(F) of {ok,B}->binary_to_integer(B);{error,enoent}->case remaining(D) of 0->error(no_capacity);_->timer:sleep(1),capacity(F,D) end end.
send_exact(P,B)->M={self(),{command,B}},M=P!M,ok.
flood(_,0,_)->ok;flood(P,N,B)->send_exact(P,B),flood(P,N-1,B).
drain_busy()->receive {monitor,_,busy_port,_}->drain_busy() after 0->ok end.
discard()->receive _->discard() end.
remaining(D)->max(0,D-erlang:monotonic_time(millisecond)).
"#;

const PACKET_WIDTH_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
 process_flag(trap_exit,true),
 [test(Mode) || Mode <- [bang,command]],halt(0).
test(Mode) ->
 P=open_port({spawn,"cat >/dev/null"},[binary,out,use_stdio,{packet,1}]),
 B=binary:copy(<<0>>,256),
 R=case Mode of bang -> M={self(),{command,B}},M=P!M,sent;command -> try port_command(P,B) catch Class:Reason:Stack -> {caught,Class,Reason,Stack} end end,
 E=receive {'EXIT',P,Why}->Why after 3000->no_exit end,
 io:format("width -> ~w~n",[{Mode,R,E,erlang:port_info(P)}]).
"#;

const INTERCEPT_RETURN_TRACE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Parent = self(),
    T = spawn(fun() -> collect([]) end),
    W = spawn(fun() ->
        receive go -> ok end,
        work(Parent)
    end),
    erlang:trace_pattern({erlang, put, 2}, [{'_', [], [{return_trace}]}], [local]),
    erlang:trace_pattern({erlang, erase, 1}, [{'_', [], [{return_trace}]}], [local]),
    erlang:trace_pattern({erlang, send, 2}, [{'_', [], [{return_trace}]}], [local]),
    erlang:trace_pattern({erlang, nonexistent_intercept_probe, '_'}, [{'_', [], [{return_trace}]}], [local]),
    erlang:trace_pattern({erlang, missing_intercept_tail, '_'}, [{'_', [], [{return_trace}]}], [local]),
    erlang:trace(W, true, [call, return_to, send, {tracer, T}]),
    W ! go,
    receive done -> ok after 15000 -> io:format("TIMEOUT~n") end,
    Ref = erlang:trace_delivered(W),
    receive {trace_delivered, W, Ref} -> ok after 5000 -> ok end,
    T ! {dump, self()},
    Evs = receive {dump, L} -> L after 5000 -> [] end,
    [io:format("ev ~p~n", [tag(E)]) || E <- Evs],
    io:format("done -> ok~n"),
    halt(0).

collect(Acc) ->
    receive
        {dump, P} -> P ! {dump, lists:reverse(Acc)};
        M -> collect([M | Acc])
    end.

tag({trace, _, call, {M, F, Args}}) -> {call, M, F, length(Args)};
tag({trace, _, send, Msg, _To}) -> {send, Msg};
tag({trace, _, return_from, {M, F, A}, Res}) -> {return_from, M, F, A, Res};
tag({trace, _, return_to, {_, F, A}}) -> {return_to, F, A};
tag(M) -> {other, M}.

work(Parent) ->
    %% Negative checks: undefined calls under wildcard patterns must not emit
    %% bogus call or return_from trace events, or orphan tail-return sentinels.
    _ = (try erlang:nonexistent_intercept_probe(1) catch _:_ -> ok end),
    _ = (try tail_nonexistent(1) catch _:_ -> ok end),
    %% Non-tail intercepted put/2
    undefined = erlang:put(k1, v1),
    %% Non-tail intercepted send/2
    msg1 = erlang:send(self(), msg1),
    receive msg1 -> ok end,
    %% Non-tail intercepted erase/1
    v1 = erlang:erase(k1),
    %% Tail calls
    tail_put_caller(Parent).

tail_nonexistent(X) ->
    erlang:missing_intercept_tail(X).

tail_put_caller(Parent) ->
    tail_put(k2, v2),
    tail_erase_caller(Parent).

tail_put(K, V) ->
    erlang:put(K, V).

tail_erase_caller(Parent) ->
    tail_erase(k2),
    tail_send_caller(Parent).

tail_erase(K) ->
    erlang:erase(K).

tail_send_caller(Parent) ->
    tail_send(self(), msg2),
    receive msg2 -> ok end,
    Parent ! done.

tail_send(Dest, Msg) ->
    erlang:send(Dest, Msg).
"#;

fn run_both(otp_root: &Path, label: &str, body: &str, args: &[&str]) -> (String, String) {
    let script = tempfile(&format!("intercept-send-trace-{label}"), ".escript", body);
    let otp = support::run_otp_escript(otp_root, &script, args);
    let dream = support::run_dream_escript(otp_root, &script, args);
    (otp, dream)
}

/// The probe's verdict lines: the `ev ...` interleaving plus the `-> ` results.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with("ev ") || line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn an_intercepted_port_send_is_traced_and_ordered_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (otp_text, dream_text) = run_both(&otp_root, "order", ORDER_PROBE, &[]);
    let oracle = verdicts(&otp_text);

    // State the oracle's own claim, so a future OTP that reordered or dropped
    // one of these fails here rather than letting the comparison below pass
    // while silently testing something else. Each intercepted form emits its
    // `call` event and THEN its `send` event; the `!` control emits only a
    // `send`; the registered name is reported as the port.
    assert_eq!(
        oracle,
        "ev {call,erlang,send,2}\n\
         ev {send,command,port}\n\
         ev {call,erlang,send,2}\n\
         ev {send,command,port}\n\
         ev {call,erlang,send,3}\n\
         ev {send,command,port}\n\
         ev {call,erlang,send,2}\n\
         ev {send,command,port}\n\
         ev {send,command,port}\n\
         ev {send,command,port}\n\
         ev {send,done,pid}\n\
         done -> ok",
        "OTP oracle drifted on the port-send trace stream\n{otp_text}"
    );

    assert_eq!(
        verdicts(&dream_text),
        oracle,
        "an `erlang:send/2,3` to a port must emit the same `send` events as \
         `Port ! Msg`, and the intercept's `call` event must precede them\n\
         === DREAM ===\n{dream_text}\n=== ORACLE ===\n{otp_text}"
    );
}

/// A busy port must re-run the original unsent command after drain.
///
/// Pinned OTP's `ERTS_PORT_OP_BUSY` leaves the command unsent. The resumed
/// `send_2` therefore reaches `trace_send` again. Both engines must report an
/// actual attempt surplus while preserving the original command count/result.
#[test]
fn a_busy_port_send_traces_once_per_do_send_attempt() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (otp_text, dream_text) = run_both(&otp_root, "busy", BUSY_PROBE, &[]);

    for (engine, text) in [("OTP", &otp_text), ("DREAM", &dream_text)] {
        for expected in [
            // Without back pressure the probe measures nothing, so a run that
            // never suspended fails rather than passing vacuously.
            "suspended_at_least_once -> true",
            "port_alive -> true",
            "commands -> 64",
            "done -> ok",
        ] {
            assert!(
                verdicts(text).contains(expected),
                "[{engine}] busy-port send probe did not report {expected:?}\n{text}"
            );
        }
    }

    for (engine, text) in [("OTP", &otp_text), ("DREAM", &dream_text)] {
        assert!(
            surplus(text, engine) > 0,
            "{engine} must reattempt an unsent busy-port command after drain, \
             reporting one send trace per actual attempt\n{text}"
        );
    }
}

fn surplus(text: &str, engine: &str) -> i64 {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("events_minus_commands -> "))
        .unwrap_or_else(|| panic!("[{engine}] probe printed no surplus line:\n{text}"));
    line.trim_start_matches("events_minus_commands -> ")
        .parse()
        .unwrap_or_else(|_| panic!("[{engine}] unparsable surplus line {line:?}"))
}

#[test]
fn a_busy_port_send_preserves_a_trappable_exit() {
    let Some(otp) = otp_root() else { return };
    let (stock, dream) = run_both(&otp, "busy-exit", BUSY_TRAPPED_EXIT_PROBE, &[]);
    let expected = "trapped_exit -> {{status,suspended},ok}";
    assert_eq!(verdicts(&stock), expected, "{stock}");
    assert_eq!(verdicts(&dream), expected, "{dream}");
}

#[cfg(target_os = "linux")]
fn busy_validation(mode: &str, schedulers: u8) {
    let Some(otp) = otp_root() else { return };
    let python = support::python3().expect("the gated-pipe control requires Python 3");
    let python = python.to_str().expect("Python executable path is UTF-8");
    let body =
        BUSY_VALIDATION_PROBE.replace("%%! -noshell", &format!("%%! -noshell +S {schedulers}"));
    let (stock, dream) = run_both(&otp, "busy-validation", &body, &[mode, python]);
    let reason = match mode {
        "bad_iolist" => "badsig",
        "wide_packet" => "einval",
        _ => unreachable!("the fixture has only raw and packet modes"),
    };
    let expected = format!("ordering -> {{{mode},{{status,suspended}},none,{reason}}}");
    assert_eq!(verdicts(&stock), expected, "{stock}");
    assert_eq!(verdicts(&dream), expected, "{dream}");
}

#[test]
#[cfg(target_os = "linux")]
fn a_busy_port_defers_invalid_iodata_until_reattempt() {
    busy_validation("bad_iolist", 1);
}

#[test]
#[cfg(target_os = "linux")]
fn a_busy_port_defers_invalid_iodata_across_scheduler_homes() {
    busy_validation("bad_iolist", 2);
}

#[test]
#[cfg(target_os = "linux")]
fn a_busy_port_defers_packet_validation_until_reattempt() {
    busy_validation("wide_packet", 1);
}

#[test]
#[cfg(target_os = "linux")]
fn a_busy_port_defers_packet_validation_across_scheduler_homes() {
    busy_validation("wide_packet", 2);
}

#[test]
fn an_oversized_packet_fails_the_original_port_driver() {
    let Some(otp) = otp_root() else { return };
    let (stock, dream) = run_both(&otp, "packet-width", PACKET_WIDTH_PROBE, &[]);
    let expected =
        "width -> {bang,sent,einval,undefined}\nwidth -> {command,true,einval,undefined}";
    assert_eq!(verdicts(&stock), expected, "{stock}");
    assert_eq!(verdicts(&dream), expected, "{dream}");
}

#[test]
fn an_intercepted_mfa_call_and_return_trace_matches_otp_in_tail_and_non_tail_positions() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (otp_text, dream_text) = run_both(
        &otp_root,
        "intercept-return-trace",
        INTERCEPT_RETURN_TRACE_PROBE,
        &[],
    );
    let oracle = verdicts(&otp_text);

    assert_eq!(
        oracle,
        "ev {call,erlang,put,2}\n\
         ev {return_from,erlang,put,2,undefined}\n\
         ev {return_to,work,1}\n\
         ev {call,erlang,send,2}\n\
         ev {send,msg1}\n\
         ev {return_from,erlang,send,2,msg1}\n\
         ev {return_to,work,1}\n\
         ev {call,erlang,erase,1}\n\
         ev {return_from,erlang,erase,1,v1}\n\
         ev {return_to,work,1}\n\
         ev {call,erlang,put,2}\n\
         ev {return_from,erlang,put,2,undefined}\n\
         ev {return_to,tail_put,2}\n\
         ev {call,erlang,erase,1}\n\
         ev {return_from,erlang,erase,1,v2}\n\
         ev {return_to,tail_erase,1}\n\
         ev {call,erlang,send,2}\n\
         ev {send,msg2}\n\
         ev {return_from,erlang,send,2,msg2}\n\
         ev {return_to,tail_send,2}\n\
         ev {send,done}\n\
         done -> ok",
        "OTP oracle drifted on the intercepted MFA return trace stream\n{otp_text}"
    );

    assert_eq!(
        verdicts(&dream_text),
        oracle,
        "intercepted MFAs must deliver call events before inner body events, followed by return_from and return_to in both non-tail and tail calls\n\
         === DREAM ===\n{dream_text}\n=== ORACLE ===\n{otp_text}"
    );
}
