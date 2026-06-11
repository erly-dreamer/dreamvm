#!/usr/bin/env escript
%%! -noshell
%% vm_args_probe.erl -- Erlang side of the erly-config vm.args
%%                      differential oracle.
%%
%% Pins `parse_vm_args` against OTP's authoritative args-file parse,
%% `init:get_arguments/0`.
%%
%% Architecture:
%%   For each scenario the probe reads one base64-encoded vm.args
%%   fixture from stdin, writes it to a temp file, and boots a child
%%   OTP node with:
%%
%%     erl -args_file <tmpfile> -boot start_clean -noshell \
%%         -eval '<emit init:get_arguments() as hex>' -eval 'init:stop()'
%%
%%   The child's `init:get_arguments/0` is the OTP-authoritative parse
%%   of the args file -- exactly the values a running node sees. The
%%   child emits `term_to_binary(init:get_arguments())` as a hex line
%%   prefixed with `HEX:`; the probe extracts it and re-emits one TSV
%%   output line per input line.
%%
%%   No peer node is needed: a fresh child `erl` is the most faithful
%%   way to exercise `-args_file` end to end (the boot path that
%%   actually consumes the file), and `init:get_arguments/0` on that
%%   child is the canonical parse.
%%
%% Input format (one line per scenario):
%%   <description>\t<base64(content)>
%%     description -- human-readable label, echoed back in the oracle
%%     content     -- the literal vm.args file bytes, base64-encoded so
%%                    a multi-line fixture survives as a single stdin line
%%
%% Output format (one line per scenario):
%%   <description>\t<reply_hex>
%%     reply_hex   -- term_to_binary hex of the child's
%%                    init:get_arguments() return value
%%
%% OTP source:
%%   erts/etc/common/erlexec.c   (build_args_from_string, read_args_file)
%%   erts/preloaded/src/init.erl (get_arguments/0)
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    Lines = read_lines(),
    lists:foreach(fun run_scenario/1, Lines),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario("") ->
    ok;
run_scenario(Line) ->
    [Desc, B64] = string:split(Line, "\t", all),
    Content = base64:decode(B64),
    ReplyHex = capture_get_arguments(Content),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

%% Write `Content` to a temp args file, boot a child erl over it, and
%% return the hex of `term_to_binary(init:get_arguments())`.
capture_get_arguments(Content) ->
    TmpFile = tmp_path(),
    ok = file:write_file(TmpFile, Content),
    try
        Cmd = build_cmd(TmpFile),
        Out = os:cmd(Cmd),
        extract_hex(Out)
    after
        _ = file:delete(TmpFile)
    end.

%% Build the child-erl command line. The child emits the hex of
%% term_to_binary(init:get_arguments()) on a line prefixed with `HEX:`.
build_cmd(ArgsFile) ->
    Erl = erl_executable(),
    Eval =
        "B = term_to_binary(init:get_arguments()), "
        "io:format(\"HEX:~s~n\", "
        "[[ element(N rem 16 + 1, "
        "{$0,$1,$2,$3,$4,$5,$6,$7,$8,$9,$a,$b,$c,$d,$e,$f}) "
        "|| <<N:4>> <= B ]]), "
        "init:stop().",
    lists:flatten(
        io_lib:format(
            "~ts -args_file ~ts -boot start_clean -noshell -eval '~ts' 2>/dev/null",
            [Erl, ArgsFile, Eval]
        )
    ).

%% The `erl` we are running under, resolved from the running emulator's
%% root so the child boots the same pinned OTP.
erl_executable() ->
    filename:join([code:root_dir(), "bin", "erl"]).

%% Pull the `HEX:<hex>` line out of the child's stdout. Any other
%% output (warnings, progress) is ignored; absence of a HEX line is a
%% hard failure (we refuse to fabricate an empty oracle entry).
extract_hex(Out) ->
    Lines = string:split(Out, "\n", all),
    case [H || L <- Lines, {match, _} <- [re:run(L, "^HEX:")], H <- [strip_hex(L)]] of
        [Hex | _] -> Hex;
        [] -> error({no_hex_line, Out})
    end.

strip_hex("HEX:" ++ Rest) -> Rest.

tmp_path() ->
    Dir = case os:getenv("TMPDIR") of
        false -> "/tmp";
        D -> D
    end,
    Unique = integer_to_list(erlang:unique_integer([positive])),
    filename:join(Dir, "erly_vm_args_oracle_" ++ Unique ++ ".args").
