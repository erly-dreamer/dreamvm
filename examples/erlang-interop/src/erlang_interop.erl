-module(erlang_interop).

-export([run/0, development_snapshot/0]).

-spec run() -> {integer(), integer()}.
run() ->
    {ok, Counter} = dreamvm:spawn_native(erlang_counter, [], counter),

    %% Counter is a normal pid. The implementation happens to be Rust, but the
    %% caller uses the same request and reply tuples as any Erlang gen_server.
    {count, First} = gen_server:call(Counter, {increment, 40}),
    {count, Second} = gen_server:call(Counter, {increment, 2}),
    {First, Second}.

-spec development_snapshot() -> {atom(), binary()}.
development_snapshot() ->
    Priv = code:priv_dir(erlang_interop),
    {ok, Resource} = file:read_file(filename:join(Priv, "overlay-marker.txt")),
    {source_baseline, Resource}.
