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
        [atoms, labeled_exports, imports, labeled_locals,
         attributes, compile_info]),
    %% beam_lib:md5/1 computes the module identity digest from significant
    %% chunk bytes. The digest is stable across compilers; two builds of the
    %% same source agree on this value. Reference: beam_lib:md5_chunks/0.
    {ok, {_Mod2, MD5}} = beam_lib:md5(Path),
    %% Docs chunk is EEP 48; not all modules have it. allow_missing_chunks
    %% lets the read succeed when absent, yielding {"Docs", missing_chunk}.
    {ok, {_Mod3, DocsChunks}} = beam_lib:chunks(Path, ["Docs"],
        [allow_missing_chunks]),
    DocsTerm = case proplists:get_value("Docs", DocsChunks) of
        missing_chunk -> undefined;
        DocsBin when is_binary(DocsBin) -> binary_to_term(DocsBin)
    end,
    %% Build a digest term and emit as ETF hex on a single line.
    BaseDigest = #{
        chunk_ids => list_chunk_ids(Path),
        atoms => proplists:get_value(atoms, Chunks, []),
        exports => proplists:get_value(labeled_exports, Chunks, []),
        imports => proplists:get_value(imports, Chunks, []),
        locals => proplists:get_value(labeled_locals, Chunks, []),
        attributes => proplists:get_value(attributes, Chunks, []),
        compile_info_present => proplists:get_value(compile_info, Chunks, undefined) =/= undefined,
        module_md5 => bin_to_hex(MD5)
    },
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
