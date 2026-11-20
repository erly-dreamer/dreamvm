%% The driver stays in bytecode; both recursive modules have admitted native text.
-module(jit_nested_external_drv).
-export([entry/1]).

entry(N) -> jit_nested_external_a:descend(N).
