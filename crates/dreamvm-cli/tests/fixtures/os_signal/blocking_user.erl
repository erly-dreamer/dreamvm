%% A `-user` module that holds kernel's start between the registration of
%% `erl_signal_server` and kernel's `erl_signal_handler:start/0`, for
%% dream_os_signal_diff.rs.
%%
%% `kernel_sup` starts `erl_signal_server` before the `user` child
%% (`kernel.erl:init/1`), and `user_sup:start_user/3` applies `start/0`
%% synchronously, so `kernel:start/2` cannot return and add kernel's handler
%% while it runs. It writes `booting` to the current directory and never
%% returns.
-module(blocking_user).
-export([start/0]).

start() ->
    ok = file:write_file("booting", <<>>),
    receive after infinity -> ok end.
