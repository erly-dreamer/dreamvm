%% A custom epmd_module that never contacts EPMD: it registers nothing and
%% resolves every peer from the kernel environment, reporting each resolution
%% call and the process that made it to `resolver_observer`, when one is set.
%%
%% `resolver_mode` selects the `address_please/3` answer: `full` names the
%% address and port, `split` names only the address so `port_please/2` must
%% answer the port, and `refuse` resolves nothing.
-module(address_resolver_probe).
-export([start_link/0, listen_port_please/2, register_node/3,
         address_please/3, port_please/2]).

start_link() ->
    ignore.

listen_port_please(_Name, _Host) ->
    {ok, 0}.

%% `resolver_register` set to `block` holds registration until the process is
%% killed, so a test can stop `net_kernel` in the middle of its start.
register_node(_Name, _Port, _Family) ->
    case application:get_env(kernel, resolver_register) of
        {ok, block} ->
            notify({register_node, self()}),
            receive after infinity -> ok end;
        _ ->
            {ok, 1}
    end.

address_please(Name, Host, Family) ->
    notify({address_please, self(), Name, Host, Family}),
    case application:get_env(kernel, resolver_mode) of
        {ok, full} -> {ok, {127, 0, 0, 1}, peer_port(), 6};
        {ok, split} -> {ok, {127, 0, 0, 1}};
        {ok, refuse} -> {error, nxdomain}
    end.

port_please(Name, Ip) ->
    notify({port_please, self(), Name, Ip}),
    {port, peer_port(), 6}.

peer_port() ->
    {ok, Port} = application:get_env(kernel, resolver_peer_port),
    Port.

notify(Message) ->
    case application:get_env(kernel, resolver_observer) of
        {ok, Observer} -> Observer ! Message;
        undefined -> ok
    end.
