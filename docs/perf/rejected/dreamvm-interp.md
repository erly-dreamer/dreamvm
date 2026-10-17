# dreamvm-interp rejected performance changes

## One-limb ETS counter digit extraction

- **Idea:** In `selected_ets_counter.rs::stage_integer`, replace the per-bit
  construction of a single 64-bit counter limb with a direct first-digit read
  when the magnitude has exactly one limb. The experiment was private to
  `dreamvm-interp`; it had a default-off direct-crate feature and no facade
  forwarding.
- **Verdict:** `inconclusive`. Do not adopt this variant. The source-level
  shortcut removes work from the target path, but matched ordinary CLI runs
  did not establish a faster runtime or a no-cost design. The results also do
  not establish an application-level regression or equivalence. The measured
  production source has been restored to the original path; the maintained
  fixed-work consumer remains available for future baseline comparisons.
- **Evidence:** Measured 2026-10-16 against the same `dreamvm-interp` source
  with the experiment disabled and enabled. Both peers were ordinary optimized
  release builds of the `dreamvm` CLI. The only normalized compiler-artifact
  graph difference was the direct dependency feature
  `dreamvm-interp/ets-counter-one-limb-digit`; the CLI and interpreter had no
  test-observability, diagnostic, or fault-injection features. Their build
  streams each contained 928 JSON events, including 847 compiler-artifact
  records; the artifact multisets matched after normalizing only the direct
  feature. Frozen ELF SHA-256 values were:

  ```sh
  cargo build --locked --release -p dreamvm-cli --bin dreamvm --message-format=json-render-diagnostics
  cargo build --locked --release -p dreamvm-cli --bin dreamvm --message-format=json-render-diagnostics \
    --features dreamvm-interp/ets-counter-one-limb-digit
  ```

  | Peer | ELF SHA-256 |
  | --- | --- |
  | Baseline, feature off | `f07108646959a6b3f48acc1efb7d6b824da80c6fd1b1c371d0160d62b6c8eee8` |
  | Candidate, feature on | `4b0e9d70281b6639fb32022ae6f1504e1bdd5a750a894539b142148b901739c1` |

  The maintained `scripts/perf-rigs/ets_update_counter_fixed_work.escript`
  creates a real ETS set with one `counter` entry. Each iteration checks the
  result returned by `ets:update_counter/3`; the final lookup checks the exact
  accumulated value. The `small-positive` row starts at zero and adds one,
  `small-negative` starts at zero and subtracts one, and `large-fallback`
  starts at `2^130` and adds one, exercising a three-limb magnitude. The
  initial fixed-work campaign ran 8,192 calls per row. A separate sustained
  campaign ran the positive and large-fallback rows for 65,536 calls, changing
  only the loop-count constant in the consumer. Each peer ran the command
  below, with `MODE` set to `small-positive`, `small-negative`, or
  `large-fallback`:

  ```sh
  dreamvm escript scripts/perf-rigs/ets_update_counter_fixed_work.escript MODE
  ```

  Every measured CLI invocation includes VM startup, escript loading, table
  setup, the checked update loop, result lookup, and shutdown.

  All six timed batches had one warmup per peer, seven A/A pairs, and seven
  interleaved A/B pairs. The four 8,192-call batches (positive, negative,
  large fallback, and the positive extension) and two 65,536-call batches
  produced 180 raw child records. All exited successfully and their complete
  stdout matched fresh output from pinned OTP 29.0.5. The 8,192-call positive
  initial and extension rows also match in inputs and environment; the pooled
  14-pair result below is reported alongside, not instead of, the two rows.

  The host was Linux 7.2.2 x86_64 on an Intel Core Ultra 9 285HX, with Rust
  1.95.0 and pinned OTP 29.0.5. The runner used `perf stat` 7.2.2 with CPU 2
  pinned, the `powersave` governor, `--task-cpu wait4-total`, and seven
  repetitions. It collected `instructions:u` and `cycles:u`; the runner's
  wait4 child CPU metric is reported separately. All timed children received
  the same seven environment values: `HOME=/home/dhedlund`,
  `PATH=/home/dhedlund/.local/share/mise/installs/erlang/29.0.5/bin:/usr/bin:/bin`,
  `LANG=C`, `LC_ALL=C`,
  `TMPDIR=/home/dhedlund/dream-slot-3-disk/tmp`, `PYTHONHASHSEED=0`, and
  `DREAM_OTP_ROOT=/home/dhedlund/.local/share/mise/installs/erlang/29.0.5`.
  Soft/hard `nofile` limits were 8192/524288, and instructions and cycles were
  reported at 100% coverage. Other host work remained active: `opencode` used
  roughly 45% CPU, Android QEMU roughly 6.8%, and an image-processing job
  appeared during the initial positive campaign. CPU 2 was in `powersave`; its
  observed frequency changed between roughly 0.8 and 5.1 GHz across these rows,
  and load averages changed during runs. No samples were excluded. Treat the
  small deltas as mixed host-loaded comparisons, not precise estimates of
  application impact.

  Each cell gives the paired median percentage change, `(B / A - 1) × 100`;
  parentheses count pairs where B was higher than A. In `A/B`, B is the
  candidate and A the baseline; `A/A` is the same-peer baseline control.
  Higher task CPU, cycles, and wall time cost more; higher instructions means
  more instructions. No ties occurred.

  | Calls / workload | Pairing | Task CPU % | Cycles % | Instructions % | Workload wall % | Outer-command wall % |
  | --- | --- | ---: | ---: | ---: | ---: | ---: |
  | 8,192 positive, initial | A/A (7) | +0.241613 (4/7) | -0.017521 (3/7) | +0.003298 (5/7) | +0.457817 (5/7) | +0.429152 (5/7) |
  | 8,192 positive, initial | A/B (7) | +0.617065 (6/7) | +0.465465 (6/7) | -0.027810 (1/7) | +0.595027 (6/7) | +0.590694 (6/7) |
  | 8,192 negative | A/A (7) | -0.277614 (3/7) | -0.034288 (3/7) | +0.005669 (5/7) | -0.181048 (3/7) | -0.171323 (3/7) |
  | 8,192 negative | A/B (7) | +0.186256 (4/7) | +0.063217 (5/7) | -0.039940 (1/7) | +0.252406 (5/7) | +0.261133 (5/7) |
  | 8,192 large fallback | A/A (7) | +0.537660 (6/7) | +0.173694 (5/7) | -0.004766 (2/7) | +0.582330 (6/7) | +0.572698 (6/7) |
  | 8,192 large fallback | A/B (7) | +0.622702 (6/7) | +0.183818 (6/7) | -0.001302 (3/7) | +0.601218 (6/7) | +0.591335 (6/7) |
  | 8,192 positive, extension | A/A (7) | +0.099666 (4/7) | +0.051616 (4/7) | -0.001451 (2/7) | +0.150333 (4/7) | +0.128991 (4/7) |
  | 8,192 positive, extension | A/B (7) | +0.199056 (4/7) | -0.040332 (2/7) | -0.015848 (3/7) | +0.150529 (4/7) | +0.158254 (4/7) |
  | 8,192 positive, pooled 14 pairs | A/A (14) | +0.142473 (8/14) | -0.004610 (7/14) | +0.000781 (7/14) | +0.182123 (9/14) | +0.164430 (9/14) |
  | 8,192 positive, pooled 14 pairs | A/B (14) | +0.310223 (10/14) | +0.148971 (8/14) | -0.023144 (4/14) | +0.454278 (10/14) | +0.440691 (10/14) |
  | 65,536 positive | A/A (7) | +0.414932 (5/7) | +0.190627 (7/7) | +0.005043 (4/7) | +0.483617 (5/7) | +0.489178 (5/7) |
  | 65,536 positive | A/B (7) | +0.263706 (4/7) | +0.192541 (5/7) | -0.117028 (0/7) | +0.327501 (5/7) | +0.336629 (5/7) |
  | 65,536 large fallback | A/A (7) | +0.001717 (4/7) | +0.049064 (4/7) | +0.029154 (4/7) | +0.000618 (4/7) | +0.000742 (4/7) |
  | 65,536 large fallback | A/B (7) | +0.197040 (5/7) | +0.187656 (6/7) | +0.000564 (4/7) | +0.221740 (5/7) | +0.225034 (5/7) |

  `Workload wall` is measured around the child ELF and includes the whole CLI
  invocation. `Outer-command wall` includes the runner, `perf`, and peak-RSS
  helper as well. A separate untimed functional check had one ON
  `small-positive` launch use the slot root for `TMPDIR` instead of its `tmp`
  child; its status and full stdout still matched OTP. The timed children all
  used the environment listed above.

  The source change was a seven-line `count == 1` branch that read the first
  digit directly and appended it to the existing vector:

  ```rust
  #[cfg(feature = "ets-counter-one-limb-digit")]
  if magnitude.count == 1
      && let Some(limb) = value.magnitude().iter_u64_digits().next()
  {
      magnitude.limbs.push(limb);
      continue;
  }
  ```

  Bounded offline disassembly of the frozen peers showed that the baseline
  still emits the bit-reconstruction loop for one-limb values, while the
  candidate directly loads the first digit and bypasses that loop. The source
  and control-flow correspondence is inferred from the identified method
  spans; the binaries had no DWARF line tables. This is evidence that the
  branch removes emitted instructions on its target path. It does not show a
  separate runtime win, reduced vector allocation, physical memory-traffic
  change, or gain in a wider application. Both paths retain the same vector
  reservation, push, completion, retry, and result conversion behavior.

