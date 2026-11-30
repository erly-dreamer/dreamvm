//! Differential test: `trace:send/3` and `trace:recv/3` must answer the same
//! match count as OTP-29, and the session's message-event pattern must read
//! back the same way through `trace:info/3`.
//!
//! # What it proves
//!
//! `trace:send(Session, MatchSpec, FlagList)` and its `'receive'` twin forward
//! to `erts_internal:trace_pattern(Session, send | 'receive', MatchSpec,
//! FlagList)` (`lib/kernel/src/trace.erl`). Inside ERTS, the `is_atom(MFA)`
//! arm of `erl_bif_trace.c::trace_pattern` hands the call to
//! `stage_trace_event_pattern`, which selects the session's `send_tracing` or
//! `receive_tracing` slot, sets or clears it, and returns a literal `1`. It
//! never walks the process table or the loaded-function table, because a
//! session has exactly one slot per event class: the count is the number of
//! entities the pattern matched, and there is always exactly one of them.
//!
//! That constant is load-bearing well beyond the return value.
//! `trace_sessions:init_group/2` -- the shared group setup for eleven OTP
//! trace suites (`erts/emulator/test/trace_sessions.erl`) -- asserts
//!
//! ```erlang
//! 1 = trace:send(S, false, [])
//! ```
//!
//! before installing the group's dummy sessions, so a VM that answers anything
//! else fails `init_per_group` and loses every case in the group along with the
//! `end_per_group` teardown that would have destroyed the sessions.
//!
//! # What is compared
//!
//! Counts, read-back shapes, and error classes -- all engine-independent.
//! Nothing here prints a session handle, a pid, or a ref: those are identity
//! values whose printed form is allowed to differ between a Rust VM and C BEAM.
//!
//! The probe covers, for both `send` and `'receive'` and for both a named
//! session and the legacy default session:
//!
//! - the count for `false`, `true`, `[]`, and a real match-spec list;
//! - the `trace:info/3` read-back before any pattern is set, which is `true`
//!   rather than `false`: `erl_bif_trace.c` seeds every new session's slots
//!   with `on = 1, match_spec = NULL`, so a session that never called
//!   `trace:send/3` still reports an unconditional pattern;
//! - the read-back after `false`, after `true`, and after a match-spec, the
//!   last of which must come back verbatim rather than as `true`;
//! - independence of the two slots: narrowing `send` must not move `'receive'`;
//! - that the pattern gates the events and not merely the read-back: a
//!   session with the class off but the process flag on reports nothing, the
//!   same holds after an unrelated process has exited, and the round trip
//!   becomes observable once the class is on again;
//! - the rejected inputs -- the `global` scope option, every breakpoint option,
//!   and the `restart` / `pause` match-spec atoms, which are call-breakpoint
//!   operations sorting above `ERTS_BREAK_SET` (`beam_bp.h`) and are not
//!   defined for an event slot.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

mod support;

use std::process::Command;
use std::time::Duration;
use support::{TempFile, executable_tempfile};

