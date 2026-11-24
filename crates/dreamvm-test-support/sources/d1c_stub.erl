-module(d1c_stub).

-export([stub_fn/1]).

stub_fn(_Value) ->
    erlang:nif_error(undef).
