-module(ets_match_spec_nesting_probe).
-export([main/1, sparse/1, apply_replay/1]).
-export([call_fun/4, call_mfa/5, call_list/3, call_fun_list/2]).

outcome(Fun) ->
    try Fun() of
        _ -> compiled
    catch
        error:Reason -> Reason
    end.

nested_or(Depth) ->
    lists:foldl(
      fun(N, Acc) -> {'or', {'=:=', N, '$1'}, Acc} end,
      true,
      lists:seq(1, Depth)).

nested_lists(Depth, Leaf) ->
    lists:foldl(fun(_, Acc) -> [Acc] end,
                Leaf,
                lists:seq(1, Depth)).

const_key_spec(Key) ->
    [{{Key, '$1'}, [], [{{{const, Key}, '$1'}}]}].

const_mode_restore_spec() ->
    HeadKey = {42, '$1'},
    BodyKey = {{{const, 42}, '$1'}},
    Replacement = {BodyKey, '$2'},
    [{{HeadKey, '$2'}, [], [{Replacement}]}].

nested_const_reinterpret_spec() ->
    [{{42, '$1'}, [], [{{{const, {const, 42}}, '$1'}}]}].

print(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).

main(_) ->
    Reasonable = [{{'$1', '_'}, [nested_or(100)], ['$_']}],
    Head = [{nested_lists(272, '_'), [], [true]}],
    Guard = [{{'$1', '_'}, [nested_or(160)], ['$_']}],
    Body = [{{'$1', '_'}, [], [nested_lists(272, true)]}],
    TraceReasonable = [{['$1'], [nested_or(100)], []}],
    GuardLimit = [{{'$1', '_'}, [nested_or(5000)], ['$_']}],
    TraceLimit = [{['$1'], [nested_or(5000)], []}],
    TraceExcessive = [{['$1'], [nested_or(160)], []}],
    CallAllowed = [{['$1'], [], [{message, {caller}}]}],
    ProcessDumpAllowed = [{'_', [], [{message, {process_dump}}]}],
    CallForbidden = [{['$1'], [], [{message, {caller, bad}}]}],
    SendAllowed = [{['$1', '_'], [], [{message, {process_dump}}]}],
    SendForbidden = [{['$1', '_'], [], [{message, {caller}}]}],
    ReceiveAllowed = [{'_', [], [{message, true}]}],
    ReceiveForbidden = [{'_', [], [{message, {process_dump}}]}],
    TraceMFA = {?MODULE, main, 1},
    EventNamedMFA = {'$event$', send, 0},
    InvalidMFA = {42, bad, 0},
    Missing = '$dream_missing_match_spec_table',
    DeepPattern = nested_lists(272, '_'),
    KeyChangeThenDeep = [
        {{key, '$1'}, [], [{{changed, '$1'}}]},
        {{key, '$1'}, [nested_or(160)], ['$_']}
    ],
    Table = ets:new(match_spec_nesting, [set]),

    print("reasonable", outcome(fun() -> ets:match_spec_compile(Reasonable) end)),
    print("head", outcome(fun() -> ets:match_spec_compile(Head) end)),
    print("guard", outcome(fun() -> ets:match_spec_compile(Guard) end)),
    print("body", outcome(fun() -> ets:match_spec_compile(Body) end)),
    print("select", outcome(fun() -> ets:select(Table, Guard) end)),
    print("select_replace", outcome(fun() -> ets:select_replace(Table, Guard) end)),
    print("missing_select", outcome(fun() -> ets:select(Missing, Guard) end)),
    print("missing_select3", outcome(fun() -> ets:select(Missing, Guard, 1) end)),
    print("missing_select_reverse",
          outcome(fun() -> ets:select_reverse(Missing, Guard) end)),
    print("missing_select_reverse3",
          outcome(fun() -> ets:select_reverse(Missing, Guard, 1) end)),
    print("missing_select_delete",
          outcome(fun() -> ets:select_delete(Missing, Guard) end)),
    print("missing_select_count",
          outcome(fun() -> ets:select_count(Missing, Guard) end)),
    print("missing_match_delete",
          outcome(fun() -> ets:match_delete(Missing, DeepPattern) end)),
    print("missing_match", outcome(fun() -> ets:match(Missing, DeepPattern) end)),
    print("missing_match3",
          outcome(fun() -> ets:match(Missing, DeepPattern, 1) end)),
    print("missing_match_object",
          outcome(fun() -> ets:match_object(Missing, DeepPattern) end)),
    print("missing_match_object3",
          outcome(fun() -> ets:match_object(Missing, DeepPattern, 1) end)),
    print("bad_limit_select3", outcome(fun() -> ets:select(Table, Guard, 0) end)),
    print("bad_limit_select_reverse3",
          outcome(fun() -> ets:select_reverse(Table, Guard, 0) end)),
    print("bad_limit_match3",
          outcome(fun() -> ets:match(Table, DeepPattern, 0) end)),
    print("bad_limit_match_object3",
          outcome(fun() -> ets:match_object(Table, DeepPattern, 0) end)),
    print("replace_const_scalar",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(42)) end)),
    print("replace_const_atom",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(key)) end)),
    print("replace_const_binary",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(<<1,2>>)) end)),
    print("replace_const_bitstring",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(<<5:3>>)) end)),
    print("replace_const_nil",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([])) end)),
    print("replace_const_list",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([a,b])) end)),
    print("replace_const_improper_list",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([a|b])) end)),
    print("replace_const_tuple",
          outcome(fun() -> ets:select_replace(Table, const_key_spec({a,1})) end)),
    print("replace_const_nested_literal",
          outcome(fun() -> ets:select_replace(Table, const_key_spec({const,42})) end)),
    print("replace_const_map",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(#{a => 1})) end)),
    print("replace_const_nested_reinterpret",
          outcome(fun() -> ets:select_replace(Table, nested_const_reinterpret_spec()) end)),
    print("replace_const_mode_restored",
          outcome(fun() -> ets:select_replace(Table, const_mode_restore_spec()) end)),
    print("replace_key_before_deep",
          outcome(fun() -> ets:select_replace(Table, KeyChangeThenDeep) end)),
    print("recovery", outcome(fun() -> ets:match_spec_compile(Reasonable) end)),
    print("match_test_trace", erlang:match_spec_test([a], [{['_'], [], []}], trace)),
    print("match_test_table", erlang:match_spec_test(a, [{'_', [], [true]}], table)),
    print("match_test_no_match", erlang:match_spec_test(a, [{b, [], [true]}], table)),
    print("match_test_bad_type", outcome(fun() -> erlang:match_spec_test(a, [], bogus) end)),
    print("match_test_diagnostic",
          erlang:match_spec_test(a, [{'_', [{'bad fun', {a,1}}], [true]}], table)),
    TcBefore = erlang:match_spec_test([a], [{['_'], [], [{message, {get_tcw}}]}], trace),
    SeqBefore = seq_trace:get_token(),
    SetTcw = erlang:match_spec_test([a], [{['_'], [], [{message, {set_tcw, 123}}]}], trace),
    SetSeq = erlang:match_spec_test([a],
                                    [{['_'], [], [{message, {set_seq_token, label, 42}}]}],
                                    trace),
    TcAfter = erlang:match_spec_test([a], [{['_'], [], [{message, {get_tcw}}]}], trace),
    SeqAfter = seq_trace:get_token(),
    print("match_test_fake_actions",
          {TcBefore, SetTcw, SetSeq, TcAfter, SeqBefore, SeqAfter}),
    print("match_test_graph",
          erlang:match_spec_test({{a,1}, [x,{y,<<1,2>>}]},
                                 [{{'$1','$2'}, [], [{{'$2','$1', #{key => '$1'}}}]}],
                                 table)),
    print("trace_reasonable",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceReasonable, []) end)),
    TraceBefore = erlang:trace_info(TraceMFA, match_spec),
    print("trace_excessive",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceExcessive, []) end)),
    TraceAfter = erlang:trace_info(TraceMFA, match_spec),
    print("trace_preserved", TraceBefore =:= TraceAfter),
    print("guard_limit", outcome(fun() -> ets:match_spec_compile(GuardLimit) end)),
    print("trace_limit",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceLimit, []) end)),
    print("trace_limit_preserved", erlang:trace_info(TraceMFA, match_spec) =:= TraceAfter),
    print("trace_recovery",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceReasonable, []) end)),
    print("call_allowed",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, CallAllowed, []) end)),
    CallBefore = erlang:trace_info(TraceMFA, match_spec),
    print("call_forbidden",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, CallForbidden, []) end)),
    CallAfter = erlang:trace_info(TraceMFA, match_spec),
    print("call_preserved", CallBefore =:= CallAfter),
    print("on_load_allowed",
          outcome(fun() -> erlang:trace_pattern(on_load, CallAllowed, []) end)),
    print("event_named_mfa_call",
          outcome(fun() -> erlang:trace_pattern(EventNamedMFA, CallAllowed, []) end)),
    erlang:trace_pattern(send, false, []),
    EventBefore = erlang:trace_info(send, match_spec),
    print("event_named_mfa_publish",
          outcome(fun() ->
              erlang:trace_pattern(EventNamedMFA, ProcessDumpAllowed, [])
          end)),
    EventAfter = erlang:trace_info(send, match_spec),
    print("event_named_mfa_preserved", EventBefore =:= EventAfter),
    print("invalid_mfa_deep",
          outcome(fun() -> erlang:trace_pattern(InvalidMFA, TraceExcessive, []) end)),
    print("send_allowed",
          outcome(fun() -> erlang:trace_pattern(send, SendAllowed, []) end)),
    SendBefore = erlang:trace_info(send, match_spec),
    print("send_forbidden",
          outcome(fun() -> erlang:trace_pattern(send, SendForbidden, []) end)),
    SendAfter = erlang:trace_info(send, match_spec),
    print("send_preserved", SendBefore =:= SendAfter),
    print("receive_allowed",
          outcome(fun() -> erlang:trace_pattern('receive', ReceiveAllowed, []) end)),
    ReceiveBefore = erlang:trace_info('receive', match_spec),
    print("receive_forbidden",
          outcome(fun() -> erlang:trace_pattern('receive', ReceiveForbidden, []) end)),
    ReceiveAfter = erlang:trace_info('receive', match_spec),
    print("receive_preserved", ReceiveBefore =:= ReceiveAfter),
    halt(0).

