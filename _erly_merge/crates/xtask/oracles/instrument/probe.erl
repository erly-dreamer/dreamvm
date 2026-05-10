#!/usr/bin/env escript
%% instrument/probe.erl -- canonical-implementation probe for the
%% rizer-instrument differential oracle.
%%
%% Reads one path to an `instrument.etf` file per line on stdin.
%% Each file was written by the fixture generator as
%% `term_to_binary(instrument:allocations(...))` or
%% `term_to_binary(instrument:carriers(...))` bytes.
%%
%% Decodes via OTP's `binary_to_term/1` and emits one TSV line per
%% input. Two shapes:
%%
%%   <fixture>\tinstrument_allocations\t<histogram_start>\t<histogram_width>\t<origin_count>\t<unscanned_seen>\t<block_types>
%%   <fixture>\tinstrument_carriers\t<histogram_start>\t<histogram_width>\t<carrier_count>\t<allocator_types>\t<block_types>
%%
%% Counts (origin_count, carrier_count) drift run-to-run with NIF /
%% driver lazy-loading and allocator carrier churn; the rizer-side
%% oracle compares them as a lower bound, not an exact match. The
%% `histogram_width` value is asserted equal across every histogram
%% tuple in the term -- if the BIF ever produced asymmetric widths
%% the probe raises so the maintainer notices.
%%
%% `unscanned_seen` is a boolean (`true` iff any
%% `UnscannedSize > 0` was observed) so the absolute byte value
%% does not drift the oracle.
%%
%% `<block_types>` and `<allocator_types>` are comma-joined,
%% lex-sorted distinct atom names.
%%
%% Both fixtures are expected to be the `{ok, ...}` form. A captured
%% `{error, not_enabled}` would surface here as `error:ok_envelope`
%% so the fixture-gen step is forced to retry against a runtime
%% with allocator tagging enabled rather than silently committing
%% an oracle entry that the parser would treat as NotEnabled.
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
        Reduction = reduce(Term),
        Line = format_line(Fixture, Reduction),
        Cleaned = re:replace(lists:flatten(Line), "[ \\r\\n]+", " ",
                             [global, {return, list}]),
        io:format("~s~n", [Cleaned])
    catch
        Class:Reason ->
            ErrLine = io_lib:format("~s\terror:~w:~p", [Fixture, Class, Reason]),
            ErrCleaned = re:replace(lists:flatten(ErrLine), "[ \\r\\n]+", " ",
                                    [global, {return, list}]),
            io:format("~s~n", [ErrCleaned])
    end.

%% Allocations: {ok, {HistStart, Unscanned, OriginsMap}}.
reduce({ok, {HistStart, Unscanned, OriginsMap}})
    when is_integer(HistStart), is_integer(Unscanned), is_map(OriginsMap) ->
    Origins = maps:to_list(OriginsMap),
    OriginCount = length(Origins),
    Width = uniform_histogram_width_alloc(Origins),
    UnscannedSeen = Unscanned > 0,
    BlockTypes = collect_block_types_alloc(Origins),
    {allocations, HistStart, Width, OriginCount, UnscannedSeen, BlockTypes};
%% Carriers: {ok, {HistStart, [Carrier...]}}.
reduce({ok, {HistStart, Carriers}})
    when is_integer(HistStart), is_list(Carriers) ->
    CarrierCount = length(Carriers),
    Width = uniform_histogram_width_carrier(Carriers),
    AllocatorTypes = collect_allocator_types(Carriers),
    BlockTypes = collect_block_types_carrier(Carriers),
    {carriers, HistStart, Width, CarrierCount, AllocatorTypes, BlockTypes};
reduce(Other) ->
    erlang:error({ok_envelope, Other}).

format_line(Fixture, {allocations, HistStart, Width, OriginCount, UnscannedSeen, BlockTypes}) ->
    io_lib:format("~s\tinstrument_allocations\t~w\t~w\t~w\t~w\t~s",
                  [Fixture, HistStart, Width, OriginCount, UnscannedSeen, BlockTypes]);
format_line(Fixture, {carriers, HistStart, Width, CarrierCount, AllocatorTypes, BlockTypes}) ->
    io_lib:format("~s\tinstrument_carriers\t~w\t~w\t~w\t~s\t~s",
                  [Fixture, HistStart, Width, CarrierCount, AllocatorTypes, BlockTypes]).

%% Walk every (origin, type) histogram tuple and assert all have
%% the same arity. If they ever differ the probe raises so the
%% maintainer regenerating the oracle sees the asymmetry, rather
%% than the parser silently disagreeing on a partial sample.
uniform_histogram_width_alloc(Origins) ->
    Widths = [tuple_size(Hist)
              || {_Origin, TypesMap} <- Origins,
                 {_Type, Hist} <- maps:to_list(TypesMap),
                 is_tuple(Hist)],
    case lists:usort(Widths) of
        [] -> 0;
        [W] -> W;
        Distinct -> erlang:error({allocations_histogram_width_drift, Distinct})
    end.

uniform_histogram_width_carrier(Carriers) ->
    Widths = [tuple_size(FreeBlocks)
              || {_, _, _, _, _, FreeBlocks} <- Carriers,
                 is_tuple(FreeBlocks)],
    case lists:usort(Widths) of
        [] -> 0;
        [W] -> W;
        Distinct -> erlang:error({carriers_histogram_width_drift, Distinct})
    end.

collect_block_types_alloc(Origins) ->
    Set = lists:foldl(
        fun({_Origin, TypesMap}, Acc) ->
            maps:fold(fun(K, _, A) -> ordsets:add_element(K, A) end, Acc, TypesMap)
        end, ordsets:new(), Origins),
    string:join([atom_to_list(K) || K <- Set], ",").

collect_allocator_types(Carriers) ->
    Set = lists:foldl(
        fun({Allocator, _InPool, _Total, _Unscanned, _Allocs, _Free}, Acc) ->
            ordsets:add_element(Allocator, Acc)
        end, ordsets:new(), Carriers),
    string:join([atom_to_list(K) || K <- Set], ",").

collect_block_types_carrier(Carriers) ->
    Set = lists:foldl(
        fun({_Allocator, _InPool, _Total, _Unscanned, Allocs, _Free}, Acc) ->
            lists:foldl(
                fun({Type, _C, _S}, A) -> ordsets:add_element(Type, A) end,
                Acc, Allocs)
        end, ordsets:new(), Carriers),
    string:join([atom_to_list(K) || K <- Set], ",").

fixture_name(Path) ->
    Dir = filename:dirname(Path),
    Base = filename:basename(Dir),
    case Base of
        "" -> filename:basename(Path);
        _ -> Base
    end.
