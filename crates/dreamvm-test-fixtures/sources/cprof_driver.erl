-module(cprof_driver).
-export([run/0, go/1, helper/1]).

%% Self-contained cprof differential driver.
%% Profiles its own go/1 + helper/1 under call-count tracing and returns
%% the cprof:analyse/1 structure for this module.
run() ->
    cprof:start(),
    _ = go(20),
    cprof:pause(),
    Analysis = cprof:analyse(?MODULE),
    cprof:stop(),
    Analysis.

go(0) -> 0;
go(N) -> helper(N) + go(N - 1).

helper(X) -> X * 2.
