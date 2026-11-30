%% `'__dreamvm_dirty_typed_park'`: where the caller of an off-scheduler native
%% job parks until the job finishes.
%%
%% A native function that runs on a dirty pool traps into `await_slot/3`. The
%% VM implements it natively: the first entry submits the job and parks the
%% caller, and the wake re-enters it to return the job's result. The Erlang
%% body only runs if no native implementation is registered.
-module('__dreamvm_dirty_typed_park').
-export([await_slot/3]).
-nifs([await_slot/3]).

await_slot(_CallsiteId, _JobId, _Args) ->
    erlang:nif_error(undef).
