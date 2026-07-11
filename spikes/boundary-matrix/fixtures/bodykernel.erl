%% Standalone body-kernel: the per-iteration body cost with NO hop, NO gen_server.
%% kernel/2 is byte-identical in semantics to the Rust m5floor kernel:
%%   acc = (acc*1000003 + k) band 16#FFFFFFFF   (fixnum range on both VMs)
%% run(N, M) runs the M-iteration kernel N times; measure two (N,M) points and
%% subtract to isolate instructions per kernel iteration.
-module(bodykernel).
-export([run/2]).

run(N, M) ->
    loop(N, M, 0).

loop(0, _M, Acc) -> Acc;
loop(N, M, _Acc) when N > 0 ->
    R = kernel(0, M),
    loop(N - 1, M, R).

kernel(Acc, 0) -> Acc;
kernel(Acc, K) when K > 0 ->
    kernel((Acc * 1000003 + K) band 16#FFFFFFFF, K - 1).
