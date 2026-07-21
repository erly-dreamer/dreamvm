%% A NIF resource is reference-shaped on stock BEAM and DREAM.
%%
%% `guard_is_reference/1` exercises the `is_reference` guard opcode. The
%% dynamic helper keeps the module and function unknown inside `apply/3`, so
%% erlc cannot replace the BIF call with that same opcode. `run/0` therefore
%% covers both observable routes.
%%
%% OTP 29.0.1 oracle: resource_reference_test:run() -> pass.
-module(resource_reference_test).
-export([run/0]).

run() ->
    Resource = atomics:new(1, [{signed, true}]),
    true = guard_is_reference(Resource),
    true = dynamic_predicate(erlang, is_reference, Resource),
    pass.

guard_is_reference(Value) when is_reference(Value) -> true;
guard_is_reference(_) -> false.

dynamic_predicate(Module, Function, Value) ->
    apply(Module, Function, [Value]).