/// The probe.
///
/// `err/1` collapses an exception to its class and reason so the comparison
/// never depends on a stacktrace, a session handle, or an error-info map --
/// all of which carry engine-specific identity.
const PROBE_BODY: &str = r#"
    %% A fresh session reports an unconditional pattern for both event
    %% classes before anything sets one.
    S = trace:session_create(diff, self(), []),
    io:format("FRESH_SEND=~p~n", [trace:info(S, send, match_spec)]),
    io:format("FRESH_RECV=~p~n", [trace:info(S, 'receive', match_spec)]),

    %% The exact assertion `trace_sessions:init_group/2` makes.
    io:format("SEND_FALSE=~p~n", [trace:send(S, false, [])]),
    io:format("RECV_FALSE=~p~n", [trace:recv(S, false, [])]),
    io:format("AFTER_FALSE_SEND=~p~n", [trace:info(S, send, match_spec)]),
    io:format("AFTER_FALSE_RECV=~p~n", [trace:info(S, 'receive', match_spec)]),

    io:format("SEND_TRUE=~p~n", [trace:send(S, true, [])]),
    io:format("RECV_TRUE=~p~n", [trace:recv(S, true, [])]),
    io:format("AFTER_TRUE_SEND=~p~n", [trace:info(S, send, match_spec)]),
    io:format("AFTER_TRUE_RECV=~p~n", [trace:info(S, 'receive', match_spec)]),

    %% The empty list is the documented short form of `[{'_',[],[]}]`, so it
    %% enables rather than filtering everything out.
    io:format("SEND_NIL=~p~n", [trace:send(S, [], [])]),
    io:format("AFTER_NIL_SEND=~p~n", [trace:info(S, send, match_spec)]),

    %% A real match-spec: counted the same, but read back verbatim.
    MS = [{['_','_'],[],[]}],
    io:format("SEND_MS=~p~n", [trace:send(S, MS, [])]),
    io:format("AFTER_MS_SEND=~p~n", [trace:info(S, send, match_spec)]),
    %% ... and narrowing `send` leaves `'receive'` where it was.
    io:format("MS_RECV_UNTOUCHED=~p~n", [trace:info(S, 'receive', match_spec)]),

    %% Turning it off again after a match-spec drops the spec, not just the
    %% enable bit.
    io:format("SEND_OFF=~p~n", [trace:send(S, false, [])]),
    io:format("AFTER_OFF_SEND=~p~n", [trace:info(S, send, match_spec)]),

    %% The scope option, the breakpoint options, and the two call-breakpoint
    %% match-spec atoms are all undefined for an event slot.
    io:format("ERR_GLOBAL=~p~n", [err(fun() -> trace:send(S, false, [global]) end)]),
    io:format("ERR_LOCAL=~p~n", [err(fun() -> trace:send(S, false, [local]) end)]),
    io:format("ERR_CALL_COUNT=~p~n",
              [err(fun() -> trace:send(S, false, [call_count]) end)]),
    io:format("ERR_CALL_TIME=~p~n",
              [err(fun() -> trace:recv(S, false, [call_time]) end)]),
    io:format("ERR_RESTART=~p~n", [err(fun() -> trace:send(S, restart, []) end)]),
    io:format("ERR_PAUSE=~p~n", [err(fun() -> trace:recv(S, pause, []) end)]),
    io:format("ERR_BAD_ITEM=~p~n", [err(fun() -> trace:info(S, send, traced) end)]),

    trace:session_destroy(S),

    %% The legacy default session behaves identically through the pre-session
    %% API, and it too starts unconditional.
    io:format("LEGACY_FRESH_SEND=~p~n", [erlang:trace_info(send, match_spec)]),
    io:format("LEGACY_FRESH_RECV=~p~n", [erlang:trace_info('receive', match_spec)]),
    io:format("LEGACY_SEND_FALSE=~p~n", [erlang:trace_pattern(send, false, [])]),
    io:format("LEGACY_RECV_FALSE=~p~n", [erlang:trace_pattern('receive', false, [])]),
    io:format("LEGACY_AFTER_SEND=~p~n", [erlang:trace_info(send, match_spec)]),
    io:format("LEGACY_AFTER_RECV=~p~n", [erlang:trace_info('receive', match_spec)]),
    io:format("LEGACY_SEND_TRUE=~p~n", [erlang:trace_pattern(send, true, [])]),
    io:format("LEGACY_RESTORED=~p~n", [erlang:trace_info(send, match_spec)]),
    io:format("LEGACY_ERR_PAUSE=~p~n",
              [err(fun() -> erlang:trace_pattern(send, pause, []) end)]),
    erlang:trace_pattern(send, true, []),
    erlang:trace_pattern('receive', true, []),

    %% The pattern gates the events, not just the read-back. A session with
    %% the class turned off but the process flag on reports nothing; turning
    %% the class back on makes the very same round trip observable. This is
    %% the shape `trace_sessions:init_group/2` builds for its dummy sessions,
    %% and its `end_per_testcase` fails the case if the dummy tracer hears
    %% anything at all.
    G = trace:session_create(gate, self(), []),
    Echo = spawn(fun echo/0),
    1 = trace:send(G, false, []),
    1 = trace:recv(G, false, []),
    trace:process(G, Echo, true, [send, 'receive']),
    io:format("GATE_OFF=~p~n", [round_trip(Echo, off)]),
    %% A process exiting must not re-open the gate. DREAM's exit-trace
    %% epilogue installs the scheduler's VM registries for the emit and used to
    %% clear them afterwards instead of restoring what the entry run had
    %% installed, so every session lookup after the first exit read an empty
    %% registry and reported events the pattern had turned off.
    {Doomed, MRef} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', MRef, process, Doomed, _} -> ok after 30000 -> halt(5) end,
    io:format("GATE_OFF_AFTER_EXIT=~p~n", [round_trip(Echo, off2)]),
    1 = trace:send(G, true, []),
    1 = trace:recv(G, true, []),
    io:format("GATE_ON=~p~n", [round_trip(Echo, on)]),
    trace:session_destroy(G),

    halt(0).

