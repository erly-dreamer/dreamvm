#!/usr/bin/env escript
%%! -noshell
%% global_probe.erl -- Erlang side of the erly-global differential oracle.
%%
%% Pins the `global` query BIF decoders (`registered_names/0`,
%% `whereis_name/1`) and the mutation BIF decoders (`register_name/2`,
%% `unregister_name/1`, `re_register_name/2`, `set_lock/1`, `del_lock/1`)
%% against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. Before
%%   running scenarios it compiles and loads a long-lived looper module
%%   (`oracle_looper`) on the peer so that `global:register_name/2` can
%%   register real pids (not escript closures, which are unavailable on the
%%   peer). Four names are registered on the peer with distinct term shapes
%%   (two atoms, one tuple, one integer) so the read-side BIFs return
%%   non-trivial results. Mutation scenarios spawn a fresh peer-local pid
%%   per scenario via `oracle_looper:start/0` so they do not disturb the
%%   query-scenario registrations above.
%%
%%   For each scenario:
%%     1. Invokes the declared BIF via rpc:call(PeerNode, ...) so the raw
%%        reply carries the rpc exception-wrapping that the erly-global
%%        decoders will see.
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:
%%     registered_names        -- global:registered_names/0
%%     whereis_name_present    -- global:whereis_name(oracle_alpha)
%%                                 (registered; returns Pid)
%%     whereis_name_absent     -- global:whereis_name(oracle_absent)
%%                                 (not registered; returns `undefined`)
%%     whereis_name_tuple      -- global:whereis_name({oracle_tuple, 1})
%%                                 (tuple name; returns Pid)
%%     whereis_name_integer    -- global:whereis_name(42)
%%                                 (integer name; returns Pid)
%%     register_name_new       -- global:register_name(mut_register_new, Pid)
%%                                 (fresh name/pid pair; returns `yes`)
%%     register_name_taken     -- global:register_name(oracle_alpha, Pid)
%%                                 (name already registered to a different
%%                                 pid; returns `no`)
%%     unregister_name         -- global:unregister_name(mut_unregister_target)
%%                                 (registers, then unregisters; returns `ok`)
%%     re_register_name        -- global:re_register_name(mut_re_register_target, Pid)
%%                                 (fresh name/pid pair; returns `yes`)
%%     set_lock                -- global:set_lock({mut_lock_resource, mut_lock_requester})
%%                                 (uncontested; returns `true`)
%%     set_lock_retries_zero   -- global:set_lock(Id, Nodes, 0)
%%                                 (contested; returns `false`)
%%     del_lock                -- global:del_lock({mut_del_lock_resource, mut_del_lock_requester})
%%                                 (set then deleted; returns `true`)
%%
%%   call_arg: the name to look up, or `-` when unused.
%%
%% OTP source: lib/kernel/src/global.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% A simple looping worker module compiled and loaded on the peer.
%% Avoids escript-closure issues: peer:call/4 needs a module/function
%% reference that exists on the peer.
looper_src() ->
    "-module(oracle_looper).\n"
    "-export([start/0, loop/0, hold_lock/3]).\n"
    "start() -> spawn(fun loop/0).\n"
    "loop() -> receive stop -> ok; _ -> loop() end.\n"
    "hold_lock(Parent, Id, Nodes) ->\n"
    "    true = global:set_lock(Id, Nodes, infinity),\n"
    "    Parent ! {lock_held, self()},\n"
    "    receive release -> global:del_lock(Id, Nodes) end.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['gl_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'gl_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "gl_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => gl_oracle_peer}),
    %% Load the looper module on the peer.
    load_looper(Peer),
    %% Register three names with distinct term shapes.
    setup_names(Peer),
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

load_looper(Peer) ->
    Src = looper_src(),
    {ok, Toks, _} = erl_scan:string(Src),
    Forms = split_dots(Toks, [], []),
    {ok, Mod, Bin} = compile:forms(Forms, [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "oracle_looper.beam", Bin]),
    ok.

