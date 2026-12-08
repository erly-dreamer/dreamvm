%% SPDX-License-Identifier: Apache-2.0
-module(reentrant_sync_ready).
-export([run/1, warmup/2]).

run(Mode) ->
    Result = reentrant_sync_ready_native:result(Mode),
    true = erlang:garbage_collect(),
    Result.

warmup(0, Acc) -> Acc;
warmup(N, Acc) -> warmup(N - 1, Acc + 1).
