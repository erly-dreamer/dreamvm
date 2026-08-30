%% Cross-module selected call-trace body for selected_call_trace.erl.
-module(selected_call_trace_peer).
-export([external_target/1]).

external_target(Tracer) ->
    Tracer ! {body, external_beam},
    ok.
