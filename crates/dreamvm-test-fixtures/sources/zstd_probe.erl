%% NIF-5 differential driver: exercises the native zstd:compress/decompress
%% BIFs through real bytecode (a loaded module calling zstd:*), so the test
%% proves native-BIF-wins dispatch end to end, not just the shim in isolation.
%%
%% Each function flattens with iolist_to_binary: OTP's zstd:compress returns an
%% iolist, DREAM's returns a single binary; both flatten to the frame bytes, so
%% the driver's result is representation-independent (the differential contract).
-module(zstd_probe).
-export([roundtrip/1, comp/1, decomp/1]).

roundtrip(Bin) -> iolist_to_binary(zstd:decompress(zstd:compress(Bin))).
comp(Bin) -> iolist_to_binary(zstd:compress(Bin)).
decomp(Frame) -> iolist_to_binary(zstd:decompress(Frame)).
