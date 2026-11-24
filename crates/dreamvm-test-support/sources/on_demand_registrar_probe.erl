%% Pinned OTP executes registrar start_link in net_sup and registration in
%% its net_kernel child. This real callback distinguishes those identities.
-module(on_demand_registrar_probe).
-export([start_link/0, listen_port_please/2, register_node/3]).

start_link() ->
    Child = spawn_link(fun loop/0),
    notify({registrar_start, self(), Child}),
    {ok, Child}.

loop() ->
    receive
        stop -> ok;
        _ -> loop()
    end.

listen_port_please(_Name, _Host) -> {ok, 0}.

register_node(_Name, _Port, _Family) ->
    notify({registrar_register, self()}),
    {ok, 1234}.

notify(Message) ->
    {ok, Observer} = application:get_env(kernel, registrar_observer),
    Observer ! Message.
