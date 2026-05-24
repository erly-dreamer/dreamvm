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
%% It also emits one additional TSV line per fixture for the
%% analysis oracle:
%%
%%   <basename>\tanalysis\t<mfa_timings>
%%
%% Where:
%%   mfa_timings = "Mod:Fun/A:cnt=C,acc=A,own=O|..." one entry
%%                 per MFA, sorted lexically by MFA string.
%%                 Times are in whole microseconds (OTP internal
%%                 representation; display is ms via *0.001).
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
    %% Use the parent directory name (e.g. "gc-major-collection") as the
    %% fixture identifier rather than the file basename ("fprof.trace"), so
    %% that each line's first column uniquely identifies its fixture.  This
    %% lets the oracle generator match analysis lines by fixture name and
    %% correctly handle the case where one fixture's analysis is absent
    %% (e.g. exception-throw's fprof:profile/1 throws {incorrect_trace_data}
    %% on plain call records).
    Dir = filename:basename(filename:dirname(Path)),
    try
        probe_trace(Path, Dir)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [Dir, Class, Reason])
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
    SeqStr = render_event_sequence(Records, 50),
    io:format("~s\tprofile\t~b\t~s\t~s\t~s~n",
              [Basename, EventCount, TagStr, MfaStr, SeqStr]),
    %% Also emit the analysis oracle line.
    probe_analysis(Path, Basename).