err(F) ->
    try F() of
        V -> {ok, V}
    catch
        C:R -> {C, R}
    end.

echo() ->
    receive {ping, To, Tag} -> To ! Tag, echo() end.

%% One message in, one message out, then flush the trace stream and report
%% which event tags arrived. `receive Tag` steps over any trace message that
%% beat the echo back.
round_trip(Echo, Tag) ->
    Echo ! {ping, self(), Tag},
    receive Tag -> ok after 30000 -> halt(3) end,
    DRef = erlang:trace_delivered(Echo),
    receive {trace_delivered, Echo, DRef} -> ok after 10000 -> halt(4) end,
    lists:usort(drain_tags()).

drain_tags() ->
    receive
        T when is_tuple(T), element(1, T) =:= trace -> [element(3, T) | drain_tags()]
    after 0 -> []
    end.
"#;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("trace-event-pattern", ".escript", src)
}

/// Keep the `KEY=value` probe lines, folding back the continuation lines that
/// `~p` wraps a long term onto.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match t.split_once('=') {
            Some((key, _))
                if !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') =>
            {
                out.push('\n');
                out.push_str(t);
            }
            _ => out.push_str(t),
        }
    }
    out.push('\n');
    out.trim_start().to_owned()
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

#[test]
fn trace_event_pattern_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = write_probe_escript();

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));

    // Sanity on the oracle. If OTP itself does not answer 1 and does not start
    // both slots unconditional, the probe is not measuring what the module
    // comment claims and an equal DREAM answer would prove nothing.
    for expected in [
        "FRESH_SEND={match_spec,true}",
        "FRESH_RECV={match_spec,true}",
        "SEND_FALSE=1",
        "RECV_FALSE=1",
        "AFTER_FALSE_SEND={match_spec,false}",
        "SEND_TRUE=1",
        "RECV_TRUE=1",
        "AFTER_TRUE_SEND={match_spec,true}",
        "SEND_NIL=1",
        "SEND_MS=1",
        "AFTER_MS_SEND={match_spec,[{['_','_'],[],[]}]}",
        "MS_RECV_UNTOUCHED={match_spec,true}",
        "AFTER_OFF_SEND={match_spec,false}",
        "ERR_GLOBAL={error,badarg}",
        "ERR_LOCAL={error,badarg}",
        "ERR_RESTART={error,badarg}",
        "ERR_PAUSE={error,badarg}",
        "LEGACY_FRESH_SEND={match_spec,true}",
        "LEGACY_SEND_FALSE=1",
        "LEGACY_RECV_FALSE=1",
        "LEGACY_RESTORED={match_spec,true}",
        "GATE_OFF=[]",
        "GATE_OFF_AFTER_EXIT=[]",
        "GATE_ON=['receive',send]",
    ] {
        assert!(
            otp.contains(expected),
            "OTP sanity: expected {expected}; got:\n{otp}"
        );
    }

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's send / 'receive' trace pattern diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}

// Event-time controls use the same real escript surface as the original
// readback law, but compare complete identity-free event payloads.
const FILTER_PROBE: &str = r##"
main(["silent_only"]) ->
    io:format("SILENT_DEFAULT=~0p~n", [silent_toggle(default)]),
    S = trace:session_create(silent_control, self(), []),
    io:format("SILENT_NAMED=~0p~n", [silent_toggle(S)]),
    trace:session_destroy(S),
    halt(0);
main(["receive_only"]) ->
    io:format("RECV_FILTER=~0p~n", [filtered('receive')]),
    halt(0);
main(_) ->
    io:format("SESSION_SHAPE=~0p~n", [session_shape()]),
    io:format("SEND_FILTER=~0p~n", [filtered(send)]),
    io:format("RECV_FILTER=~0p~n", [filtered('receive')]),
    halt(0).

session_shape() ->
    S = trace:session_create(shape, self(), []),
    {Handle,{shape,_}} = S,
    Shape = {is_reference(Handle), is_port(Handle),
        lists:prefix("#Ref<",lists:flatten(io_lib:format("~p",[Handle])))},
    trace:session_destroy(S),
    Shape.

