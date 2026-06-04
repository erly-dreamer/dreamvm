# DREAM v0.5 performance posture

The honest performance picture at v0.5. This document exists because the
v0.5 performance claim "competitive by v0.5" was not citable. The single
published number is the cold-start baseline; everything else is explicitly
unmeasured.

Cross-reference: `docs/stewardship/performance-bar.md` for the milestone
performance principles and re-baseline rationale.

---

## The one published number: cold-start baseline

**v0.5 cold-start: ~1030ms** (wall-clock from daemon spawn to first TCP
connection on the Phoenix endpoint port).

Measurement conditions:
- **What is measured:** time from `Command::spawn` of a release-build
  `dreamvm-cli daemon` to the first successful `TcpStream::connect` on
  the Phoenix endpoint port.
- **Variant:** dist-less single-daemon (no EPMD registration, no TLS dist
  listener). This is the simplest representative shape; it isolates the
  boot path from dist-setup overhead.
- **Configuration:** full Phoenix application stack (`kernel` -> `stdlib`
  -> `crypto` -> `ssl` -> `elixir` -> `logger` -> `phoenix` -> `bandit`
  -> the acceptance app), all modules loaded lazily from `.beam` files.
- **Build:** release binary (`cargo build --release`).
- **Test:** `crates/dreamvm-acceptance/tests/perf.rs`, test
  `g3a_cold_start_under_threshold`, run under `just acceptance`.
- **Hardware:** recorded on a developer machine under the v0.5 readiness
  walk; not a CI median. See `docs/process/v0.5-readiness-walk.md`.

**The v0.5 original bar was <100ms.** The measured ~1030ms is ~10x over
that bar. The bar has been re-baselined to v0.6 per the readiness walk
decision; see `docs/stewardship/performance-bar.md` *Re-baseline rationale*.

**Why 1030ms?** The dominant cost is the boot path interpreting real OTP
`application:ensure_all_started/1` against a fresh DREAM interpreter. The
boot sequence runs approximately 9000+ BEAM instructions per scheduler slot
before the endpoint binds. Closing the gap needs either AOT prebake of the
OTP boot script or the Tier 2 JIT lifting the boot path; both are v0.6
substrate work.

---

## Benchmark methodology

The cold-start measurement lives in the acceptance test suite:

    RUSTFLAGS="--cfg acceptance" cargo test \
      -p dreamvm-acceptance --test perf -- --nocapture

The test polls the endpoint port with a 5ms connect timeout and 1ms sleep
between attempts, recording wall-clock elapsed from spawn to first success.
It prints the elapsed time on every run so the trajectory toward the bar
is visible in CI logs.

There is no Criterion harness for cold-start (it is an OS-process workload,
not a micro-benchmark). The per-crate Criterion benchmarks (in `benches/`
subdirectories of `dreamvm-interp`, `dreamvm-bif-erlang`, `dreamvm-mailbox`,
`dreamvm-gc`) measure hot-path dispatch, BIF throughput, mailbox scan, and
GC pause at the micro level. They are not part of `just preflight` (compile
and clippy gate the bench code; execution is per-milestone):

    cargo bench -p dreamvm-interp -p dreamvm-bif-erlang \
      -p dreamvm-mailbox -p dreamvm-gc

v0.2 baselines from the Criterion harness have not yet been committed. The
bench files compile and pass the gate; numbers pending the first full bench
run.

---

## What is NOT measured

DREAM does not yet have a published throughput or latency-under-load number
to cite. The single published number is the v0.5 cold-start baseline.

| Measurement | Status |
| ----------- | ------ |
| Cold-start time | Measured; ~1030ms at v0.5 (see above) |
| Throughput vs C BEAM (PubSub, WebSocket) | Not measured (v0.6 work) |
| Request latency p50/p95/p99 | Not measured (v0.6 work) |
| Scheduler tail latency | Not measured (v0.6 work) |
| GC pause distribution (live workload) | Not measured; Criterion harness exists for synthetic inputs |
| Memory footprint vs C BEAM | Not measured (v0.6 work) |

The throughput half of the v0.5 bar (<=1.5x C BEAM) requires a companion
shell harness (`scripts/perf-throughput.sh`) that spawns `mix phx.server`
(C BEAM oracle) alongside `dreamvm-cli` and runs a synthetic WebSocket
broadcast load. That harness is v0.6 scope. The designed methodology:
N=100 WebSocket clients each subscribed to a topic; one publisher sends
M=10,000 messages; p50/p95/p99 broadcast latency and total throughput
measured on each runtime; ratio computed and recorded.

Until that harness exists, "competitive by v0.5" is not citable. This
document is the honest replacement: one baseline number, one methodology,
and a clear list of what is not yet measured.

---

## What shapes the trajectory

The dominant cost drivers identified at v0.5:

1. **Interpreter-only boot path.** Every OTP application's `start_link`,
   `init`, `handle_call` runs in the DREAM interpreter. No JIT lift on the
   boot path yet.
2. **Single scheduler thread.** v0.5 is single-scheduler. Multi-scheduler
   dispatch is v0.6+ per `docs/design/02-roadmap.md`.
3. **4096-reduction batch with 50ms idle sleep.** The daemon drives 4096
   reductions per loop iteration before yielding. Under low load the idle
   sleep fires, collapsing throughput. A demand-driven yield is the clean fix.

The v0.6 perf path: Tier 2 JIT lifting the hot boot-path functions (the
biggest single lever), multi-scheduler dispatch, and the throughput
harness to measure the outcome against C BEAM.