%% OTP dmc_one_term triggers global match_compact only when a numbered head
%% variable reaches the initial variable heap size. The copied execution
%% source changes while trace_info and lint diagnostics retain source labels.
sparse(_) ->
    lists:foreach(
      fun({Name, Head}) ->
          Table = [{Head, [], [{const, '$4294967296'}]}],
          Trace = [{[Head], [], [{message, {const, '$4294967296'}}]}],
          print(Name, {ets:match_spec_run([value], ets:match_spec_compile(Table)),
                       erlang:match_spec_test(value, Table, table),
                       erlang:match_spec_test([value], Trace, trace)})
      end,
      [{sparse_24, '$24'}, {sparse_25, '$25'}]),
    lists:foreach(
      fun({Name, Head}) ->
          Spec = [{Head, [{'==', {const, '$4294967296'}, {const, '$0'}}], [yes]}],
          print(Name, ets:match_spec_run([value], ets:match_spec_compile(Spec)))
      end,
      [{sparse_guard_24, '$24'}, {sparse_guard_25, '$25'}]),
    Literal = {'$4294967296', ['$025', '$2147483648'],
               #{'$4294967296' => '$25'}},
    Spec = [{'$25', [], [{const, Literal}]}],
    print(sparse_literal, ets:match_spec_run([value], ets:match_spec_compile(Spec))),
    Clauses = [{{'$25', miss}, [], [true]},
               {'$0', [], [{const, {'$25', '$0'}}]}],
    print(sparse_clauses,
          ets:match_spec_run([value], ets:match_spec_compile(Clauses))),
    Trace = [{['$25'], [], [{message, {const, Literal}}]}],
    MFA = {?MODULE, const_key_spec, 1},
    1 = erlang:trace_pattern(MFA, Trace, [local]),
    print(sparse_readback, erlang:trace_info(MFA, match_spec) =:= {match_spec, Trace}),
    print(sparse_trace, erlang:match_spec_test([value], Trace, trace)),
    print(sparse_lint,
          erlang:match_spec_test([value], [{['$25'], [{is_integer, '$99'}], []}], trace)),
    1 = erlang:trace_pattern(MFA, false, [local]),
    print(sparse_term_diagnostic,
          erlang:match_spec_test([value],
             [{['$25'], [{'$25', {const, '$4294967296'}}], []}], trace)),
    Key = {key, '$25'},
    NoTriggerBody = {{'$0', {const, '$4294967296'}}},
    NoTrigger = [{#{Key => '$0'}, [], [NoTriggerBody]}],
    NoTriggerTrace = [{[#{Key => '$0'}], [], [{message, NoTriggerBody}]}],
    print(sparse_map_key_literal,
          {ets:match_spec_run([#{Key => value}], ets:match_spec_compile(NoTrigger)),
           erlang:match_spec_test([#{Key => value}], NoTriggerTrace, trace)}),
    TriggerMap = [{#{{key, '$25'} => '$99'}, [], [{const, '$4294967296'}]}],
    TriggerTrace = [{[#{{key, '$25'} => '$99'}], [],
                     [{message, {const, '$4294967296'}}]}],
    print(sparse_map_key_rewritten,
          {ets:match_spec_run([#{{key, '$1'} => value}], ets:match_spec_compile(TriggerMap)),
           erlang:match_spec_test([#{{key, '$1'} => value}], TriggerTrace, trace)}),
    Labels = [list_to_atom("$" ++ integer_to_list(N)) || N <- lists:seq(0, 300)],
    ManyTable = [{'$999', [], [{{'$999', {const, Labels}}}]}],
    ManyTrace = [{['$999'], [], [{message, {{'$999', {const, Labels}}}}]}],
    print(sparse_many_labels,
          {ets:match_spec_run([value], ets:match_spec_compile(ManyTable)),
           erlang:match_spec_test([value], ManyTrace, trace)}).

%% Keep the original exception_SUITE non-matching input alongside a match and
%% a compiler diagnostic. Exported helpers retain each actual call instruction
%% family instead of letting the compiler specialize their callable arguments.
apply_replay(_) ->
    Spec = [{{'$1', '$2', '$3'}, [], ['$$']}],
    Calls = [
        {direct, fun(A, S) -> erlang:match_spec_test(A, S, table) end},
        {external_fun,
         fun(A, S) -> call_fun(fun erlang:match_spec_test/3, A, S, table) end},
        {variable_apply,
         fun(A, S) -> call_mfa(erlang, match_spec_test, A, S, table) end},
        {list_apply3,
         fun(A, S) -> call_list(erlang, match_spec_test, [A, S, table]) end},
        {list_apply2,
         fun(A, S) -> call_fun_list(fun erlang:match_spec_test/3,
                                    [A, S, table]) end},
        {nested_apply3,
         fun(A, S) -> call_list(erlang, apply,
                                [erlang, match_spec_test, [A, S, table]]) end}
    ],
    lists:foreach(
      fun({Name, Call}) ->
          print(Name, {replay_outcome(fun() -> Call(abc, Spec) end),
                       replay_outcome(fun() -> Call({a, b, c}, Spec) end),
                       replay_outcome(fun() -> Call(abc, not_a_list) end)})
      end, Calls).

replay_outcome(Call) ->
    try Call()
    catch
        error:Reason -> {unexpected_error, Reason}
    end.

call_fun(Fun, Against, Spec, Dialect) -> Fun(Against, Spec, Dialect).
call_mfa(Module, Function, Against, Spec, Dialect) ->
    Module:Function(Against, Spec, Dialect).
call_list(Module, Function, Arguments) -> erlang:apply(Module, Function, Arguments).
call_fun_list(Fun, Arguments) -> erlang:apply(Fun, Arguments).
