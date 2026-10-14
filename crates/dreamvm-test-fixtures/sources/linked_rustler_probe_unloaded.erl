-module(linked_rustler_probe).
-export([increment/1]).

increment(_) -> erlang:nif_error(nif_not_loaded).
