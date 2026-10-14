-module(linked_rustler_loader).
-export([load/1, generation/1]).

load(Bytes) ->
    Loaded = code:load_binary(
        linked_rustler_probe, "linked_rustler_probe.beam", list_to_binary(Bytes)),
    {module, linked_rustler_probe} = Loaded,
    true.

generation(Bytes) ->
    Retained = linked_rustler_probe:retained(),
    true = load(Bytes),
    {42, nif_not_loaded} = Retained(),
    true.
