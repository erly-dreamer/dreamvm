%% One module name with two bodies, so two VMs can each load their own
%% `iso_probe` (dreamvm-host-runtime's per-VM isolation test). gen.escript
%% compiles it once per `VAL`.
-module(iso_probe).
-export([val/0]).

val() -> ?VAL.
