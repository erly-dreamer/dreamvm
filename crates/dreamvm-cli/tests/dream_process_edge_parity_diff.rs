//! Focused OTP differential for monitor flushing, PID locality, registration
//! liveness, default process information, local spawn monitoring, and
//! timer-access option validation.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

has_monitor_message(Ref, [{_, R, _, _, _} | _]) when R =:= Ref -> true;
has_monitor_message(Ref, [_ | Rest]) -> has_monitor_message(Ref, Rest);
has_monitor_message(_, []) -> false.

wait_monitor_message(_, 0) -> timeout;
wait_monitor_message(Ref, Left) ->
    {messages, Messages} = process_info(self(), messages),
    case has_monitor_message(Ref, Messages) of
        true -> queued;
        false -> timer:sleep(1), wait_monitor_message(Ref, Left - 1)
    end.

main(_) ->
    io:format("process_iterator_initial|~p~n", [erlang:processes_iterator()]),

    Target1 = spawn(fun() -> receive stop -> ok end end),
    Ref1 = monitor(process, Target1, [{tag, custom_down}]),
    exit(Target1, kill),
    queued = wait_monitor_message(Ref1, 2000),
    true = demonitor(Ref1, [flush]),
    Flush = receive {_, Ref1, _, _, _} -> left_behind after 0 -> flushed end,
    io:format("custom_tag_flush|~p~n", [Flush]),

    Target2 = spawn(fun() -> receive after infinity -> ok end end),
    exit(Target2, kill),
    false = is_process_alive(Target2),
    Register = try register(observed_dead_name, Target2) of
        true -> unregister(observed_dead_name), unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("register_observed_dead|~p~n", [Register]),

    %% NEW_PID_EXT with this node's atom and another creation is an old local
    %% incarnation. A different node atom names a genuinely remote PID.
    <<131, 88, 119, NodeLen:8, Node:NodeLen/binary,
      Id:32, Serial:32, Creation:32>> = term_to_binary(self()),
    Stale = binary_to_term(<<131, 88, 119, NodeLen:8, Node/binary,
                             Id:32, Serial:32, (Creation bxor 1):32>>),
    RemoteNode = <<"other@nowhere">>,
    Remote = binary_to_term(<<131, 88, 119, (byte_size(RemoteNode)):8,
                              RemoteNode/binary, Id:32, Serial:32, Creation:32>>),
    Alive = fun(Pid) ->
        try is_process_alive(Pid) of Value -> Value
        catch error:badarg -> badarg end
    end,
    io:format("pid_locality|~p~n",
              [{node(Stale) =:= node(), Alive(Stale),
                node(Remote) =/= node(), Alive(Remote)}]),

    Abandon = fun(Request) ->
        try spawn_request_abandon(Request)
        catch error:badarg -> badarg end
    end,
    io:format("spawn_request_abandon_unknown|~p~n",
              [{Abandon(make_ref()), Abandon(not_a_reference)}]),

    DefaultInfo = process_info(self()),
    DefaultKeys = [Key || {Key, _} <- DefaultInfo],
    false = lists:keymember(registered_name, 1, DefaultInfo),
    register(process_info_probe, self()),
    RegisteredInfo = process_info(self()),
    RegisteredName = proplists:get_value(registered_name, RegisteredInfo),
    RegisteredFirst = element(1, hd(RegisteredInfo)),
    unregister(process_info_probe),
    {DeadInfoPid, DeadInfoRef} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', DeadInfoRef, process, DeadInfoPid, _} -> ok end,
    BadInfo = try process_info(not_a_pid) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("process_info_default|~0p~n",
              [{DefaultKeys, proplists:get_value(trap_exit, DefaultInfo),
                RegisteredFirst, RegisteredName, process_info(DeadInfoPid), BadInfo}]),

    {MfaPid, MfaRef} = spawn_monitor(erlang, self, []),
    MfaDown = receive
        {'DOWN', MfaRef, process, MfaPid, Reason} -> Reason
    after 2000 -> timeout
    end,
    InvalidMfa = try spawn_monitor(42, self, []) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("spawn_monitor_mfa|~p~n",
              [{is_pid(MfaPid), is_reference(MfaRef), MfaDown, InvalidMfa}]),

    ZeroFunPid = spawn_opt(fun() -> receive stop -> ok end end, []),
    ZeroInitial = process_info(ZeroFunPid, initial_call),
    ZeroFunPid ! stop,
    io:format("spawn_opt_initial_call|~p~n",
              [{is_pid(ZeroFunPid), ZeroInitial}]),

    BadarityFun = fun(_) -> ok end,
    {FunPid, FunRef} = spawn_opt(BadarityFun, [monitor]),
    FunDown = receive
        {'DOWN', FunRef, process, FunPid,
         {{badarity, {BadarityFun, []}}, _}} -> badarity
    after 2000 -> timeout
    end,
    InvalidFun = try spawn_monitor(BadarityFun) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("spawn_opt_fun|~p~n",
              [{is_pid(FunPid), is_reference(FunRef), FunDown, InvalidFun}]),

    Timer = erlang:start_timer(60000, self(), never),
    Read = try erlang:read_timer(Timer, [{info, false}]) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    Cancel = erlang:cancel_timer(Timer, [{info, false}]),
    io:format("timer_option_split|~p~n", [{Read, Cancel}]),

    Timer2 = erlang:start_timer(60000, self(), never),
    ok = erlang:read_timer(Timer2, [{async, true}]),
    AsyncRead = receive
        {read_timer, Timer2, Remaining} -> is_integer(Remaining)
    after 2000 -> timeout
    end,
    erlang:cancel_timer(Timer2),
    io:format("read_timer_async|~p~n", [AsyncRead]),

    BadBump = fun(Value) ->
        try erlang:bump_reductions(Value) of Result -> Result
        catch error:badarg -> badarg end
    end,
    io:format("bump_reductions|~p~n",
              [{erlang:bump_reductions(0), erlang:bump_reductions(2001),
                BadBump(-1), BadBump(1 bsl 80)}]),
    halt(0).
"#;

#[test]
fn process_edge_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("process-edge-parity", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "custom_tag_flush|flushed",
            "register_observed_dead|badarg",
            "pid_locality|{true,false,true,badarg}",
            "process_info_default|{[current_function,initial_call,status,\
message_queue_len,links,dictionary,trap_exit,error_handler,priority,\
group_leader,total_heap_size,heap_size,stack_size,reductions,\
garbage_collection,suspending],false,registered_name,process_info_probe,undefined,badarg}",
            "spawn_monitor_mfa|{true,true,normal,badarg}",
            "spawn_opt_initial_call|{true,{initial_call,{erlang,apply,2}}}",
            "spawn_opt_fun|{true,true,badarity,badarg}",
            "timer_option_split|{badarg,ok}",
            "read_timer_async|true",
            "bump_reductions|{true,true,badarg,badarg}",
        ],
        "sanity: pinned OTP process-edge baseline changed:\n{otp:#?}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM process-edge behavior diverged from pinned OTP",
    );
}
