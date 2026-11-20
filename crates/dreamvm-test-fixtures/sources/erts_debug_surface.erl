%% erts_debug_surface: unicode:bin_is_7bit/1, erts_debug:size_shared/1, and the
%% erts_debug internal-state test interface, printed for a differential
%% against the pinned OTP.
%%
%% OTP source: erl_unicode.c unicode_bin_is_7bit_1; erl_debug.c
%% erts_debug_size_shared_1; erl_bif_info.c erts_debug_get_internal_state_1
%% and erts_debug_set_internal_state_2; erts_internal.erl
%% get_internal_state_blocked/1.
-module(erts_debug_surface).
-export([run/1, bin_is_7bit/0, size_shared/0, internal_state/0, id/1]).

run(Entry) -> ?MODULE:Entry().

bin_is_7bit() ->
    Big = binary:copy(<<"abcdefgh">>, 16),
    <<_:3/binary, Sub:5/binary, _/binary>> = Big,
    [unicode:bin_is_7bit(B) || B <- [<<>>, <<"abc">>, <<200>>, <<1, 127, 128>>,
                                     <<1:3>>, <<"ab", 1:3>>, Big, Sub,
                                     <<Big/binary, 255>>]]
        ++ [unicode:bin_is_7bit(abc), unicode:bin_is_7bit([1, 2])].

%% Terms are built at run time, through `id/1` so that the compiler cannot
%% fold them, and only `literal/0` is a literal.
size_shared() ->
    T = list_to_tuple(?MODULE:id([1, 2])),
    L = [T, T, T],
    N = lists:seq(1, ?MODULE:id(4)),
    Nested = {N, N, [N | N]},
    F = list_to_float(?MODULE:id("1.5")),
    Floats = [F, F],
    Big = list_to_integer(?MODULE:id("123456789012345678901234567890")),
    Bigs = {Big, Big},
    M = maps:from_list([{?MODULE:id(a), T}, {b, T}]),
    [{erts_debug:size_shared(X), erts_debug:flat_size(X)}
     || X <- [T, L, Nested, Floats, Bigs, M, atom, 7, []]]
        ++ [erts_debug:size_shared(literal())].

literal() -> {lit, [1, 2, 3], {x, y}}.

id(X) -> X.

internal_state() ->
    {ok, #{level := Level}} = logger:get_handler_config(default),
    ok = logger:set_handler_config(default, level, none),
    Rows = [t(fun() -> erts_debug:get_internal_state(available_internal_state) end),
            t(fun() -> erts_debug:set_internal_state(reds_left, 1) end),
            t(fun() -> erts_internal:get_internal_state_blocked(no_such_key) end),
            t(fun() -> erts_debug:set_internal_state(available_internal_state, maybe_not) end),
            erts_debug:set_internal_state(available_internal_state, true),
            erts_debug:set_internal_state(available_internal_state, true),
            erts_debug:get_internal_state(available_internal_state),
            erts_debug:get_internal_state(force_heap_frags),
            is_integer(erts_debug:get_internal_state(reds_left)),
            erts_debug:set_internal_state(ets_force_trap, true),
            t(fun() -> erts_debug:get_internal_state(no_such_key) end),
            t(fun() -> erts_debug:get_internal_state({no_such_key, blocked}) end),
            t(fun() -> erts_debug:set_internal_state(no_such_key, 1) end),
            t(fun() -> erts_internal:get_internal_state_blocked(no_such_key) end),
            erlang:system_info(multi_scheduling),
            erts_debug:set_internal_state(available_internal_state, false),
            t(fun() -> erts_debug:get_internal_state(available_internal_state) end)],
    ok = logger:set_handler_config(default, level, Level),
    Rows.

t(F) -> try F() catch C:R -> {C, R} end.
