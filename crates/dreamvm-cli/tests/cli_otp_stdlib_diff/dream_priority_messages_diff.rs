//! Differential for OTP 28+ priority message reception, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! Since OTP 28.0 a process can enable *priority message reception* by creating
//! a *priority alias* (`erlang:alias([priority])`). A signal is accepted as a
//! priority message only when BOTH the priority alias is used as the
//! destination AND the `priority` option is passed to `erlang:send/3`. An
//! accepted priority message is inserted after the last priority message
//! already in the queue -- i.e. ahead of every ordinary message -- so a later
//! priority send jumps in front of ordinary messages already queued. Priority
//! messages preserve order among themselves, ordinary messages preserve order
//! among themselves, and neither the priority alias alone nor the `priority`
//! option alone is enough to promote a message. See the "Enabling Priority
//! Message Reception" section of the Erlang reference manual (processes).
//!
//! This probe pins down two behaviours whose ordering must match BEAM exactly:
//!
//! - **priority jumps the queue**: with `o1, o2` (ordinary) already queued, a
//!   `priority` send of `p1` lands ahead of them; a later `o3` (ordinary) and
//!   `p2` (priority) slot into `[p1, p2, o1, o2, o3]` -- priorities first in
//!   send order, then ordinaries in send order.
//! - **both the alias and the option are required**: a send *to the priority
//!   alias but without the `priority` option* (the `!` operator) is ordinary,
//!   and a send *with the `priority` option* is only promoted because it also
//!   targets the alias. `[x3, x1, x2]` proves it: `x3` (priority) leads, then
//!   the two ordinaries `x1`, `x2` in send order.
//!
//! The probe drains the mailbox into a list and asserts the resulting *order*,
//! never a wall-clock duration.
//!
//! A second probe covers the other priority sources: `link/2` and `monitor/3` with
//! `priority`, exit signals sent to a priority alias with `exit_signal/3`,
//! `process_info(Pid, priority_messages)` for self and another process, and
//! option validation (`cause => badopt`).
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Two priority-ordering cases run sequentially in one process. `drain/0`
/// folds the whole mailbox into a list so the resulting queue order is
/// asserted positionally. `flush/0` resets the mailbox between cases.
const PRIORITY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% Priority sends jump ahead of ordinary messages already queued.
    flush(),
    PA = alias([priority]),
    erlang:send(Self, {m, o1}),
    erlang:send(Self, {m, o2}),
    erlang:send(PA, {m, p1}, [priority]),
    erlang:send(Self, {m, o3}),
    erlang:send(PA, {m, p2}, [priority]),
    io:format("prio_order|~p~n", [drain()]),

    %% Both the priority alias AND the priority option are required: a bare
    %% `!' to the alias is ordinary; only the [priority] send is promoted.
    flush(),
    PA2 = alias([priority]),
    erlang:send(Self, {m, x1}),
    erlang:send(PA2, {m, x2}),
    erlang:send(PA2, {m, x3}, [priority]),
    io:format("prio_alias_needs_opt|~p~n", [drain()]),
    halt(0).

drain() -> drain([]).
drain(Acc) ->
    receive {m, X} -> drain([X | Acc]) after 100 -> lists:reverse(Acc) end.
flush() -> receive _ -> flush() after 0 -> ok end.
"#;

/// OTP 28+ priority message reception -- a priority-alias + `priority`-option
/// send jumping ahead of ordinary messages, and the requirement that both the
/// alias and the option be present -- must match the pinned OTP on queue order.
#[test]
fn priority_messages_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("priority-messages", ".escript", PRIORITY_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the priority battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "prio_order|[p1,p2,o1,o2,o3]",
            "prio_alias_needs_opt|[x3,x1,x2]",
        ],
        "sanity: pinned OTP priority-message baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM priority-message queue ordering diverged from the pinned OTP",
    );
}

/// Priority links, monitors and alias exit signals, with the `priority_messages`
/// flag that follows them. Each case prints one `tag|term` line.
const PRIORITY_SOURCES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    process_flag(trap_exit, true),
    p("flag_initial", fun() -> pm() end),

    %% link/2 priority: the linked process's EXIT jumps the queue.
    p("link_prio_exit", fun() ->
        {Pid, Ref} = spawn_opt(fun() -> receive go -> exit(boom) end end, [monitor]),
        true = link(Pid, [priority]),
        F1 = pm(),
        self() ! ordinary,
        Pid ! go,
        receive {'DOWN', Ref, process, Pid, boom} -> ok end,
        timer:sleep(50),
        {F1, pm(), drain()}
    end),
    %% link/1 after link/2 resets the priority.
    p("link_reset", fun() ->
        {Pid, Ref} = spawn_opt(fun() -> receive go -> exit(boom) end end, [monitor]),
        true = link(Pid, [priority]),
        true = link(Pid),
        F1 = pm(),
        self() ! ordinary,
        Pid ! go,
        receive {'DOWN', Ref, process, Pid, boom} -> ok end,
        timer:sleep(50),
        {F1, drain()}
    end),
    %% unlink clears the flag.
    p("unlink_clears", fun() ->
        Pid = spawn(fun() -> receive stop -> ok end end),
        true = link(Pid, [priority]),
        F1 = pm(),
        true = unlink(Pid),
        Pid ! stop,
        {F1, pm()}
    end),
    %% monitor priority.
    p("monitor_prio", fun() ->
        {Pid, _} = spawn_opt(fun() -> receive go -> ok end end, [monitor]),
        Ref = monitor(process, Pid, [priority]),
        F1 = pm(),
        flush(),
        self() ! ordinary,
        Pid ! go,
        timer:sleep(100),
        F2 = pm(),
        {F1, F2, [element(1, M) || M <- drain_all(), is_tuple(M)], is_reference(Ref)}
    end),
    p("monitor_prio_demonitor", fun() ->
        Pid = spawn(fun() -> receive stop -> ok end end),
        Ref = monitor(process, Pid, [priority]),
        F1 = pm(),
        true = demonitor(Ref),
        Pid ! stop,
        {F1, pm()}
    end),
    p("monitor_prio_dead", fun() ->
        Pid = spawn(fun() -> ok end),
        timer:sleep(50),
        flush(),
        self() ! ordinary,
        Ref = monitor(process, Pid, [priority]),
        timer:sleep(50),
        {_, Msgs} = process_info(self(), messages),
        {is_reference(Ref), [case M of {'DOWN',_,_,_,_} -> down; _ -> M end || M <- Msgs], pm()}
    end),
    %% exit signal to a priority alias with the priority option.
    p("exit_alias_prio", fun() ->
        flush(),
        A = alias([priority]),
        self() ! ordinary,
        true = exit_signal(A, why, [priority]),
        timer:sleep(50),
        R = {pm(), drain()},
        unalias(A),
        R
    end),
    p("exit_alias_noopt", fun() ->
        flush(),
        A = alias([priority]),
        self() ! ordinary,
        true = exit_signal(A, why),
        timer:sleep(50),
        R = drain(),
        unalias(A),
        R
    end),
    p("exit_alias_plain_alias", fun() ->
        flush(),
        A = alias(),
        self() ! ordinary,
        true = exit_signal(A, why, [priority]),
        timer:sleep(50),
        drain()
    end),
    p("exit_alias_inactive", fun() ->
        flush(),
        A = alias(),
        true = unalias(A),
        true = exit_signal(A, why),
        timer:sleep(50),
        drain()
    end),
    p("exit_pid_prio", fun() ->
        flush(),
        _ = alias([priority]),
        self() ! ordinary,
        true = exit(self(), why2, [priority]),
        timer:sleep(50),
        drain()
    end),
    p("exit_signal_self_normal", fun() ->
        flush(),
        process_flag(trap_exit, false),
        R = try exit_signal(self(), normal) catch C:E -> {C,E} end,
        process_flag(trap_exit, true),
        R
    end),
    p("alias_flag", fun() ->
        flush(),
        A = alias([priority]),
        F1 = pm(),
        true = unalias(A),
        {F1, pm()}
    end),
    p("process_info_other", fun() ->
        Me = self(),
        Pid = spawn(fun() -> A = alias([priority]), Me ! {a, A, process_info(self(), priority_messages)}, receive stop -> ok end end),
        receive {a, _, Own} -> ok end,
        timer:sleep(20),
        {Own, process_info(Pid, priority_messages), process_info(Pid, [priority_messages])}
    end),
    p("badopt", fun() ->
        [bad(fun() -> link(self(), O) end) || O <- [[unknown], priority, [priority|x]]]
        ++ [bad(fun() -> exit(self(), why, O) end) || O <- [[unknown]]]
        ++ [bad(fun() -> exit_signal(self(), why, O) end) || O <- [[unknown], priority]]
    end),
    halt(0).

bad(F) -> try F() catch error:badarg:S -> case hd(S) of {erlang,_,_,I} -> maps:get(cause, proplists:get_value(error_info, I, #{}), none); _ -> nofr end end.
pm() -> {priority_messages, B} = process_info(self(), priority_messages), B.
p(Tag, F) -> R = try F() catch C:E -> {C, E} end, io:format("~s|~0p~n", [Tag, R]).
flush() -> receive _ -> flush() after 0 -> ok end.
drain() -> [simp(M) || M <- drain_all()].
simp({'EXIT', P, R}) when is_pid(P) -> {'EXIT', pid, R};
simp({'DOWN', _, process, _, R}) -> {'DOWN', R};
simp(M) -> M.
drain_all() -> receive M -> [M | drain_all()] after 0 -> [] end.
"#;

/// `link/2`, `monitor/3` and `exit_signal/3` with `priority`, and
/// `process_info(_, priority_messages)`, must match the pinned OTP.
#[test]
fn priority_links_monitors_and_exit_signals_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script =
        support::executable_tempfile("priority-sources", ".escript", PRIORITY_SOURCES_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert!(
        otp.iter()
            .any(|l| l == "link_prio_exit|{true,false,[{'EXIT',pid,boom},ordinary]}"),
        "sanity: pinned OTP priority-link baseline changed:\n{otp:#?}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM priority link/monitor/exit-signal behavior diverged from the pinned OTP",
    );
}
