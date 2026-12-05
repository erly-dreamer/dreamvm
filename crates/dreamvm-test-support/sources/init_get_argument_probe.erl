%% Exercises the runtime-owned init:get_argument/1 compatibility endpoint.
%%
%% OTP source: erts/preloaded/src/init.erl, get_argument/1 and request/1.
-module(init_get_argument_probe).
-export([read/1, read_pair/2, read_bare/0, queued_queries/0, retained_pid_queries/0]).

read(Flag) ->
    init:get_argument(Flag).

read_pair(Present, Missing) ->
    {init:get_argument(Present), init:get_argument(Missing)}.

%% A bare runtime has canonical arguments without a registered init owner.
%% The named lookup is independent of the flag's position, so the presence
%% check uses keyfind rather than pinning dream_probe to the first position.
read_bare() ->
    {dream_probe, First} = lists:keyfind(dream_probe, 1, init:get_arguments()),
    {init:get_argument(dream_probe), First, init:get_plain_arguments()}.

%% The original mailbox is the admission witness for public and raw requests.
queued_queries() ->
    Init = whereis(init),
    true = erlang:suspend_process(Init),
    Parent = self(),
    Jobs = [{argument, {get_argument, dream_probe}, fun() -> init:get_argument(dream_probe) end},
            {arguments, get_arguments, fun() -> init:get_arguments() end},
            {plain, get_plain_arguments, fun() -> init:get_plain_arguments() end},
            {bad_flag, {get_argument, []}, fun() -> init:get_argument([]) end},
            {raw_argument, {get_argument, dream_probe}, fun() ->
                Init ! {self(), {get_argument, dream_probe}},
                receive {init, Value} -> Value end
             end},
            {raw_plain, get_plain_arguments, fun() ->
                Init ! {self(), get_plain_arguments},
                receive {init, Value} -> Value end
             end}],
    Workers = [{Tag, spawn(fun() -> Parent ! {init_result, self(), Tag, Call()} end), Request}
               || {Tag, Request, Call} <- Jobs],
    Mode = try
        await_queries(Init, Workers, 5000)
    after
        %% The only resume. It must run on every path: on the queued path so
        %% init answers the queued requests and the workers can reply, and on
        %% a raise so a failed admission cannot leave init suspended forever.
        true = erlang:resume_process(Init)
    end,
    case Mode of
        queued ->
            [Argument, Arguments, Plain, BadFlag, RawArgument, RawPlain] =
                [receive {init_result, Pid, Tag, Value} -> Value
                 after 5000 -> erlang:error({missing_init_reply, Tag}) end
                 || {Tag, Pid, _} <- Workers],
            Expected = {ok, [["alpha", "beta"], ["gamma"]]},
            {init_query_owner, queued,
             Argument =:= Expected andalso RawArgument =:= Expected andalso
             lists:keyfind(dream_probe, 1, Arguments) =:= {dream_probe, ["alpha", "beta"]} andalso
             Plain =:= ["plain_alpha", "plain_beta"] andalso
             RawPlain =:= [<<"plain_alpha">>, <<"plain_beta">>] andalso
             BadFlag =:= error};
        Early -> {init_query_owner, Early, false}
    end.

%% Polls the suspended init's mailbox until every worker's request is queued.
%% `Budget` bounds receive-iteration SAMPLES, not elapsed time: each sample
%% waits at most 1 ms and also scans the mailbox, so a run's wall clock
%% exceeds the raw sample count. Exhausting the samples raises
%% `missing_init_admission`; an init reply arriving before admission takes
%% the separate `{early, Tag}` branch instead of the queued verdict.
await_queries(_Init, _Workers, 0) -> erlang:error(missing_init_admission);
await_queries(Init, Workers, Remaining) ->
    {messages, Messages} = process_info(Init, messages),
    case lists:all(fun({_Tag, Pid, Request}) -> lists:member({Pid, Request}, Messages) end, Workers) of
        true -> queued;
        false ->
            receive
                {init_result, _Pid, Tag, _Value} -> {early, Tag}
            after 1 -> await_queries(Init, Workers, Remaining - 1)
            end
    end.

%% Name removal does not retire the original init process or its raw protocol.
retained_pid_queries() ->
    Init = whereis(init),
    true = unregister(init),
    try
        Init ! {self(), {get_argument, dream_probe}},
        Argument = receive {init, A} -> A after 5000 -> missing_argument end,
        Init ! {self(), get_plain_arguments},
        Plain = receive {init, P} -> P after 5000 -> missing_plain end,
        {init_retained_pid,
         Argument =:= {ok, [["alpha", "beta"], ["gamma"]]},
         Plain =:= [<<"plain_alpha">>, <<"plain_beta">>]}
    after
        true = register(init, Init)
    end.
