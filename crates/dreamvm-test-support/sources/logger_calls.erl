-module(logger_calls).
-export([call_emit_log_event/0]).

%% Calls dreamvm_internal:emit_log_event/1 with a serialized OTP log event.
%% This is the path `dreamvm_log_handler:log/2` takes; calling it
%% directly lets the unit test exercise the ring-buffer bridge without needing
%% a live `logger_server` or `persistent_term` initialisation.
%%
%% The log-event shape mirrors what `logger_backend:call_handlers/3` passes to
%% `Module:log(LogEvent, HandlerConfig)`:
%%   #{level => error, msg => {string, <<"ring buffer test">>}, meta => #{}}
call_emit_log_event() ->
    Event = #{level => error,
              msg   => {string, <<"ring buffer test via emit_log_event">>},
              meta  => #{}},
    dreamvm_internal:emit_log_event(term_to_binary(Event)).