setup_names(Peer) ->
    %% Atom name: oracle_alpha
    PidAlpha = peer:call(Peer, oracle_looper, start, []),
    yes = peer:call(Peer, global, register_name, [oracle_alpha, PidAlpha]),
    %% Atom name: oracle_beta (second atom name for multi-name list coverage)
    PidBeta = peer:call(Peer, oracle_looper, start, []),
    yes = peer:call(Peer, global, register_name, [oracle_beta, PidBeta]),
    %% Tuple name: {oracle_tuple, 1}
    PidTuple = peer:call(Peer, oracle_looper, start, []),
    yes = peer:call(Peer, global, register_name, [{oracle_tuple, 1}, PidTuple]),
    %% Integer name: 42
    PidInt = peer:call(Peer, oracle_looper, start, []),
    yes = peer:call(Peer, global, register_name, [42, PidInt]),
    %% Give global time to propagate registrations locally.
    timer:sleep(100),
    ok.

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif, CallArg),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_bif(PeerNode, "registered_names", _) ->
    rpc:call(PeerNode, global, registered_names, []);
invoke_bif(PeerNode, "whereis_name_present", _CallArg) ->
    rpc:call(PeerNode, global, whereis_name, [oracle_alpha]);
invoke_bif(PeerNode, "whereis_name_absent", _) ->
    rpc:call(PeerNode, global, whereis_name, [oracle_absent]);
invoke_bif(PeerNode, "whereis_name_tuple", _) ->
    rpc:call(PeerNode, global, whereis_name, [{oracle_tuple, 1}]);
invoke_bif(PeerNode, "whereis_name_integer", _) ->
    rpc:call(PeerNode, global, whereis_name, [42]);
invoke_bif(PeerNode, "whereis_name_beta", _) ->
    rpc:call(PeerNode, global, whereis_name, [oracle_beta]);
invoke_bif(PeerNode, "register_name_new", _) ->
    %% Fresh name, pid holds no other global name -> yes.
    Pid = spawn_peer_local(PeerNode),
    rpc:call(PeerNode, global, register_name, [mut_register_new, Pid]);
invoke_bif(PeerNode, "register_name_taken", _) ->
    %% oracle_alpha is already registered to a different pid (setup_names)
    %% -> no.
    Pid = spawn_peer_local(PeerNode),
    rpc:call(PeerNode, global, register_name, [oracle_alpha, Pid]);
invoke_bif(PeerNode, "unregister_name", _) ->
    %% Register a throwaway name, then remove it -> ok.
    Pid = spawn_peer_local(PeerNode),
    yes = rpc:call(PeerNode, global, register_name, [mut_unregister_target, Pid]),
    rpc:call(PeerNode, global, unregister_name, [mut_unregister_target]);
invoke_bif(PeerNode, "re_register_name", _) ->
    %% Fresh name; re_register_name always returns yes, registered or not.
    Pid = spawn_peer_local(PeerNode),
    rpc:call(PeerNode, global, re_register_name, [mut_re_register_target, Pid]);
invoke_bif(PeerNode, "set_lock", _) ->
    %% Uncontested lock acquires immediately -> true.
    rpc:call(PeerNode, global, set_lock, [{mut_lock_resource, mut_lock_requester}]);
invoke_bif(PeerNode, "set_lock_retries_zero", _) ->
    %% Keep the first requester's process alive while a second requester
    %% makes one immediate attempt at the same resource.
    Resource = mut_bounded_lock_resource,
    HolderId = {Resource, mut_bounded_lock_holder},
    ContenderId = {Resource, mut_bounded_lock_contender},
    Holder = rpc:call(PeerNode, erlang, spawn,
                      [oracle_looper, hold_lock, [self(), HolderId, [PeerNode]]]),
    receive {lock_held, Holder} -> ok after 5000 -> error(lock_holder_timeout) end,
    Reply = rpc:call(PeerNode, global, set_lock, [ContenderId, [PeerNode], 0]),
    Holder ! release,
    Reply;
invoke_bif(PeerNode, "del_lock", _) ->
    %% Set the lock first (not itself the captured reply), then delete it
    %% -> true.
    true = rpc:call(PeerNode, global, set_lock,
                     [{mut_del_lock_resource, mut_del_lock_requester}]),
    rpc:call(PeerNode, global, del_lock, [{mut_del_lock_resource, mut_del_lock_requester}]).

%% Spawn a fresh long-lived pid local to the peer node via the preloaded
%% `oracle_looper` module. Local (not escript-side) so it crosses the dist
%% boundary cleanly for `register_name`/`re_register_name`.
spawn_peer_local(PeerNode) ->
    rpc:call(PeerNode, oracle_looper, start, []).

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
