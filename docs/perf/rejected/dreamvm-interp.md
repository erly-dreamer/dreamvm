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
