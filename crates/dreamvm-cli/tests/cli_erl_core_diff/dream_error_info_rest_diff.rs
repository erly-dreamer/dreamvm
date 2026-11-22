//! Differential: the order of argument checks and their `error_info` for
//! `monitor/2,3`, `spawn_opt/2`, `trace_info/2` on `new`, `new_processes` and
//! `on_load`, `spawn_request/2` priorities, `hibernate/3` and every
//! `system_flag/2` value error, DREAM vs pinned OTP 29. Each case prints the
//! class, reason, raising frame, `error_info` and the `erl_erts_errors`
//! explanation, so a cause or frame that differs shows on its own line.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_error_info_rest).
-export([main/0]).

%% The error_info of BIFs whose checks run in OTP's order: `monitor_3` parses
%% the options before the type (`bif.c`), `spawn_opt/2` takes a fun before
%% options (`erlang.erl`), `trace_info_on_load` and `trace_info_pid` answer
%% `on_load` and `new`, and each `system_flag/2` value error.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

probe(F) ->
    try F() of V -> {ok, V}
    catch C:R:S ->
        [{M, Fn, A, Info} | _] = S,
        Arity = if is_list(A) -> length(A); true -> A end,
        Formatted = try erl_erts_errors:format_error(R, S) catch _:_ -> no_format end,
        {C, R, {M, Fn, Arity}, proplists:get_value(error_info, Info), Formatted}
    end.

main() ->
    %% The deprecated system flags log a warning; keep the output to results.
    ok = logger:set_primary_config(level, error),
    %% monitor/3: options are parsed before the type is checked.
    line("monitor_bad_type_bad_opts", probe(fun() -> erlang:monitor(bad, self(), [bad_opt]) end)),
    line("monitor_bad_type_good_opts", probe(fun() -> erlang:monitor(bad, self(), []) end)),
    line("monitor_bad_opts_list", probe(fun() -> erlang:monitor(process, self(), not_a_list) end)),
    line("monitor_alias_bad", probe(fun() -> erlang:monitor(process, self(), [{alias, bad}]) end)),
    %% monitor(time_offset, ...)
    line("monitor_time_offset", probe(fun() -> R = erlang:monitor(time_offset, clock_service), is_reference(R) end)),
    line("monitor_time_offset_bad", probe(fun() -> erlang:monitor(time_offset, bad) end)),
    line("monitor_time_offset_opts", probe(fun() -> R = erlang:monitor(time_offset, clock_service, []), is_reference(R) end)),
    %% spawn_opt/2: the fun is checked before the options.
    line("spawn_opt_bad_fun_bad_opts", probe(fun() -> erlang:spawn_opt(not_fun, [bad_opt]) end)),
    line("spawn_opt_bad_fun", probe(fun() -> erlang:spawn_opt(not_fun, []) end)),
    line("spawn_opt_bad_opts", probe(fun() -> erlang:spawn_opt(fun() -> ok end, [bad_opt]) end)),
    %% trace_info(new | on_load, Item)
    [line(io_lib:format("trace_info_~p_~p", [S, I]), probe(fun() -> erlang:trace_info(S, I) end))
     || S <- [new, on_load, new_processes, new_ports], I <- [flags, tracer, traced, bad_item]],
    %% spawn_request priority low
    line("spawn_request_low", probe(fun() ->
        R = erlang:spawn_request(fun() -> ok end, [{priority, low}, monitor]),
        receive {spawn_reply, R, ok, P} -> receive {'DOWN', R, process, P, Why} -> Why end end end)),
    %% hibernate system_limit
    line("hibernate_badarg", probe(fun() -> erlang:hibernate(lists, reverse, not_a_list) end)),
    line("hibernate_bad_module", probe(fun() -> erlang:hibernate("m", f, []) end)),
    line("hibernate_limit", probe(fun() -> erlang:hibernate(lists, reverse, lists:seq(1, 300)) end)),
    %% system_flag value causes
    [line(io_lib:format("system_flag_~p", [Flag]), probe(fun() -> erlang:system_flag(Flag, bad_value) end))
     || Flag <- [backtrace_depth, fullsweep_after, min_heap_size, min_bin_vheap_size,
                 max_heap_size, multi_scheduling, schedulers_online, trace_control_word,
                 scheduler_wall_time, microstate_accounting, cpu_topology, dirty_cpu_schedulers_online,
                 erts_alloc, system_logger, outstanding_system_requests_limit, time_offset,
                 scheduler_bind_type, sequential_tracer, no_such_flag]],
    line("trace_control_word", [erlang:system_flag(trace_control_word, 5),
                                 erlang:system_info(trace_control_word),
                                 erlang:system_flag(trace_control_word, 0),
                                 probe(fun() -> erlang:system_flag(trace_control_word, -1) end)]),
    halt(0).
"#;

#[test]
fn error_info_check_order_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("error-info-rest");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_error_info_rest", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "error_info check order",
        &otp_root,
        &code_dir,
        &[],
        "dream_error_info_rest:main().",
        &[],
        40,
    );
}
