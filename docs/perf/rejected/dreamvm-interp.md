# dreamvm-interp rejected performance changes

## Same-frame instruction settlement

The shared opcode producer was fused with its existing settlement consumer,
then changed to lend its local canonical result. Native dispatch retained its
raw owner and separate postlude. No new holder, unsafe code or allocation was
introduced. The final source is `dcf6f89bf74fc8ef9818cf0e715dc529ae5cc94d`,
measured against the selected ABI 2.2 source named in the
[cached-policy comparison](../runs/live-pending-policy-2026-10-30.md).
The combined candidate also contains that policy change; these results do not
isolate a causal cost for the dispatch edit alone.

The final ordinary release still copies 472 bytes after canonical cleanup
before inspecting success. Earlier generic completion variants relocate the
payload into additional large copies; source fusion does not prove placement.
Final combined dispatch text grows about 12.1%, while nested stack reservations
fall about 2.5 KiB. These static properties do not establish density or speed.

Three interleaved ordinary-product pairs with A/A controls give:

| Workload | CPU change | Instruction change |
| --- | ---: | ---: |
| Ring, 1,000 processes and 750K hops | -0.916% | +0.560% |
| Gen_server, 300K requests | +0.144% | +1.004% |
| ETF, 500 | +0.756% | -0.028% |
| Parser, 1 MiB and 200 iterations | -1.246% | +0.344% |

ETF is slower in every initial pair with separated ranges. An independent
five-pair repeat costs 0.824% CPU: parent 4,224.180 ms
(4,219.127-4,252.840), candidate 4,259.003 ms (4,255.787-4,263.965).
All five pairs are slower; A/A CPU changes +0.204%, and sibling activity stays
below 0.5%. Complete stdout agrees with pinned OTP 29.0.5 and counters have
full coverage. Request ranges overlap. Ring's A/A drift is comparable to its
small improvement. These are whole-command measurements, not original recovery.

The recurring copy remains, and the small mixed gains do not repay the added
handoff complexity and repeated ETF cost. The experiment is removed; original
dispatch and settlement are restored. Cached enforcement is qualified
separately. Reopen this shape only with new executed attribution or a materially
different complete consumer design and ordinary workload evidence.

## Borrowed native-debit retirement transport

- **Idea:** Keep the optional consumed native debit local to `run_slot`,
  construct it under an explicit native-state guard, and lend it to
  `finish_original_instruction`. Only the existing qualified prebody restore
  arms take it; explicitly drop the remaining record before caller-side hint
  or result processing. The transaction caller lends an empty option.
- **Verdict:** `slower` on ring; removed despite request and ETF improvements.
  Ordinary release assembly removes both unconditional 184-byte transports
  from the absent-native-state path. That mechanical result does not justify
  the reproduced ring CPU regression or explain its cause. Do not repeat this
  producer/settlement transport experiment without new attribution.
- **Evidence:** Measured 2026-10-29 with ordinary Rust 1.95.0 release builds,
  pinned OTP 29.0.5 and identical original fixtures. The parent runtime matches
  the selected pre-experiment code; the candidate contains only the borrowed
  native-debit code change and documentation corrections. Neither executable
  enables test observation or diagnostic compiler flags. Five A/A and five
  interleaved A/B pairs per row use `perf-fixed-compare.py`, one pinned CPU,
  a fixed governor, complete expected stdout/exit checks, whole-child CPU and
  hardware counters. Values are medians and ratios of medians.

  | Workload | Parent CPU ms | Candidate CPU ms | CPU change | Instruction change |
  | --- | ---: | ---: | ---: | ---: |
  | Ring, 1000 processes and 750K hops | 3,334.143 | 3,367.572 | +1.003% | -0.702% |
  | Gen_server, 300K requests | 13,874.493 | 13,457.750 | -3.004% | -0.692% |
  | ETF, 500 | 4,557.652 | 4,513.949 | -0.959% | -0.002% |
  | External call, 100M | 1,071.833 | 1,080.414 | +0.801% | -0.022% |
  | Append BIF, 200M | 908.239 | 908.848 | +0.067% | -0.001% |

  The initial ring ranges separate, but its A/A control contains an outlier.
  An independent fifteen-pair A/A and A/B repeat uses the same frozen binaries.
  Ring CPU medians are 3,343.589 ms and 3,386.280 ms (+1.277%); fourteen of
  fifteen pairs are slower. CPU ranges overlap narrowly
  (3,323.171-3,378.638 versus 3,372.910-3,421.966 ms), while instructions fall
  0.704% with separated ranges. Repeat A/A CPU ranges overlap and medians
  differ by -0.414%; A/B sibling activity remains below 0.875%. This reinforces
  the adverse ring direction without claiming disjoint repeat CPU ranges.

  All five request and ETF pairs improve with separated CPU ranges. External
  and append CPU ranges overlap; neither establishes a change. All command
  peak RSS ranges overlap, so this is not a density result. This comparison
  establishes no original pre-C1/C3 recovery or whole-basket benefit.

  The parent CLI SHA-256 is
  `dcb11cb98f636199c2a5e06082de44f3b930f551326400929b5fd3cebb53b359`;
  the candidate CLI SHA-256 is
  `6e1c4bf5826fee50cbf6125f9bd3daf4b4a70597ea884f1ac1a50feecb8c35ec`.
  Both source variants remain in Git history under the native-debit transport
  and guarded-construction commits. Raw captures remain external.
