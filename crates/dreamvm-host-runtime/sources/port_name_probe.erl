%% A registered port reports its name through `erlang:port_info/1,2`, and an
%% unregistered one answers `[]` for the keyed item.
-module(port_name_probe).
-export([registered_name/0]).

registered_name() ->
    Port = open_port({spawn, "cat"}, []),
    true = register(port_name_probe_port, Port),
    Keyed = erlang:port_info(Port, registered_name),
    Listed = lists:keyfind(registered_name, 1, erlang:port_info(Port)),
    true = unregister(port_name_probe_port),
    Unnamed = erlang:port_info(Port, registered_name),
    UnnamedListed = lists:keyfind(registered_name, 1, erlang:port_info(Port)),
    true = port_close(Port),
    {Keyed, Listed, Unnamed, UnnamedListed}.
