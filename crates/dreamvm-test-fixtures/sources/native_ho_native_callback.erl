%% Higher-order native external-fun dispatch probe.
%%
%% On C BEAM both callbacks resolve to the bytecode module below and return
%% #{value => 42}. DREAM's scheduler regression overlays native registrations
%% for the same MFAs: dirty/1 traps, while normal/1 returns synchronously.
-module(native_ho_native_callback).

-export([
    run_dirty/0,
    run_dirty_twice/0,
    run_normal/0,
    run_resume_error_caught/0,
    run_reverse/1
]).

run_dirty() ->
    maps:update_with(
      value,
      fun native_ho_native_target:dirty/1,
      #{value => 41}).

run_dirty_twice() ->
    First = maps:update_with(
              value,
              fun native_ho_native_target:dirty/1,
              #{value => 41}),
    Second = maps:update_with(
               value,
               fun native_ho_native_target:dirty/1,
               First),
    {First, Second}.

run_normal() ->
    maps:update_with(
      value,
      fun native_ho_native_target:normal/1,
      #{value => 41}).

run_resume_error_caught() ->
    Caught =
        try lists:filtermap(
              fun native_ho_native_target:normal/1,
              [0]) of
            _ -> unexpected
        catch
            error:_ -> caught
        end,
    {Caught, run_normal()}.

run_reverse(Value) ->
    maps:get(
      value,
      maps:update_with(
        value,
        fun lists:reverse/1,
        #{value => Value})).
