%% Drives the native public_key CA-cache leaves through real bytecode.
%%
%% The cache belongs to the VM. Tests keep two scheduler runtimes alive and
%% interleave these calls to prove that clearing one cache cannot clear the
%% other.
-module(cacerts_vm_isolation_probe).
-export([load/1, clear/0]).

load(Path) ->
    public_key:cacerts_load([Path]).

clear() ->
    public_key:cacerts_clear().
