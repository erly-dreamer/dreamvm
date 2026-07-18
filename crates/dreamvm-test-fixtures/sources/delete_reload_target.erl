%% First generation for the code deletion and reload differentials.
%%
%% The tests load this module from a code-path directory, replace that path's
%% bytecode with delete_reload_target_v2, delete the current generation, and
%% call version/0 again. Keeping both generations committed makes the tests
%% independent of an Erlang compiler at runtime.
-module(delete_reload_target).
-export([run/0, version/0]).

run() -> version().
version() -> 1.
