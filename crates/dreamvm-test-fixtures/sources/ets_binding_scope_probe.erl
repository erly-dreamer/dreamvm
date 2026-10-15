%% Real ETS match-binding publication with retained process state.
%% No timing assertions live in the fixture: every result is checked in BEAM.
-module(ets_binding_scope_probe).
-export([run/4, callback/0, control/1]).

run(Rounds, Rows, Retained, Collect)
  when is_integer(Rounds), Rounds > 0,
       is_integer(Rows), Rows > 0,
       is_integer(Retained), Retained >= 0,
       is_boolean(Collect) ->
    Table = ets:new(binding_scope, [ordered_set]),
    Expected = populate(Table, Rows, []),
    Keep = retain(Retained, []),
    Count = loop(Rounds, Table, Expected, Keep, Collect, 0),
    true = ets:delete(Table),
    Retained = drain(Retained, lists:reverse(Keep), 0),
    {Count, Rows, length(Keep)}.

populate(_, 0, Acc) -> Acc;
populate(Table, N, Acc) ->
    Value = {binding, N, [N | tail], #{key => N}},
    true = ets:insert(Table, {N, Value}),
    populate(Table, N - 1, [[Value] | Acc]).

retain(0, Acc) -> Acc;
retain(N, Acc) ->
    Value = {retained, N, [N, N + 1]},
    self() ! Value,
    retain(N - 1, [Value | Acc]).

loop(0, _, _, Keep, _, Count) ->
    %% Use the retained graph after all match operations and collections.
    true = length(Keep) >= 0,
    Count;
loop(N, Table, Expected, Keep, Collect, Count) ->
    Expected = ets:match(Table, {'_', '$1'}),
    case Collect andalso N rem 16 =:= 0 of
        true -> true = erlang:garbage_collect();
        false -> ok
    end,
    loop(N - 1, Table, Expected, Keep, Collect, Count + 1).

%% Keep was accumulated in ascending order; sends entered the mailbox in
%% descending order. Compare every complete retained value after all collections.
%% Catchall receive prevents selective receive from hiding a reordered message.
drain(0, [], Count) ->
    receive
        Extra -> error({unexpected_retained, Extra})
    after 0 ->
        Count
    end;
drain(N, [Expected | Rest], Count) ->
    receive
        Message ->
            Expected = Message,
            {retained, N, [N, Next]} = Expected,
            true = Next =:= N + 1,
            drain(N - 1, Rest, Count + 1)
    after 0 ->
        error({missing_retained, N})
    end.

%% Same entry/recursion machinery without ETS or retained mailbox state.
control(N) when is_integer(N), N >= 0 -> control(N, 0).
control(0, Count) -> Count;
control(N, Count) -> control(N - 1, Count + 1).

%% A real fold callback retains its original fold holder in the interpreter
%% bank while the nested match publishes nodes from an independent table.
callback() ->
    Table = ets:new(binding_callback, [ordered_set]),
    true = ets:insert(Table, {trigger, retained}),
    1 = ets:foldl(fun(_, Count) ->
                         {17, 16, 64} = run(17, 16, 64, true),
                         Count + 1
                 end, 0, Table),
    true = ets:delete(Table),
    callback_ok.
