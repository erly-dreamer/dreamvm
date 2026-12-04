%% erl_debugger breakpoint-ENUMERATION differential fixture (OTP 28+ line
%% debugger).
%%
%% Companion to erl_debugger_autohit_test, which covers the hit/suspend/resume
%% loop. THIS module covers what the debugger can see BEFORE it arms anything:
%% erl_debugger:breakpoints/1,3 enumeration and erl_debugger:breakpoint/3's
%% line-level verdict taxonomy.
%%
%% Compiled with `erlc +beam_debug_info` (recipe fixtures/autohit_gen/gen.escript)
%% so its own executable lines carry `debug_line` markers. The `Others` argument
%% names modules compiled WITHOUT that option, so one run covers both sides of
%% the `{badkey, Line}` / `{unsupported, Line}` split.
%%
%% probe/1 returns a map-free normalisation of every answer so DREAM and OTP can
%% be compared term for term without depending on map iteration order.
%%
%% LINE LAYOUT -- probe/1's literal line numbers below must stay in sync:
%%   line 35  target/1's head        -> `entry`-kind debug_line, NOT armable
%%   line 36  target/1's body        -> `line`-kind debug_line, armable
%%   line 37  blank                  -> no marker at all
-module(erl_debugger_breakpoints_test).
-export([probe/1, target/1]).

-define(HEAD_LINE, 35).
-define(BODY_LINE, 36).
-define(BLANK_LINE, 37).

%% Recursively normalise values, replacing every map with a sorted {Key, Value}
%% proplist (keys kept as-is), so printed maps are iteration-order independent.
norm(M) when is_map(M) -> lists:sort([{K, norm(V)} || {K, V} <- maps:to_list(M)]);
norm(T) when is_tuple(T) -> list_to_tuple([norm(E) || E <- tuple_to_list(T)]);
norm(L) when is_list(L) -> [norm(E) || E <- L];
norm(X) -> X.

target(X) ->
    X * 2 + 1.

probe(Others) ->
    Steps =
        [{self_all, erl_debugger:breakpoints(?MODULE)},
         {self_target, erl_debugger:breakpoints(?MODULE, target, 1)},
         {self_probe, erl_debugger:breakpoints(?MODULE, probe, 1)},
         {no_such_fun, erl_debugger:breakpoints(?MODULE, nope, 9)},
         {unloaded_1, erl_debugger:breakpoints(no_such_module_xyzzy)},
         {unloaded_3, erl_debugger:breakpoints(no_such_module_xyzzy, f, 0)},
         {arm_body, erl_debugger:breakpoint(?MODULE, ?BODY_LINE, true)},
         {armed_target, erl_debugger:breakpoints(?MODULE, target, 1)},
         {disarm_body, erl_debugger:breakpoint(?MODULE, ?BODY_LINE, false)},
         {disarmed_target, erl_debugger:breakpoints(?MODULE, target, 1)},
         {head_line, erl_debugger:breakpoint(?MODULE, ?HEAD_LINE, true)},
         {blank_line, erl_debugger:breakpoint(?MODULE, ?BLANK_LINE, true)},
         {past_eof, erl_debugger:breakpoint(?MODULE, 9999, true)},
         {unloaded_bp, erl_debugger:breakpoint(no_such_module_xyzzy, 5, true)}]
        ++ [{{other, M}, erl_debugger:breakpoints(M), erl_debugger:breakpoint(M, 5, true)}
            || M <- Others],
    norm(Steps).
