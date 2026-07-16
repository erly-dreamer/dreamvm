#!/usr/bin/env escript
%%! -noshell
%% app_runtime_probe.erl -- Erlang side of the erly-app-runtime differential
%%                          oracle.
%%
%% Pins the application BIF decoder surface against a real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module.
%%   Before running scenarios it loads a synthetic test application
%%   (`oracle_app`) on the peer via `application:load/1` with a known
%%   inline AppSpec so that `get_all_key`, `get_all_env`, and `get_key`
%%   can be exercised against controlled key values.
%%
%%   For each scenario:
%%     1. Invokes the declared BIF via rpc:call(PeerNode, ...) so the
%%        raw reply carries the rpc exception-wrapping that the
%%        erly-app-runtime decoders will see.
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:
%%     which_applications   -- application:which_applications/0
%%     loaded_applications  -- application:loaded_applications/0
%%     get_all_env          -- application:get_all_env(App) where App = call_arg
%%     get_all_env_unknown  -- get_all_env on an unknown app (returns [])
%%     get_all_key          -- application:get_all_key(App) where App = call_arg
%%     get_all_key_unknown  -- get_all_key on an unknown app (returns undefined)
%%     get_application_mod  -- application:get_application(Module atom)
%%     get_key_description  -- application:get_key(App, description)
%%     get_key_vsn          -- application:get_key(App, vsn)
%%     get_key_modules      -- application:get_key(App, modules)
%%     get_key_applications -- application:get_key(App, applications)
%%     get_key_env          -- application:get_key(App, env)
%%     get_key_mod          -- application:get_key(App, mod)
%%     get_key_undefined    -- application:get_key(UnknownApp, description) = undefined
%%
%%   Mutation bifs (all drive the `sasl` application, which the standard OTP
%%   distribution ships but a bare `peer` boot does not auto-start, through
%%   an explicit load -> start -> stop -> unload -> reload lifecycle so each
%%   scenario's precondition is exactly what the previous scenario left
%%   behind -- see the `sasl` state-machine comment below):
%%     load                    -- application:load(App)
%%     unload                  -- application:unload(App)
%%     start                   -- application:start(App)
%%     ensure_started          -- application:ensure_started(App)
%%     stop                    -- application:stop(App)
%%     ensure_all_started      -- application:ensure_all_started(App)
%%     ensure_all_started_unknown -- ensure_all_started(oracle_nonexistent_app)
%%     permit_true             -- application:permit(App, true)
%%     permit_false            -- application:permit(App, false)
%%     set_env_kv              -- application:set_env(App, oracle_test_key, oracle_test_val)
%%     unset_env               -- application:unset_env(App, oracle_test_key)
%%
%%   call_arg: the atom name for the app or `-` when unused.
%%
%% `sasl` state machine (inputs.toml scenarios run in this exact order;
%% each mutation scenario's precondition is the previous mutation
%% scenario's postcondition):
%%   1. load(sasl)            unloaded         -> ok                    loaded, not started
%%   2. load(sasl)            loaded           -> {error,{already_loaded,sasl}}   unchanged
%%   3. start(sasl)           loaded, !started -> ok                    started
%%   4. ensure_started(sasl)  started          -> ok                    unchanged
%%   5. stop(sasl)            started          -> ok                    loaded, !started
%%   6. unload(sasl)          loaded, !started -> ok                    unloaded
%%   7. unload(sasl)          unloaded         -> {error,{not_loaded,sasl}}       unchanged
%%   8. ensure_all_started(sasl) unloaded      -> {ok,[sasl]}            started
%%   9. ensure_all_started(oracle_nonexistent_app) -> {error,{oracle_nonexistent_app, _}}
%%  10. permit(sasl, true)    started          -> ok                    unchanged
%%  11. permit(sasl, false)   started          -> ok                    stopped (permission false)
%%  12. set_env(sasl, oracle_test_key, oracle_test_val) -> ok            (independent of run state)
%%  13. unset_env(sasl, oracle_test_key)                -> ok            (independent of run state)
%%
%% OTP source: lib/kernel/src/application.erl,
%% lib/kernel/src/application_controller.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% The inline AppSpec loaded on the peer. Uses well-known, stable values
%% for all catalogue keys so assertions can pin the exact decoded output.
app_spec() ->
    {application, oracle_app,
     [{description, "Oracle test application"},
      {vsn, "1.2.3"},
      {id, "oracle-id-1"},
      {modules, [oracle_mod_a, oracle_mod_b]},
      {maxP, 100},
      {maxT, infinity},
      {registered, [oracle_reg_name]},
      {included_applications, []},
      {optional_applications, []},
      {applications, [kernel, stdlib]},
      {env, [{key1, hello}, {key2, 42}]},
      {mod, {oracle_mod_a, []}},
      {start_phases, [{init, []}, {go, []}]}
     ]}.

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['ar_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'ar_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "ar_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => ar_oracle_peer}),
    %% Load the synthetic oracle_app on the peer so get_all_key / get_key
    %% have controlled values to decode.
    load_oracle_app(Peer),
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

load_oracle_app(Peer) ->
    Spec = app_spec(),
    ok = peer:call(Peer, application, load, [Spec]).

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif, CallArg),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_bif(PeerNode, "which_applications", _) ->
    rpc:call(PeerNode, application, which_applications, []);
invoke_bif(PeerNode, "loaded_applications", _) ->
    rpc:call(PeerNode, application, loaded_applications, []);
invoke_bif(PeerNode, "get_all_env", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_all_env, [App]);
invoke_bif(PeerNode, "get_all_env_unknown", _) ->
    rpc:call(PeerNode, application, get_all_env, [oracle_nonexistent_app]);
invoke_bif(PeerNode, "get_all_key", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_all_key, [App]);
invoke_bif(PeerNode, "get_all_key_unknown", _) ->
    rpc:call(PeerNode, application, get_all_key, [oracle_nonexistent_app]);
invoke_bif(PeerNode, "get_application_mod", ModStr) ->
    Mod = list_to_atom(ModStr),
    rpc:call(PeerNode, application, get_application, [Mod]);
invoke_bif(PeerNode, "get_key_description", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, description]);
invoke_bif(PeerNode, "get_key_vsn", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, vsn]);
invoke_bif(PeerNode, "get_key_modules", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, modules]);
invoke_bif(PeerNode, "get_key_applications", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, applications]);
invoke_bif(PeerNode, "get_key_env", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, env]);
invoke_bif(PeerNode, "get_key_mod", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, get_key, [App, 'mod']);
invoke_bif(PeerNode, "get_key_undefined", _) ->
    rpc:call(PeerNode, application, get_key, [oracle_nonexistent_app, description]);
invoke_bif(PeerNode, "load", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, load, [App]);
invoke_bif(PeerNode, "unload", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, unload, [App]);
invoke_bif(PeerNode, "start", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, start, [App]);
invoke_bif(PeerNode, "ensure_started", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, ensure_started, [App]);
invoke_bif(PeerNode, "stop", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, stop, [App]);
invoke_bif(PeerNode, "ensure_all_started", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, ensure_all_started, [App]);
invoke_bif(PeerNode, "ensure_all_started_unknown", _) ->
    rpc:call(PeerNode, application, ensure_all_started, [oracle_nonexistent_app]);
invoke_bif(PeerNode, "permit_true", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, permit, [App, true]);
invoke_bif(PeerNode, "permit_false", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, permit, [App, false]);
invoke_bif(PeerNode, "set_env_kv", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, set_env, [App, oracle_test_key, oracle_test_val]);
invoke_bif(PeerNode, "unset_env", AppStr) ->
    App = list_to_atom(AppStr),
    rpc:call(PeerNode, application, unset_env, [App, oracle_test_key]).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
