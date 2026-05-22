#!/usr/bin/env escript
%%! -noshell
%%
%% beam-disasm oracle probe.
%%
%% Reads .beam absolute paths (one per stdin line) and, for each,
%% captures the full beam_disasm:file/1 term as hex-encoded ETF on a
%% single stdout line, in input order. Mirrors the beam-format probe's
%% one-line-per-input I/O contract; the difference is the captured
%% value -- here it is the whole disassembly term rather than a
%% structural digest, because the disasm oracle compares the resolved
%% instruction stream value-for-value.

main(_) ->
    Lines = read_lines(),
    lists:foreach(fun process/1, Lines).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        Line ->
            case string:trim(Line) of
                "" -> read_lines();
                Trimmed -> [Trimmed | read_lines()]
            end
    end.

process(Path) ->
    {ok, Bin} = file:read_file(Path),
    Term = beam_disasm:file(Bin),
    Etf = term_to_binary(Term),
    io:format("~s~n", [bin_to_hex(Etf)]).

bin_to_hex(Bin) ->
    [hex_byte(B) || <<B>> <= Bin].

hex_byte(B) ->
    [hex_nibble(B bsr 4), hex_nibble(B band 16#0F)].

hex_nibble(N) when N < 10 -> N + $0;
hex_nibble(N) -> N - 10 + $a.
