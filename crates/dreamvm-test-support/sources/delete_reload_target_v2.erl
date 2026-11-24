%% Second generation for the code deletion and reload differentials.
%%
%% This source intentionally declares the same module as
%% delete_reload_target.erl. The fixture generator preserves the `_v2` stem on
%% disk, so both bytecode generations can be embedded and staged by one test.
-module(delete_reload_target).
-export([run/0, version/0]).

run() -> version().
version() -> 2.
