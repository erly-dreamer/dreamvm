#!/usr/bin/env escript
%% atom_probe.erl -- Erlang side of the erly-symbols atom oracle.
%%
%% Reads atom oracle queries from stdin, one per line. Each line has
%% two tab-separated fields:
%%
%%   <hex_input>\t<encoding>
%%
%% where:
%%
%%   hex_input -- raw atom-name bytes encoded as a hex string
%%                (uppercase or lowercase digits; may be empty)
%%   encoding  -- "utf8" or "latin1"
%%
%% For each input line the script prints exactly one output line with
%% three tab-separated fields:
%%
%%   <hex_input>\t<encoding>\tok:<hex_output>     on success
%%   <hex_input>\t<encoding>\terror:<reason>      on failure
%%
%% The Rust side (`xtask gen-atom-oracle`) feeds the curated input set
%% to this script and assembles the committed oracle TOML from the
%% output. See ADR 0008 for the oracle discipline.

-mode(compile).
%% `catch binary_to_atom/2` below is a deliberate best-effort decode of
%% an arbitrary input; OTP 29 deprecates the bare `catch` form and emits
%% a deprecation warning that escript prints to stdout, which would
%% corrupt the oracle parser that reads this probe's stdout. Silence the
%% deprecation rather than reshape it; the intent (catch any failure as a
%% value) is exactly what bare catch expresses here.
-compile(nowarn_deprecated_catch).

main([]) ->
    each_line().

each_line() ->
    case io:get_line('') of
        eof ->
            ok;
        Line0 ->
            handle_line(strip_eol(Line0)),
            each_line()
    end.

handle_line("") ->
    ok;
handle_line(Line) ->
    case string:split(Line, "\t") of
        [HexIn, EncStr] ->
            Bin = list_to_binary(hex_decode(HexIn)),
            Enc = list_to_atom(EncStr),
            print_result(HexIn, EncStr, probe(Bin, Enc));
        _ ->
            io:format(standard_error, "malformed input line: ~p~n", [Line]),
            halt(1)
    end.

probe(Bin, Enc) ->
    case (catch binary_to_atom(Bin, Enc)) of
        {'EXIT', {Reason, _}} when is_atom(Reason) ->
            {error, atom_to_list(Reason)};
        Atom when is_atom(Atom) ->
            OutBin = atom_to_binary(Atom, utf8),
            {ok, hex_encode(binary_to_list(OutBin))}
    end.

print_result(HexIn, EncStr, {ok, HexOut}) ->
    io:format("~s\t~s\tok:~s~n", [HexIn, EncStr, HexOut]);
print_result(HexIn, EncStr, {error, Reason}) ->
    io:format("~s\t~s\terror:~s~n", [HexIn, EncStr, Reason]).

%% -- helpers ----------------------------------------------------------

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).

hex_decode([]) ->
    [];
hex_decode([A, B | Rest]) ->
    [list_to_integer([A, B], 16) | hex_decode(Rest)].
