#!/usr/bin/env escript
%%! +Muatags true
%%
%% gen_instrument_fixtures.erl -- generate instrument fixture ETF files.
%%
%% Invoked as: escript <script> <scenario> <kind> <options_erl> <dest_dir>
%%
%% `<options_erl>` is an Erlang map literal (e.g.
%% "#{histogram_start => 128, histogram_width => 18}") that is parsed
%% via erl_scan/erl_parse/erl_eval. The escript sets `+Muatags true`
%% via the leading `%%!` line so the alloc_util allocators tag blocks
%% with origin atoms; without that flag instrument:allocations/1
%% returns {error, not_enabled}.

main([Scenario, Kind, OptionsSrc, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    Options = parse_options(OptionsSrc),
    %% Smoke-check the runtime actually has allocator tagging enabled.
    %% Without `+Muatags true` (set via the `%%!` line above) the BIF
    %% returns {error, not_enabled} and the captured fixture would be
    %% useless. Fail loudly here so a future maintainer regenerating
    %% on a non-tagging build does not silently commit an empty oracle.
    case instrument:allocations() of
        {ok, _} -> ok;
        Err -> erlang:error({instrument_not_tagged, Err})
    end,
    %% Brief workload to exercise allocators.
    workload(),
    Term = call_instrument(list_to_atom(Kind), Options),
    Path = filename:join(DestDir, "instrument.etf"),
    ok = file:write_file(Path, term_to_binary(Term)),
    io:format("scenario ~s kind ~s wrote ~s~n", [Scenario, Kind, Path]),
    ok.

call_instrument(allocations, Options) -> instrument:allocations(Options);
call_instrument(carriers, Options) -> instrument:carriers(Options).

parse_options(Src) ->
    {ok, Tokens, _} = erl_scan:string(Src ++ "."),
    {ok, ExprList} = erl_parse:parse_exprs(Tokens),
    {value, Value, _} = erl_eval:exprs(ExprList, []),
    Value.

workload() ->
    %% Spawn a handful of workers that allocate binaries and ETS
    %% tables briefly. Aim is enough variety to populate per-origin
    %% block-type histograms; counter values are not compared.
    Self = self(),
    Pids = [spawn(fun() -> worker(Self, N) end) || N <- lists:seq(1, 8)],
    [receive {done, P} -> ok end || P <- Pids],
    ok.

worker(Parent, _N) ->
    Bins = [crypto:strong_rand_bytes(256) || _ <- lists:seq(1, 32)],
    Tab = ets:new(rizer_instrument_workload, [set, public]),
    [ets:insert(Tab, {K, B}) || {K, B} <- lists:zip(lists:seq(1, length(Bins)), Bins)],
    ets:delete(Tab),
    erlang:garbage_collect(),
    _ = length(Bins),
    Parent ! {done, self()}.
