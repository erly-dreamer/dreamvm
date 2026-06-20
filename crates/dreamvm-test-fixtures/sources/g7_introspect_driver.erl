%% G7 driver: verify supervisor introspection API shapes against OTP 29.0.1.
%%
%% Covers the result shapes that callers (and tooling) depend on:
%%   - get_childspec/2 on a present id -> {ok, NormalizedSpecMap}. The
%%     supervisor normalizes the spec, filling defaults: a spec given
%%     without `modules` reports modules => [CallbackModule], and
%%     significant => false is materialized.
%%   - get_childspec/2 on a missing id -> {error, not_found}.
%%   - check_childspecs/1 on a valid spec list -> ok.
%%   - check_childspecs/1 on an invalid entry -> {error, {invalid_child_spec, Bad}}.
%%
%% OTP 29.0.1 oracle (verified live, erl -eval):
%%   get_childspec(Sup, w) ->
%%     {ok, #{id => w, restart => transient, shutdown => 5000,
%%            start => {g7_exit_worker, start_link, []},
%%            type => worker, modules => [g7_exit_worker],
%%            significant => false}}
%%   get_childspec(Sup, nope) -> {error, not_found}
%%   check_childspecs([ValidSpec]) -> ok
%%   check_childspecs([bad]) -> {error, {invalid_child_spec, bad}}
%%
%% Returns `pass` only if every shape matches; otherwise crashes.
%%
%% OTP citations:
%%   lib/stdlib/src/supervisor.erl get_childspec/2, check_childspecs/1
-module(g7_introspect_driver).
-export([run/0]).

run() ->
    {ok, Sup} = g7_transient_sup:start_link(),

    %% get_childspec/2 on a present id: normalized map with filled defaults.
    {ok, Spec} = supervisor:get_childspec(Sup, w),
    w = maps:get(id, Spec),
    transient = maps:get(restart, Spec),
    5000 = maps:get(shutdown, Spec),
    {g7_exit_worker, start_link, []} = maps:get(start, Spec),
    worker = maps:get(type, Spec),
    [g7_exit_worker] = maps:get(modules, Spec),
    false = maps:get(significant, Spec),

    %% get_childspec/2 on a missing id.
    {error, not_found} = supervisor:get_childspec(Sup, nope),

    %% check_childspecs/1 on a valid then an invalid spec.
    ValidSpec = #{id => x, start => {g7_exit_worker, start_link, []}},
    ok = supervisor:check_childspecs([ValidSpec]),
    {error, {invalid_child_spec, bad}} =
        supervisor:check_childspecs([bad]),
    pass.
