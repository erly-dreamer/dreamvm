//! Differential: the `scheduler_id` trace flag, DREAM vs pinned OTP 29. A
//! traced process's messages carry the scheduler that made them after any
//! match-spec result and before the timestamp, the order `erl_tracer`'s
//! `trace/5` builds, and a port's events carry the scheduler of the process
//! that ran the port signal. The probe prints each message's shape and checks
//! the id against the tracee's own `erlang:system_info(scheduler_id)`, since
//! the two VMs place processes on different schedulers. `trace_info/2` reads
//! the flag back, and opening a port is a `procs` `link` event.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_scheduler_id_probe).
-export([main/0, f/0]).
f() -> ok.
line(L, V) -> io:format("~s -> ~0p~n", [L, V]).
shape(Msg, Sched) ->
    L = tuple_to_list(Msg),
    [Head, _Who, Tag | Rest] = L,
    {Head, Tag, length(Rest), [case X of Sched -> sched; _ when is_integer(X) -> int; {_, _} -> pair; _ -> other end || X <- Rest]}.
collect(Acc) -> receive M when element(1, M) =:= trace; element(1, M) =:= trace_ts -> collect([M | Acc]) after 300 -> lists:reverse(Acc) end.
main() ->
    Me = self(),
    P = spawn(fun() ->
                  receive go -> ok end,
                  Me ! {sched, erlang:system_info(scheduler_id)},
                  ?MODULE:f(),
                  Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
                  Me ! {port, Port},
                  true = port_command(Port, <<"x">>),
                  receive {Port, {data, _}} -> ok end,
                  erlang:garbage_collect(),
                  Me ! done,
                  receive stop -> ok end
              end),
    1 = erlang:trace(P, true, [send, call, procs, garbage_collection, scheduler_id, strict_monotonic_timestamp]),
    line("flags", erlang:trace_info(P, flags)),
    erlang:trace_pattern({?MODULE, f, 0}, [{'_', [], [{message, hello}, {return_trace}]}], [local]),
    P ! go,
    Sched = receive {sched, S} -> S end,
    Port = receive {port, Pt} -> Pt end,
    1 = erlang:trace(Port, true, ['receive', scheduler_id]),
    receive done -> ok end,
    MRef = erlang:monitor(process, P),
    P ! stop,
    %% The exit event and the DOWN both come from P, so the DOWN follows it.
    receive {'DOWN', MRef, process, P, _} -> ok end,
    Msgs = collect([]),
    [line(atom_to_list(element(3, M)), shape(M, Sched)) || M <- Msgs, element(2, M) =:= P],
    line("port_flags", erlang:trace_info(Port, flags)),
    MySched = erlang:system_info(scheduler_id),
    Q = open_port({spawn_executable, "/bin/cat"}, [binary]),
    1 = erlang:trace(Q, true, ['receive', scheduler_id]),
    line("traced_port_flags", erlang:trace_info(Q, flags)),
    true = port_command(Q, <<"y">>),
    receive {Q, {data, _}} -> ok end,
    [line("port_" ++ atom_to_list(element(3, M)), shape(M, MySched)) || M <- collect([]), element(2, M) =:= Q],
    port_close(Q),
    halt(0).
"#;

#[test]
fn scheduler_id_trace_flag_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-scheduler-id");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_scheduler_id_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "scheduler_id trace flag",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_scheduler_id_probe:main().",
        &[],
        12,
    );
}
