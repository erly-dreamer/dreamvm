#!/usr/bin/env escript
%% cover/probe.erl -- canonical-implementation probe for the
%% rizer-cover differential oracle.
%%
%% Reads one path to a `.coverdata` file per line on stdin. For each
%% file, the probe is a faithful reimplementation of
%% `cover.erl::get_term/1`: 1-byte size prefix, optional
%% `{'$size', Size2}` indirection, ETF decode via `binary_to_term/1`.
%% This is the same code path `cover:import/1` itself drives, minus
%% the cover_server / ETS lifecycle. The differential signal we want
%% is "what does `binary_to_term/1` decode each blob to," not "what
%% does the cover_server state machine do with it" -- the parser's
%% job ends at typed bumps.
%%
%% Output: one TSV line per input:
%%
%%   <fixture_name>\tcover\t<bump_count>\t<bumps_block>
%%
%% where <bumps_block> is:
%%
%;   mod1|fun1|arity1|clause1|line1|count1;mod2|...
%%
%% Bumps are sorted lex by (module, function, arity, clause, line)
%% for deterministic ordering. The same lex order is what
%% rizer-cover's tests apply when computing the comparison key.
%% File-decl items are not emitted by the probe -- they are
%% routing scaffolding, not coverage data.
%%
%% On error:
%%   <fixture_name>\terror:<class>:<reason>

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
        Items = decode_all(Bytes),
        Bumps = [B || B <- Items, is_bump(B)],
        Sorted = lists:sort(fun bump_lt/2, Bumps),
        BumpsBlock = render_bumps(Sorted),
        io:format("~s\tcover\t~w\t~s~n", [Fixture, length(Sorted), BumpsBlock])
    catch
        Class:Reason ->
            io:format("~s\terror:~w:~p~n", [Fixture, Class, Reason])
    end.

%% ---- format reader (mirror of cover.erl::get_term/1) ----------

decode_all(Bytes) ->
    decode_all(Bytes, []).

decode_all(<<>>, Acc) ->
    lists:reverse(Acc);
decode_all(<<Size1:8, Rest/binary>>, Acc) ->
    case Rest of
        <<Bin1:Size1/binary, Tail1/binary>> ->
            case binary_to_term(Bin1) of
                {'$size', Size2} ->
                    case Tail1 of
                        <<Bin2:Size2/binary, Tail2/binary>> ->
                            Item = binary_to_term(Bin2),
                            decode_all(Tail2, [Item | Acc]);
                        _ ->
                            error({truncated_indirection, Size2, byte_size(Tail1)})
                    end;
                Item ->
                    decode_all(Tail1, [Item | Acc])
            end;
        _ ->
            error({truncated_blob, Size1, byte_size(Rest)})
    end.

%% ---- item classification + rendering ------------------------

is_bump({Bump, _Count}) when is_tuple(Bump), tuple_size(Bump) =:= 6 ->
    element(1, Bump) =:= bump;
is_bump(_) -> false.

bump_lt({{bump, M1, F1, A1, C1, L1}, _}, {{bump, M2, F2, A2, C2, L2}, _}) ->
    {M1, F1, A1, C1, L1} =< {M2, F2, A2, C2, L2}.

render_bumps([]) -> "";
render_bumps(Bumps) ->
    Pieces = [render_bump(B) || B <- Bumps],
    string:join(Pieces, ";").

render_bump({{bump, M, F, A, C, L}, Count}) ->
    lists:flatten(io_lib:format("~ts|~ts|~w|~w|~w|~w",
                                [atom_to_list(M), atom_to_list(F), A, C, L, Count])).

%% ---- helpers ---------------------------------------------------

%% Fixture name = parent directory's basename. Mirrors the cprof
%% probe's convention so the xtask side can map paths to names.
fixture_name(Path) ->
    Dir = filename:dirname(Path),
    Base = filename:basename(Dir),
    case Base of
        "" -> filename:basename(Path);
        _ -> Base
    end.
