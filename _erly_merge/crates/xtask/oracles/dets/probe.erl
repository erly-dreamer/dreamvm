#!/usr/bin/env escript
%% dets/probe.erl -- canonical-implementation probe for the rizer-dets
%% differential oracle.
%%
%% Reads one DETS fixture path per line on stdin. For each fixture:
%%
%%   1. Opens the DETS file via dets:open_file/2 in read mode.
%%   2. Pulls metadata via dets:info/2 (type, keypos, no_objects,
%%      no_keys).
%%   3. Walks every active object via dets:foldl/3.
%%   4. Encodes each object via term_to_binary/1.
%%   5. Sorts the encoded bytes lexicographically (so the Rust side
%%      can reproduce the order without implementing Erlang term
%%      ordering).
%%   6. Emits one stdout line:
%%
%%        <fixture>\t<type>\t<keypos>\t<no_objects>\t<no_keys>\t<HEX1,HEX2,...>
%%
%% On error, emits:
%%        <fixture>\terror:<reason>
%%
%% See ADR 0008 for the discipline; oracle entries are committed at
%% crates/rizer-dets/tests/fixtures/dets_oracle.toml.

-mode(compile).

main([]) ->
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
    Filename = filename:basename(Path),
    try
        %% open_file/1 (the file-path form) auto-detects the type
        %% from the on-disk header. open_file/2 with a name atom
        %% and no explicit `{type, _}` option defaults to `set` and
        %% rejects bag tables with `{error, {type_mismatch, _}}`.
        {ok, Tab} = dets:open_file(Path),
        try
            %% dets:info/1 returns a small proplist; some items
            %% (notably no_keys) are only available via the
            %% per-item info/2 form.
            Type = dets:info(Tab, type),
            KeyPos = dets:info(Tab, keypos),
            NoObjs = dets:info(Tab, no_objects),
            NoKeys = dets:info(Tab, no_keys),
            Encoded = dets:foldl(
                        fun(O, Acc) -> [term_to_binary(O) | Acc] end,
                        [], Tab),
            %% Sort by lexicographic byte order. Same order Rust will
            %% reproduce after encoding via rizer_etf::encode_with_prefix.
            Sorted = lists:sort(Encoded),
            Hexes = [bin_to_hex(B) || B <- Sorted],
            io:format("~s\t~s\t~b\t~b\t~b\t~s~n",
                      [Filename,
                       atom_to_list(Type),
                       KeyPos,
                       NoObjs,
                       NoKeys,
                       string:join(Hexes, ",")])
        after
            dets:close(Tab)
        end
    catch
        Class:Reason ->
            %% Render the error on a single line so the consumer's
            %% line-count check does not trip; ~999999p is the
            %% widely-used trick for "no line wrap".
            io:format("~s\terror:~999999p:~999999p~n",
                      [Filename, Class, Reason])
    end.

bin_to_hex(B) when is_binary(B) ->
    lists:flatten([io_lib:format("~2.16.0b", [Byte])
                   || <<Byte:8>> <= B]).
