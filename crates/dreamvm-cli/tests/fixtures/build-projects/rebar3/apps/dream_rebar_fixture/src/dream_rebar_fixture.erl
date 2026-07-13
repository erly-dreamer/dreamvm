-module(dream_rebar_fixture).
-export([answer/0, probe/0]).

answer() -> dream_rebar_dep:answer().

probe() ->
    Priv = code:priv_dir(dream_rebar_fixture),
    {ok, Message} = file:read_file(filename:join(Priv, "message.txt")),
    {answer(), Message}.