filtered(Kind) ->
    Parent = self(),
    {P, Watch} = spawn_monitor(fun() -> worker(Parent) end),
    Head = case Kind of send -> ['_','$1']; 'receive' -> ['_','_','$1'] end,
    1 = erlang:trace_pattern(Kind, [{Head,[{'=:=','$1',hit}],[{message,tagged}]}], []),
    1 = erlang:trace(P, true, [Kind]),
    case Kind of
        send -> P ! send;
        'receive' -> P ! hit, P ! miss, P ! done
    end,
    receive
        {done,P} -> ok;
        {'DOWN',Watch,process,P,Reason} -> error({worker_failed,Reason})
    after 10000 -> error(worker_timeout)
    end,
    Ref = erlang:trace_delivered(P),
    receive {trace_delivered,P,Ref} -> ok after 10000 -> error(trace_timeout) end,
    Events = drain(P, Parent),
    1 = erlang:trace(P, false, [Kind]),
    1 = erlang:trace_pattern(Kind, true, []),
    P ! stop,
    receive {'DOWN',Watch,process,P,normal} -> ok after 5000 -> error(exit_timeout) end,
    Events.

silent_toggle(Session) ->
    Parent = self(),
    {P, Watch} = spawn_monitor(fun() -> worker(Parent) end),
    1 = set_silent_pattern(Session, true),
    1 = set_silent_trace(Session, P, true),
    First = silent_send(P, Watch),
    {flags, FirstFlags} = silent_flags(Session, P),
    1 = set_silent_pattern(Session, false),
    Second = silent_send(P, Watch),
    {flags, SecondFlags} = silent_flags(Session, P),
    1 = set_silent_trace(Session, P, false),
    1 = case Session of
        default -> erlang:trace_pattern(send, true, []);
        _ -> trace:send(Session, true, [])
    end,
    P ! stop,
    receive {'DOWN',Watch,process,P,normal} -> ok after 5000 -> error(exit_timeout) end,
    {lists:member(silent,FirstFlags), First, lists:member(silent,SecondFlags), Second}.

set_silent_pattern(Session, Value) ->
    Spec = [{['_','$1'],[{'=:=','$1',hit}],[{silent,Value},{message,tagged}]}],
    case Session of
        default -> erlang:trace_pattern(send, Spec, []);
        _ -> trace:send(Session, Spec, [])
    end.

set_silent_trace(default, P, Enable) -> erlang:trace(P, Enable, [send]);
set_silent_trace(Session, P, Enable) -> trace:process(Session, P, Enable, [send]).

silent_flags(default, P) -> erlang:trace_info(P, flags);
silent_flags(Session, P) -> trace:info(Session, P, flags).

silent_send(P, Watch) ->
    P ! send,
    receive
        {done,P} -> ok;
        {'DOWN',Watch,process,P,Reason} -> error({worker_failed,Reason})
    after 10000 -> error(worker_timeout)
    end,
    Ref = erlang:trace_delivered(P),
    receive {trace_delivered,P,Ref} -> ok after 10000 -> error(trace_timeout) end,
    drain(P, self()).

worker(Parent) ->
    receive
        send -> Parent ! hit, Parent ! miss, Parent ! {done,self()}, worker(Parent);
        done -> Parent ! {done,self()}, worker(Parent);
        stop -> ok;
        _ -> worker(Parent)
    end.

drain(P, Parent) ->
    receive
        {trace,P,send,Message,Parent,Extra} -> [{send,Message,Extra}|drain(P,Parent)];
        {trace,P,send,Message,Parent} -> [{send,Message}|drain(P,Parent)];
        {trace,P,'receive',Message,Extra} -> [{'receive',Message,Extra}|drain(P,Parent)];
        {trace,P,'receive',Message} -> [{'receive',Message}|drain(P,Parent)]
    after 0 -> []
    end.
"##;

#[test]
fn receive_message_event_narrowing_matches_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n{FILTER_PROBE}");
    let script = executable_tempfile("trace-receive-narrowing", ".escript", source);
    let run_checked = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "receive control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("trace event output is UTF-8")
    };
    let oracle = run_checked(
        Command::new(otp_root.join("bin/escript"))
            .arg(&script)
            .arg("receive_only"),
    );
    assert_eq!(oracle, "RECV_FILTER=[{'receive',hit,tagged}]\n");
    for schedulers in ["1", "2"] {
        let dream = run_checked(
            Command::new(support::dream_bin())
                .arg("escript")
                .arg(&script)
                .arg("receive_only")
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
        );
        assert_eq!(dream, oracle);
    }
}

