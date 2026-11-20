//! Differential: port tracing, DREAM vs pinned OTP 29.
//!
//! `trace_port_lifecycle:run/0` (a committed `.beam` fixture) checks the future
//! Port trace default, inherited flags and tracer, the original `open` and
//! `closed` events, raw control `send` bytes and disabling. The probe adds an
//! explicit `erlang:trace(Port, true, [ports])` session with link and unlink
//! events, `new_ports` inheritance, switching it off, and a bad flag. Port
//! and pid identities are reduced to shapes so the two runtimes compare term
//! for term. The `tcp_inet` driver performs no socket traffic.
//!
//! KNOWN-RED, two divergences on the core runtime:
//!
//! - `erlang:open_port({spawn, "tcp_inet"}, ..)` runs `tcp_inet` as an OS
//!   command (`/bin/sh: tcp_inet: command not found`) instead of opening
//!   OTP's driver of that name. Owner: `dreamvm-port` / `dreamvm-host-runtime`.
//! - `erlang:trace/3` on a Port or on `new_ports` and `erlang:trace_info/2`
//!   for `new_ports` or a Port raise `badarg`, so no port trace event is ever
//!   delivered. Owner: the trace operations in `dreamvm-core-exec`.
//!
//! Remove the `ignore` when both are fixed.

mod support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_port_trace_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

%% Replace runtime identities with stable shapes so the two runtimes compare.
shape(Me, Port, T) when is_tuple(T) ->
    list_to_tuple([shape(Me, Port, E) || E <- tuple_to_list(T)]);
shape(Me, _Port, Me) -> tracer;
shape(_Me, Port, Port) -> port;
shape(_Me, _Port, X) when is_pid(X) -> pid;
shape(_Me, _Port, X) when is_port(X) -> other_port;
shape(_Me, _Port, X) when is_reference(X) -> ref;
shape(_Me, _Port, X) -> X.

drain(Me, Port, Acc) ->
    receive
        {trace, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc]);
        {trace, _, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc]);
        {trace, _, _, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc])
    after 200 -> lists:reverse(Acc)
    end.

main() ->
    Me = self(),
    line("lifecycle", trace_port_lifecycle:run()),
    %% Trace a port explicitly: open/closed plus link and unlink events.
    P1 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("trace_one", erlang:trace(P1, true, [ports, {tracer, Me}])),
    line("flags_one", erlang:trace_info(P1, flags)),
    true = link(P1),
    true = unlink(P1),
    true = erlang:port_close(P1),
    line("events_one", drain(Me, P1, [])),
    %% `new_ports` tracing is inherited by ports opened afterwards.
    line("new_ports", erlang:trace(new_ports, true, [ports, {tracer, Me}])),
    line("new_ports_flags", erlang:trace_info(new_ports, flags)),
    P2 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("inherited_flags", erlang:trace_info(P2, flags)),
    true = erlang:port_close(P2),
    line("events_new", drain(Me, P2, [])),
    line("new_ports_off", erlang:trace(new_ports, false, [ports])),
    P3 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("flags_after_off", erlang:trace_info(P3, flags)),
    true = erlang:port_close(P3),
    line("events_after_off", drain(Me, P3, [])),
    %% `all_ports` trace-flag matching and a bad flag.
    line("bad_flag", try erlang:trace(P3, true, [no_such_flag]) catch C:R -> {C, R} end),
    halt(0).
"#;

#[test]
#[ignore = "KNOWN-RED: spawn driver names (tcp_inet) and port tracing (erlang:trace on ports/new_ports) are not implemented on the core runtime"]
fn port_tracer_lifecycle_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("port-trace-lifecycle");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_port_trace_probe", PROBE_SRC)],
    );
    std::fs::write(
        code_dir.join("trace_port_lifecycle.beam"),
        dreamvm_test_fixtures::fixture_bytes("trace_port_lifecycle"),
    )
    .expect("stage fixture");
    support::assert_erl_eval_matches_otp(
        "port tracer lifecycle",
        &otp_root,
        &code_dir,
        &[],
        "dream_port_trace_probe:main().",
        &[],
        12,
    );
}
