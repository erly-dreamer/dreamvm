%% Slot-exit probe: reductions and context switches per call shape.
%% Usage: erlc slot_exit_probe.erl && dreamvm erl -noshell -pa . -eval "slot_exit_probe:main(), halt()."
%% Run the same command under OTP to compare.
-module(slot_exit_probe).
-export([main/0, run/2, noop/2, id/1]).
id(X) -> X.
noop(_, _) -> ok.

%% Each kind loops N times; the loop counter keeps it a native-candidate
%% integer loop unless the kind says "trav".
run(K, N) -> go(K, N).
go(ctl, N) -> ctl(N);
go(yield, N) -> yl(N);
go(atom_arg, N) -> aa(N);
go(res_arg, N) -> ra(N, mk());
go(res_arg_flat, N) -> ra(N, {v, id(3)});
go(res_list, N) -> ra(N, [id(1), 2, 3]);
go(res_map, N) -> ra(N, #{id(a) => 1});
go(res_bin, N) -> ra(N, binary:copy(<<"x">>, 100));
go(lit_arg, N) -> la(N);
go(lit_map_arg, N) -> lm(N);
go(lit_list_arg, N) -> ll(N);
go(res_tail, N) -> rt(N, mk());
go(res_remote, N) -> rr(N, mk());
go(res_keep, N) -> rk(N, mk());
go(lit_move, N) -> lmv(N, x);
go(trav_ctl, N) -> trav(N, ctl, mk());
go(trav_res, N) -> trav(N, res, mk());
go(trav_lit, N) -> trav(N, lit, mk());
go(trav_atom, N) -> trav(N, atom, mk());
go(lit_flat2, N) -> lf2(N);
go(lit_deep, N) -> ld(N);
go(lit_list100, N) -> l100(N);
go(lit_bin, N) -> lb(N);
go(lit_in_tuple, N) -> lit(N, 0);
go(lit_two, N) -> l2(N);
go(fun_ctl, N) -> fl(N, fun() -> ok end);
go(fun_atom, N) -> fl(N, fun() -> noop(x, y) end);
go(fun_env_res, N) -> T = mk(), fl(N, fun() -> noop(T, y) end);
go(fun_env_ret, N) -> T = mk(), fl(N, fun() -> T end);
go(fun_env_int, N) -> T = id(7), fl(N, fun() -> noop(T, y) end);
go(fun_env_two, N) -> T = mk(), S = mk(), fl(N, fun() -> noop(T, S) end);
go(fun_arg_res, N) -> fa(N, fun(A) -> noop(A, y) end, mk());
go(fun_arg_ret, N) -> fa(N, fun(A) -> A end, mk()).

mk() -> {v, {id(3), a}}.
fl(0, _) -> ok; fl(N, F) -> F(), fl(N - 1, F).
fa(0, _, _) -> ok; fa(N, F, T) -> F(T), fa(N - 1, F, T).

ctl(0) -> ok; ctl(N) -> ctl(N - 1).
yl(0) -> ok; yl(N) -> erlang:yield(), yl(N - 1).
aa(0) -> ok; aa(N) -> noop(x, y), aa(N - 1).
ra(0, _) -> ok; ra(N, T) -> noop(T, y), ra(N - 1, T).
la(0) -> ok; la(N) -> noop({v, {3, a}}, y), la(N - 1).
lm(0) -> ok; lm(N) -> noop(#{a => {1, 2}, b => 2}, y), lm(N - 1).
ll(0) -> ok; ll(N) -> noop([1, 2, 3], y), ll(N - 1).
rt(0, T) -> T; rt(N, T) -> rt(N - 1, T).
rr(0, _) -> ok; rr(N, T) -> ?MODULE:noop(T, y), rr(N - 1, T).
%% the term stays live across the call in a Y register, but is not an argument
rk(0, _) -> ok; rk(N, T) -> noop(x, y), rk(N - 1, T).
%% literal moved into a register and returned, no call
lmv(0, A) -> A; lmv(N, _) -> lmv(N - 1, element(1, {{v, {3, a}}})).

lf2(0) -> ok; lf2(N) -> noop({v, 3}, y), lf2(N - 1).
ld(0) -> ok; ld(N) -> noop({a, {b, {c, {d, {e, {f, [1, 2, 3, 4, 5, 6, 7, 8]}}}}}}, y), ld(N - 1).
l100(0) -> ok; l100(N) -> noop([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100], y), l100(N - 1).
lb(0) -> ok; lb(N) -> noop(<<"hello world, this is a literal binary of some size">>, y), lb(N - 1).
lit(0, A) -> A; lit(N, _) -> lit(N - 1, {N, {v, {3, a}}}).
l2(0) -> ok; l2(N) -> noop({v, {3, a}}, {w, {4, b}}), l2(N - 1).
trav(N, K, T) -> trav_n(N div 1000, lists:seq(1, 1000), K, T).
trav_n(0, _, _, _) -> ok;
trav_n(M, L, K, T) -> t(K, L, T), trav_n(M - 1, L, K, T).
t(ctl, [_ | R], T) -> t(ctl, R, T);
t(res, [_ | R], T) -> noop(T, y), t(res, R, T);
t(lit, [_ | R], T) -> noop({v, {3, a}}, y), t(lit, R, T);
t(atom, [_ | R], T) -> noop(x, y), t(atom, R, T);
t(_, [], _) -> ok.

measure(K, N) ->
    erlang:garbage_collect(),
    {_, R0} = process_info(self(), reductions),
    {C0, _} = statistics(context_switches),
    run(K, N),
    {_, R1} = process_info(self(), reductions),
    {C1, _} = statistics(context_switches),
    {R1 - R0, C1 - C0}.

main() ->
    N = 10000,
    lists:foreach(
      fun(K) ->
              {R, C} = measure(K, N),
              io:format("~-14w red/iter ~8.2f  cs/1000 ~8.2f~n", [K, R / N, C * 1000 / N])
      end,
      [ctl, atom_arg, res_arg, res_arg_flat, res_list, res_map, res_bin, lit_arg,
       lit_map_arg, lit_list_arg, res_tail, res_remote, res_keep, lit_move, lit_flat2, lit_deep, lit_list100, lit_bin, lit_in_tuple, lit_two,
       trav_ctl, trav_res, trav_lit, trav_atom, fun_ctl, fun_atom, fun_env_res, fun_env_ret, fun_env_int, fun_env_two, fun_arg_res, fun_arg_ret]).
