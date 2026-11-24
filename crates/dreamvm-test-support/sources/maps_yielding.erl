%% Original OTP maps_SUITE sizes, shuffled input construction and BIF assertions.
%% The tracer is also a real co-scheduled progress observer during the BIF.
-module(maps_yielding).
-export([main/1, run/1]).
main([Name]) ->
    Operation = list_to_existing_atom(Name),
    io:format("RESULT=~p~n", [run(Operation)]);
main(["save", Name, File]) ->
    Operation = list_to_existing_atom(Name),
    io:format("RESULT=~p~n", [run(Operation, {save, File})]);
main(["decode_map", _Name, File]) ->
    {ok, Bytes} = file:read_file(File),
    io:format("DECODED_MAP=~p~n", [map_size(binary_to_term(Bytes))]);
main(["load", Name, File]) ->
    Operation = list_to_existing_atom(Name),
    io:format("RESULT=~p~n", [run(Operation, {load, File})]).
run(Operation) -> run(Operation, original).
run(Operation, Source) ->
    Parent = self(),
    Phase = ets:new(phase, [set, public]),
    {Pid, Mon} = spawn_monitor(fun() ->
        Input = prepare_source(Operation, Source),
        Parent ! {ready, self()},
        receive go -> ok end,
        erlang:trace(self(), true, [running, {tracer, Parent}]),
        ets:insert(Phase, {phase, inside}),
        Result = invoke(Operation, Input),
        ets:insert(Phase, {phase, finished}),
        validate(Operation, Result),
        Parent ! {done, self()}
    end),
    receive
        {ready, Pid} -> io:format("INPUT_READY=~p~n", [Operation]), Pid ! go;
        {'DOWN', Mon, process, Pid, Reason} -> error({setup_exit, Reason})
    end,
    MFA = mfa(Operation),
    {Out, In, Progress} = observe(Pid, MFA, Phase, 0, 0, false),
    receive {'DOWN', Mon, process, Pid, normal} -> ok end,
    true = Out > 2,
    true = Out =:= In,
    true = Progress,
    ets:delete(Phase),
    {Operation, paired_yields, co_scheduled_progress}.
%% The focused operation control exports the original argument once on OTP.
%% Both engines decode those identical bytes before tracing. The ordinary
%% single-argument entry retains the original local preparation unchanged.
prepare_source(Operation, original) -> prepare(Operation);
prepare_source(Operation, {save, File}) ->
    Bytes = term_to_binary(prepare(Operation)),
    ok = file:write_file(File, Bytes),
    binary_to_term(Bytes);
prepare_source(_, {load, File}) ->
    {ok, Bytes} = file:read_file(File),
    binary_to_term(Bytes).
prepare(from_list) -> pairs(100000);
prepare(from_keys) -> keys(1000000);
prepare(keys) -> maps:from_keys(keys(1000000), ok);
prepare(values) -> maps:from_list(pairs(1000000)).
keys(N) -> [-1 | [X || X <- [X || {_,X} <- lists:sort([{rand:uniform(), I} || I <- lists:seq(1,N)])]]].
pairs(N) -> [{X,X} || X <- keys(N)].
invoke(from_list, Input) -> maps:from_list(Input);
invoke(from_keys, Input) -> maps:from_keys(Input, ok);
invoke(keys, Input) -> maps:keys(Input);
invoke(values, Input) -> maps:values(Input).
validate(from_list, M) -> -1 = maps:get(-1, M);
validate(from_keys, M) -> ok = maps:get(-1, M);
validate(_, List) -> [-1|_] = lists:sort(List).
mfa(from_list) -> {maps,from_list,1};
mfa(from_keys) -> {maps,from_keys,2};
mfa(keys) -> {maps,keys,1};
mfa(values) -> {maps,values,1}.
observe(Pid, MFA, Phase, Out, In, Progress) ->
    receive
        {trace, Pid, out, MFA} ->
            Inside = ets:lookup(Phase, phase) =:= [{phase, inside}],
            observe(Pid, MFA, Phase, Out+1, In, Progress orelse Inside);
        {trace, Pid, in, MFA} ->
            observe(Pid, MFA, Phase, Out, In+1, Progress);
        {done, Pid} ->
            Ref = erlang:trace_delivered(Pid),
            finish(Pid, MFA, Ref, Out, In, Progress);
        {trace, Pid, _, _} -> observe(Pid, MFA, Phase, Out, In, Progress);
        {'DOWN', _, process, Pid, Reason} -> error({operation_exit, Reason})
    end.
finish(Pid, MFA, Ref, Out, In, Progress) ->
    receive
        {trace, Pid, out, MFA} -> finish(Pid, MFA, Ref, Out+1, In, Progress);
        {trace, Pid, in, MFA} -> finish(Pid, MFA, Ref, Out, In+1, Progress);
        {trace, Pid, _, _} -> finish(Pid, MFA, Ref, Out, In, Progress);
        {trace_delivered, Pid, Ref} -> {Out, In, Progress}
    end.
