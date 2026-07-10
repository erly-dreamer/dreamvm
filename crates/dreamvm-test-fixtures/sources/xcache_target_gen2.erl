%% Generation 2 target for the export-call-cache reload regression (see
%% xcache_target_gen1). `pad/0` is exported ahead of `val/0` so `val/0`'s entry
%% offset differs from generation 1: a cache that served the stale generation-1
%% offset would misdispatch, not merely return a stale value. `val/0` returns 2.
-module(xcache_target_gen2).
-export([pad/0, val/0]).

pad() -> 0.
val() -> 2.
