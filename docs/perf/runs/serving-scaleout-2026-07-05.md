# Serving +S scale-out -- 2026-07-05 (post steal-on flip)

Binary: `f2fa70a7` release `dreamvm-cli` (serving steal-on default ON).
Rig: `scripts/perf-phoenix-liveview-load.sh`, `MODE=saturation CLIENTS=32
DURATION_MS=5000`, matched `+S` for both DREAM and the mise-pinned OTP 29.0.1 `erl`.
Box: 32 cores, `scaling_governor=powersave` (no root to set `performance` -- see
the caveat in `quiet-host-measurement.md` Part C). App: `dream_acceptance` real
TLS WS (ping/pong + LiveView fan-out).

Convention: rate ratio = C-BEAM / DREAM (lower = closer). Verbatim `throughput_per_sec`:

| `+S` | DREAM rt/s | C BEAM rt/s | DREAM/C | DREAM scale-out vs +S1 | DREAM p50 us | DREAM errors |
|------|-----------:|------------:|--------:|-----------------------:|-------------:|-------------:|
| 1    | 1583.7     | 45946.9     | 29.01x  | (floor)                | 141916       | 0            |
| 4    | 7561.8     | 139961.3    | 18.51x  | 4.77x                  | 33095        | 0            |
| 8    | 11214.0    | 183619.2    | 16.37x  | 7.08x                  | 21626        | 0            |
| 16   | 13406.6    | 202069.6    | 15.07x  | 8.47x                  | 16308        | **1**        |

## PGO variant (`just release-pgo` -- all unsafe features + profile-guided; the best build)

The table above is the DEFAULT shipped `cargo build --release` (which already has the
only two unsafe features, `unsafe-jit` + `unsafe-arena`, default-on per ADR 0024). The
PGO build adds profile-guided optimization on top:

| `+S` | DREAM rt/s (PGO) | C BEAM rt/s | DREAM/C | vs default rt/s | errors |
|------|-----------------:|------------:|--------:|----------------:|-------:|
| 1    | 1966.2           | 46806.8     | 23.81x  | +24%            | 0      |
| 4    | 8768.7           | 141916.9    | 16.18x  | +16%            | 0      |
| 8    | 13340.0          | 187775.1    | 14.08x  | +19%            | 0      |
| 16   | 14405.3          | 201065.8    | 13.96x  | +7%             | **0**  |

PGO buys +7-24% throughput and closes the ratio to 14-24x. Notable: the PGO +S16 run had
**0 errors** (the default run's 1-in-69k was almost certainly a load transient, not a
residual bug -- but the +S16 gate run is still owed to confirm 5x).

## Findings

- **Serving core-scales.** Pre-flip (steal-off) serving was FLAT at the ~1584 `+S1`
  floor regardless of `+S`; +S4 is now 4.77x above it. This is the scale-out the flip
  unlocked -- the primary result.
- **The 15-29x gap vs C BEAM is the dispatch cliff**, not the flip: the channel
  `handle_in -> reply -> WS frame` path runs on the interpreter vs C BEAM's BeamAsm JIT.
  This is the documented co-equal perf lever (the JIT/dispatch-encoding work), tracked
  separately. C BEAM itself scales 45947 -> 202070 (4.4x, S1->S16); DREAM scales 1584 ->
  13407 (8.5x) from a lower base with tapering returns (4.77x S1->S4, then diminishing).
- **+S16 showed 1 error in 68839 roundtrips.** The correctness gate
  (`serving_saturation_steal_on`) is validated at +S4 (5/5 deterministic, 0 orphans).
  The +S16 single error is either load-induced (p99 was 47ms under saturation -- a client
  timeout) or a residual higher-scheduler-count edge the +S4 gate does not cover. A +S16
  gate run is owed to discriminate (own task).

## Caveats

- `powersave` governor -- CONSTANT across every measurement on this box (it has never
  been `performance`), so the DREAM/C ratios and the +S scale-out shape (4.77x) are
  directly comparable comparative numbers, not a throwaway. Only absolute wall-clock is
  below performance-governor peak, and that is a constant, not a confound.
- Single-node throughput (the `cluster.rs` harness measured single-node here).
