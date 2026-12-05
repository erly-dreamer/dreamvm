-module(compare).
-export([
    eq/2,
    neq/2,
    lt/2,
    gt/2,
    le/2,
    ge/2,
    exact_eq/2,
    exact_neq/2,
    apply_compare/3,
    apply_compare_nontail/3,
    nested_hybrid_eq/0,
    nested_hybrid_exact_eq/0,
    nested_hybrid_order/0,
    max_numeric_first/0,
    min_numeric_first/0,
    max_nested_hybrid_first/0,
    min_nested_hybrid_first/0,
    min_first/2,
    max_first/2,
    cmp_equal/2,
    cmp_less/2,
    hybrid_key_order/0,
    record_order/0,
    capture/1,
    capture_tuple/1,
    capture_same_identity/0,
    capture_numeric_equal/0,
    capture_numeric_exact/0,
    capture_unequal/0,
    capture_distinct_identity/0,
    min_float_tie_first/0,
    max_float_tie_first/0
]).

%% Keeps the numeric-tie arguments opaque so erlc cannot fold the probes the
%% way it folds `erlang:min(1, 1.0) =:= 1` inside max_numeric_first/0.
-compile({no_inline, [id/1]}).
id(X) -> X.
eq(A, B) -> A == B.
neq(A, B) -> A /= B.
lt(A, B) -> A < B.
gt(A, B) -> A > B.
le(A, B) -> A =< B.
ge(A, B) -> A >= B.
exact_eq(A, B) -> A =:= B.
exact_neq(A, B) -> A =/= B.

%% Keep the function atom dynamic so the compiler emits Apply / ApplyLast
%% instead of folding the call back into a comparison opcode.
apply_compare(Op, A, B) -> apply(erlang, Op, [A, B]).
apply_compare_nontail(Op, A, B) -> {apply(erlang, Op, [A, B]), continued}.

%% A map larger than the Flat boundary followed by replacement and insertion
%% exercises the selected Store-plus-overlay representation. Nest one further
%% map in the replacement value so recursive equality and order must use the
%% source-free Hybrid schedule at more than one level.
hybrid(Value) ->
    Base = #{
        0 => zero, 1 => one, 2 => two, 3 => three, 4 => four, 5 => five,
        6 => six, 7 => seven, 8 => eight, 9 => nine, 10 => ten,
        11 => eleven, 12 => twelve, 13 => thirteen, 14 => fourteen,
        15 => fifteen, 16 => sixteen, 17 => seventeen, 18 => eighteen,
        19 => nineteen, 20 => twenty, 21 => twenty_one, 22 => twenty_two,
        23 => twenty_three, 24 => twenty_four, 25 => twenty_five,
        26 => twenty_six, 27 => twenty_seven, 28 => twenty_eight,
        29 => twenty_nine, 30 => thirty, 31 => thirty_one, 32 => thirty_two
    },
    Base#{16 := #{nested => Value}, 33 => inserted}.

nested_hybrid_eq() -> apply_compare('==', hybrid(1), hybrid(1.0)).
nested_hybrid_exact_eq() -> apply_compare('=:=', hybrid(1), hybrid(1.0)).
nested_hybrid_order() -> apply_compare('=<', hybrid(1), hybrid(1.0)).

max_numeric_first() -> erlang:max(1, 1.0) =:= 1.
min_numeric_first() -> erlang:min(1, 1.0) =:= 1.
max_nested_hybrid_first() ->
    First = hybrid(1),
    erlang:max(First, hybrid(1.0)) =:= First.
min_nested_hybrid_first() ->
    First = hybrid(1),
    erlang:min(First, hybrid(1.0)) =:= First.

%% The first argument survives both arithmetic ties and exact identity checks.
min_first(A, B) -> erlang:min(A, B) =:= A.
max_first(A, B) -> erlang:max(A, B) =:= A.

%% Runtime numeric-tie probes (float-first order) through the /2 exports.
%% min/max return the first argument on a numeric tie, so both report true.
%% Pinned OTP 29.1.2: true for each. The core-exec spine drives these because
%% a boxed float cannot be passed as an MFA argument there.
min_float_tie_first() -> min_first(id(1.0), id(1)).
max_float_tie_first() -> max_first(id(1.0), id(1)).

cmp_equal(A, B) -> erts_internal:cmp_term(A, B) =:= 0.
cmp_less(A, B) -> erts_internal:cmp_term(A, B) < 0.

%% Physical base/overlay order cannot choose an early value difference before
%% discovering a later differing key. The key sets choose the opposite result.
hybrid_key_order() ->
    Left = (hybrid(99))#{0 := zzz, 34 => inserted},
    Right = (hybrid(-99))#{0 := aaa, 35 => inserted},
    apply_compare('<', Left, Right).

%% Native-record field_order restores definition order, including values.
record_order() ->
    Left = records:create(order_module, order_record,
                          [{z, 1}, {a, 2}], #{is_exported => true}),
    Right = records:create(order_module, order_record,
                           [{a, 2}, {z, 1}], #{is_exported => true}),
    Left > Right.

%% Exported factory calls retain the same compiled fun identity while each
%% invocation captures the actual supplied value in its environment.
capture(Value) -> fun() -> Value end.
capture_tuple(Value) -> fun() -> {Value} end.

capture_same_identity() -> ?MODULE:capture(7) =:= ?MODULE:capture(7).
capture_numeric_equal() -> ?MODULE:capture(7) == ?MODULE:capture(7.0).
capture_numeric_exact() -> ?MODULE:capture(7) =:= ?MODULE:capture(7.0).
capture_unequal() -> ?MODULE:capture(7) == ?MODULE:capture(8.0).
capture_distinct_identity() -> ?MODULE:capture(7) == ?MODULE:capture_tuple(7.0).