- **Source:** The existing debit capture and restore implementations stay
  unchanged. The candidate changes their transport:

  ```rust
  let mut consumed_native_debit = None;
  if native_state_published {
      consumed_native_debit = Some(consume_native_instruction_debit(...));
  }
  let outcome = dispatch_instr(...);
  let settled = finish_original_instruction(..., &mut consumed_native_debit);
  drop(consumed_native_debit);
  // Only the two existing restore arms use slot.take().is_none_or(restore).
  ```

  Replay from the recorded source variants with
  `cargo build --release --locked -p dreamvm-cli`, freezing each executable
  outside the repository. Use the
  [original ring and request replay](../runs/scoped-transaction-2026-10-28.md#replay)
  with `--reps 5`; use `--reps 15` for the independent ring repeat. The
  [completed-result comparison](../runs/completed-slot-results-2026-10-28.md)
  names the ETF and external/append consumers; retain their original inputs
  listed above. Default and term-control prebody tests, native lifetime and
  reduction controls, transaction-feature compilation, the OTP tracing/profile
  differential, strict lint and both source reviews pass. The rejection is a
  performance decision, not a reported correctness failure.
- **Reopen when:** Attribution explains the ring regression and a simpler
  complete transport cut preserves ordinary runtime performance through the
  original workloads. Lower instructions or absence of copies alone is not
  sufficient. Keep the existing capture guard and owned settlement path.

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

  The host was Linux x86_64 on an x86-64 system, with Rust
  1.95.0 and pinned OTP 29.0.5. The runner used `perf stat` 7.2.2 with the selected CPU
  pinned, the `powersave` governor, `--task-cpu wait4-total`, and seven
  repetitions. It collected `instructions:u` and `cycles:u`; the runner's
  wait4 child CPU metric is reported separately. All timed children received
  matched environments with the pinned OTP 29.0.5 on `PATH`, a scratch
  directory outside the repository, `LANG=C`, `LC_ALL=C`, and
  `PYTHONHASHSEED=0`.
  Soft/hard `nofile` limits were 8192/524288, and instructions and cycles were
  reported at 100% coverage. Other host work remained active: `opencode` used
  roughly 45% CPU, Android QEMU roughly 6.8%, and an image-processing job
  appeared during the initial positive campaign. the selected CPU was in `powersave`; its
  observed frequency changed between roughly 0.8 and variable frequency across these rows,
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
    --baseline <baseline-ELF> \
    --candidate <candidate-ELF> \
    --cpu <work-cpus> --output <outside-repo-work/row.json> --reps 7 --peak-rss \
    --task-cpu wait4-total --env RUST_LOG=warn \
    --env TMPDIR=<outside-repo-scratch> -- <mode>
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
  measured source. Measurements ran on Linux x86_64 with an x86-64 system, `perf` 7.2.2-1, the selected CPU pinned,
  and the `powersave` governor. the selected CPU frequency varied from about with variable frequency. The host was not idle during the initial block; extension snapshots
  showed light overall load with brief activity. No samples were excluded.
  Instructions and cycles include the `perf-fixed-compare.py` wrapper
  process. Wait4 child CPU combines user and system CPU, and peak RSS is for
  the measured child; no wall-time or separate user/system result is reported.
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
    --cpu <work-cpus> --output <outside-repo-work/row.json> --reps 7 --peak-rss \
    --task-cpu wait4-total --env RUST_LOG=warn \
    --env TMPDIR=<outside-repo-scratch> -- <row>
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

  The host ran Linux x86-64 with glibc 2.44. Runs were pinned to a core
  without an additional SMT sibling, under the
  `powersave` governor. The initial two-second CPU sample showed 2.45% busy;
  the later block had a one-second host monitor on a separate CPU. Frequency and load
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

## Short-circuit the second boolean-atom name check

- **Idea:** In `dreamvm-interp`'s `Dispatcher::op_is_boolean`, replace the two
  eager atom-name checks with a short-circuit `true || false` check. The
  experiment used a default-off, direct-crate selector and changed no facade
  feature.
- **Verdict:** `slower`. This applies to the measured false-atom, nonatom, and
  mixed rows; the true-heavy and tiny rows did not establish a task-clock
  change. It rejects this short-circuit implementation, not the broader
  possibility of avoiding repeated atom-name projection. It establishes no
  whole-application speed result.
- **Evidence:** Measured 2026-10-18 against the same interpreter source and
  ordinary optimized owning-crate bench. The baseline had both maintained
  consumer features enabled and the direct candidate feature disabled; the
  candidate enabled only `boolean-guard-short-circuit`. Both builds used Cargo
  default features. Their compiler-artifact graphs each contained 408 records
  and matched after removing only that selector from the candidate graph. The
  workload was the maintained `boolean_guard_short_circuit` Harness consumer,
  which ran the committed `guards` BEAM fixture and checked the returned guard
  pass count. The five rows were: 64 calls (`tiny`); and 262,144 calls each for
  all-true booleans, all-false booleans, nonatoms, and the mixed
  `true,false,int0` pattern. The exact fixed input accounting was:

  | Row | Pattern | Guard calls | Expected guard passes |
  | --- | --- | ---: | ---: |
  | `tiny` | `true,false,int0` | 64 | 43 |
  | `true-heavy` | `true` | 262,144 | 262,144 |
  | `false-atom-heavy` | `false` | 262,144 | 262,144 |
  | `nonatom-heavy` | `int0` | 262,144 | 0 |
  | `mixed` | `true,false,int0` | 262,144 | 174,763 |

  Expected pass counts were checked inside the consumer and the complete
  two-line output, exit status, and perf stderr were
  checked for every invocation. `guard_calls` is only a work counter, not a
  semantic-result digest.

  Each row was run in two seven-pair blocks. Every block had two warmups, seven
  A/A baseline pairs, and seven interleaved A/B pairs; the two blocks were
  pooled to N=14. Across the five rows this collected 300 observations: 280
  measured invocations (70 A/A pairs and 70 A/B pairs, two invocations per
  pair) plus 20 warmups, with no exclusions. A/A is
  reported separately and was not subtracted from A/B. Pair confidence
  intervals use 10,000 paired-percentile bootstrap resamples (seed 20261018).
  The runner pinned the measured child to the selected CPU and the monitor to a separate observer CPU, used
  a two-second quiet gate (at most 10% the selected CPU busy), sampled host state every
  250 ms, and bounded each row phase at 120 seconds. The machine was Linux Arch x86_64 with glibc 2.44 and an x86-64 system; perf was
  7.2.2-1 and the selected CPU used the powersave governor.

  Baseline and candidate were built with the ordinary release profile using
  these feature sets:

  ```sh
  cargo build --release --locked -p dreamvm-interp \
    --bench selected_etf_fun_environment --bench boolean_guard_short_circuit \
    --features selected-etf-fun-env-index-consumer,boolean-guard-short-circuit-consumer \
    --message-format=json
  cargo build --release --locked -p dreamvm-interp \
    --bench selected_etf_fun_environment --bench boolean_guard_short_circuit \
    --features selected-etf-fun-env-index-consumer,boolean-guard-short-circuit-consumer,boolean-guard-short-circuit \
    --message-format=json
  ```

  Each of the five rows (`tiny`, `true-heavy`, `false-atom-heavy`,
  `nonatom-heavy`, and `mixed`) was run in both the initial block and the
  `extra7` block, using `python3 f44-run-phase.py ROW` and
  `python3 f44-run-phase.py ROW extra7`, respectively. Each block contained
  seven A/A pairs and seven interleaved A/B pairs, pooled to N=14 per row.
  The bench ran with no positional arguments, `DREAM_F44_ROW=ROW`, and
  a scratch directory outside the repository, using `instructions:u`,
  `cycles:u`, and `task-clock:u` on the selected CPU. Each child used
  `PATH=/usr/bin:/bin`, `LANG=C`, and `LC_ALL=C`; the controller used a
  scrubbed environment and recorded the row-specific environment. The runner
  validated full stdout,
  status, counter coverage, source/build bindings, and every raw record.

  In the tables, `A → B` gives the two arm medians; each paired delta and 95%
  interval is in percent. The A/A table compares the same baseline executable
  against itself.

**A/A control** — paired deltas are `(second / first - 1) × 100`; task-clock is milliseconds.

| Workload | Instructions, first → second | Paired Δ [95% CI] | Cycles, first → second | Paired Δ [95% CI] | Task-clock ms, first → second | Paired Δ [95% CI] |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tiny | 83,863,529.5 → 83,864,626.5 | -0.006754% [-0.018138%, +0.016278%] | 41,935,242.5 → 41,731,882.5 | -0.519997% [-0.937837%, -0.018358%] | 10.600 → 10.565 | -0.611616% [-1.984108%, +0.571429%] |
| true-heavy | 5,433,077,755 → 5,433,076,495 | -0.000069% [-0.000306%, +0.000281%] | 1,109,701,430 → 1,109,656,734.5 | +0.094042% [-0.518594%, +0.749434%] | 210.900 → 211.125 | -0.078063% [-0.290589%, +0.447278%] |
| false-atom-heavy | 5,433,341,446.5 → 5,433,343,522.5 | +0.000055% [-0.000139%, +0.000140%] | 1,116,823,820 → 1,114,762,809 | -0.501137% [-0.907627%, +0.516192%] | 212.700 → 212.180 | -0.348489% [-0.754134%, +0.356444%] |
| nonatom-heavy | 5,303,067,680.5 → 5,303,059,680 | -0.000137% [-0.000280%, +0.000099%] | 1,094,502,928 → 1,092,782,656.5 | -0.241930% [-0.802995%, +0.295874%] | 209.300 → 208.390 | -0.155058% [-0.813715%, +0.627966%] |
| mixed | 4,646,454,968.5 → 4,646,450,236.5 | -0.000107% [-0.000546%, +0.000168%] | 980,116,272 → 978,568,125 | +0.844454% [-1.599023%, +1.448739%] | 186.515 → 186.750 | +0.597547% [-1.643093%, +1.548950%] |

**A/B candidate** — paired deltas are `(second / first - 1) × 100`; task-clock is milliseconds.

| Workload | Instructions, first → second | Paired Δ [95% CI] | Cycles, first → second | Paired Δ [95% CI] | Task-clock ms, first → second | Paired Δ [95% CI] |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tiny | 83,872,281.5 → 83,860,527.5 | -0.011904% [-0.025446%, +0.013263%] | 42,288,405 → 42,475,943.5 | +1.226740% [+0.117074%, +2.033360%] | 10.790 → 10.735 | +0.756252% [-0.278293%, +2.442957%] |
| true-heavy | 5,433,082,067 → 5,412,095,959 | -0.386181% [-0.386440%, -0.385892%] | 1,121,628,982.5 → 1,119,104,562 | -0.055680% [-0.824212%, +0.905192%] | 212.365 → 212.415 | -0.129981% [-0.726151%, +0.490589%] |
| false-atom-heavy | 5,433,348,258.5 → 5,433,075,953 | -0.004929% [-0.005162%, -0.004727%] | 1,119,347,781 → 1,128,406,336.5 | +1.266081% [+0.334351%, +1.649834%] | 212.240 → 214.750 | +1.233544% [+0.209800%, +1.630486%] |
| nonatom-heavy | 5,303,055,799 → 5,302,784,918 | -0.005106% [-0.005324%, -0.004948%] | 1,101,076,826 → 1,108,347,250.5 | +0.925383% [+0.135353%, +1.594637%] | 209.235 → 211.480 | +1.128144% [+0.459198%, +1.649849%] |
| mixed | 4,646,457,968 → 4,639,275,497 | -0.154620% [-0.154711%, -0.154436%] | 977,756,687.5 → 986,642,634.5 | +0.942384% [+0.273394%, +1.534474%] | 185.285 → 187.365 | +0.955192% [+0.385873%, +1.487470%] |

  In A/B task-clock, the false-atom row increased 1.234%
  (95% CI +0.210% to +1.630%), the nonatom row increased 1.128%
  (+0.459% to +1.650%), and the mixed row increased 0.955%
  (+0.386% to +1.487%). True-heavy was −0.130%
  (−0.726% to +0.491%) and tiny was +0.756%
  (−0.278% to +2.443%), both uncertain. Instructions decreased on all four
  sustained rows, but paired cycles rose on false-atom, nonatom, and mixed;
  no causal explanation is inferred from those metric differences.
- **Source:** The measured baseline computed both predicates before combining
  them:

  ```rust
  let is_true = term
      .atom_name_is("true")
      .map_err(|_| InterpError::MalformedLexicalOperand)?;
  let is_false = term
      .atom_name_is("false")
      .map_err(|_| InterpError::MalformedLexicalOperand)?;
  let passed = is_true || is_false;
  ```

  The candidate evaluated the second predicate only after the first returned
  false:

  ```rust
  let passed = term
      .atom_name_is("true")
      .map_err(|_| InterpError::MalformedLexicalOperand)?
      || term
          .atom_name_is("false")
          .map_err(|_| InterpError::MalformedLexicalOperand)?;
  ```

  The source selector and conditional production branch were removed; the
  eager baseline remains. Both consumer benches and the committed `guards`
  BEAM fixture remain available for the existing interpreter oracle.
- **Reopen when:** A simpler one-projection implementation can resolve one
  borrowed canonical atom name and compare both literals while preserving
  malformed-index errors and activated-literal projection errors, then measure
  that implementation against the current eager baseline on the same rows.

## Resolve the boolean atom name once for guard classification

- **Idea:** In `dreamvm-interp`'s `Dispatcher::op_is_boolean`, replace the two
  eager atom-name checks with one Resident atom-registry lookup and a comparison
  against both boolean names. The experiment used the default-off direct-crate
  selector `boolean-guard-single-lookup`; it changed no facade feature.
- **Verdict:** `slower` on the sustained `true-heavy` and `nonatom-heavy`
  workloads. The false-atom, mixed, and tiny task-clock intervals include zero,
  so those rows are inconclusive. This rejects the tested projection approach,
  not every possible implementation of the broader F44 idea, and establishes
  no whole-application result.
- **Evidence:** Measured 2026-10-18 against the ordinary eager implementation
  with both consumer features enabled and the direct selector disabled. The
  candidate enabled only `boolean-guard-single-lookup`; the other candidate
  selector, `selected-introspect-demand-capture`, was off in both arms. Both
  release builds used Cargo defaults and targeted `process_info_snapshot` and
  `boolean_guard_short_circuit`. Their combined artifact graphs each had 425
  records and matched after removing only the F44 selector: 44 DREAM product
  libraries used opt-level 3, debuginfo 0, and test=false; all other artifact
  profiles and targets matched. The build commands were:

  ```sh
  cargo build --release --locked -p dreamvm-sched -p dreamvm-interp \
    --bench process_info_snapshot --bench boolean_guard_short_circuit \
    --features dreamvm-sched/process-info-snapshot-bench,dreamvm-interp/boolean-guard-short-circuit-consumer \
    --message-format=json
  cargo build --release --locked -p dreamvm-sched -p dreamvm-interp \
    --bench process_info_snapshot --bench boolean_guard_short_circuit \
    --features dreamvm-sched/process-info-snapshot-bench,dreamvm-interp/boolean-guard-short-circuit-consumer,dreamvm-interp/boolean-guard-single-lookup \
    --message-format=json
  ```

  The maintained `boolean_guard_short_circuit` Harness consumer ran the
  committed `guards` BEAM fixture and checked the guard-pass count. Inputs were
  64 calls for `tiny` and 262,144 calls for each sustained row:

  | Row | Input pattern | Expected guard passes |
  | --- | --- | ---: |
  | `tiny` | `true,false,int0` | 43 |
  | `true-heavy` | `true` | 262,144 |
  | `false-atom-heavy` | `false` | 262,144 |
  | `nonatom-heavy` | `int0` | 0 |
  | `mixed` | `true,false,int0` | 174,763 |

  Every row ran in an initial block and an `extra7` block. Each block had two
  warmups, seven A/A pairs, and seven interleaved A/B pairs; the two blocks
  pooled to N=14 for each comparison phase. The five rows collected 300 observations: 280 measured invocations and 20 warmups, with no exclusions. A/A
  is reported separately and was not subtracted from A/B. The runner checked
  full output, status, counter coverage, and source/build bindings. It pinned
  the measured command to the selected CPU and the monitor to a separate observer CPU on an x86-64 system; counters were `instructions:u`, `cycles:u`, and `task-clock:u`. Each
  child used `PATH=/usr/bin:/bin`, `LANG=C`, `LC_ALL=C`, a scratch directory
  outside the repository, and
  `DREAM_F44_ROW=ROW`. A two-second quiet gate required at most 10% the selected CPU busy;
  monitor on a separate CPU sampled every 250 ms, and each row had a 120-second
  process-group deadline. Paired deltas are the median of individual B/A percentages;
  the 95% intervals use 10,000 paired-percentile bootstrap resamples (seed
  20261018).

  In the following tables, I and C are instructions and cycles; task-clock is
  in milliseconds. A→B gives the arm medians. The final column is the paired
  task-clock delta and its 95% interval in percent. A/A compares the baseline
  executable against itself; A/B compares baseline against candidate.

  **A/A control:**

  | Row | Instructions A→B | Cycles A→B | Task-clock ms A→B | Paired Δ [95% CI] |
  | --- | ---: | ---: | ---: | ---: |
  | tiny | 84,136,388.5 → 84,138,274.5 | 42,067,295.5 → 42,002,288.5 | 10.560 → 10.570 | +0.327003% [−1.260137%, +0.762631%] |
  | true-heavy | 5,433,387,445.5 → 5,433,370,471 | 1,119,857,618 → 1,121,963,702 | 212.515 → 212.950 | +0.462718% [−0.041746%, +0.913966%] |
  | false-atom-heavy | 5,433,632,630 → 5,433,638,071 | 1,116,738,946 → 1,114,573,339 | 213.900 → 213.045 | −0.306897% [−1.045711%, +0.080378%] |
  | nonatom-heavy | 5,303,343,648 → 5,303,346,039.5 | 1,100,475,522 → 1,105,520,556.5 | 210.100 → 210.790 | +0.196477% [−0.200662%, +0.906534%] |
  | mixed | 4,646,734,817.5 → 4,646,739,438.5 | 972,168,001 → 982,201,081 | 185.805 → 187.195 | +0.815126% [+0.333800%, +1.232289%] |

  **A/B candidate:**

  | Row | Instructions A→B | Cycles A→B | Task-clock ms A→B | Paired Δ [95% CI] |
  | --- | ---: | ---: | ---: | ---: |
  | tiny | 84,138,091.5 → 84,116,890.5 | 42,542,169.5 → 42,626,340.5 | 10.725 → 10.775 | −0.081522% [−2.438302%, +3.603620%] |
  | true-heavy | 5,433,368,984.5 → 5,406,093,880.5 | 1,117,723,321.5 → 1,129,889,809.5 | 213.330 → 215.285 | +0.844646% [+0.377947%, +1.679419%] |
  | false-atom-heavy | 5,433,625,643 → 5,407,399,605 | 1,127,850,852.5 → 1,124,177,786 | 214.040 → 214.130 | +0.126142% [−0.400074%, +0.446683%] |
  | nonatom-heavy | 5,303,344,632 → 5,289,959,654 | 1,094,854,678 → 1,099,241,618.5 | 210.305 → 211.310 | +0.379261% [+0.027183%, +0.803767%] |
  | mixed | 4,646,729,540 → 4,624,443,754.5 | 976,753,155 → 980,245,276 | 186.870 → 186.785 | −0.062164% [−0.933176%, +0.758993%] |

  A/A was not used as a subtraction or a noise explanation. Instructions fell
  on all four sustained A/B rows. Paired cycles increased on true-heavy and
  nonatom-heavy; the other three cycle intervals include zero. The task-clock
  regressions on true-heavy and nonatom-heavy remain the direct basis for this
  scoped verdict. No aggregate application gain or causal explanation is
  inferred.
- **Source:** The baseline called `atom_name_is("true")` and
  `atom_name_is("false")` and then combined the results. The candidate's
  `is_boolean_atom` helper resolves a Resident atom-registry index once and
  compares the borrowed name with `"true"` and `"false"`; a missing entry
  remains a malformed lexical operand. For Activated terms, a direct atom's
  borrowed name is checked against both literals, while terms without a direct
  atom retain both existing projection checks and their errors. Thus the
  measured change did not remove both checks on every term representation. The
  selector and candidate branch
  were removed after measurement; the eager baseline remains.
- **Reopen when:** A materially different implementation or compiler lowering
  can avoid the measured costs while preserving malformed-index and activated
  projection errors. Measure that implementation against the current eager
  baseline on these same workload classes; these measurements do not reject
  all possible one-projection implementations.

## Native-record admission buffer reuse

- **Idea:** In the private direct Interp preparation path, reuse the caller's activated-record vector and input-root vector when their capacities happen to match the admitted sizes. The candidate keeps exact-allocation fallbacks for every other capacity.
- **Verdict:** not worth its complexity. The tiny literal-update and creation rows each showed a paired CPU reduction, which this result credits. The 4,096-update steady rows and creation control did not establish a consistent effect: the final A/B intervals for instructions, cycles, child CPU, and peak RSS cross zero on the two N14 rows and the N7 creation row. This rejects the capacity-branch implementation, not the underlying F17 observation that admission copies buffers; that finding remains open.
- **Evidence:** Measured 2026-10-19 with Rust 1.95.0 against the same clean DREAM source, Cargo.lock, and Erly checkout in both ordinary optimized Interp benchmark builds. Candidate B enabled only the direct default-off feature native-record-admission-buffer-reuse. The maintained native_record_admission benchmark loads the committed native_records BEAM fixture through the scheduled ETF harness and verifies every full result. Its six rows exercise one and 4,096 updates from a register value, one and 4,096 updates from a compound module literal, and one and 4,096 record creations. The fixture was generated and verified against OTP 29.0.5; the focused native-record tests and strict Interp Clippy passed with the feature off and on.

  A and B used these build commands; the complete compiler-artifact graphs differed only by the direct Interp feature:

  ~~~~sh
  cargo build --release --locked -p dreamvm-interp --bench native_record_admission --features native-record-admission-buffer-reuse-bench --message-format=json-render-diagnostics
  cargo build --release --locked -p dreamvm-interp --bench native_record_admission --features native-record-admission-buffer-reuse,native-record-admission-buffer-reuse-bench --message-format=json-render-diagnostics
  ~~~~

  The frozen benchmark executables were A (fa97deb375e528ce3bba6f8459e73a55a6ea528a8ee17120cd28b469119a85a2, 77,596,408 bytes) and B (50d7bea2351f9599f5432016385ffafc00579016c13e995309bf5b02c023e8c8, 77,585,360 bytes). All 12 functional legs (six rows on each peer) exited successfully with empty stderr and exact expected two-line output.

  Timed invocations used comparator flags --cpu <work-cpus> --reps 7 --peak-rss --task-cpu wait4-total, with a separate the selected CPU observer, a two-second quiet gate, and 250 ms host sampling. Each block had two warm invocations and seven repetitions per phase. For each row the controller ran seven same-peer A/A pairs and seven baseline/candidate A/B pairs. The two 4,096-update rows were repeated for a second seven-pair block, giving 240 raw records, 16 warm records, 224 measured records, and 56 pairs in each phase.

  The register-steady and literal-steady rows also used a confirm-7 run. Every invocation was checked against the complete row output. Host monitoring collected 813 samples with a maximum 257 ms gap, load average 0.09–1.14 and PSI some avg10 0.00–0.63. No builders or workload CPU-steal ticks were observed. Quiet-gate busy fractions were at most 1.96%; this is a quiet-gate measurement, not workload busy time.

  Each cell reports the two absolute medians followed by the median of paired percentage changes, 100 × (second/first − 1), and the final paired 95% interval. The intervals use 10,000 paired percentile-bootstrap resamples with Random(20261018).choices, reset for each metric and phase; the reported endpoints are zero-based sorted elements 249 and 9,749. For the two N14 rows, the seven confirm pairs were pooled before the seven initial pairs. In A/A both executions use baseline A; in A/B the first uses baseline A and the second candidate B. Instructions and cycles include the common RSS shim/C supervisor and benchmark ELF, excluding the outer row comparator. Child CPU and peak RSS are direct benchmark-child wait4 measurements.

  **A/A control**

  | Row | Instructions (count) | Cycles (count) | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| register-tiny | 174,650,962 → 174,649,349; -0.0099% [-0.0527%, +0.0099%] | 99,053,380 → 98,977,746; +0.0820% [-0.1051%, +1.4257%] | 11.383 → 11.399; +0.3557% [-1.7240%, +4.4562%] | 54,092 → 53,924; -0.1854% [-0.7290%, +0.3788%] |
| register-steady | 15,624,025,097 → 15,631,130,892; +0.0688% [-0.1000%, +0.1161%] | 6,514,416,073.5 → 6,511,617,756.5; +0.0112% [-0.4867%, +0.5138%] | 1,225.3435 → 1,219.6435; -0.1045% [-1.1901%, +0.5512%] | 56,444 → 55,668; -0.6742% [-1.7362%, -0.1456%] |
| literal-tiny | 174,716,491 → 174,682,835; -0.0282% [-0.0589%, -0.0089%] | 98,698,923 → 98,902,005; +0.0327% [-0.4023%, +0.3246%] | 11.244 → 11.253; -0.1601% [-0.7637%, +0.7160%] | 53,492 → 53,824; +0.6207% [-0.1487%, +0.8382%] |
| literal-steady | 17,350,261,722.5 → 17,347,410,241.5; -0.0204% [-0.0735%, +0.0611%] | 6,689,007,922.5 → 6,693,698,458.5; -0.0091% [-0.1904%, +0.2824%] | 1,260.1785 → 1,262.9205; +0.2496% [-0.2074%, +0.5376%] | 55,276 → 55,462; +0.3977% [-0.1410%, +0.8558%] |
| create-tiny | 174,552,030 → 174,678,751; +0.0726% [-0.0150%, +0.1138%] | 98,575,884 → 99,050,404; +0.2901% [+0.0111%, +0.8677%] | 11.163 → 11.175; +0.5489% [-0.7751%, +2.3536%] | 54,180 → 53,776; -0.5401% [-1.2765%, -0.1924%] |
| create-steady | 16,290,490,163 → 16,286,066,530; -0.1065% [-0.1653%, +0.1733%] | 6,629,165,277 → 6,624,921,634; -0.1172% [-0.2946%, +0.0805%] | 1,244.707 → 1,239.107; -0.4781% [-0.6170%, +0.3500%] | 55,764 → 55,392; -0.3024% [-1.6877%, +0.3274%] |

  **A/B comparison**

  | Row | Instructions (count) | Cycles (count) | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| register-tiny | 174,741,055 → 174,687,932; -0.0074% [-0.0550%, +0.0248%] | 99,415,422 → 99,324,782; +0.5448% [-0.8574%, +0.7116%] | 11.332 → 11.194; -0.9972% [-2.6215%, +0.6142%] | 54,068 → 54,452; +0.5169% [-0.0816%, +1.4722%] |
| register-steady | 15,638,957,280 → 15,599,235,308.5; -0.1893% [-0.3785%, +0.0525%] | 6,512,756,473 → 6,500,824,912.5; -0.1228% [-0.9534%, +0.1445%] | 1,219.9385 → 1,220.7685; -0.0812% [-0.7503%, +0.6088%] | 56,420 → 56,124; -0.5583% [-1.2939%, +0.8934%] |
| literal-tiny | 174,702,283 → 174,693,727; -0.0049% [-0.1107%, +0.0884%] | 99,145,387 → 98,696,529; -0.2932% [-0.9612%, -0.1437%] | 11.423 → 11.181; -3.5039% [-4.0882%, -0.6519%] | 53,860 → 53,972; +0.1639% [-0.0149%, +1.4406%] |
| literal-steady | 17,340,920,992 → 17,342,538,988; -0.0050% [-0.0647%, +0.0667%] | 6,707,830,478.5 → 6,706,959,217.5; +0.0555% [-0.3633%, +0.4058%] | 1,259.113 → 1,257.295; +0.2840% [-0.2283%, +0.5992%] | 55,252 → 55,594; +0.8640% [-0.0506%, +1.6379%] |
| create-tiny | 174,636,369 → 174,618,936; -0.0082% [-0.0377%, +0.0328%] | 98,645,888 → 98,751,260; -0.2566% [-0.7495%, +0.9818%] | 11.159 → 11.05; -0.5191% [-2.4786%, -0.0540%] | 54,108 → 54,292; +0.3401% [-0.6196%, +1.1699%] |
| create-steady | 16,285,274,882 → 16,291,779,670; +0.0205% [-0.0575%, +0.1441%] | 6,622,792,125 → 6,614,378,895; +0.0744% [-0.2500%, +0.1786%] | 1,245.993 → 1,244.543; -0.4264% [-0.8432%, +0.7602%] | 55,424 → 56,152; +1.2874% [-0.3708%, +2.7019%] |

- **Source:** The candidate reused the activated vector only when capacity equaled the admitted count. It reused the input-root vector only when its capacity matched and reserving the final nil slot produced the exact requested capacity; other cases allocated and copied into exact-sized vectors. Those capacity tests and fallback branches have been removed, and direct_prepare.rs is restored to the original exact-buffer preparation. The candidate feature is removed; the shared fixed-work benchmark, fixture, OTP comparison, and baseline tests remain.
- **Reopen when:** A simpler complete ownership change demonstrates a worthwhile CPU or resource benefit on the same real update and creation consumers without adding capacity-selection branches.

## Native-record final admission buffers

- **Idea:** Have native-record producers count existing and activated fields,
  reserve the final `E + 1` value buffer and `A` coordinate buffer, and fill
  those buffers during the source pass so admission need not repack them.
- **Verdict:** not worth its complexity. This complete producer change showed
  no CPU benefit in the four measured rows. A separate allocation profile
  found a small reduction, insufficient to justify the extra counting,
  capacity, and producer logic. The original F0017 finding remains unresolved;
  this result does not establish semantic equivalence or close that finding.
- **Evidence:** Measured 2026-10-19 against the current Interp baseline with
  ordinary optimized release builds and the maintained
  `native_record_admission` benchmark. Each row used seven interleaved A/B
  pairs on the selected CPU, with child CPU measured by `wait4` and cycles and instructions
  collected by `perf`. The host was Linux x86_64 on an x86-64 system. Values below are A→B medians; percentages are the median paired
  change.

  | Row | Child CPU (ms) | Cycles | Instructions |
  | --- | ---: | ---: | ---: |
  | register-steady | 1066.274 → 1067.477 (+0.113%) | 5,711,433,993 → 5,712,051,984 (+0.011%) | 15,033,111,107 → 14,961,620,109 (−0.476%) |
  | literal-steady | 1124.576 → 1125.702 (+0.100%) | 6,009,866,884 → 6,028,056,970 (+0.303%) | 16,720,272,182 → 16,713,000,083 (−0.043%) |
  | create-steady | 1088.040 → 1089.095 (+0.097%) | 5,815,951,380 → 5,826,384,682 (+0.179%) | 15,650,916,445 → 15,651,651,764 (+0.005%) |
  | nonrecord-dispatch-tiny | 11.270 → 11.280 (+0.089%) | 94,850,271 → 95,482,154 (+0.666%) | 169,237,554 → 169,213,950 (−0.014%) |

  One `heaptrack --record-only` profile per peer on `literal-steady` reported
  16,317,002 allocations / 3,309,430,151 requested bytes for A and
  16,308,809 / 3,309,268,593 for B: a reduction of 8,193 allocations and
  161,558 bytes against totals of about 16.3 million allocations and 3.31 GB.
- **Source:** The candidate reserved exact final buffers before the record
  source pass, wrote existing and activated values directly into them, and
  appended the final nil once. Its producer counting and capacity logic has
  been removed; the current baseline remains in place.
- **Reopen when:** A simpler complete producer change shows a worthwhile CPU
  or resource benefit against the current baseline while addressing the full
  admission repacking described by F0017.
