%% DREAM-shipped OTP logger handler.
%%
%% Registered via `logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{})`
%% at DREAM daemon startup (and in any test helper that boots `:logger`). Receives
%% every log event that passes `logger_backend`'s filter chain and forwards it to
%% the DREAM ring buffer + tracing bridge via the native BIF
%% `dreamvm_internal:emit_log_event/1`. The event is serialized in BEAM so
%% the native bridge never borrows a resident process map.
%%
%% The source lives at `crates/dreamvm-host-runtime/sources/dreamvm_log_handler.erl`.
%% The compiled `.beam` fixture is regenerated via `cargo xtask gen-fixtures`
%% against the `mise.toml`-pinned OTP and committed to
%% `crates/dreamvm-host-runtime/fixtures/dreamvm_log_handler.beam`.
%%
%% OTP logger handler contract (`logger` module doc, `logger:add_handler/3`):
%%   - `adding_handler/1`   -- called by `logger_server` when the handler is added;
%%                             must return `{ok, Config}` or `{error, Reason}`.
%%   - `removing_handler/1` -- called by `logger_server` when the handler is removed.
%%   - `log/2`              -- called by `logger_backend:call_handlers/3` for each
%%                             event that passes level + filter checks.
%%                             LogEvent = #{level, msg, meta}; Config = handler config map.
-module(dreamvm_log_handler).

-export([log/2, adding_handler/1, removing_handler/1]).

%% Forward each allowed event to DREAM's host logging bridge.
-spec log(logger:log_event(), logger:handler_config()) -> ok.
log(LogEvent, _Config) ->
    dreamvm_internal:emit_log_event(term_to_binary(LogEvent)).

-spec adding_handler(logger:handler_config()) -> {ok, logger:handler_config()}.
adding_handler(Config) ->
    {ok, Config}.

-spec removing_handler(logger:handler_config()) -> ok.
removing_handler(_Config) ->
    ok.
