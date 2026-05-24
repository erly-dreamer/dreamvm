#!/usr/bin/env escript
%% dets/probe.erl -- canonical-implementation probe for the rizer-dets
%% differential oracle.
%%
%% Reads one DETS fixture path per line on stdin. For each fixture:
%%
%%   1. Opens the DETS file via dets:open_file/2 in read mode.
%%   2. Pulls metadata via dets:info/2 (type, keypos, no_objects,
%%      no_keys).
%%   3. Reads the 188-byte file header directly from disk to extract
%%      the 12 additional header fields not exposed by dets:info/2:
%%      freelist_pos, cookie, closed_properly, version, m, next,
%%      min_no_slots, max_no_slots, hash_method, n, buddy_counters,
%%      md5, and fl_base.
%%   4. Walks every active object via dets:foldl/3.
%%   5. Encodes each object via term_to_binary/1.
%%   6. Sorts the encoded bytes lexicographically (so the Rust side
%%      can reproduce the order without implementing Erlang term
%%      ordering).
%%   7. Emits one stdout line (all fields tab-separated):
%%
%%        <fixture>\t<type>\t<keypos>\t<no_objects>\t<no_keys>\t
%%        <freelist_pos>\t<cookie>\t<closed_properly>\t<version>\t
%%        <m>\t<next>\t<min_no_slots>\t<max_no_slots>\t<hash_method>\t
%%        <n>\t<buddy_counters_hex>\t<md5_hex>\t<fl_base>\t<HEX1,HEX2,...>
%%
%% On error, emits:
%%        <fixture>\terror:<reason>
%%
%% See ADR 0008 for the discipline; oracle entries are committed at
%% crates/rizer-dets/tests/fixtures/dets_oracle.toml.

-mode(compile).

%% ?HEADSZ from dets.hrl: 56 + 28*4 + 16 + 4 = 188.
-define(HEADSZ, 188).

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

            %% Read the 188-byte header directly for fields not exposed
            %% by dets:info/2. Layout from dets_v9.erl read_file_header/2
            %% and dets.hrl:
            %%   freelist_pos:32, cookie:32, closed_properly:32, type:32,
            %%   version:32, m:32, next:32, keypos:32, no_objects:32,
            %%   no_keys:32, min_no_slots:32, max_no_slots:32,
            %%   hash_method:32, n:32, buddy_counters:28*32,
            %%   md5:16/binary, fl_base:32
            {ok, HeaderBin} = file:read_file(Path),
            <<FreelistPos:32, Cookie:32, ClosedProperly:32, _Type2:32,
              Version:32, M:32, Next:32, _Kp:32,
              _NoObjects:32, _NoKeys:32, MinNoSlots:32, MaxNoSlots:32,
              HashMethod:32, N:32,
              BuddyBin:(28*4)/binary,
              Md5Bin:16/binary,
              FlBase:32,
              _/binary>> = HeaderBin,

            BuddyHex = bin_to_hex(BuddyBin),
            Md5Hex = bin_to_hex(Md5Bin),

            Encoded = dets:foldl(
                        fun(O, Acc) -> [term_to_binary(O) | Acc] end,
                        [], Tab),
            %% Sort by lexicographic byte order. Same order Rust will
            %% reproduce after encoding via rizer_etf::encode_with_prefix.
            Sorted = lists:sort(Encoded),
            Hexes = [bin_to_hex(B) || B <- Sorted],
            io:format("~s\t~s\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~b\t~s\t~s\t~b\t~s~n",
                      [Filename,
                       atom_to_list(Type),
                       KeyPos,
                       NoObjs,
                       NoKeys,
                       FreelistPos,
                       Cookie,
                       ClosedProperly,
                       Version,
                       M,
                       Next,
                       MinNoSlots,
                       MaxNoSlots,
                       HashMethod,
                       N,
                       BuddyHex,
                       Md5Hex,
                       FlBase,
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
