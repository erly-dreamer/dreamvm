# Distribution RTT + io_uring (erly-owned)

- **Lever**: inter-node small-message RTT -- the async round-trip socket path.
- **Branch**: `perf/io-uring`
- **Status**: on-the-bar straddle; host-noise-dominated; **erly-owned hot path.**

## Current state

Small-msg RTT **~1.15-1.46x** (median ~1.46x, host-noise-dominated, on the bar
boundary; `status.md` "Distribution throughput"; `dreamvm-distribution.md:863`).
Large-msg wire across the 64 KiB fragmentation boundary is correct +
regression-tested. Rig: `scripts/perf-dist-throughput.sh` (DREAM `dist_storm`
client vs an `erl` rpc loop against the SAME C-BEAM `rex` responder, isolating
DREAM's dist-CLIENT cost). **The bottleneck is NOT encode allocations**
(`dreamvm-distribution.md:852-876`): the hot path is entirely in the erly crates
(`erly-rpc-tokio::AsyncClient` -> `erly-erldist-tokio::DistConnection` ->
`erly-erldist` ETF); `DistTransport` is a one-line pass-through with no leverage.
The obvious per-message zero-copy lever was implemented on erly branch
`perf-dist-small-msg-zerocopy` (`send_into` + reused read buffer) and **A/B
measured statistically identical** -- the 8-byte RTT (p50 ~16us) is dominated by
the **async round-trip machinery** (oneshot channel hop + `select!` driver loop +
read/write syscalls), not the few-hundred-ns of encode.

## Hypothesis

The residual is per-round-trip syscall + async-task-wakeup overhead, not CPU
work. io_uring (roadmap-named, v0.7) batches submission-queue socket I/O,
collapsing the per-RTT read+write syscall pair, buying on the syscall-bound 8-byte
RTT exactly where zero-copy found nothing. Secondary: the `select!` driver-loop +
oneshot hop is itself a fraction; an io_uring-native completion path could shorten
the wakeup chain.

## Sub-chunks

- **(S)** isolate the RTT cost: instrument the erly `DistConnection` poll loop to
  split syscall time vs channel-hop/`select!` time vs wakeup, on a quiesced host.
  Decides whether io_uring (syscall) or the async machinery (wakeup) dominates --
  they need different fixes.
- **(L, erly-side)** io_uring socket backend for `erly-erldist-tokio` behind a
  Linux-only feature flag, falling back to the tokio path; wire-bytes
  byte-identical (the ETF round-trip oracle + live-node test gate it). Interleaved
  A/B vs base.
- **(M, erly-side, contingent on S)** shorten the `select!`/oneshot wakeup chain
  if S attributes the residual there.

## Attribution target

`scripts/perf-dist-throughput.sh` (small msg/s C/D ratio + RTT p50/p95/p99).
**Interleaved A/B** (base vs io_uring) on a quiesced host -- single-pass is noise.

## erly-ownership boundary (load-bearing)

This is **primarily an erly change**, not a `dreamvm-distribution` one -- the RTT
path lives in `erly-rpc-tokio` / `erly-erldist-tokio` / `erly-erldist`. Per the
erly-pool pattern (erly is a path-dep; direct edits break in-flight dreamvm
builds), io_uring work goes through `~/projects/erly/.claude/agent-pool/slot-*`.
The dreamvm side is only the rig + the verdict.

## Risks

Host-noise dominance -- a marginal win is easily inside the noise band (the
zero-copy A/B already hit this wall); needs a quiesced box + interleaved A/B.
io_uring is Linux-only -- clean feature-gated fallback so non-Linux + CI still
build.

## Dependencies / sequencing

erly agent-pool boundary. Linux io_uring. The ETF round-trip oracle + live-node
test (wire-byte gate). Low priority / late v0.7 (it's a marginal number).

## Safe/unsafe

io_uring crates (`io-uring`, `tokio-uring`) carry `unsafe` at the submission/
completion-queue boundary -- ADR 0009 per-crate feature gate (default off,
Linux-only) + >=20% criterion evidence on the RTT workload, AND the win must clear
the A/B noise band to justify the unsafe surface. If chunk S attributes the
residual to the async machinery rather than syscalls, the safe wakeup-chain chunk
is the better lever. **Gate the unsafe on the measurement, not vice versa.**