- **Source:** The branch above was enabled only by the direct, default-off
  `dreamvm-interp/ets-counter-one-limb-digit` feature. The experiment and its
  prototype unit test were removed; the existing bit-at-a-time path remains.
  The fixed-work escript is kept as baseline coverage, with no active feature
  selector.
- **Reopen when:** A matched representative runtime comparison demonstrates a
  repeatable CPU or cycle benefit for small counters without moving cost to
  fallback workloads. There is no fixed percentage threshold; compare the
  complete current behavior with A/A controls and checked BEAM-compatible
  results.

## Inline-capable binary-match destinations

- **Idea:** Store transient destination coordinates in the existing
  `SmallVec<[Register; 4]>` answer representation from admission onward,
  avoiding the intermediate `Vec` and its conversion. The candidate was a
  direct-crate, default-off `dreamvm-interp/binary-match-inline-destinations`
  feature. The retained `ResidentBinaryMatchAnswer` was already inline-capable;
  the candidate changed producer storage and removed its conversion step.
- **Verdict:** **slower on this workload set:** paired-median cycles were
  higher on all three binary rows.
  Reject the candidate for this workload set. It lowered instructions and
  peak RSS on the binary rows, but paired-median cycles were higher on all
  three; paired-median child CPU was higher on `bin_match` and `ws_header`,
  with `utf16` essentially flat. The arithmetic control also had higher
  pooled child CPU.
  This is a measured resource trade, not an established general application
  result. The feature and producer branch were removed; the independent
  real-BEAM consumer remains for future comparisons.
