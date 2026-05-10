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
%%   <fixture>\tinstrument_allocations\t<histogram_start>\t<histogram_width>\t<origin_count>\t<unscanned_size>\t<block_types>
%%   <fixture>\tinstrument_carriers\t<histogram_start>\t<histogram_width>\t<carrier_count>\t<allocator_types>\t<block_types>
%%
%% where <block_types> and <allocator_types> are comma-joined,
%% lex-sorted distinct atom names. Counter / size *values* are not
%% compared (run-to-run drift) -- structural shape is.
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
    HistogramWidth = first_histogram_width_alloc(Origins),
    BlockTypes = collect_block_types_alloc(Origins),
    {allocations, HistStart, HistogramWidth, OriginCount, Unscanned, BlockTypes};
%% Carriers: {ok, {HistStart, [Carrier...]}}.
reduce({ok, {HistStart, Carriers}})
    when is_integer(HistStart), is_list(Carriers) ->
    CarrierCount = length(Carriers),
    HistogramWidth = first_histogram_width_carrier(Carriers),
    AllocatorTypes = collect_allocator_types(Carriers),
    BlockTypes = collect_block_types_carrier(Carriers),
    {carriers, HistStart, HistogramWidth, CarrierCount, AllocatorTypes, BlockTypes};
reduce(Other) ->
    erlang:error({ok_envelope, Other}).

format_line(Fixture, {allocations, HistStart, Width, OriginCount, Unscanned, BlockTypes}) ->
    io_lib:format("~s\tinstrument_allocations\t~w\t~w\t~w\t~w\t~s",
                  [Fixture, HistStart, Width, OriginCount, Unscanned, BlockTypes]);
format_line(Fixture, {carriers, HistStart, Width, CarrierCount, AllocatorTypes, BlockTypes}) ->
    io_lib:format("~s\tinstrument_carriers\t~w\t~w\t~w\t~s\t~s",
                  [Fixture, HistStart, Width, CarrierCount, AllocatorTypes, BlockTypes]).

first_histogram_width_alloc([]) -> 0;
first_histogram_width_alloc([{_Origin, TypesMap} | Rest]) ->
    case maps:to_list(TypesMap) of
        [] -> first_histogram_width_alloc(Rest);
        [{_Type, Hist} | _] when is_tuple(Hist) -> tuple_size(Hist);
        _ -> first_histogram_width_alloc(Rest)
    end.

first_histogram_width_carrier([]) -> 0;
first_histogram_width_carrier([{_, _, _, _, _, FreeBlocks} | _])
    when is_tuple(FreeBlocks) ->
    tuple_size(FreeBlocks);
first_histogram_width_carrier(_) -> 0.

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
