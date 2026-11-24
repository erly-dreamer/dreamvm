%% The BEAM module a `#[beam_module]` import in dreamvm-host-runtime's
%% embed_runtime_compile test calls from a fiber.
-module(fiber_beam_math).
-export([add_pair/2]).

add_pair(A, B) -> A + B.