- **Scope and method:** The owning `dreamvm-interp` Harness benchmark called
  one committed BEAM runner per selected mode. Each runner made 65,536 calls,
  checked each result inside BEAM, and returned a fixed call count and digest.
  Rows were `arith` (control), `bin_match`, `utf16`, and `ws_header`. Each
  baseline and candidate was an ordinary optimized owning-crate bench binary,
  with the same consumer feature enabled; the candidate added only the direct
  implementation feature. No facade forwarding, test-observability,
  diagnostics, or fault-injection feature was enabled. The normalized Cargo
  artifact multisets differed only by that implementation feature.

  ```sh
  cargo bench -p dreamvm-interp --bench binary_match_admission \
    --features binary-match-admission-consumer --no-run \
    --message-format=json-render-diagnostics -j 2
  cargo bench -p dreamvm-interp --bench binary_match_admission \
    --features binary-match-admission-consumer,binary-match-inline-destinations \
    --no-run --message-format=json-render-diagnostics -j 2
  python3 scripts/perf-fixed-compare.py \
    --baseline /home/dhedlund/audrey/dreamvm/orchestration/interp-f0014-owning-consumer-2026-10-17/ordinary-builds/off/binary_match_admission \
    --candidate /home/dhedlund/audrey/dreamvm/orchestration/interp-f0014-owning-consumer-2026-10-17/ordinary-builds/on/binary_match_admission \
    --cpu 1 --output <row.json> --reps 7 --peak-rss \
    --task-cpu wait4-total --env RUST_LOG=warn \
    --env TMPDIR=/home/dhedlund/dream-slot-2-disk/tmp -- <mode>
  ```

  The last command was run once per mode in an initial and an extension
  block, changing `<mode>` to `arith`, `bin_match`, `utf16`, and `ws_header`
  and using a distinct output path for every run. Each row in each block had
  two warmups, seven A/A pairs, and seven interleaved A/B pairs. All 240 child
  runs, including warmups, exited successfully, and each full output matched its
  pinned-OTP control byte-for-byte. Pair deltas are `(ON / OFF - 1) × 100`;
  signs count pairs where ON was lower, higher, or tied. Values are pooled
  medians across the 14 pairs; negative means lower measured cost.

  | Workload | Child CPU | Instructions | Cycles | Peak RSS |
  | --- | ---: | ---: | ---: | ---: |
  | `arith` | +0.3338% (6/8/0) | +0.0036% (7/7/0) | +0.4851% (5/9/0) | -0.1889% (9/5/0) |
  | `bin_match` | +0.6159% (3/11/0) | -0.4485% (14/0/0) | +0.6574% (2/12/0) | -0.9824% (14/0/0) |
  | `utf16` | -0.0024% (7/7/0) | -0.4417% (14/0/0) | +0.2473% (2/12/0) | -0.9273% (12/2/0) |
  | `ws_header` | +0.6195% (2/12/0) | -0.2774% (14/0/0) | +0.4199% (0/14/0) | -1.2707% (14/0/0) |

  Same-binary A/A paired-median deltas (lower/higher/tied signs) were:

  | Workload | Child CPU | Instructions | Cycles | Peak RSS |
  | --- | ---: | ---: | ---: | ---: |
  | `arith` | -0.2491% (7/7/0) | -0.0076% (9/5/0) | +0.0914% (7/7/0) | +0.1346% (7/7/0) |
  | `bin_match` | -0.0711% (8/6/0) | +0.0002% (6/8/0) | +0.0976% (6/8/0) | -0.0457% (7/6/1) |
  | `utf16` | -0.0965% (8/6/0) | -0.0007% (9/5/0) | -0.0994% (8/6/0) | -0.2701% (9/5/0) |
  | `ws_header` | +0.2241% (5/9/0) | -0.0065% (9/5/0) | +0.1582% (3/11/0) | +0.2389% (4/10/0) |

  The candidate lowered instructions and peak RSS across all 14 pairs on
  `bin_match` and `ws_header`; `utf16` also had lower instructions in 14/14
  and lower peak RSS in 12/14. Cycles were higher in 12/14 pairs for both
  `bin_match` and `utf16`, and in 14/14 for `ws_header`. Child CPU was higher
  in 11/14 pairs for `bin_match` and 12/14 for `ws_header`; `utf16` split
  evenly. The arithmetic control had effectively unchanged instructions.
  The AA values show ordinary run-to-run variation, so these measurements do
  not justify an application-wide speed or memory claim. The original UTF-16
  outlier remains in the sample; no observations were excluded. Host monitoring
  sampled at one-second intervals and cannot resolve frequency or contention
  during each short child run.
