%% A real slave child using the corpus driver's cleared ERL_FLAGS.
-module(corpus_cookie_SUITE).
-export([all/0, inherited_slave_cookie/1]).

all() -> [inherited_slave_cookie].

inherited_slave_cookie(_Config) ->
    false = os:getenv("ERL_FLAGS"),
    [_, Host] = string:split(atom_to_list(node()), "@", all),
    Name = list_to_atom("corpus_cookie_child_" ++
                       integer_to_list(erlang:unique_integer([positive]))),
    {ok, Child} = slave:start_link(Host, Name),
    try
        Cookie = erlang:get_cookie(),
        Cookie = rpc:call(Child, erlang, get_cookie, []),
        Child = rpc:call(Child, erlang, node, []),
        true = lists:member(Child, nodes()),
        ok
    after
        slave:stop(Child)
    end.