#[test]
fn trace_message_event_narrowing_matches_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n{FILTER_PROBE}");
    let script = executable_tempfile("trace-message-narrowing", ".escript", source);
    let run_checked = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "event control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("trace event output is UTF-8")
    };
    let oracle = run_checked(Command::new(otp_root.join("bin/escript")).arg(&script));
    assert_eq!(
        oracle,
        "SESSION_SHAPE={true,false,true}\nSEND_FILTER=[{send,hit,tagged}]\nRECV_FILTER=[{'receive',hit,tagged}]\n"
    );
    for schedulers in ["1", "2"] {
        let dream = run_checked(
            Command::new(support::dream_bin())
                .arg("escript")
                .arg(&script)
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
        );
        assert_eq!(dream, oracle);
    }
}

#[test]
fn send_message_silent_actions_match_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n{FILTER_PROBE}");
    let script = executable_tempfile("trace-send-silent", ".escript", source);
    let run_checked = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "receive control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("trace event output is UTF-8")
    };
    let oracle = run_checked(
        Command::new(otp_root.join("bin/escript"))
            .arg(&script)
            .arg("silent_only"),
    );
    assert_eq!(
        oracle,
        "SILENT_DEFAULT={true,[],false,[{send,hit,tagged}]}\nSILENT_NAMED={true,[],false,[{send,hit,tagged}]}\n"
    );
    for schedulers in ["1", "2"] {
        let dream = run_checked(
            Command::new(support::dream_bin())
                .arg("escript")
                .arg(&script)
                .arg("silent_only")
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
        );
        assert_eq!(dream, oracle);
    }
}

