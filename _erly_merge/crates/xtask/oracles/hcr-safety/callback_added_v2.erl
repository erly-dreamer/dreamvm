%% callback_added_v2.erl -- v2 of the callback-added fixture pair.
%%
%% New -callback handle_event/1 added; existing implementing modules that
%% don't define it will crash when this behaviour dispatches to it.
%% Expected: CallbackAdded finding, Verdict::Risky.
-module(callback_added_v1).

-export([]).

-vsn(2).

-callback on_start() -> ok.
-callback on_stop() -> ok.
-callback handle_event(term()) -> ok.
