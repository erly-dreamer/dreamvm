-module(native_extension_demo).

-export([run/0]).

-spec run() -> {non_neg_integer(), non_neg_integer(), non_neg_integer()}.
run() ->
    Counter = native_extension:new(0),

    %% The resource is an opaque BEAM term. Passing it back into another BIF
    %% reaches the same Rust allocation rather than copying its state.
    First = native_extension:add(Counter, 1),
    ok = application:set_env(native_extension_demo, increment_scale, 2),
    Second = native_extension:add(Counter, 2),
    Current = native_extension:value(Counter),
    {First, Second, Current}.
