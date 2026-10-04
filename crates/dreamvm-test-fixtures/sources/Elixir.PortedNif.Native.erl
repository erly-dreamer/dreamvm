%% Actual selected Rustler initialization for the custom tracer oracle.
-module('Elixir.PortedNif.Native').
-export([load/0, enabled/3, trace/5, enabled_send/3, trace_send/5]).
-nifs([enabled/3, trace/5, enabled_send/3, trace_send/5]).

load() -> erlang:load_nif("selected_custom_tracer", 0).
enabled(_, _, _) -> erlang:nif_error(nif_not_loaded).
trace(_, _, _, _, _) -> erlang:nif_error(nif_not_loaded).
enabled_send(_, _, _) -> erlang:nif_error(nif_not_loaded).
trace_send(_, _, _, _, _) -> erlang:nif_error(nif_not_loaded).
