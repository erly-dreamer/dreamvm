%% EUnit tests for the pure lease modules, run by `dreamvm test`
%% (`rebar3 eunit`).
-module(job_lease_tests).
-include_lib("eunit/include/eunit.hrl").

renewals_keep_the_lease_test_() ->
    [?_assertEqual({{busy, worker_b}, ok, [{worker_b, 1}]},
                   lease_sim_suite:timeline(Mod, healthy))
     || Mod <- [job_lease_buggy, job_lease_fenced]].

unfenced_lease_accepts_a_stale_commit_test() ->
    ?assertEqual({{granted, 2}, ok, [{worker_c, 2}, {worker_b, 1}]},
                 lease_sim_suite:timeline(job_lease_buggy, split)).

fenced_lease_refuses_a_stale_commit_test() ->
    ?assertEqual({{granted, 2}, {error, {stale_epoch, 1, 2}}, [{worker_c, 2}]},
                 lease_sim_suite:timeline(job_lease_fenced, split)).

renewal_after_expiry_is_lost_test() ->
    {{granted, 1}, Lease} = job_lease_fenced:acquire(worker_b, 0, job_lease_fenced:new(100)),
    ?assertMatch({ok, _}, job_lease_fenced:renew(worker_b, 99, Lease)),
    ?assertMatch({lost, _}, job_lease_fenced:renew(worker_b, 100, Lease)),
    ?assertMatch({lost, _}, job_lease_fenced:renew(worker_c, 50, Lease)).
