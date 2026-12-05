%% GENERAL (non-self) tail-call chain -- the S3e general-tail-call workload.
%%
%% WHY THIS EXISTS: the JIT call-path perf harness needs a workload that
%% isolates the S3e *general* tail-call lever, distinct from the S3b SELF-tail
%% loop (`gc_stress:run/2`, which tail-calls the SAME function) and the
%% NON-tail SCC recursion (`rec_mutual`, which does work after the call).
%%
%% `ping/2` tail-calls `pong/2` and `pong/2` tail-calls `ping/2` -- each a
%% `call_only` to a DIFFERENT local function (a general tail call), never a
%% self-call and never a body-recursion. This is the canonical tail-heavy
%% call chain: every iteration crosses a function boundary via a tail call
%% with zero frame growth. All arithmetic is fixnum (Tier-2 fast path).
%%
%% run(N) = N  (each ping/pong step adds 1 to the accumulator, N steps total).
%% Deterministic, and a fixnum for the benchmark's input range: the committed
%% `scripts/perf-throughput.sh` inputs fit inside both runtimes' small-integer
%% ranges; the result is a plain integer so the script can compare it
%% verbatim to OTP.
-module(jit_tailchain).
-export([run/1]).

run(N) when is_integer(N), N >= 0 -> ping(N, 0).

ping(0, Acc) -> Acc;
ping(N, Acc) when N > 0 -> pong(N - 1, Acc + 1).

pong(0, Acc) -> Acc;
pong(N, Acc) when N > 0 -> ping(N - 1, Acc + 1).