- **Evidence (2026-10-17 CEST, UTC 16):** The frozen OFF and ON ELF SHA-256
  values were
  `7fe68bbb35df486eceb62d17dbfdf025a1299d3d3144c9720af63973a2442579` and
  `381bd1b1834f7b3c76b2a4c6df8fc46d29d0e7a5eaa4c56b051c4a9924aef1a5`.
  The source snapshot and binaries were frozen at campaign start and kept
  unchanged through the extension block. The current repository tip is not the
  measured source. Measurements ran on Linux 7.2.2 x86_64 with an Intel Core
  Ultra 9 285HX, `perf` 7.2.2-1, CPU 1 pinned,
  and the `powersave` governor. CPU 1 frequency varied from about 0.8 to
  5.4 GHz. The host was not idle during the initial block; extension snapshots
  showed light overall load with brief activity. No samples were excluded.
  Instructions and cycles include the `perf-fixed-compare.py` wrapper
  process. Wait4 child CPU combines user and system CPU, and peak RSS is for
  the measured child; no wall-time or separate user/system result is reported.
  Raw records and the frozen artifacts remain in
  `/home/dhedlund/audrey/dreamvm/orchestration/interp-f0014-owning-consumer-2026-10-17`;
  the frozen candidate source is preserved in
  `/home/dhedlund/audrey/dreamvm/orchestration/slot-2-f14-preservation-2026-10-17/agent-slot-2.bundle`.
