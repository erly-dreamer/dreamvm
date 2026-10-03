%% Selected profile, monitor and timer producers for scheduler routing tests.
-module(runtime_authority_routes).
-export([profile/1, clear_profile/0, monitor/2, clear_monitor/0, timer/1]).

profile(Target) -> erlang:system_profile(Target, [runnable_procs, scheduler]).
clear_profile() -> erlang:system_profile(undefined, []).
monitor(Target, Flag) -> erlang:system_monitor(Target, [Flag]).
clear_monitor() -> erlang:system_monitor(undefined).
timer(Target) -> erlang:start_timer(0, Target, 99).