%% Render the first N decoded records as a per-event sequence string.
%% Structural-error records (call_nocp) are excluded from the output
%% sequence (they are already covered by the parse_errors count), but
%% their pids ARE symbolized so the remaining entries have stable
%% symbols consistent with the Rust-side symbolization (which also
%% skips those records).  The sequence contains at most N entries.
%%
%% Each event entry is "|"-separated; fields within an entry are
%% ","-separated in the form "tag,PSYM[,key=val...]".
%% Pids are symbolized: first-seen pid -> "P1", second -> "P2", etc.
%% Timestamps are not included (non-deterministic across runs).
render_event_sequence(Records, N) ->
    {Entries, _PidMap} = lists:foldl(
        fun(R, {Acc, PM}) ->
            {MaybeEntry, PM1} = event_seq_entry(R, PM),
            case MaybeEntry of
                skip ->
                    {Acc, PM1};
                _ ->
                    case length(Acc) < N of
                        true  -> {[MaybeEntry | Acc], PM1};
                        false -> {Acc, PM1}
                    end
            end
        end,
        {[], #{}},
        Records),
    Parts = lists:reverse(Entries),
    string:join([lists:flatten(P) || P <- Parts], "|").

%% Symbolize a pid: return {"P<N>", UpdatedMap}.
pid_sym(ErlPid, PidMap) ->
    PidKey = pid_to_list(ErlPid),
    case maps:get(PidKey, PidMap, undefined) of
        undefined ->
            N = map_size(PidMap) + 1,
            Sym = "P" ++ integer_to_list(N),
            {Sym, maps:put(PidKey, Sym, PidMap)};
        Sym ->
            {Sym, PidMap}
    end.

%% Produce a sequence entry string for one record.
event_seq_entry({trace_ts, P, call, MFA, {cp, CP}, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    Callee = lists:flatten(mfa_key(MFA)),
    CallerStr = case CP of
        undefined -> "";
        _ -> ",caller=" ++ lists:flatten(mfa_key(CP))
    end,
    Entry = io_lib:format("call,~s,callee=~s~s", [PSym, Callee, CallerStr]),
    {Entry, PM1};
event_seq_entry({trace_ts, P, call, MFA, _Cp, _Ts}, PM) ->
    %% 6-element call record where the 5th slot is NOT {cp, _}: structural
    %% error in fprof (FrameShape on the Rust side).  Symbolize the pid so
    %% downstream entries have stable symbols, but exclude this entry from the
    %% output sequence (already covered by parse_errors; not a decoded event on
    %% the Rust side).
    {_PSym, PM1} = pid_sym(P, PM),
    _Callee = lists:flatten(mfa_key(MFA)),
    {skip, PM1};
event_seq_entry({trace_ts, P, call, MFA, _Ts}, PM) ->
    %% 5-element call record without {cp,_}: structural error in fprof
    %% (FrameShape on the Rust side, same class as the 6-element case above).
    %% Produced by erlang:trace_pattern with {exception_trace}.  Symbolize
    %% the pid for stable downstream symbols; skip from the sequence.
    {_PSym, PM1} = pid_sym(P, PM),
    _Callee = lists:flatten(mfa_key(MFA)),
    {skip, PM1};
event_seq_entry({trace_ts, P, return_to, MFA, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    Entry = case MFA of
        undefined ->
            io_lib:format("return_to,~s", [PSym]);
        _ ->
            io_lib:format("return_to,~s,target=~s", [PSym, lists:flatten(mfa_key(MFA))])
    end,
    {Entry, PM1};
event_seq_entry({trace_ts, P, in, MFA, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    Entry = case MFA of
        0 -> io_lib:format("in,~s", [PSym]);
        _ -> io_lib:format("in,~s,mfa=~s", [PSym, lists:flatten(mfa_key(MFA))])
    end,
    {Entry, PM1};
event_seq_entry({trace_ts, P, out, MFA, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    Entry = case MFA of
        0 -> io_lib:format("out,~s", [PSym]);
        _ -> io_lib:format("out,~s,mfa=~s", [PSym, lists:flatten(mfa_key(MFA))])
    end,
    {Entry, PM1};
event_seq_entry({trace_ts, P, gc_minor_start, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_minor_start,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, gc_minor_end, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_minor_end,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, gc_major_start, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_major_start,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, gc_major_end, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_major_end,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, gc_start, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_start,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, gc_end, _Info, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("gc_end,~s", [PSym]), PM1};
event_seq_entry({trace_ts, P, spawn, Child, _MFA, _Ts}, PM) ->
    %% pre-OTP-19 spawn: P is the parent, Child is the new pid.
    {PSym, PM1} = pid_sym(P, PM),
    {ChildSym, PM2} = pid_sym(Child, PM1),
    Entry = io_lib:format("spawned,~s,parent=~s", [ChildSym, PSym]),
    {Entry, PM2};
event_seq_entry({trace_ts, P, spawned, Parent, _MFA, _Ts}, PM) ->
    %% OTP-19+ spawned: P is the new pid, Parent is the spawning process.
    {PSym, PM1} = pid_sym(P, PM),
    {ParentSym, PM2} = pid_sym(Parent, PM1),
    Entry = io_lib:format("spawned,~s,parent=~s", [PSym, ParentSym]),
    {Entry, PM2};
event_seq_entry({trace_ts, P, exception_from, _MFA, {Class, _Value}, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    ClassStr = atom_to_list(Class),
    Entry = io_lib:format("exception_from,~s,class=~s", [PSym, ClassStr]),
    {Entry, PM1};
event_seq_entry({trace_ts, P, exit, _Reason, _Ts}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    {io_lib:format("exit,~s", [PSym]), PM1};
event_seq_entry({drop, N}, PM) ->
    {io_lib:format("drop,_,n=~w", [N]), PM};
event_seq_entry({trace, P, call, MFA, {cp, CP}}, PM) ->
    {PSym, PM1} = pid_sym(P, PM),
    Callee = lists:flatten(mfa_key(MFA)),
    CallerStr = case CP of
        undefined -> "";
        _ -> ",caller=" ++ lists:flatten(mfa_key(CP))
    end,
    Entry = io_lib:format("call,~s,callee=~s~s", [PSym, Callee, CallerStr]),
    {Entry, PM1};
event_seq_entry({trace, P, call, MFA, _Cp}, PM) ->
    %% Same as above: structural error on the Rust side; skip from sequence.
    {_PSym, PM1} = pid_sym(P, PM),
    _Callee = lists:flatten(mfa_key(MFA)),
    {skip, PM1};
event_seq_entry(Other, PM) ->
    Tag = classify(Other),
    {io_lib:format("~s,_", [Tag]), PM}.

probe_analysis(Path, Basename) ->
    %% Load the trace into fprof and run analyse to get per-MFA
    %% CNT/ACC/OWN in microseconds.
    %%
    %% fprof:profile loads the trace into fprof's internal ETS table.
    %% fprof:analyse writes Erlang terms to a file (parseable with
    %% file:consult/1). We use {totals, true}, {details, false},
    %% no_callers to get per-MFA global aggregates only.
    %%
    %% Time values in the analyse output are in milliseconds (floats);
    %% multiply by 1000 and round to recover the exact integer
    %% microseconds that OTP stores internally.
    TmpFile = temp_analysis_file(),
    try
        ok = fprof:profile([{file, Path}]),
        ok = fprof:analyse([{dest, TmpFile},
                            no_callers,
                            {totals, true},
                            {details, false},
                            {sort, acc}]),
        {ok, Terms} = file:consult(TmpFile),
        Entries = extract_mfa_timings(Terms),
        TimingStr = render_mfa_timings(Entries),
        io:format("~s\tanalysis\t~s~n", [Basename, TimingStr])
    after
        file:delete(TmpFile)
    end.

temp_analysis_file() ->
    Rand = erlang:unique_integer([positive]),
    Dir = case os:getenv("TMPDIR") of
        false -> "/tmp";
        D -> D
    end,
    filename:join(Dir, io_lib:format("fprof_oracle_~w.txt", [Rand])).

%% Extract per-MFA timings from the file:consult/1 output of
%% fprof:analyse. Terms is a list of Erlang terms from the analysis
%% file.
%%
%% The analysis file structure (with no_callers, totals=true,
%% details=false) is:
%%   {analysis_options, [...]}.              -- first term
%%   [{totals, TotalCnt, TotalAcc, TotalOwn}].  -- totals header
%%   {MFA, Cnt, AccMs, OwnMs}.              -- one per function
%%   ...
%%
%% We skip the analysis_options and the totals header, then collect
%% the MFA tuples.
extract_mfa_timings(Terms) ->
    lists:filtermap(
        fun(Term) ->
            case Term of
                {{M,F,A}, Cnt, AccMs, OwnMs}
                    when is_atom(M), is_atom(F), is_integer(A),
                         is_integer(Cnt),
                         (is_float(AccMs) orelse is_integer(AccMs)),
                         (is_float(OwnMs) orelse is_integer(OwnMs)) ->
                    MfaStr = io_lib:format("~s:~s/~w",
                                           [atom_to_list(M),
                                            atom_to_list(F),
                                            A]),
                    AccUs = ms_to_us(AccMs),
                    OwnUs = ms_to_us(OwnMs),
                    {true, {lists:flatten(MfaStr), Cnt, AccUs, OwnUs}};
                _ ->
                    false
            end
        end,
        Terms).

%% Convert milliseconds (float or integer from fprof:analyse output)
%% to microseconds (integer). OTP stores time as integer microseconds
%% and displays as ms via *0.001; round(Ms * 1000) recovers the exact
%% integer.
ms_to_us(Ms) when is_float(Ms) ->
    round(Ms * 1000);
ms_to_us(Ms) when is_integer(Ms) ->
    Ms * 1000.

%% Render per-MFA timings as a "|"-separated string, sorted
%% lexically by MFA string for a stable oracle.
%%
%%   "erlang:demonitor/1:cnt=1,acc=1,own=1|fprof_worker:is_prime/2:cnt=2207,acc=..."
render_mfa_timings(Entries) ->
    %% Sort lexically by MFA string.
    Sorted = lists:sort(fun({K1,_,_,_},{K2,_,_,_}) -> K1 =< K2 end,
                        Entries),
    Parts = [io_lib:format("~s:cnt=~w,acc=~w,own=~w",
                           [MfaStr, Cnt, AccUs, OwnUs])
             || {MfaStr, Cnt, AccUs, OwnUs} <- Sorted],
    string:join([lists:flatten(P) || P <- Parts], "|").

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
