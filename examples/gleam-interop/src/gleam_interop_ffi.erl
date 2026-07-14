-module(gleam_interop_ffi).

-export([read_priv/0]).

-spec read_priv() -> binary().
read_priv() ->
    Priv = code:priv_dir(gleam_interop),
    {ok, Resource} = file:read_file(filename:join(Priv, "overlay-marker.txt")),
    Resource.
