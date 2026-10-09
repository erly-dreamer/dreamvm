# C1/C3 current-runtime performance

The accepted authority cut does not close the C1/C3 performance objective.
The ordinary interpreter-only product has large CPU and application-time gaps
against pinned OTP. Ownership, compatibility and deletion validation are
necessary, but they do not establish removal of the structural performance
ceilings. Performance closure needs demonstrated improvements over the
pre-arc product as well as progress toward OTP.

## Measurement

The frozen file 02 authority-closeout source includes the fallible cold
match-spec owner correction. The ordinary default CLI uses jemalloc and no
generated execution. It is built with `cargo build --release -p dreamvm-cli`,
Rust 1.95.0, optimization level 3 and no PGO. The reference is OTP 29.0.5;
application compilation also uses pinned Elixir 1.20.3. No source, executable,
input, oracle or workload deadline changes during the campaign.

The AMD Ryzen AI MAX+ 395 host has no concurrent builds or unrelated workload
during measurement. Both sides use CPU 2 and one BEAM scheduler, warm page
cache and the powersave governor. OTP counter runs disable scheduler busy-wait.
Existing repository harnesses and committed BEAM fixtures supply the workloads.
Counter runs use three repetitions; Mix uses three alternating paired rounds.
No new benchmark or acceptance framework is introduced. Raw output, profiles,
source identities, hashes and replay records remain outside Git.

## Current CPU work

These are workload counters after the harness's same-VM boot subtraction.
Ratios are DREAM divided by OTP. Instructions measure work; cycles measure a
different aspect of execution and do not substitute for application time.

| Workload | DREAM instructions, billions | OTP instructions, billions | Instruction ratio | Cycle ratio |
| --- | ---: | ---: | ---: | ---: |
| Fib, argument 35 | 253.803 | 1.088 | 233.17 | 331.46 |
| Ring, 1,000 processes and 750,000 hops | 227.751 | 2.085 | 109.23 | 135.22 |
| Gen_server, 300,000 calls | 443.583 | 3.227 | 137.47 | 193.48 |
| Socket binary receive, existing bulk row | 2.487 | 3.814 | 0.65 | 0.53 |
| Socket list receive, existing bulk row | 591.569 | 7.515 | 78.72 | 76.64 |
| ETF round-trip, 500 iterations | 485.481 | 2.730 | 177.81 | 461.69 |

Completed rows pass their existing answer comparisons. The fib OTP instruction
boot share is 40%, so its exact net ratio remains startup-sensitive. The socket
binary DREAM boot share is 77%; that row is a diagnostic control, not a broad
throughput win. These qualifications do not erase the large message and term
work gaps. The daemon restart loses the outer core-counter runner's exit record;
its child completes the report with all selected rows and no failure marker.

The original binary-parse input, 1,048,576 bytes and 200 iterations, reaches
its existing 120-second correctness-run timeout without an answer. OTP returns
`{1048576,33816576,4096,4097,1044480}`. The harness labels missing output as a
correctness mismatch; this observation establishes a timeout, not a differing
computed answer. It continues through ETF and reports failure overall. The
limit remains unchanged, and there is no performance estimate for that row.

## Real application time

The existing Mix sampler provisions dependencies with the oracle, then measures
a fresh VM rebuilding the committed Plug+Bandit app and its fresh-VM no-op
control. Both use one scheduler and the same fixture tree.

| Workload | DREAM median seconds | OTP median seconds | Ratio |
| --- | ---: | ---: | ---: |
| Fresh-VM app rebuild | 68.801 | 0.359 | 191.65 |
| Fresh-VM no-op control | 6.335 | 0.227 | 27.91 |

DREAM rebuild samples range from 68.755 to 68.850 seconds; no-op samples range
from 6.303 to 6.347 seconds. Rebuilds produce the oracle's artifact names and
module set. Every no-op compiles no source and preserves its preceding
subject's artifact hashes. Cross-VM BEAM bytes differ; this harness checks the
artifact set and no-op preservation, not cross-VM byte identity or the compiled
application's runtime behavior. Existing behavioral evidence remains separate.
The boot proxy uses different subjects and is not subtracted from these rows.

## First profiles

User-cycle sampling uses the same release executable at 199 Hz. There are no
lost samples. These are coarse symbol self shares, not inclusive attribution,
exact invocation counts or predicted optimization gains.

On fib, dispatch has 20.09% of samples. Owner-word validation has 12.51%,
immediate classification 6.48%, module-literal classification 4.08% and operand
resolution 7.20%. Allocation entry and origin-index removal/admission are also
prominent, as are call-trace preflight and route snapshots. Source inspection
shows that ordinary local calls resolve an MFA and inspect trace routes before
entry. The profile therefore identifies repeated classification, allocation and
observability work alongside interpreter dispatch.

On the smaller ring profile, ArcSwap local-node access has 14.20%, microstate
phase transition 4.42%, PID projection 4.03% and live-generation lookup 3.50%.
Allocation-index admission/removal and allocation functions are prominent;
libc symbols also appear in the hot set. These shared symbols do not identify
one caller or prove that all their cost is removable. Microstate phase source
currently locks and samples time before checking its accounting enable flags.
The next investigation follows these concrete paths, preserving dynamic
statistics and trace behavior rather than deleting required accounting.

## Next work

1. Compare the reconstructed pre-arc default and interpreter control with the
   frozen current executable on identical input, host and compiler. The old
   JIT and collector stay confined to that historical reference. Until this
   comparison completes, historical ratios do not isolate the cost of C1/C3.
2. Remove evidenced repeated work in ordinary calls, message delivery and
   term construction. Reuse admitted scopes and keep optional tracing and
   statistics cold when inactive, while preserving ownership, roots, dynamic
   enablement and exact OTP behavior. A profile identifies a starting point,
   not permission to remove checks or a causal speedup estimate.
3. Restore a C1/C3-compatible JIT path under the existing native-code design.
   Correct roots, reduction charging, yield/resume, RunLease and code lifetime
   must join a working local-call path. The old owning-term ABI cannot return.
4. Measure useful scheduler placement and scaling once per-process work is
   understood. Fixed residency and extra idle schedulers are not scale-out.

The existing performance bar already requires comparison with DREAM's previous
baseline, attribution of regressions and progress toward representative OTP
parity. Use existing rows and affected correctness checks to retain meaningful
improvements. A green preflight or a smaller metadata field alone cannot close
this objective. The current process-density qualification remains valid under
its stated bounds; CPU work takes priority over small per-process differences.

## Replay

Use the main checkout's on-disk Cargo target and scratch environment. Build and
measure serially, and record the executable identity before running:

```sh
cargo build --release -p dreamvm-cli
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  REPEAT=3 WORKLOADS='ring gen_server fib' FIB_N=35 \
  taskset -c 2 bash scripts/perf-counters.sh
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  REPEAT=3 SUBSYSTEM_ROWS='binary_parse etf_roundtrip socket_recv_binary socket_recv_list' \
  CPU_SET_S1=2 CPU_SET_S4=0-3 bash scripts/perf-subsystems.sh
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  ROUNDS=3 SCHEDULERS=1 taskset -c 2 bash scripts/perf-macro.sh
```