- **Source:** The baseline fallibly gathers coordinates in an exactly-sized
  `Vec<Register>`, then converts it to the retained `SmallVec` answer. The
  candidate passed that `SmallVec` directly with a spill-aware capacity check:

  ```text
  baseline: Vec::try_reserve_exact + extend -> SmallVec::from_vec
  candidate: SmallVec destinations -> resident preparation
  ```

  The feature and producer branch were deleted after rejection. The fixed
  consumer and baseline admission regression remain.
- **Reopen when:** A representative real-BEAM consumer shows this storage
  change reducing CPU or cycles without moving cost to other common rows.
  There is no fixed percentage threshold; compare the complete baseline and
  candidate with the same fixed inputs and A/A controls.

## Effective activated map-update scan cursor

- **Idea:** Cache the position of the first unresolved activated source, key,
  or value while an ordinary map update is resumed. The candidate stored this
  position in both the resident map-update holder and its owner-flight form;
  the baseline rescanned the effective source and selected key/value order on
  each attempt.
- **Verdict:** `inconclusive`. The measured rows did not establish a faster
  complete interpreter invocation. One row reduced instructions consistently,
  but its CPU and cycle results were mixed; the runtime-value control used more
  instructions in every pair. Keep the fixed real-BEAM consumer for future
  comparisons, but do not retain the cursor on this evidence.
