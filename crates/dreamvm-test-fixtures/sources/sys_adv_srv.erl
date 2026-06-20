%% sys ADVANCED introspection differential: callback gen_server.
%%
%% A minimal gen_server whose state is an integer counter. `ping` bumps the
%% counter and replies `pong`, so a driver can exercise `sys:statistics`,
%% `sys:log`, and `sys:replace_state` against an observable, mutable state.
%% Driven by `sys_adv_driver:run/0`.
-module(sys_adv_srv).
-behaviour(gen_server).
-export([init/1, handle_call/3, handle_cast/2]).

init([]) -> {ok, 1}.

handle_call(ping, _From, S) -> {reply, pong, S + 1};
handle_call(_Req, _From, S) -> {reply, ok, S}.

handle_cast(_Msg, S) -> {noreply, S}.
