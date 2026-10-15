%% Real generated Rustler registrations supply these exact native leaves.
-module(bounded_document_perf_native).
-export([load/0, prepare/3, probe/4]).

load() -> erlang:load_nif("bounded_document_perf_native", 0).
prepare(_Case, _Left, _Right) -> erlang:nif_error(nif_not_loaded).
probe(_Case, _Left, _Right, _Witness) -> erlang:nif_error(nif_not_loaded).
