%% NIF-5 differential driver: exercises the native zstd:compress/decompress
%% BIFs through real bytecode (a loaded module calling zstd:*), so the test
%% proves native-BIF-wins dispatch end to end, not just the shim in isolation.
%%
%% Each function flattens with iolist_to_binary: OTP's zstd:compress returns an
%% iolist, DREAM's returns a single binary; both flatten to the frame bytes, so
%% the driver's result is representation-independent (the differential contract).
-module(zstd_probe).
-export([roundtrip/1, comp/1, decomp/1, roundtrip2/2, comp2/2, decomp2/1, comp_opts/2, comp_windowlog/1]).

roundtrip(Bin) -> iolist_to_binary(zstd:decompress(zstd:compress(Bin))).
comp(Bin) -> iolist_to_binary(zstd:compress(Bin)).
decomp(Frame) -> iolist_to_binary(zstd:decompress(Frame)).

%% Arity-2 surface: compress/2 honors #{compressionLevel => N}; decompress/2
%% with an empty options map == decompress/1.
roundtrip2(Bin, Level) ->
    iolist_to_binary(zstd:decompress(zstd:compress(Bin, #{compressionLevel => Level}), #{})).
comp2(Bin, Level) -> iolist_to_binary(zstd:compress(Bin, #{compressionLevel => Level})).
decomp2(Frame) -> iolist_to_binary(zstd:decompress(Frame, #{})).

%% Pass an arbitrary options map straight through -- used to exercise the
%% unsupported-option notsup path from a loaded module.
comp_opts(Bin, Opts) -> iolist_to_binary(zstd:compress(Bin, Opts)).

%% An unsupported (first-surface) option, built map-side in Erlang -> notsup.
comp_windowlog(Bin) -> iolist_to_binary(zstd:compress(Bin, #{windowLog => 20})).
