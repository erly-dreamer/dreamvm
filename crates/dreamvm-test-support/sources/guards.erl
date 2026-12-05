%% Exercises the type-test guard opcodes. Each BEAM type-test (is_integer,
%% is_atom, is_number, is_float, is_list, is_tuple, is_binary, is_pid,
%% is_reference, is_boolean, is_map, is_port) is a distinct opcode; testing
%% only two of them lets a wrong dispatch on the rest go undetected.
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab:927-1050 (the is_* test
%% instructions). beam_common.c:1015-1019 (function_clause when no clause's
%% guards hold).
%%
%% The original is_int/1, is_atom_/1, classify/1 are kept. Each new guard is
%% exposed as a pair of nullary functions returning the guard's boolean result
%% against an internally-constructed positive and negative term. Nullary
%% functions keep the interp oracle (integer-only arg parser) able to drive
%% every case, including those whose positive value is not an integer.
-module(guards).
-export([
    is_int/1,
    is_atom_/1,
    classify/1,
    classify_strict/1,
    is_number_true/0,
    is_number_false/0,
    is_float_true/0,
    is_float_false/0,
    is_list_true/0,
    is_list_false/0,
    is_tuple_true/0,
    is_tuple_false/0,
    is_binary_true/0,
    is_binary_false/0,
    is_pid_true/0,
    is_pid_false/0,
    is_reference_true/0,
    is_reference_false/0,
    boolean_guard/1,
    boolean_guard_repeat/2,
    is_boolean_true/0,
    is_boolean_false_atom/0,
    is_boolean_false/0,
    is_map_true/0,
    is_map_false/0,
    is_port_false/0,
    tagged_tuple/1,
    init_yregs_probe/0,
    swap_probe/0
]).

is_int(X) -> is_integer(X).
is_atom_(X) -> is_atom(X).

classify(X) when is_integer(X) -> integer;
classify(X) when is_atom(X) -> atom;
classify(_) -> other.

%% Strict variant: no catch-all clause. A non-integer, non-atom argument
%% raises error:function_clause instead of being classified `other`. A guard
%% that succeeds WRONGLY is distinguishable in classify/1 already (the typed
%% tags differ from the catch-all's `other`), so the strict variant exists to
%% make even the all-guards-failed case loud rather than silently `other`.
classify_strict(X) when is_integer(X) -> integer;
classify_strict(X) when is_atom(X) -> atom.

is_number_true() -> is_number(1.5).
is_number_false() -> is_number(x).

is_float_true() -> is_float(1.5).
is_float_false() -> is_float(7).

is_list_true() -> is_list([1, 2, 3]).
is_list_false() -> is_list({1, 2}).

is_tuple_true() -> is_tuple({1, 2}).
is_tuple_false() -> is_tuple([1, 2]).

is_binary_true() -> is_binary(<<"hi">>).
is_binary_false() -> is_binary(x).

is_pid_true() -> is_pid(self()).
is_pid_false() -> is_pid(x).

is_reference_true() -> is_reference(make_ref()).
is_reference_false() -> is_reference(x).

%% Distinct non-boolean branch results keep the compiler from rewriting this
%% guarded function into the value-producing is_boolean/1 BIF. The wrappers
%% below preserve the boolean oracle contract.
boolean_guard(X) when is_boolean(X) -> boolean_value;
boolean_guard(_) -> not_boolean_value.

is_boolean_true() -> boolean_guard(true) =:= boolean_value.
is_boolean_false_atom() -> boolean_guard(false) =:= boolean_value.
is_boolean_false() -> boolean_guard(x) =:= boolean_value.

%% Fixed-work consumer for the real is_boolean guard opcode. Values come from
%% the runtime caller so the compiler cannot fold the tested value. The values
%% list cycles while one BEAM process performs exactly Repeats guard calls.
boolean_guard_repeat([_|_]=Values, Repeats)
  when is_integer(Repeats), Repeats >= 0 ->
    boolean_guard_repeat_loop(Values, Values, Repeats, 0).

boolean_guard_repeat_loop(_Remaining, _Values, 0, TrueCount) -> TrueCount;
boolean_guard_repeat_loop([], Values, Repeats, TrueCount) ->
    boolean_guard_repeat_loop(Values, Values, Repeats, TrueCount);
boolean_guard_repeat_loop([Value|Rest], Values, Repeats, TrueCount) ->
    NextTrueCount = case boolean_guard(Value) of
                        boolean_value -> TrueCount + 1;
                        not_boolean_value -> TrueCount
                    end,
    boolean_guard_repeat_loop(Rest, Values, Repeats - 1, NextTrueCount).

is_map_true() -> is_map(#{a => 1}).
is_map_false() -> is_map(x).

%% No positive case for is_port: constructing a live port needs a driver and
%% is not stable across compiles. The false case still exercises the is_port
%% test opcode against a non-port term.
is_port_false() -> is_port(x).

%% The record test emits the dedicated `is_tagged_tuple` opcode. Keep the
%% payload observable so the compiler cannot fold the match into a literal
%% result. The runtime oracle supplies distinct arity, tag, and non-tuple
%% failures to this single record test.
tagged_tuple(Value) when is_record(Value, selected_tag, 2) -> element(2, Value);
tagged_tuple(_) -> -3.

%% Keep one local-call result live across a second call so the loader emits an
%% `init_yregs` slot clear before the first call can collect.
init_yregs_probe() ->
    Value = init_yregs_identity(41),
    init_yregs_identity(ok),
    Value.

init_yregs_identity(Value) -> Value.

%% Keep the first call result live while the saved pid becomes the next call's
%% argument. The compiler exchanges the live X and Y words with `swap`.
swap_probe() ->
    Pid = self(),
    Value = init_yregs_identity(41),
    Swapped = init_yregs_identity(Pid),
    {is_pid(Swapped), Value}.
