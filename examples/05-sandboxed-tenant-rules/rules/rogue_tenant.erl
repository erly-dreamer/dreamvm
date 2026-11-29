%% Rules a careless or hostile tenant might upload. Each one tries
%% something the sandbox must stop.
-module(rogue_tenant).
-export([try_shell/0, spin_forever/1, binary_bomb/1]).

%% Run a shell command on the host.
try_shell() ->
    os:cmd("id").

%% Never return.
spin_forever(N) ->
    spin_forever(N + 1).

%% Allocate one binary of Bytes bytes.
binary_bomb(Bytes) ->
    binary:copy(<<0>>, Bytes).
