#!/usr/bin/env escript
%% fprof/probe.erl -- canonical-implementation probe for the
%% rizer-fprof differential oracle.
%%
%% Reads one fprof trace file path per line on stdin. Drives
%% dbg:trace_client(file, Path) with a counting handler over the
%% trace and emits one TSV line per file:
%%
%%   <basename>\tprofile\t<event_count>\t<tag_counts>\t<top_mfa_calls>
%%
%% Where:
%%   tag_counts      = "tag1=N1,tag2=N2,..." sorted by tag name,
%%                     covering the trace_ts tags fprof recognises
%%                     (call, return_to, in, out, gc_*_start/end,
%%                     spawn/spawned, exit, drop).
%%   top_mfa_calls   = "Mod1:Fun1/Arity1=N1,..." sorted lex by
%%                     MFA string, top 20 by count.
%%
%% On error:
%%   <basename>\terror:<class>:<reason>

-mode(compile).

main([]) ->
    %% Silence info reports.
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(strip_eol(Line)),
            each_line()
    end.

strip_eol(L) -> string:trim(L, trailing, "\r\n").

handle("") -> ok;
handle(Path) ->
    Basename = filename:basename(Path),
    try
        probe_trace(Path, Basename)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [Basename, Class, Reason])
    end.

probe_trace(Path, Basename) ->
    %% dbg:trace_client/2 expects {file, Path}; we accumulate
    %% counts as it walks the file.
    Self = self(),
    HandlerFun = fun(Trace, Acc) ->
        %% Filter the synthetic end_of_trace marker dbg emits when
        %% it reaches EOF -- it is not a record in the file, and
        %% rizer-fprof's parser does not surface it.
        case Trace of
            end_of_trace -> Acc;
            _ -> Self ! {trace_record, Trace}, Acc
        end
    end,
    Pid = dbg:trace_client(file, Path, {HandlerFun, []}),
    %% trace_client runs asynchronously; wait for it to finish.
    MRef = erlang:monitor(process, Pid),
    receive
        {'DOWN', MRef, process, Pid, _} -> ok
    after 30000 ->
        exit({trace_client_timeout, Pid})
    end,
    Records = drain_records([]),
    {TagCounts, MfaCalls} = tally(Records, #{}, #{}),
    EventCount = length(Records),
    TagStr = render_counts(TagCounts),
    MfaStr = render_top_mfa(MfaCalls, 20),
    io:format("~s\tprofile\t~b\t~s\t~s~n",
              [Basename, EventCount, TagStr, MfaStr]).

drain_records(Acc) ->
    receive
        {trace_record, R} -> drain_records([R | Acc])
    after 100 ->
        lists:reverse(Acc)
    end.

%% Tally tag counts and per-MFA call counts.
tally([], TagAcc, MfaAcc) ->
    {TagAcc, MfaAcc};
tally([R | Rest], TagAcc, MfaAcc) ->
    Tag = classify(R),
    TagAcc1 = bump(Tag, TagAcc),
    MfaAcc1 =
        case R of
            {trace_ts, _Pid, call, MFA, _Cp, _Ts} ->
                MfaKey = mfa_key(MFA),
                bump(MfaKey, MfaAcc);
            {trace, _Pid, call, MFA, _Cp} ->
                MfaKey = mfa_key(MFA),
                bump(MfaKey, MfaAcc);
            _ ->
                MfaAcc
        end,
    tally(Rest, TagAcc1, MfaAcc1).

bump(K, M) ->
    maps:update_with(K, fun(V) -> V + 1 end, 1, M).

%% Collapse a record into its tag string for tag-count tally.
%% Both pre-OTP-19 `spawn` and OTP-19+ `spawned` are normalised
%% to `spawned` so the tag-count cardinality matches the typed
%% rizer-fprof enum (`FprofEvent::Spawned` covers both wire
%% forms).
classify({trace_ts, _Pid, spawn, _, _, _}) -> "spawned";
classify({trace_ts, _Pid, Tag, _, _, _})   -> atom_to_list(Tag);
classify({trace_ts, _Pid, Tag, _, _})      -> atom_to_list(Tag);
classify({trace, _Pid, spawn, _, _})       -> "spawned";
classify({trace, _Pid, Tag, _, _})         -> atom_to_list(Tag);
classify({trace, _Pid, Tag, _})            -> atom_to_list(Tag);
classify({drop, _})                         -> "drop";
classify(end_of_trace)                      -> "end_of_trace";
classify(_Other)                            -> "unknown".

%% MFA can be {M, F, A} (arity) or {M, F, ArgList}; we render
%% both as "M:F/Arity".
mfa_key({M, F, A}) when is_integer(A) ->
    io_lib:format("~s:~s/~b", [atom_to_list(M), atom_to_list(F), A]);
mfa_key({M, F, Args}) when is_list(Args) ->
    io_lib:format("~s:~s/~b",
                  [atom_to_list(M), atom_to_list(F), length(Args)]);
mfa_key(Other) ->
    io_lib:format("~999999p", [Other]).

render_counts(M) ->
    Sorted = lists:keysort(1, maps:to_list(M)),
    Parts = [io_lib:format("~s=~b", [K, V]) || {K, V} <- Sorted],
    string:join([lists:flatten(P) || P <- Parts], ",").

render_top_mfa(M, N) ->
    %% Top N by count, ties broken lexically by MFA string.
    L0 = [{lists:flatten(K), V} || {K, V} <- maps:to_list(M)],
    %% Sort by (-count, key) so highest count first; stable sort.
    L1 = lists:sort(fun({K1, V1}, {K2, V2}) ->
        if V1 > V2 -> true;
           V1 < V2 -> false;
           true    -> K1 =< K2
        end
    end, L0),
    Top = lists:sublist(L1, N),
    %% Re-sort the top N lexically by MFA so the oracle output
    %% is stable across ties at the cutoff.
    Lex = lists:sort(fun({K1, _}, {K2, _}) -> K1 =< K2 end, Top),
    Parts = [io_lib:format("~s=~b", [K, V]) || {K, V} <- Lex],
    string:join([lists:flatten(P) || P <- Parts], ",").
