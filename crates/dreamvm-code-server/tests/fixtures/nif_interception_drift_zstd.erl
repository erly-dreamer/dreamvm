%% Synthesized drift fixture: a module whose name collides with the Tier-0
%% NIF interception for the `zstd` package, carrying an out-of-range `-vsn`.
%% Used only by nif_interception_collision.rs to drive the version-drift path;
%% it is NOT the real zstd module.
-module(zstd).
-vsn("0.0.1").
-export([dummy/0]).
dummy() -> ok.
