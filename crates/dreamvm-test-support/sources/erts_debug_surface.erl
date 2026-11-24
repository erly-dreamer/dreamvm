%% erts_debug_surface: unicode:bin_is_7bit/1, erts_debug:size_shared/1, the
%% erts_debug internal-state test interface, and the term-inspection and
%% build-feature BIFs (map_info/1, copy_shared/2, unaligned_bitstring/2,
%% dist_ext_to_term/2, lcnt_*, interpreter_size/0, disassemble/1 and the
%% normal-scheduler dirty/3 operations), printed for a differential against
%% the pinned OTP.
%%
%% OTP source: erl_unicode.c unicode_bin_is_7bit_1; erl_debug.c
%% erts_debug_size_shared_1; erl_bif_info.c erts_debug_get_internal_state_1,
%% erts_debug_set_internal_state_2 and the lcnt BIFs; erts_internal.erl
%% get_internal_state_blocked/1; erl_map.c erts_debug_map_info_1;
%% beam_debug.c copy_shared, unaligned_bitstring, interpreter_size,
%% disassemble and dirty_test; external.c erts_debug_dist_ext_to_term_2.
-module(erts_debug_surface).
-export([run/1, bin_is_7bit/0, size_shared/0, internal_state/0, map_info/0,
         copy_shared/0, unaligned_bitstring/0, dist_ext_to_term/0, build_features/0,
         id/1]).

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

%% Keys whose map hash does not depend on the atoms a VM has created, so the
%% trie has the same shape on every VM.
map_info() ->
    Ints = [maps:from_list([{K, K} || K <- lists:seq(1, N)])
            || N <- [33, 40, 100, 257, 1000, 5000]],
    Others = [maps:from_list([{K, 1} || K <- Ks])
              || Ks <- [[integer_to_binary(N) || N <- lists:seq(1, 700)],
                        [float(N) || N <- lists:seq(1, 64)],
                        [N bsl 70 || N <- lists:seq(1, 90)],
                        [[N, N] || N <- lists:seq(1, 50)]]],
    Removed = maps:without(lists:seq(1, 900), lists:nth(5, Ints)),
    [t(fun() -> erts_debug:map_info(M) end)
     || M <- Ints ++ Others ++ [Removed, #{a => 1}, #{}, not_a_map]].

copy_shared() ->
    X = {make_ref(), lists:seq(1, ?MODULE:id(20))},
    Dag = lists:foldl(fun(_, Acc) -> {Acc, Acc} end, x, lists:seq(1, ?MODULE:id(12))),
    Bin = binary:copy(<<1:8000>>),
    F = fun() -> X end,
    Terms = [42, atom, [], literal(), X, {X, X, [X | X], literal(), literal()}, Dag,
             {Bin, Bin}, 1 bsl 80, list_to_float(?MODULE:id("3.5")), {F, F}],
    [begin
         C = erts_debug:copy_shared(T, CopyLiterals),
         {CopyLiterals, C =:= T, erts_debug:size_shared(C), erts_debug:flat_size(C),
          erts_debug:same(C, T)}
     end || T <- Terms, CopyLiterals <- [false, true]]
        ++ [erts_debug:copy_shared(literal()) =:= literal(),
            t(fun() -> erts_debug:copy_shared(a, ?MODULE:id(maybe_not)) end)].

unaligned_bitstring() ->
    Srcs = [<<>>, <<1>>, <<1:3>>, <<"hello">>, <<5:13>>, binary:copy(<<"x">>, 64),
            binary:copy(<<"y">>, 65), binary:copy(<<"z">>, 300), <<255:7>>,
            element(2, split_binary(binary:copy(<<"abcdef">>, 30), 7))],
    [t(fun() ->
               U = erts_debug:unaligned_bitstring(B, O),
               {O, U =:= B, bit_size(U), binary:referenced_byte_size(U), is_binary(U)}
       end) || B <- Srcs, O <- [0, 1, 4, 7, 8]]
        ++ [t(fun() -> erts_debug:unaligned_bitstring(B, O) end)
            || {B, O} <- [{a, 1}, {<<1>>, x}, {<<1>>, -1}]].

dist_ext_to_term() ->
    T = {foo, [bar, 1], <<"bin">>, baz},
    Ext = term_to_binary(T),
    Cached = <<131, 104, 3, 82, 0, 82, 1, 97, 7>>,
    [t(fun() -> erts_debug:dist_ext_to_term(A, B) end)
     || {A, B} <- [{{}, Ext}, {{x, y}, Cached}, {{x}, Cached}, {{}, Cached},
                   {{x, 1}, Cached}, {not_tuple, Ext}, {{}, <<>>}, {{}, <<130, 97, 1>>},
                   {{}, <<131, 97, 1, 0, 0>>}, {{}, <<131, 97>>}, {{}, not_bin},
                   {{}, <<131, 97, 1, 1:3>>},
                   {list_to_tuple(lists:duplicate(255, a)), <<131, 97, 1>>},
                   {list_to_tuple(lists:duplicate(256, a)), <<131, 97, 1>>},
                   {{}, term_to_binary(T, [compressed])}]].

%% A JIT emulator without lock counting, and the dirty-test operations that do
%% not need a dirty scheduler.
build_features() ->
    [t(fun erts_debug:lcnt_clear/0), t(fun erts_debug:lcnt_collect/0),
     t(fun() -> erts_debug:lcnt_control(mask) end),
     t(fun() -> erts_debug:lcnt_control(copy_save, true) end),
     t(fun() -> erts_debug:lcnt_control(mask, [process]) end),
     erts_debug:interpreter_size(),
     erts_debug:disassemble({lists, reverse, 2}), erts_debug:disassemble(foo)]
        ++ [t(fun() -> erts_debug:dirty(A, B, C) end)
            || {A, B, C} <- [{normal, scheduler, type}, {normal, scheduler, x},
                             {normal, error, undef}, {normal, error, noproc},
                             {normal, error, badarith}, {normal, error, system_limit},
                             {normal, error, notsup}, {normal, error, foo},
                             {bogus, scheduler, type}, {normal, bogus, x}]].
