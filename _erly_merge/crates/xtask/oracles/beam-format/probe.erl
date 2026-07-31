#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Lines = read_lines(),
    lists:foreach(fun process/1, Lines).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        Line -> [string:trim(Line) | read_lines()]
    end.

process(Path) ->
    %% Use labeled_exports / labeled_locals so each entry is a 3-tuple
    %% {Name, Arity, Label} -- the bare exports / locals variants emit
    %% 2-tuples without labels, which would prevent value-level
    %% differential checking of the label field.
    {ok, {_Mod, Chunks}} = beam_lib:chunks(Path,
        [atoms, labeled_exports, imports, labeled_locals]),
    %% beam_lib:md5/1 computes the module identity digest from significant
    %% chunk bytes. The digest is stable across compilers; two builds of the
    %% same source agree on this value. Reference: beam_lib:md5_chunks/0.
    {ok, {_Mod2, MD5}} = beam_lib:md5(Path),
    %% Read the ETF-blob chunks (Attr, CInf, Dbgi, Docs) as raw binaries so
    %% the oracle compares our erly_etf decode against OTP's binary_to_term
    %% of the same bytes. beam_lib:chunks/2 with the atom name `attributes`
    %% runs the result through attributes/1 which sorts and groups the
    %% list (beam_lib.erl attributes/1: keysort + splitwith + append), and
    %% the atom name `debug_info` runs it through anno_from_term/1 which
    %% rewrites location annotations. Reading the raw binaries bypasses
    %% both transforms so the comparison is apples-to-apples (wire order,
    %% not beam_lib-normalised).
    %% allow_missing_chunks lets the read succeed when a chunk is absent.
    {ok, {_Mod3, BlobChunks}} = beam_lib:chunks(Path,
        ["Attr", "CInf", "Dbgi", "Docs"], [allow_missing_chunks]),
    %% The `undefined` sentinel tells the oracle to skip the value-level
    %% assertion for that key, so it is emitted only for the shapes that
    %% genuinely are not ETF blobs. Both non-ETF shapes below are facts
    %% about Dbgi specifically -- an empty payload is +strip /
    %% no_debug_info, and a leading zero byte is beam_lib's encrypted-
    %% payload marker -- so both arms are guarded on the chunk id. A
    %% leading zero or an empty payload in Attr, CInf or Docs means the
    %% chunk is corrupt; the probe crashes on binary_to_term/1 rather
    %% than emitting a sentinel that would silently disable an assertion.
    Decode = fun(Key) ->
        case proplists:get_value(Key, BlobChunks) of
            missing_chunk -> undefined;
            <<>> when Key =:= "Dbgi" -> undefined;
            <<0:8, _/binary>> when Key =:= "Dbgi" -> undefined;
            Bin when is_binary(Bin) -> binary_to_term(Bin)
        end
    end,
    %% LitT is not a bare ETF blob: it carries a 4-byte marker word and an
    %% optionally zlib-compressed body of length-prefixed per-literal ETF
    %% blobs. beam_lib's `literals` chunk name runs extract_literals/1 over
    %% it, yielding [{Index, Term}] with contiguous 0-based indices
    %% (lists:enumerate(0, Literals) in beam_lib.erl). That is the
    %% structural decode to compare against, so use the named chunk here
    %% rather than the raw binary.
    {ok, {_Mod4, LitChunks}} = beam_lib:chunks(Path, [literals],
        [allow_missing_chunks]),
    Literals = case proplists:get_value(literals, LitChunks) of
        missing_chunk -> undefined;
        L when is_list(L) -> L
    end,
    %% Build a digest term and emit as ETF hex on a single line.
    BaseDigest = #{
        chunk_ids => list_chunk_ids(Path),
        atoms => proplists:get_value(atoms, Chunks, []),
        exports => proplists:get_value(labeled_exports, Chunks, []),
        imports => proplists:get_value(imports, Chunks, []),
        locals => proplists:get_value(labeled_locals, Chunks, []),
        attributes => Decode("Attr"),
        compile_info => Decode("CInf"),
        debug_info => Decode("Dbgi"),
        literals => Literals,
        module_md5 => bin_to_hex(MD5)
    },
    DocsTerm = Decode("Docs"),
    Digest = case DocsTerm of
        undefined -> BaseDigest;
        _         -> BaseDigest#{documentation => DocsTerm}
    end,
    Bin = term_to_binary(Digest),
    io:format("~s~n", [bin_to_hex(Bin)]).

list_chunk_ids(Path) ->
    {ok, _Mod, Pairs} = beam_lib:all_chunks(Path),
    [list_to_binary(Id) || {Id, _} <- Pairs].

bin_to_hex(Bin) ->
    [hex_byte(B) || <<B>> <= Bin].

hex_byte(B) ->
    [hex_nibble(B bsr 4), hex_nibble(B band 16#0F)].

hex_nibble(N) when N < 10 -> N + $0;
hex_nibble(N) -> N - 10 + $a.
