%% A module whose `on_load` takes a while before it accepts the load, so a
%% second load can arrive while the first image's `on_load` still runs. The
%% `on_load` process is registered as `on_load_slow_running` while it runs.
-module(on_load_slow).
-on_load(init/0).
-export([init/0, hello/0]).

init() ->
    true = register(on_load_slow_running, self()),
    receive
    after 1000 -> ok
    end.

hello() -> world.
