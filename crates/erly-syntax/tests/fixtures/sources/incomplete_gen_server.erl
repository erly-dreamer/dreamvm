%% incomplete_gen_server.erl -- missing init/1 callback.
-module(incomplete_gen_server).
-behaviour(gen_server).
-export([handle_call/3, handle_cast/2]).

handle_call(_, _From, State) -> {reply, ok, State}.
handle_cast(_, State) -> {noreply, State}.
