-module(gleam_service_bridge).
-export([start/0, add/2, stop/1, start_link/0]).

start() ->
    {ok, _} = application:ensure_all_started(gleam_counter),
    put(gleam_client, self()),
    whereis(gleam_counter).

add(Service, Amount) ->
    Caller = self(),
    Caller = get(gleam_client),
    gen_server:call(Service, {add, Amount}).

stop(Service) ->
    Ref = monitor(process, Service),
    ok = application:stop(gleam_counter),
    receive
        {'DOWN', Ref, process, Service, shutdown} -> true
    after 5000 ->
        error(service_shutdown_timeout)
    end.

start_link() ->
    case application:get_env(gleam_counter, backend, native) of
        native -> dreamvm_native:spawn_link(gleam_counter_factory, {init, 0}, gleam_counter);
        otp -> gleam_counter_otp:start_link()
    end.
