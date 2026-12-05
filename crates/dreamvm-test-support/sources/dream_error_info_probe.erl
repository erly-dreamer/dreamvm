-module(dream_error_info_probe).
-export([main/0]).

%% unicode_SUITE:error_info/1.
unicode_cases() ->
    [{characters_to_binary, [abc]},
     {characters_to_binary, [abc, utf8]},
     {characters_to_binary, [abc, bad_encoding]},
     {characters_to_binary, [abc, pqr, xyz]},
     {characters_to_binary, [abc, latin1, utf8]},
     {characters_to_binary, [<<1:1>>, utf8, latin1]},
     {characters_to_list, [abc]},
     {characters_to_list, [<<1:1>>]},
     {characters_to_list, [<<"abc">>, xyz]},
     {characters_to_list, [<<"abc",1:1>>, utf8]}].

%% os_SUITE:error_info/1, minus the file-descriptor-exhaustion entries.
os_cases() ->
    [{cmd, [{no, string}]},
     {cmd, [["echo 1", 0, 0, 0, 1]]},
     {cmd, [{no, string}, #{}]},
     {cmd, [{no, string}, no_map]},
     {cmd, [<<"echo hello">>, no_map]},
     {getenv, [{no, string}]},
     {getenv, ["abc="]},
     {getenv, [[97,98,99,0,120,121,122]]},
     {getenv, [<<"PATH">>]},
     {getenv, [a, default]},
     {perf_counter, [bad_time_unit]},
     {putenv, [<<"bad_key">>, <<"bad_value">>]},
     {putenv, ["key", <<"bad_value">>]},
     {putenv, [<<"bad_key">>, "value"]},
     {putenv, ["k=1", "value"]},
     {putenv, ["key", [0]]},
     {set_signal, [bad_signal, bad_handling]},
     {set_signal, [{bad, signal}, bad_handling]},
     {set_signal, [{bad, signal}, ignore]},
     {set_signal, [bad_signal, ignore]},
     {set_signal, [sigint, ignore]},
     {system_time, [bad_time_unit]},
     {unsetenv, [{bad, key}]},
     {unsetenv, [<<"bad_key">>]}] ++
    case os:type() of
        {unix, linux} -> [{set_signal, [siginfo, ignore]}];
        _ -> []
    end.

%% re_SUITE:error_info/1, minus the compile-diagnostic and `import/1` entries.
re_cases() ->
    [{compile, [not_iodata]},
     {compile, [not_iodata, not_list]},
     {compile, [<<".*">>, [a|b]]},
     {compile, [<<".*">>, [bad_option]]},
     {compile, [{a,b}, [bad_option]]},
     {inspect, [{re_pattern,0,0,0,<<"xyz">>}, namelist]},
     {replace, [{a,b}, {x,y}, {z,z}]},
     {replace, [{a,b}, {re_pattern,0,0,0,<<"xyz">>}, {z,z}]},
     {replace, [{a,b}, {x,y}, {z,z}, [a|b]]},
     {replace, [{a,b}, {re_pattern,0,0,0,<<"xyz">>}, [bad_option]]},
     {replace, [[], [], {z,z}, not_a_list]},
     {replace, ["abc", ".*", "x", [bad_option]]},
     {run, [{a,b}, {x,y}]},
     {run, [{a,b}, ".*", [a|b]]},
     {run, [{a,b}, ".*", bad_options]},
     {run, ["abc", {x,y}, [bad_option]]},
     {run, ["abc", {re_pattern,0,0,0,<<"xyz">>}, 9999]},
     {run, ["abc", ".*", [bad_option]]},
     {run, ["abc", ".*", 9999]},
     {split, ["abc", {re_pattern,0,0,0,<<"xyz">>}]},
     {split, [{a,b}, ".*"]},
     {split, ["abc", {re_pattern,0,0,0,<<"xyz">>}, [a|b]]},
     {split, [{a,b}, ".*", [bad_option]]},
     {split, ["abc", ".*", [bad_option]]}].

%% atomics_SUITE / counters_SUITE:error_info/1.
atomics_cases(Ref) ->
    [{add, [Ref, bad_index, bad_value]},
     {add, [Ref, 0, 99]},
     {add, [Ref, 11, 99]},
     {add_get, [Ref, bad_index, bad_value]},
     {add_get, [Ref, 0, 99]},
     {compare_exchange, [Ref, bad_index, 50, 99]},
     {exchange, [Ref, bad_index, 50]},
     {get, [Ref, 0]},
     {get, [Ref, bad_index]},
     {info, [abc]},
     {new, [0, []]},
     {new, [11, bad_option_list]},
     {new, [11, [bad_option]]},
     {new, [1 bsl 64, []]},
     {put, [Ref, 0, 42]},
     {put, [Ref, 0, abc]},
     {sub, [Ref, 0, 99]},
     {sub, [Ref, 11, 99]},
     {sub_get, [Ref, 0, 99]}].

counters_cases(Ref) ->
    [{add, [bad_ref, 1, 99]},
     {add, [Ref, bad_index, bad_value]},
     {add, [Ref, 0, 99]},
     {add, [Ref, 11, 99]},
     {get, [Ref, 0]},
     {get, [Ref, bad_index]},
     {info, [abc]},
     {new, [0, []]},
     {put, [Ref, 0, 42]},
     {sub, [Ref, 0, 99]}].

persistent_term_cases() ->
    [{get, [{?MODULE, certainly_not_existing}]},
     {get, [{?MODULE, certainly_not_existing}, default]},
     {erase, [{?MODULE, certainly_not_existing}]}].

%% `exception_SUITE:error_info/1` distinguishes an invalid discriminator from
%% invalid remaining arguments through the BIF's `badopt` cause. Ordinary
%% value validation keeps its argument-specific branch. The time_offset flag
%% is recognized only with finalize, so other values select badopt too.
erlang_cases() ->
    [{append, [a, b]},
     {decode_packet, [xyz, not_binary, not_list]},
     {decode_packet, [xyz, <<>>, []]},
     {decode_packet, [xyz, not_binary, [bad_option]]},
     {decode_packet, [-1, <<>>, []]},
     {decode_packet, [3, <<>>, []]},
     {decode_packet, [<<>>, <<>>, []]},
     {decode_packet, [raw, not_binary, []]},
     {decode_packet, [raw, <<0:1>>, []]},
     {decode_packet, [raw, <<>>, not_list]},
     {decode_packet, [asn1, <<"abc">>, [bad_option]]},
     {decode_packet, [raw, <<>>, [{packet_size, -1}]]},
     {decode_packet, [raw, <<"body">>, []]},
     {decode_packet, [line, <<"hello\nrest">>, []]},
     {check_process_code, [self(), {no, module}]},
     {system_flag, [bad_flag, some_value]},
     {system_flag, [{bad, flag}, whatever]},
     {system_flag, [42, whatever]},
     {system_flag, [time_offset, invalid]},
     {system_flag, [time_offset, 42]},
     {system_flag, [backtrace_depth, bad_depth]},
     {system_flag, [min_heap_size, bad_size]},
     {system_flag, [trace_control_word, -1]},
     {system_flag, [error_logger, false]},
     %% Multi-arg blame and error causes across local erlang BIFs
     {binary_part, [bad, bad]},
     {binary_part, [bad, bad, bad]},
     {binary_part, [<<"abc">>, bad]},
     {binary_part, [bad, {0, 1}]},
     {binary_part, [<<"abc">>, {0, 10}]},
     {element, [bad, bad]},
     {element, [bad, {a}]},
     {element, [0, {a}]},
     {element, [1, bad]},
     {setelement, [bad, bad, bad]},
     {setelement, [0, {a}, val]},
     {setelement, [1, bad, val]},
     {insert_element, [bad, bad, bad]},
     {insert_element, [0, {a}, val]},
     {insert_element, [1, bad, val]},
     {delete_element, [bad, bad]},
     {delete_element, [0, {a}]},
     {delete_element, [1, bad]},
     {make_tuple, [bad, bad]},
     {make_tuple, [-1, bad]},
     {make_tuple, [bad, bad, bad]},
     {make_tuple, [-1, bad, []]},
     {make_tuple, [2, bad, bad]},
     {iolist_to_binary, [bad]},
     {iolist_to_iovec, [bad]},
     {iolist_size, [bad]},
     {list_to_binary, [bad]},
     {list_to_bitstring, [bad]}].

%% Original exception_SUITE monitor arguments and mixed-invalid controls.
%% monitor/3 validates its options before admitting either type or target.
monitor_cases() ->
    [{monitor, [moon, whatever]},
     {monitor, [port, self()]},
     {monitor, [moon, whatever, []]},
     {monitor, [port, self(), []]},
     {monitor, [process, self(), [bad_option]]},
     {monitor, [process, self(), not_a_list]},
     {monitor, [42, whatever]},
     {monitor, [42, whatever, []]},
     {monitor, [moon, whatever, [bad_option]]},
     {monitor, [moon, whatever, not_a_list]},
     {monitor, [port, self(), [bad_option]]},
     {monitor, [time_offset, not_clock_service, []]},
     {monitor, [time_offset, not_clock_service, [bad_option]]},
     {monitor, [process, not_a_pid, [bad_option | improper]]}].

spawn_cases() ->
    [{spawn_opt, [bad_fun, []]},
     {spawn_opt, [bad_fun, [a | b]]},
     {spawn_opt, [bad_fun, [bad_option]]},
     {spawn_opt, [fun() -> ok end, [bad_option]]},
     {spawn_opt, [0, 1, 2, bad_options]},
     {spawn_opt, [0, 1, 2, [bad_option]]},
     {spawn_opt, [0, 1, 2, []]},
     {spawn_opt, [erlang, apply, [], [bad_option]]},
     {spawn_opt, [erlang, apply, not_a_list, []]},
     {spawn_opt, [erlang, apply, [], [{min_heap_size, 1000}, {max_heap_size, 233}]]},
     {spawn_opt, [0, 1, 2, [{min_heap_size, 1000}, {max_heap_size, 233}]]}].

trace_cases() ->
    [{trace_pattern, [a, b]},
     {trace_pattern, [a, b, c]},
     {trace_pattern, [a, b, []]},
     {trace_pattern, [a, true, []]},
     {trace_pattern, [a, true, [bad_option]]},
     {trace_pattern, [a, b, [bad_option | improper]]},
     {trace_pattern, [a, true, [local, global]]},
     {trace_pattern, [{?MODULE, '_', '_'}, b, [local]]},
     {trace_pattern, [{?MODULE, '_', '_'}, [{[self(), '_'], [], []}], [call_count]]},
     {trace_info, [self(), bad_item]},
     {trace_info, [bad_tracee_spec, flags]},
     {trace_info, [42, flags]},
     {trace_info, [bad_tracee_spec, 42]},
     {trace_info, [self(), 42]},
     {trace_info, [new, bad_item]},
     {trace_info, [on_load, bad_item]}].

hibernate_cases() ->
    [{hibernate, [1, 2, a]},
     {hibernate, [erlang, 42, []]},
     {hibernate, [erlang, self, not_a_list]},
     {hibernate, [erlang, self, [one | improper]]},
     {hibernate, [erlang, self, lists:duplicate(300, x)]}].

%% Both spawn entry points share option parsing. Keep a successful asynchronous
%% admission, its custom reply tag and original monitor alongside the errors.
spawn_request_control() ->
    Tag = {?MODULE, make_ref()},
    Ref = spawn_request(erlang, apply,
                        [fun() -> receive release -> ok end end, []],
                        [{priority, low}, {reply_tag, Tag}, monitor]),
    receive
        {Tag, Ref, ok, Pid} ->
            {priority, Priority} = process_info(Pid, priority),
            Pid ! release,
            Reason = receive
                {'DOWN', Ref, process, Pid, DownReason} -> DownReason
            after 2000 -> down_timeout
            end,
            io:format("spawn_request_options => ~p~n", [{is_reference(Ref), Priority, Reason}])
    after 2000 -> error(spawn_reply_timeout)
    end.

%% A missing caller hold is rejected before an ordered target request. Already
%% admitted asynchronous holds still count before the target's acknowledgement.
suspension_control() ->
    {Pid, Ref} = spawn_monitor(fun() -> receive release -> ok end end),
    render(erlang, resume_process, [Pid]),
    true = erlang:suspend_process(Pid, [asynchronous]),
    true = erlang:suspend_process(Pid, [asynchronous]),
    true = erlang:resume_process(Pid),
    true = erlang:resume_process(Pid),
    render(erlang, resume_process, [Pid]),
    Pid ! release,
    Reason = receive {'DOWN', Ref, process, Pid, DownReason} -> DownReason
             after 2000 -> down_timeout end,
    render(erlang, resume_process, [Pid]),
    io:format("suspend_resume_order => ~p~n", [{nested, Reason}]).

%% The rendered exception: what a user sees, and what the error_info map's
%% marker and cause unlock.
render(M, F, Args) ->
    R = try apply(M, F, Args) of
            V -> io_lib:format("ok ~P", [V, 4])
        catch error:Reason:Stk ->
            erl_error:format_exception(error, Reason, prune(M, Stk), #{})
        end,
    Flat = unicode:characters_to_binary(R),
    %% `~p` inside `called as ...` wraps at a width that shifts with the printed
    %% length of an opaque identity, so unwrap after a comma before joining.
    One = re:replace(re:replace(Flat, ",\\s*\n\\s*", ",", [global, unicode, {return, binary}]),
                     "\\s*\n\\s*", " | ", [global, unicode, {return, binary}]),
    io:format("~p:~p/~p => ~ts~n", [M, F, length(Args), scrub(One)]).

%% Keep the faulting frame only: everything under it is this probe's own.
prune(M, [{M,_,_,_} = Top|_]) -> [Top];
prune(_, Stk) -> Stk.

%% An opaque identity prints differently on every run of ONE engine, so it
%% cannot take part in a cross-engine diff. scrub/1 replaces only those
%% identities. The one other normalisation lives in render/3 above: it
%% rewraps the `~p` line breaks (whose width shifts with the printed
%% identity length) into single-line output before scrubbing.
scrub(Bin) ->
    Refs = re:replace(Bin, "#Ref<[0-9.]+>", "#Ref", [global, unicode, {return, binary}]),
    re:replace(Refs, "<[0-9]+\\.[0-9]+\\.[0-9]+>", "#Pid",
               [global, unicode, {return, binary}]).

%% Opaque identity helper preventing compile-time evaluation of failing BIFs.
opaque(X) -> X.

render_direct(Tag, Fun) ->
    R = try Fun() of
            V -> io_lib:format("ok ~P", [V, 4])
        catch error:Reason:Stk ->
            erl_error:format_exception(error, Reason, prune(erlang, Stk), #{})
        end,
    Flat = unicode:characters_to_binary(R),
    One = re:replace(re:replace(Flat, ",\\s*\n\\s*", ",", [global, unicode, {return, binary}]),
                     "\\s*\n\\s*", " | ", [global, unicode, {return, binary}]),
    io:format("direct:~ts => ~ts~n", [Tag, scrub(One)]).

direct_bif_cases() ->
    Bad = opaque(bad),
    [
     %% Direct Bif opcode
     fun() -> render_direct("bif:element/2", fun() -> element(Bad, Bad) end) end,
     %% Direct GcBif opcodes
     fun() -> render_direct("gcbif:binary_part/2", fun() -> binary_part(Bad, Bad) end) end,
     fun() -> render_direct("gcbif:binary_part/3", fun() -> binary_part(Bad, Bad, Bad) end) end,
     %% CallExt opcodes
     fun() -> render_direct("callext:setelement/3", fun() -> setelement(Bad, Bad, Bad) end) end,
     fun() -> render_direct("callext:insert_element/3", fun() -> erlang:insert_element(Bad, Bad, Bad) end) end,
     fun() -> render_direct("callext:delete_element/2", fun() -> erlang:delete_element(Bad, Bad) end) end,
     fun() -> render_direct("callext:make_tuple/2", fun() -> erlang:make_tuple(Bad, Bad) end) end,
     fun() -> render_direct("callext:make_tuple/3", fun() -> erlang:make_tuple(Bad, Bad, Bad) end) end,
     fun() -> render_direct("callext:iolist_to_binary/1", fun() -> iolist_to_binary(Bad) end) end,
     fun() -> render_direct("callext:iolist_to_iovec/1", fun() -> erlang:iolist_to_iovec(Bad) end) end,
     fun() -> render_direct("callext:iolist_size/1", fun() -> iolist_size(Bad) end) end,
     fun() -> render_direct("callext:list_to_binary/1", fun() -> list_to_binary(Bad) end) end,
     fun() -> render_direct("callext:list_to_bitstring/1", fun() -> list_to_bitstring(Bad) end) end,
     %% apply/2 and apply/3 invocations
     fun() -> render_direct("apply2:element/2", fun() -> apply(fun erlang:element/2, [Bad, Bad]) end) end,
     fun() -> render_direct("apply3:binary_part/2", fun() -> apply(erlang, binary_part, [Bad, Bad]) end) end
    ].

main() ->
    [render(erlang, F, A) || {F, A} <- erlang_cases()],
    [render(erlang, F, A) || {F, A} <- monitor_cases()],
    [render(erlang, F, A) || {F, A} <- spawn_cases()],
    [render(erlang, F, A) || {F, A} <- trace_cases()],
    [render(erlang, F, A) || {F, A} <- hibernate_cases()],
    spawn_request_control(),
    suspension_control(),
    [render(unicode, F, A) || {F, A} <- unicode_cases()],
    [render(os, F, A) || {F, A} <- os_cases()],
    [render(re, F, A) || {F, A} <- re_cases()],
    Atomics = atomics:new(10, []),
    [render(atomics, F, A) || {F, A} <- atomics_cases(Atomics)],
    Counters = counters:new(10, [write_concurrency]),
    [render(counters, F, A) || {F, A} <- counters_cases(Counters)],
    [render(persistent_term, F, A) || {F, A} <- persistent_term_cases()],
    [F() || F <- direct_bif_cases()],
    io:format("done~n"),
    halt(0).