/// Runs `module:entry()` from the committed fixture under pinned OTP and
/// DREAM (1 and 2 schedulers) and requires the printed text to equal `expected`.
fn committed_control(module: &str, entry: &str, expected: &str) {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let directory = support::tempdir("trace-committed-control");
    let evaluation = format!("{module}:{entry}(), halt(0).");
    std::fs::write(
        directory.join(format!("{module}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(module),
    )
    .expect("stage committed fixture bytecode");
    let run_checked = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "event control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("trace event output is UTF-8")
    };
    let oracle = run_checked(
        Command::new(otp_root.join("bin/erl"))
            .args(["-noshell", "-pa"])
            .arg(&directory)
            .args(["-eval", &evaluation]),
    );
    assert_eq!(oracle, expected);
    for schedulers in ["1", "2"] {
        let dream = run_checked(
            Command::new(support::dream_bin())
                .arg("erl")
                .args(["-noshell", "-pa"])
                .arg(&directory)
                .args(["-eval", &evaluation])
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
        );
        assert_eq!(dream, oracle);
    }
}

#[test]
fn send_message_process_dump_uses_original_stack() {
    committed_control(
        "trace_events",
        "message_process_dump",
        "PROCESS_DUMP=[{send,hit}]\n",
    );
}

#[test]
fn public_trace_wrappers_preserve_real_keyfind_calls() {
    committed_control(
        "trace_events",
        "trace_wrapper_calls",
        "TRACE_WRAPPER={flags,{call_count,2},[{tracer,[call],{erlang,ensure_tracer_module_loaded,2}}]}\n\
         TRACE_WRAPPER={pattern,{call_count,3},[{meta,[call_count],{erlang,ensure_tracer_module_loaded,2}},{tracer,[call],{erlang,ensure_tracer_module_loaded,2}}]}\n",
    );
}

#[test]
fn send_message_trace_actions_match_pinned_otp() {
    committed_control(
        "trace_events",
        "message_trace_actions",
        r#"TRACE_ACTION={default,enable,true,[{send,hit,{enable,true,true}}]}
TRACE_ACTION={default,enable_for,true,[{send,hit,{enable_for,true,true}}]}
TRACE_ACTION={default,disable,false,[{send,hit,{disable,true,true}}]}
TRACE_ACTION={default,disable_for,false,[{send,hit,{disable_for,true,true}}]}
TRACE_ACTION={default,trace,true,[{send,hit,{trace,false,true}}]}
TRACE_ACTION={default,trace_for,true,[{send,hit,{trace_for,false,true}}]}
TRACE_ACTION={named,enable,true,[{send,hit,{enable,true,true}}]}
TRACE_ACTION={named,enable_for,true,[{send,hit,{enable_for,true,true}}]}
TRACE_ACTION={named,disable,false,[{send,hit,{disable,true,true}}]}
TRACE_ACTION={named,disable_for,false,[{send,hit,{disable_for,true,true}}]}
TRACE_ACTION={named,trace,true,[{send,hit,{trace,false,true}}]}
TRACE_ACTION={named,trace_for,true,[{send,hit,{trace_for,false,true}}]}
"#,
    );
}

#[test]
fn send_message_tracer_actions_match_pinned_otp() {
    committed_control(
        "trace_events",
        "message_trace_tracers",
        "TRACE_TRACER={default,pid,true,[],[{send,hit}]}\n\
TRACE_TRACER={default,module,true,[],[{send,hit}]}\n\
TRACE_TRACER={default,invalid,false,[{send,hit,'EXIT'}],[]}\n\
TRACE_TRACER={named,pid,false,[{send,hit,'EXIT'}],[]}\n\
TRACE_TRACER={named,module,false,[{send,hit,'EXIT'}],[]}\n\
TRACE_TRACER={named,invalid,false,[{send,hit,'EXIT'}],[]}\n",
    );
}

#[test]
fn receive_message_tracer_actions_are_rejected_like_pinned_otp() {
    committed_control(
        "trace_events",
        "receive_trace_tracers",
        "RECEIVE_TRACER={default,pid,badarg}\n\
RECEIVE_TRACER={default,module,badarg}\n\
RECEIVE_TRACER={default,invalid,badarg}\n\
RECEIVE_TRACER={named,pid,badarg}\n\
RECEIVE_TRACER={named,module,badarg}\n\
RECEIVE_TRACER={named,invalid,badarg}\n",
    );
}

const ASSOCIATION_REMOVAL_PROBE: &str = r#"
main(["case_c"]) ->
    Parent = self(),
    Target = spawn(fun Echo() -> receive {ping, From, Tag} -> From ! {pong, Tag}, Echo() end end),
    Worker = spawn(fun() ->
        receive go ->
            Res1 = (Target ! {ping, self(), c1}),
            receive {pong, c1} -> ok after 5000 -> error(pong_c1_timeout) end,
            Res2 = (Target ! {ping, self(), c2}),
            receive {pong, c2} -> ok after 5000 -> error(pong_c2_timeout) end,
            Parent ! {done_c, self(), Res1 =:= {ping, self(), c1}, Res2 =:= {ping, self(), c2}},
            receive stop -> ok end
        end
    end),
    1 = erlang:trace_pattern(send, [{['_', '_'], [], [{disable_trace, send}]}], []),
    1 = erlang:trace(Worker, true, [send]),
    Worker ! go,
    receive {done_c, Worker, true, true} -> ok after 5000 -> error(timeout_c) end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok after 5000 -> error(trace_timeout_c) end,
    {flags, Flags} = erlang:trace_info(Worker, flags),
    Worker ! stop,
    Events = drain_tags(),
    io:format("CASE_C={default,~w,~w}~n", [Flags, Events]),

    %% Also test with a named session
    S = trace:session_create(sess_c, Parent, []),
    WorkerS = spawn(fun() ->
        receive go ->
            Res1s = (Target ! {ping, self(), cs1}),
            receive {pong, cs1} -> ok after 5000 -> error(pong_cs1_timeout) end,
            Res2s = (Target ! {ping, self(), cs2}),
            receive {pong, cs2} -> ok after 5000 -> error(pong_cs2_timeout) end,
            Parent ! {done_cs, self(), Res1s =:= {ping, self(), cs1}, Res2s =:= {ping, self(), cs2}},
            receive stop -> ok end
        end
    end),
    1 = trace:send(S, [{['_', '_'], [], [{disable_trace, send}]}], []),
    1 = trace:process(S, WorkerS, true, [send]),
    WorkerS ! go,
    receive {done_cs, WorkerS, true, true} -> ok after 5000 -> error(timeout_cs) end,
    RefS = erlang:trace_delivered(WorkerS),
    receive {trace_delivered, WorkerS, RefS} -> ok after 5000 -> error(trace_timeout_cs) end,
    {flags, FlagsS} = trace:info(S, WorkerS, flags),
    WorkerS ! stop,
    EventsS = drain_tags(),
    io:format("CASE_C={named,~w,~w}~n", [FlagsS, EventsS]),
    trace:session_destroy(S),
    halt(0);

main(_) ->
    Parent = self(),
    Target = spawn(fun Echo() -> receive {ping, From, Tag} -> From ! {pong, Tag}, Echo() end end),

    %% Default session: Case A (residual flags remain: [send, procs] + {disable_trace, send})
    WorkerA = spawn(fun() ->
        receive go ->
            Target ! {ping, self(), a1},
            receive {pong, a1} -> ok after 5000 -> error(pong_a1_timeout) end,
            Target ! {ping, self(), a2},
            receive {pong, a2} -> ok after 5000 -> error(pong_a2_timeout) end,
            Parent ! {done_a, self()},
            receive stop -> ok end
        end
    end),
    1 = erlang:trace_pattern(send, [{['_', '_'], [], [{disable_trace, send}]}], []),
    1 = erlang:trace(WorkerA, true, [send, procs]),
    WorkerA ! go,
    receive {done_a, WorkerA} -> ok after 5000 -> error(timeout_a) end,
    RefA = erlang:trace_delivered(WorkerA),
    receive {trace_delivered, WorkerA, RefA} -> ok after 5000 -> error(trace_timeout_a) end,
    {flags, FlagsA} = erlang:trace_info(WorkerA, flags),
    EventsA = drain_tags(),
    MRefA = monitor(process, WorkerA),
    WorkerA ! stop,
    receive {'DOWN', MRefA, process, WorkerA, _} -> ok end,
    drain_tags(),
    io:format("CASE_A={default,~w,~w,~w}~n", [lists:member(send, FlagsA), lists:member(procs, FlagsA), EventsA]),

    %% Default session: Case B (association removed + {message, false})
    WorkerB = spawn(fun() ->
        receive go ->
            Target ! {ping, self(), b1},
            receive {pong, b1} -> ok after 5000 -> error(pong_b1_timeout) end,
            Target ! {ping, self(), b2},
            receive {pong, b2} -> ok after 5000 -> error(pong_b2_timeout) end,
            Parent ! {done_b, self()},
            receive stop -> ok end
        end
    end),
    1 = erlang:trace_pattern(send, [{['_', '_'], [], [{message, false}, {disable_trace, send}]}], []),
    1 = erlang:trace(WorkerB, true, [send]),
    WorkerB ! go,
    receive {done_b, WorkerB} -> ok after 5000 -> error(timeout_b) end,
    RefB = erlang:trace_delivered(WorkerB),
    receive {trace_delivered, WorkerB, RefB} -> ok after 5000 -> error(trace_timeout_b) end,
    {flags, FlagsB} = erlang:trace_info(WorkerB, flags),
    EventsB = drain_tags(),
    MRefB = monitor(process, WorkerB),
    WorkerB ! stop,
    receive {'DOWN', MRefB, process, WorkerB, _} -> ok end,
    drain_tags(),
    io:format("CASE_B={default,~w,~w}~n", [FlagsB, EventsB]),

    %% Named session: Case A (residual flags remain: [send, procs] + {disable_trace, send})
    S = trace:session_create(sess_ab, Parent, []),
    WorkerNA = spawn(fun() ->
        receive go ->
            Target ! {ping, self(), na1},
            receive {pong, na1} -> ok after 5000 -> error(pong_na1_timeout) end,
            Target ! {ping, self(), na2},
            receive {pong, na2} -> ok after 5000 -> error(pong_na2_timeout) end,
            Parent ! {done_na, self()},
            receive stop -> ok end
        end
    end),
    1 = trace:send(S, [{['_', '_'], [], [{disable_trace, send}]}], []),
    1 = trace:process(S, WorkerNA, true, [send, procs]),
    WorkerNA ! go,
    receive {done_na, WorkerNA} -> ok after 5000 -> error(timeout_na) end,
    RefNA = erlang:trace_delivered(WorkerNA),
    receive {trace_delivered, WorkerNA, RefNA} -> ok after 5000 -> error(trace_timeout_na) end,
    {flags, FlagsNA} = trace:info(S, WorkerNA, flags),
    EventsNA = drain_tags(),
    MRefNA = monitor(process, WorkerNA),
    WorkerNA ! stop,
    receive {'DOWN', MRefNA, process, WorkerNA, _} -> ok end,
    drain_tags(),
    io:format("CASE_A={named,~w,~w,~w}~n", [lists:member(send, FlagsNA), lists:member(procs, FlagsNA), EventsNA]),

    %% Named session: Case B (association removed + {message, false})
    WorkerNB = spawn(fun() ->
        receive go ->
            Target ! {ping, self(), nb1},
            receive {pong, nb1} -> ok after 5000 -> error(pong_nb1_timeout) end,
            Target ! {ping, self(), nb2},
            receive {pong, nb2} -> ok after 5000 -> error(pong_nb2_timeout) end,
            Parent ! {done_nb, self()},
            receive stop -> ok end
        end
    end),
    1 = trace:send(S, [{['_', '_'], [], [{message, false}, {disable_trace, send}]}], []),
    1 = trace:process(S, WorkerNB, true, [send]),
    WorkerNB ! go,
    receive {done_nb, WorkerNB} -> ok after 5000 -> error(timeout_nb) end,
    RefNB = erlang:trace_delivered(WorkerNB),
    receive {trace_delivered, WorkerNB, RefNB} -> ok after 5000 -> error(trace_timeout_nb) end,
    {flags, FlagsNB} = trace:info(S, WorkerNB, flags),
    EventsNB = drain_tags(),
    MRefNB = monitor(process, WorkerNB),
    WorkerNB ! stop,
    receive {'DOWN', MRefNB, process, WorkerNB, _} -> ok end,
    drain_tags(),
    io:format("CASE_B={named,~w,~w}~n", [FlagsNB, EventsNB]),
    trace:session_destroy(S),

    halt(0).

drain_tags() ->
    receive
        T when is_tuple(T), element(1, T) =:= trace ->
            [element(3, T) | drain_tags()]
    after 0 ->
        []
    end.
"#;

#[test]
fn send_message_match_spec_association_removal_cases_a_and_b() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n{ASSOCIATION_REMOVAL_PROBE}");
    let script = executable_tempfile("trace-send-removal", ".escript", source);
    let run_checked = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "association removal control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        probe_lines(&String::from_utf8_lossy(&output.stdout))
    };
    let oracle = run_checked(Command::new(otp_root.join("bin/escript")).arg(&script));
    assert_eq!(
        oracle,
        "CASE_A={default,false,true,[send]}\nCASE_B={default,[],[]}\nCASE_A={named,false,true,[send]}\nCASE_B={named,[],[]}\n"
    );
    for schedulers in ["1", "2"] {
        let dream = run_checked(
            Command::new(support::dream_bin())
                .arg("escript")
                .arg(&script)
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
        );
        assert_eq!(dream, oracle);
    }
}