- **Evidence:** Measured 2026-10-17 against the same captured source and fixed
  inputs, with the candidate feature disabled and enabled. Both peers were
  ordinary optimized `dreamvm-interp` benchmark executables. The normalized
  Cargo compiler-artifact graphs each contained 407 records and matched after
  removing only `dreamvm-interp/map-update-effective-operand-cursor`. The
  owning interpreter library was opt-level 3, with `test=false`, debug
  assertions off and no test-observability or fault-injection feature.
  The frozen benchmark ELF SHA-256 values were:

  | Peer | ELF SHA-256 |
  | --- | --- |
  | Feature off | `516bc9e2d38d7541f70d45d365c90faab91665a6a535df7c76d248d126493f72` |
  | Feature on | `cedb0bc75091dde33d0deb502358b605c72e0a66647f9d505666f8f9baebdc03` |

  ```sh
  cargo bench -p dreamvm-interp --bench map_update_effective_operands \
    --features map-update-effective-operands-consumer --no-run \
    --message-format=json-render-diagnostics -j 2
  cargo bench -p dreamvm-interp --bench map_update_effective_operands \
    --features map-update-effective-operands-consumer,map-update-effective-operand-cursor \
    --no-run --message-format=json-render-diagnostics -j 2
  python3 scripts/perf-fixed-compare.py \
    --baseline <frozen-feature-off-ELF> --candidate <frozen-feature-on-ELF> \
    --cpu 1 --output <row.json> --reps 7 --peak-rss \
    --task-cpu wait4-total --env RUST_LOG=warn \
    --env TMPDIR=/home/dhedlund/dream-slot-4-disk/tmp -- <row>
  ```

  The owning `map_update_effective_operands` consumer starts a complete
  `Harness`, loads the committed `map_ops_test` fixture, and makes one module
  entry for the selected row. The BEAM function performs 8,192 updates and
  checks every complete result before returning a count and digest. Each timed
  process therefore includes VM and scheduler setup, fixture loading, the
  checked BEAM loop, result validation and process shutdown. The rows are
  `literal-control` (a compound literal update), `literal-values-16` (sixteen
  distinct compound values added to a two-entry map, with the full 18-entry
  result checked), and `runtime-smallint` (a runtime key/value control, with
  the full three-entry result checked). The pinned-OTP escript uses the same
  fixture runner. All three rows on both frozen peers matched fresh OTP 29.0.5
  output; the timed executions exited successfully.

  Each row was measured in two blocks. Every block had seven same-peer A/A
  pairs and seven interleaved feature-off/feature-on A/B pairs; the table
  reports all fourteen A/B pairs pooled per row. No samples were excluded.
  Percentages are paired medians of `(on / off - 1) * 100`; signs count
  feature-on pairs that were lower/higher, with no ties. CPU is the measured
  child's wait4 user-plus-system CPU total, and peak RSS is that child's
  maximum. The runner places `perf stat` around `perf-peak-rss.py`; its
  instructions and cycles include the Python wrapper and inherited benchmark
  child. Values are not wall time or throughput.

  | Row | Child CPU | Instructions | Cycles | Peak RSS |
  | --- | ---: | ---: | ---: | ---: |
  | `literal-control` | +0.023235% (6/8) | +0.035639% (1/13) | -0.055420% (8/6) | -0.203089% (9/5) |
  | `literal-values-16` | -0.160872% (8/6) | -0.164287% (14/0) | -0.014476% (7/7) | -0.234975% (10/4) |
  | `runtime-smallint` | -0.342620% (9/5) | +0.042185% (0/14) | -0.229473% (11/3) | -0.037836% (7/7) |

  The separate same-peer A/A controls, pooled over fourteen pairs per row,
  were:

  | Row | Child CPU | Instructions | Cycles | Peak RSS |
  | --- | ---: | ---: | ---: | ---: |
  | `literal-control` | +0.048985% (6/8) | +0.010645% (5/9) | +0.108655% (4/10) | -0.476678% (12/2) |
  | `literal-values-16` | -0.030168% (7/7) | +0.001491% (5/9) | +0.066060% (7/7) | +0.393484% (2/12) |
  | `runtime-smallint` | -0.035202% (7/7) | +0.000464% (5/9) | -0.030344% (7/7) | +0.127500% (5/9) |

  The initial `literal-values-16` A/A block contained one large same-peer
  outlier: child CPU -8.6081% and cycles -8.7558%. It remains in the pooled
  fourteen-pair control and was not excluded. For `runtime-smallint`, the
  paired-median child CPU change is -0.342620%, while the ratio of the
  feature-on and feature-off per-leg medians is +0.217944%. These different
  summaries point in opposite directions and reinforce the inconclusive
  result.

  The host was Linux 7.2.2 x86_64 with glibc 2.44 and an Intel Core Ultra 9
  285HX. Runs were pinned to CPU 1, whose only sibling was CPU 1, under the
  `powersave` governor. The initial two-second CPU sample showed 2.45% busy;
  the later block had a one-second host monitor on CPU 0. Frequency and load
  varied, and one-second samples cannot rule out brief per-run contention.
  All children used `RUST_LOG=warn` and the same on-disk `TMPDIR`. No
  user/system split or wall-time result was collected.

  An earlier layout probe covered eight types. In its unit-test composition,
  `ResidentMapUpdateHolder`, its `Option`, the owner-flight type and its
  `Option` each measured 2,768 bytes off and 2,776 bytes on; the test-composed
  `ProcessImpl<LatencyPolicy>` measured 34,384/34,392 bytes and its owner flight
  34,344/34,352 bytes. A separate ordinary-library integration probe measured
  `ProcessImpl` at 34,376/34,384 bytes and
  `ProcessImplOwnerTransfer<LatencyPolicy>` at 34,336/34,344 bytes. All had
  eight-byte alignment. The unit figures include test-only state, and these
  historical type sizes are not RSS or allocator measurements.

  The complete measured candidate range remains available in the verified
  external bundle
  `/home/dhedlund/audrey/dreamvm/orchestration/slot-4-f5-source-preservation-2026-10-17/agent-slot-4-f5-full.bundle`
  (SHA-256
  `e198ec06d15d5dc663556d51437a76a8dbe039025bf2b295a5d57c83fbf038a7`).
  The source change added a scalar position to the resident holder and its
  owner-flight carrier. Starting at the source operand, the scan follows the
  existing selected key/value order, advances over resident or already
  resolved roles, and remains parked on the first unresolved activated role
  until its existing publication path resolves it. This does not change
  operand order or map-update effects; the added field also changes process
  owner layout.
- **Reopen when:** A lower-noise comparison of the complete VM-entry consumer
  shows a repeatable CPU or cycle reduction without moving cost to the control
  or other populated rows. There is no fixed percentage threshold; include
  same-peer controls and the layout cost in any new comparison.
