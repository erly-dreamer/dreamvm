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

mod support;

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

fn run_both(otp_root: &Path, label: &str, body: &str) -> (String, String) {
    let script = tempfile(&format!("intercept-send-trace-{label}"), ".escript", body);
    let otp = support::run_otp_escript(otp_root, &script, &[]);
    let dream = support::run_dream_escript(otp_root, &script, &[]);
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
    let (otp_text, dream_text) = run_both(&otp_root, "order", ORDER_PROBE);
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

/// A busy port makes OTP re-run the whole send, trace included; DREAM parks on
/// the write instead and traces once.
///
/// OTP's `ERTS_PORT_OP_BUSY` means "nothing has been sent": `do_send` suspends
/// the sender and returns `SEND_YIELD`, which `erl_send` turns into
/// `ERTS_BIF_PREP_YIELD2(BIF_send_2, p, to, msg)` (`bif.c`). The resumed process
/// re-enters `send_2` at the top, so it reaches `trace_send` a second time for
/// the same command -- the event count is one per ATTEMPT, and equals
/// `commands + suspensions`. Measured on the pinned OTP 29.0.5 over 64
/// commands: 2-3 suspensions and 66-67 events across runs, the surplus
/// tracking the suspension count exactly.
///
/// DREAM's busy path is the other OTP answer's shape. The command IS written
/// (the write's own trap is what the sender parks on), which is
/// `ERTS_PORT_OP_BUSY_SCHEDULED` -> `SEND_YIELD_RETURN` ->
/// `ERTS_BIF_PREP_YIELD_RETURN`, and that arm yields WITHOUT re-running
/// `do_send`, so OTP traces it once too. DREAM therefore reports exactly one
/// event per command however many times it suspends.
///
/// Asserted as an invariant rather than as a count, because the number of
/// suspensions is load-dependent on both engines: OTP's event total is
/// `commands + suspensions` and DREAM's is `commands`. Registered as a parity
/// gap; closing it means the busy arm re-running the send from the top rather
/// than parking on the accepted write, at which point this test's DREAM
/// expectation becomes OTP's and the row retires.
#[test]
fn a_busy_port_send_traces_once_per_do_send_attempt() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (otp_text, dream_text) = run_both(&otp_root, "busy", BUSY_PROBE);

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

    // The divergence itself. OTP's surplus is its suspension count, so the
    // assertion is only that there IS a surplus; DREAM's is exactly zero.
    let otp_surplus = surplus(&otp_text, "OTP");
    assert!(
        otp_surplus > 0,
        "OTP must trace one send per `do_send` attempt, so a suspended sender \
         adds events beyond its command count\n{otp_text}"
    );
    assert_eq!(
        surplus(&dream_text, "DREAM"),
        0,
        "DREAM parks on the accepted write rather than re-running the send, so \
         it traces once per command. If this now matches OTP's {otp_surplus}, \
         the busy arm learned to re-run `do_send` -- retire the parity row and \
         make both sides assert a surplus\n{dream_text}"
    );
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
