#!/usr/bin/env escript
%%! -noshell
%% code_probe.erl -- Erlang side of the erly-code differential oracle.
%%
%% Pins the `code:all_loaded/0`, `code:which/1`, `code:module_status/1,0`,
%% `code:get_path/0`, `code:get_mode/0`, `code:purge/1`, and
%% `code:soft_purge/1` BIF decoders against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. The peer
%%   already has all kernel/stdlib modules loaded from boot. Before running
%%   the purge/soft_purge scenarios the probe compiles and loads a fresh
%%   ephemeral module (`oracle_eph`) on the peer so those BIFs have a real
%%   loaded module to act on.
%%
%%   For each scenario:
%%     1. Invokes the declared BIF via rpc:call(PeerNode, ...) so the raw
%%        reply carries the rpc exception-wrapping that the erly-code
%%        decoders will see.
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:
%%     all_loaded           -- code:all_loaded/0
%%     which_present        -- code:which(kernel)      (always loaded)
%%     which_absent         -- code:which(oracle_absent_xyz)  (not loaded)
%%     which_preloaded      -- code:which(erlang)      (preloaded)
%%     module_status_loaded -- code:module_status(kernel)    (loaded)
%%     module_status_not_loaded -- code:module_status(oracle_absent_xyz)
%%     get_path             -- code:get_path/0
%%     get_mode             -- code:get_mode/0
%%     purge_no_kill        -- code:purge(oracle_eph)  (no processes; false)
%%     soft_purge_purged    -- code:soft_purge(oracle_eph2)  (true)
%%
%%   call_arg: the module atom name, or `-` when unused.
%%
%% OTP source: lib/kernel/src/code.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% A minimal module that can be loaded and immediately purged.
%% We load it once for `purge`, load a second copy for `soft_purge`.
eph_src(Name) ->
    "-module(" ++ atom_to_list(Name) ++ ").\n"
    "-export([noop/0]).\n"
    "noop() -> ok.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['code_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'code_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "code_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => code_oracle_peer}),
    %% Load two ephemeral modules: one for purge, one for soft_purge.
    load_eph(Peer, oracle_eph),
    load_eph(Peer, oracle_eph2),
    Lines = read_lines(),
    lists:foreach(fun(Line) -> run_scenario(PeerNode, Line) end, Lines),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

load_eph(Peer, Name) ->
    Src = eph_src(Name),
    {ok, Toks, _} = erl_scan:string(Src),
    Forms = split_dots(Toks, [], []),
    {ok, Mod, Bin} = compile:forms(Forms, [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, atom_to_list(Name) ++ ".beam", Bin]),
    ok.

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif, CallArg),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_bif(PeerNode, "all_loaded", _) ->
    rpc:call(PeerNode, code, all_loaded, []);
invoke_bif(PeerNode, "which_present", _) ->
    rpc:call(PeerNode, code, which, [kernel]);
invoke_bif(PeerNode, "which_absent", _) ->
    rpc:call(PeerNode, code, which, [oracle_absent_xyz]);
invoke_bif(PeerNode, "which_preloaded", _) ->
    rpc:call(PeerNode, code, which, [erlang]);
invoke_bif(PeerNode, "module_status_loaded", _) ->
    rpc:call(PeerNode, code, module_status, [kernel]);
invoke_bif(PeerNode, "module_status_not_loaded", _) ->
    rpc:call(PeerNode, code, module_status, [oracle_absent_xyz]);
invoke_bif(PeerNode, "get_path", _) ->
    rpc:call(PeerNode, code, get_path, []);
invoke_bif(PeerNode, "get_mode", _) ->
    rpc:call(PeerNode, code, get_mode, []);
invoke_bif(PeerNode, "purge_no_kill", _) ->
    %% oracle_eph was loaded once; no processes run it. purge returns false
    %% (no processes killed). The module has no old-code slot at this point
    %% so purge is a no-op that returns false.
    rpc:call(PeerNode, code, purge, [oracle_eph]);
invoke_bif(PeerNode, "soft_purge_purged", _) ->
    %% oracle_eph2 was loaded once; no processes run it. soft_purge returns
    %% true (purged, no blocking processes).
    rpc:call(PeerNode, code, soft_purge, [oracle_eph2]).

%% -- Module compilation helpers --------------------------------------------

split_dots([], _Cur, Acc) ->
    [begin {ok, F} = erl_parse:parse_form(T), F end || T <- lists:reverse(Acc)];
split_dots([{dot, _} = D | R], Cur, Acc) ->
    split_dots(R, [], [lists:reverse([D | Cur]) | Acc]);
split_dots([T | R], Cur, Acc) ->
    split_dots(R, [T | Cur], Acc).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
