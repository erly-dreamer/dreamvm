//! Differential: `trace:session_info/1`, `erts_internal:trace_info(any, What,
//! session)`, DREAM vs pinned OTP 29. It lists the sessions that trace a
//! process (this one or another), a port, or a function (its local
//! breakpoints, then its `global` one), or that have an event class on:
//! `all`, `send`, `'receive'`, `new_processes`, `new_ports` and `on_load`.
//! Lists read oldest session first and the legacy session last. A missing
//! function is `undefined`, a dead process `undefined`, an unknown atom or
//! other term a `badopt`, and any key but `session` a plain `badarg`. The
//! probe prints session names, as weak ids are the VMs' own counters, and
//! keeps every handle referenced, as OTP destroys a session whose handle is
//! collected.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_session_info_probe).
-export([main/0, f/0, g/0]).
f() -> ok.
g() -> ok.
line(L, V) -> io:format("~s -> ~0p~n", [L, V]).
names(L) when is_list(L) -> lists:sort([N || {N, _} <- L]);
names(X) -> X.
t(F) -> try names(F()) catch C:R:S -> [{M, Fn, A, Info} | _] = S, {C, R, {M, Fn, if is_list(A) -> length(A); true -> A end}, proplists:get_value(error_info, Info)} end.
main() ->
    Me = self(),
    W = spawn(fun() -> receive stop -> ok end end),
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    S1 = trace:session_create(one, self(), []),
    S2 = trace:session_create(two, self(), []),
    line("all", t(fun() -> trace:session_info(all) end)),
    1 = trace:process(S1, W, true, [send]),
    1 = trace:process(S2, W, true, [send]),
    1 = erlang:trace(W, true, ['receive']),
    1 = trace:process(S2, self(), true, [procs]),
    line("worker", t(fun() -> trace:session_info(W) end)),
    line("self", t(fun() -> trace:session_info(Me) end)),
    1 = trace:port(S1, Port, true, [send]),
    line("port", t(fun() -> trace:session_info(Port) end)),
    1 = trace:function(S2, {?MODULE, f, 0}, true, [local]),
    1 = trace:function(S1, {?MODULE, f, 0}, true, [global]),
    1 = erlang:trace_pattern({?MODULE, f, 0}, true, [call_count]),
    line("func_f", t(fun() -> trace:session_info({?MODULE, f, 0}) end)),
    line("func_g", t(fun() -> trace:session_info({?MODULE, g, 0}) end)),
    line("func_missing", t(fun() -> trace:session_info({?MODULE, nope, 0}) end)),
    trace:send(S1, false, []),
    line("send", t(fun() -> trace:session_info(send) end)),
    line("receive", t(fun() -> trace:session_info('receive') end)),
    1 = trace:recv(S2, false, []),
    line("receive_after", t(fun() -> trace:session_info('receive') end)),
    trace:process(S2, new_processes, true, [send]),
    line("new_processes", t(fun() -> trace:session_info(new_processes) end)),
    line("new_ports", t(fun() -> trace:session_info(new_ports) end)),
    trace:function(S1, on_load, true, []),
    line("on_load", t(fun() -> trace:session_info(on_load) end)),
    line("bad_atom", t(fun() -> trace:session_info(bogus) end)),
    line("bad_term", t(fun() -> trace:session_info(1.5) end)),
    line("bad_key_pid", t(fun() -> erts_internal:trace_info(any, W, flags) end)),
    line("bad_key_atom", t(fun() -> erts_internal:trace_info(any, send, flags) end)),
    exit(W, kill), timer:sleep(20),
    line("dead_pid", t(fun() -> trace:session_info(W) end)),
    trace:session_destroy(S1),
    line("after_destroy", t(fun() -> trace:session_info(all) end)),
    true = trace:session_destroy(S2),
    halt(0).
"#;

#[test]
fn session_info_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-session-info");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_session_info_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "trace session info",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_session_info_probe:main().",
        &[],
        19,
    );
}
