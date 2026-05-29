-module(logger_calls).
-export([emit_info/0, emit_error/0, emit_debug_below_threshold/0]).
-export([emit_error_report/0]).

%% Calls logger:info/2 with a format string and args. With the default primary
%% level (notice), info is below threshold and must be dropped before render.
emit_info() ->
    logger:info("user logged in: ~p", [alice]).

%% Calls logger:error/2. error is above the notice threshold, so it is emitted.
emit_error() ->
    logger:error("connection failed: ~p", [timeout]).

%% Calls logger:debug/1. debug is below the default threshold and is dropped.
emit_debug_below_threshold() ->
    logger:debug("noisy debug line").

%% Calls error_logger:error_report/1 -- the legacy/SASL report path that
%% gen_server/supervisor crashes flow through. Maps to level error and is
%% framed with the SASL "=ERROR REPORT=" title.
emit_error_report() ->
    error_logger:error_report([{reason, killed}, {module, my_worker}]).
