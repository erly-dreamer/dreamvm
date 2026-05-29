-module(logger_calls).
-export([emit_info/0, emit_error/0, emit_debug_below_threshold/0]).
-export([emit_error_report/0]).
-export([boot_sequence/0, get_config_call/0, get_handler_config_default/0]).
-export([update_primary_to_warning/0, add_error_logger_handler/0]).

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

%% Mimics the config/handler MFA dance that Elixir's Logger.App.start/2 runs at
%% application start (logger/app.ex). None of these may hit an undef, or the
%% Logger application crashes on the Phoenix boot path.
%%
%% Mirrors, in order: get_primary_config/0, set_primary_config/2 (level),
%% add_primary_filter/2, get_handler_config/1, remove_handler/1, add_handler/3.
boot_sequence() ->
    _Primary = logger:get_primary_config(),
    ok = logger:set_primary_config(level, notice),
    %% DREAM does not run the OTP filter chain; the filter spec is accepted as
    %% an opaque term (placeholder atom used here to avoid relying on fun-term
    %% construction in the fixture). The call must still return ok, not undef.
    ok = logger:add_primary_filter(logger_process_level, placeholder_filter),
    %% get/remove/re-add the default handler, as remove_erlang_handler does.
    HandlerResult =
        case logger:get_handler_config(default) of
            {ok, Config} ->
                ok = logger:add_handler(default, logger_std_h, Config),
                ok = logger:remove_handler(default),
                got_config;
            {error, {not_found, default}} ->
                %% No default registered yet: add one, then it round-trips.
                ok = logger:add_handler(default, logger_std_h, #{level => all}),
                no_config
        end,
    {ok, HandlerResult}.

%% Returns logger:get_config/0 so the harness can assert the OTP map shape.
get_config_call() ->
    logger:get_config().

%% Returns logger:get_handler_config/1 for a handler added in the same call,
%% proving add_handler/3 -> get_handler_config/1 round-trips the level.
get_handler_config_default() ->
    ok = logger:add_handler(my_default, logger_std_h, #{level => warning}),
    logger:get_handler_config(my_default).

%% Raises the primary threshold to warning via update_primary_config/1, then
%% logs an info event (below warning) and an error event (above). Proves the
%% update takes effect on the allow/2 gate: the info call is dropped, the error
%% call is emitted.
update_primary_to_warning() ->
    ok = logger:update_primary_config(#{level => warning}),
    logger:info("gated info line: ~p", [bob]),
    logger:error("kept error line: ~p", [boom]),
    ok.

%% error_logger:add_report_handler/1 must return ok (the SASL/gen_event report
%% handler registration path supervisors hit on first crash report).
add_error_logger_handler() ->
    error_logger:add_report_handler(my_report_handler).
