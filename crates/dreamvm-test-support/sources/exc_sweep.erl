%% Differential exception-surface sweep: each exported `c_*/0` function
%% triggers exactly one auto-generated exception, catches it with
%% `C:R:Stk`, and returns `{C, R, {M, F, ArgsOrArity}}` -- the class atom,
%% the EXACT reason term, and the top stacktrace frame's M:F:A (with the
%% Loc slot dropped, since file/line precision is a documented bounded gap,
%% not a reason-term divergence).
%%
%% The triggering operation lives in a named helper (`*_boom`,
%% `fc_target/1`, ...) so the top frame's function name is stable and
%% unambiguous -- never the catcher. This mirrors OTP's behaviour exactly;
%% the oracle was captured live on OTP 29.0.1 (see the
%% suite_02_exc_stacktrace_sweep suite in
%% crates/dreamvm-core-jit/tests/interp_bucket_a_suites_otp29.rs).
%%
%% OTP source for the top-frame rule: erts/emulator/beam/beam_common.c
%% (save_stacktrace / build_stacktrace). BIF-raised errors name
%% `{erlang, F, Args}` with the ACTUAL argument list; bytecode-raised
%% errors name `{Module, Function, Arity}` with the arity.
-module(exc_sweep).
-export([
    c_badarg_abs/0,
    c_badarith_plus/0,
    c_badarith_div0/0,
    c_badarith_rem0/0,
    c_badmatch/0,
    c_case_clause/0,
    c_if_clause/0,
    c_try_clause/0,
    c_badmap_update/0,
    c_badmap_update_rt/0,
    c_badmap_exact_rt/0,
    c_badkey_update/0,
    c_badmap_maps_get/0,
    c_badkey_maps_get/0,
    c_badfun_call/0,
    c_badarity_fun/0,
    c_function_clause/0,
    c_system_limit_atom/0,
    c_system_limit_atom_malformed_256/0,
    c_badarg_atom_improper_after_255/0,
    c_badarg_existing_atom_malformed_256/0,
    c_undef_apply/0,
    c_throw/0,
    c_exit/0,
    c_error_1/0,
    c_error_2/0,
    c_b2a_badarg/0,
    c_l2i_badarg/0,
    c_tuple_to_list_badarg/0,
    c_hd_badarg/0,
    c_element_badarg/0,
    c_setelement_badarg/0,
    c_lists_nth_fc/0,
    c_lists_nthtail_fc/0,
    c_lists_last_fc/0
]).

%% Capture {Class, Reason, {M, F, ArgsOrArity}} from a 0-arity boom fun.
cap(Fun) ->
    try
        Fun(),
        no_exception
    catch
        C:R:S ->
            Top =
                case S of
                    [{M, F, A, _Loc} | _] -> {M, F, A};
                    _ -> S
                end,
            {C, R, Top}
    end.

