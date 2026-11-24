%% A loaded module whose name a decoded fun borrows: its code exists, but not
%% with that fun's uniq, so calling the fun is `badfun`.
-module(undefined_lambda_loaded).
-export([make/1]).

make(X) -> fun() -> {loaded, X} end.