#[test]
fn send_message_match_spec_association_removal_case_c_divergence() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n{ASSOCIATION_REMOVAL_PROBE}");
    let script = executable_tempfile("trace-send-removal-c", ".escript", source);

    // Case C: When the match specification disables the last trace flag without {message, false},
    // OTP 29.0.5 crashes with SIGSEGV in erl_trace.c:3330 (use-after-free).
    let mut otp_probe = Command::new(otp_root.join("bin/escript"));
    otp_probe.arg(&script).arg("case_c");
    let otp_output = support::run_bounded(otp_probe, Duration::from_secs(30));
    assert!(
        !otp_output.status.success(),
        "OTP 29.0.5 must crash with SIGSEGV on Case C; got success: {:?}",
        otp_output.status
    );

    // DREAM drops emission cleanly and completes send operations without error.
    let expected = "CASE_C={default,[],[]}\nCASE_C={named,[],[]}\n";
    for schedulers in ["1", "2"] {
        let output = support::output_bounded(
            Command::new(support::dream_bin())
                .arg("escript")
                .arg(&script)
                .arg("case_c")
                .env("DREAMVM_OTP_ROOT", &otp_root)
                .env("DREAMVM_SCHEDULERS", schedulers)
                .env("RUST_LOG", "off"),
            Duration::from_secs(30),
        );
        assert!(
            output.status.success(),
            "DREAM Case C control failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let dream = probe_lines(&String::from_utf8_lossy(&output.stdout));
        assert_eq!(dream, expected);
    }
}

#[test]
fn trace_probes_restore_the_callers_legacy_send_pattern() {
    committed_control(
        "trace_events",
        "send_pattern_restored",
        "PROCESS_DUMP=[{send,hit}]\n\
TRACE_TRACER={default,pid,true,[],[{send,hit}]}\n\
SEND_PATTERN={match_spec,false}\n",
    );
}

#[test]
fn a_failed_port_probe_setup_leaves_no_port_behind() {
    committed_control(
        "trace_port_lifecycle",
        "read_probe_setup_failure",
        "PORT_SETUP={{error,badarg},0}\n",
    );
}

#[test]
fn a_parent_that_never_starts_is_retired_at_the_readiness_deadline() {
    committed_control(
        "typed_stop_contract",
        "parent_start_timeout",
        "{parent_start_timeout,undefined}",
    );
}
