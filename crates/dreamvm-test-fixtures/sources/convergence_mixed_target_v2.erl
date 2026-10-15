%% A distinct current generation for the cached local-policy fun consumer.
%% The old closure must retain its own captured graph and defining code while
%% its remote bridge calls resolve against this generation's exports.
-module(convergence_mixed_target).
-export([cached_policy_fun/0, nested_fun_outer/0, nested_fun_bridge/1,
         nested_fun_second_bridge/1]).

cached_policy_fun() -> fun() -> current_policy_generation end.

nested_fun_outer() ->
    Retained = {outer_fun_root, lists:seq(300, 302)},
    receive {cached_policy, Resource} ->
        put(cached_policy_resource, Resource),
        Reply = ?MODULE:nested_fun_bridge(Resource),
        {self(), Reply, Retained}
    end.

nested_fun_bridge(_Resource) -> erlang:error(native_only).

nested_fun_second_bridge(_Resource) ->
    convergence_apply_mailbox:take_wait_started(nested_fun_release).
