-module(linked_rustler_loader).
-export([load/1]).

load(Bytes) ->
    {module, linked_rustler_probe} = code:load_binary(
        linked_rustler_probe, "linked_rustler_probe.beam", list_to_binary(Bytes)),
    true.
