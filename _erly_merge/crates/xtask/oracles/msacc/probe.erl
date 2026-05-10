#!/usr/bin/env escript
%% msacc/probe.erl -- canonical-implementation probe for the
%% rizer-msacc differential oracle.
%%
%% Reads one path to an `msacc.etf` file per line on stdin. Each
%% file was written by the fixture generator as
%% `term_to_binary(erlang:statistics(microstate_accounting))` or
%% `term_to_binary(msacc:stats(realtime, msacc:stats()))` bytes.
%%
%% The probe decodes via OTP's `binary_to_term/1` and emits one TSV
%% line per input:
%%
%%   <fixture>\tmsacc\t<kind>\t<thread_count>\t<type_histogram>\t<state_keys>
%%
%% where <type_histogram> is `scheduler:N,async:N,...` (lex-sorted),
%% <state_keys> is `alloc,aux,...` lex-sorted distinct state atoms
%% across all threads.
%%
%% Counter-value comparison is intentionally not in scope: msacc
%% counter values drift run-to-run for the same workload (timer
%% resolution, scheduler quirks). The oracle compares structural
%% shape -- thread count by type and the set of state keys -- which
%% IS deterministic for a fixed workload + OTP version.
%%
%% On error:
%%   <fixture>\terror:<class>:<reason>

-mode(compile).

main([]) ->
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(string:trim(Line, trailing, "\r\n")),
            each_line()
    end.

handle("") -> ok;
handle(Path) ->
    Fixture = fixture_name(Path),
    try
        {ok, Bytes} = file:read_file(Path),
        Term = binary_to_term(Bytes),
        {Kind, ThreadCount, TypeHist, StateKeys} = reduce(Term),
        Line = io_lib:format("~s\tmsacc\t~s\t~w\t~s\t~s",
                             [Fixture, Kind, ThreadCount, TypeHist, StateKeys]),
        %% Collapse embedded whitespace runs (space / CR / NL only;
        %% NOT tab, which is the TSV separator). Mirrors the error
        %% branch's discipline: every probe line stays on a single
        %% line so the xtask `splitn` parser sees uniform input.
        Cleaned = re:replace(lists:flatten(Line), "[ \\r\\n]+", " ",
                             [global, {return, list}]),
        io:format("~s~n", [Cleaned])
    catch
        Class:Reason ->
            ErrLine = io_lib:format("~s\terror:~w:~p", [Fixture, Class, Reason]),
            %% Same whitespace-collapse as the success branch:
            %% space / CR / NL but not tab.
            ErrCleaned = re:replace(lists:flatten(ErrLine), "[ \\r\\n]+", " ",
                                    [global, {return, list}]),
            io:format("~s~n", [ErrCleaned])
    end.

reduce(Threads) when is_list(Threads) ->
    {Kind, _} = case Threads of
                    [] -> {data, []};
                    [#{'$type' := T} | _] -> {T, T}
                end,
    KindStr = atom_to_list(Kind),
    Count = length(Threads),
    Hist = type_histogram(Threads),
    Keys = state_keys(Threads),
    {KindStr, Count, Hist, Keys}.

type_histogram(Threads) ->
    Counts = lists:foldl(
        fun(#{type := T}, Acc) ->
            maps:update_with(T, fun(N) -> N + 1 end, 1, Acc)
        end, #{}, Threads),
    Sorted = lists:sort(maps:to_list(Counts)),
    string:join(
        [io_lib:format("~ts:~w", [atom_to_list(T), N]) || {T, N} <- Sorted],
        ","
    ).

state_keys(Threads) ->
    All = lists:foldl(
        fun(#{counters := C}, Acc) ->
            maps:fold(fun(K, _, A) -> ordsets:add_element(K, A) end, Acc, C)
        end, ordsets:new(), Threads),
    string:join([atom_to_list(K) || K <- All], ",").

fixture_name(Path) ->
    Dir = filename:dirname(Path),
    Base = filename:basename(Dir),
    case Base of
        "" -> filename:basename(Path);
        _ -> Base
    end.
