-module(linked_rustler_probe).
-export([held_body_state/1, increment/1]).

increment(_) -> erlang:nif_error(nif_not_loaded).

held_body_state(_) -> erlang:nif_error(nif_not_loaded).
