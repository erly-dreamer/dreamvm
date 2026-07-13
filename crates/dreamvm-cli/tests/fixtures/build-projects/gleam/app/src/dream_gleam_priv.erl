-module(dream_gleam_priv).
-export([read/0]).

read() ->
    Priv = code:priv_dir(dream_gleam_fixture),
    {ok, Message} = file:read_file(filename:join(Priv, "message.txt")),
    Message.