c_badarg_abs() -> cap(fun() -> abs(x) end).
c_badarith_plus() -> cap(fun() -> plus_boom(1, an_atom) end).
c_badarith_div0() -> cap(fun() -> div_boom(1, 0) end).
c_badarith_rem0() -> cap(fun() -> rem_boom(5, 0) end).
c_badmatch() -> cap(fun() -> badmatch_boom(error_v) end).
c_case_clause() -> cap(fun() -> case_boom(foo) end).
c_if_clause() -> cap(fun() -> if_boom(false) end).
c_try_clause() -> cap(fun() -> try_boom(nomatch) end).
c_badmap_update() -> cap(fun() -> badmap_update_boom(not_a_map) end).
%% Runtime non-map (routed through id/1 so the compiler cannot fold the
%% type and emit a direct error/1; the put_map_assoc/exact opcode is the
%% one that must raise {badmap, Map}, not badarg).
c_badmap_update_rt() -> cap(fun() -> assoc_rt(id(not_a_map_rt)) end).
c_badmap_exact_rt() -> cap(fun() -> exact_rt(id(not_a_map_rt)) end).
c_badkey_update() -> cap(fun() -> badkey_update_boom(#{a => 1}) end).
c_badmap_maps_get() -> cap(fun() -> maps:get(k, not_a_map) end).
c_badkey_maps_get() -> cap(fun() -> maps:get(k, #{}) end).
c_badfun_call() -> cap(fun() -> badfun_boom(not_a_fun) end).
c_badarity_fun() -> cap(fun() -> badarity_boom() end).
c_function_clause() -> cap(fun() -> fc_target(nope) end).
c_system_limit_atom() -> cap(fun() -> list_to_atom(big_list(256)) end).
c_system_limit_atom_malformed_256() ->
    Name = malformed_256th_element(),
    cap(fun() -> list_to_atom(Name) end).
c_badarg_atom_improper_after_255() ->
    Name = improper_after_255(),
    cap(fun() -> list_to_atom(Name) end).
c_badarg_existing_atom_malformed_256() ->
    Name = malformed_256th_element(),
    cap(fun() -> list_to_existing_atom(Name) end).
c_undef_apply() -> cap(fun() -> apply(no_mod_xyz, no_fun, [1, 2]) end).
c_throw() -> cap(fun() -> throw_boom(my_throw) end).
c_exit() -> cap(fun() -> exit_boom(my_exit) end).
c_error_1() -> cap(fun() -> error_1_boom(boom) end).
c_error_2() -> cap(fun() -> error_2_boom() end).
c_b2a_badarg() -> cap(fun() -> binary_to_atom(<<255, 255>>, utf8) end).
c_l2i_badarg() -> cap(fun() -> list_to_integer("xyz") end).
c_tuple_to_list_badarg() -> cap(fun() -> tuple_to_list(not_a_tuple) end).
c_hd_badarg() -> cap(fun() -> hd(not_a_list) end).
c_element_badarg() -> cap(fun() -> element(5, {a, b}) end).
c_setelement_badarg() -> cap(fun() -> setelement(5, {a, b}, x) end).
%% Pure-Erlang stdlib functions DREAM registers as #[bif] for performance.
%% OTP faults them as ordinary interpreted calls, so the TOP frame names the
%% stdlib function itself ({lists, nth, [0,[a]]}, ...), NOT the caller. A BIF
%% that raised function_clause with no synthesised frame would drop this top
%% frame entirely (visible as a missing entry in rpc/erpc error stacktraces).
c_lists_nth_fc() -> cap(fun() -> lists:nth(0, [a]) end).
c_lists_nthtail_fc() -> cap(fun() -> lists:nthtail(0, not_a_list) end).
c_lists_last_fc() -> cap(fun() -> lists:last([]) end).

%% Bytecode-raise helpers: each names its own top frame (Module, Fun, Arity).
plus_boom(A, B) -> A + B.
div_boom(A, B) -> A div B.
rem_boom(A, B) -> A rem B.
badmatch_boom(V) -> {ok, X} = V, X.
case_boom(V) -> case V of bar -> 1 end.
if_boom(V) -> if V -> 1 end.
try_boom(V) ->
    try id(V) of
        matches -> ok
    catch
        _:_ -> caught
    end.
badmap_update_boom(M) -> M#{a => 1}.
assoc_rt(M) -> M#{k => 1}.
exact_rt(M) -> M#{k := 1}.
badkey_update_boom(M) -> M#{missing := 2}.
badfun_boom(F) -> F().
badarity_boom() ->
    F = fun(X) -> X end,
    F(1, 2).
fc_target(matches) -> ok.
throw_boom(V) -> throw(V).
exit_boom(V) -> exit(V).
error_1_boom(R) -> erlang:error(R).
%% error/2 attaches its Args list to its OWN frame, so error_2_boom is the
%% top frame and its arity slot is replaced by [1, 2, 3].
error_2_boom() -> erlang:error(boom, [1, 2, 3]).

id(V) -> V.
big_list(0) -> [];
big_list(N) -> [$a | big_list(N - 1)].

%% OTP checks the 255-character cap before inspecting the 256th cons CAR.
%% The atom at that position therefore cannot turn system_limit into badarg.
malformed_256th_element() ->
    lists:duplicate(255, $a) ++ [not_an_integer].

%% An improper tail after exactly 255 valid characters is not a 256th cons,
%% so it remains a malformed charlist and raises badarg.
improper_after_255() ->
    improper_after_255(255).

improper_after_255(0) -> not_a_list;
improper_after_255(N) -> [$a | improper_after_255(N - 1)].
