%% callback_added_v1.erl -- v1 of the callback-added fixture pair.
%%
%% A behaviour module. v2 adds a new -callback declaration.
%% Expected v1->v2: CallbackAdded finding, Verdict::Risky.
-module(callback_added_v1).

-export([]).

-vsn(1).

-callback on_start() -> ok.
-callback on_stop() -> ok.
