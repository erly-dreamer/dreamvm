-module(gleam_counter_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, ?MODULE}, ?MODULE, []).
init([]) ->
    Child = #{id => gleam_counter,
              start => {gleam_service_bridge, start_link, []},
              restart => permanent,
              shutdown => 5000,
              type => worker,
              modules => [gleam_counter_otp]},
    {ok, {#{strategy => one_for_one}, [Child]}}.
