# Cold detach operation storage, 2026-10-27

Admitting shared detach state once removes repeated bulk from inactive process
holders, transfer and retirement states. The selected ordinary release uses
35.5% less CPU on ring and 15.6% less on gen_server than its published parent.
The maintained native round-trip controls also improve. These local results do
not establish original benchmark recovery, process density or final acceptance.

## Products and behavior

| Product | DREAM source | CLI SHA-256 |
| --- | --- | --- |
| Published parent | `2787f98f4a97e5ee8a2a4ae09c7cdc03821ffc30` | `b0af824edfd0ed26909908c5f3a51b5db541c9ea6fef2bc2a12a604f4c8c4f3a` |
| Selected operation storage | `389b2f5b05b9680f80db8ee49eb13f8a24dd911f` | `ec21aa5722bdd9a340e11808b64fa94d3be9f2b463ee730d9e83641fcf3982b0` |

Both use erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, Rust 1.95.0,
embedded OTP 29.0.5 and Elixir 1.20.3-otp-29, ordinary default CLI features,
and `cargo build --release --locked -p dreamvm-cli --bin dreamvm`. No profiling,
test-observation, private experiment, RUSTFLAGS or profile override is enabled.

TERM admits one private allocator-origin core and moves that same allocation
through distinct seated, flight and cancellation wrappers. GC separately
admits neutral cohort progress and publication, retaining its typed lower TERM
wrapper outside the core. Standalone fragment cancellation wraps its existing
owner without allocation. Cancellation, withdrawal and restoration allocate
nothing. Per-field retirement and first-panic containment remain after the
original heap and resident loans.

Core access stays private; custody cannot be bypassed through a mutable common
projection. The transfer-service entry checks for its original migration home
before calling a non-inlined service body. Configured-home drain, halt,
nomination, refusal, acknowledgement and unwind behavior stay unchanged.
This removes the large service frame from the absent-home path.

## Ordinary CLI comparison

Use the [quiet-host procedure](../quiet-host-measurement.md) and
`scripts/perf-fixed-compare.py` with symmetric warmups, seven A/A pairs and
seven alternating A/B pairs, `--task-cpu wait4-total`, `--peak-rss`,
`--expected-stdout` and `--timeout 90`. Both products share one verified core;
orchestration uses another, the powersave governor is constant, and builds and
tests are stopped. Whole-child CPU includes startup and shutdown. User hardware
counters include the common wrapper and child; RSS is command peak, not PSS or
density. Values are medians.

Inputs are the same frozen 568-file BEAM set as the
[published refresh](runtime-cost-refresh-2026-10-27.md), aggregate SHA-256
`ce54fe19316da106e8a5a18f69112c6e7f64551cf83535adb24e2fbafecdfc0b`.
Every invocation matches complete pinned-OTP 29.0.5 stdout and exits
successfully. The published refresh supplies a portable full replay, including
the additional gen_server OTP-helper path. Change its products and table
arguments for this comparison; raw output belongs outside the repositories.

| Original command | Parent CPU (s) | Selected CPU (s) | CPU change | Instruction change | Parent / selected RSS (MiB) | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 5.434824 | 3.508204 | -35.45% | -2.64% | 392.96 / 203.62 | -0.21% |
| `ping_pong_bench:run(300000)` | 17.910887 | 15.126595 | -15.55% | -3.03% | 168.28 / 176.08 | +0.49% |
| `callext_bif_loop:run(5000000,[0])` | 0.179016 | 0.171371 | -4.27% | -0.06% | 143.03 / 147.69 | +0.49% |
| `callext_bif_loop:run(200000000,[0])` | 0.911156 | 0.908513 | -0.29% | -0.00% | 143.27 / 146.84 | -0.16% |
| `jit_callext_a:run(100000000,0)` | 1.258767 | 1.090482 | -13.37% | -0.28% | 143.68 / 147.00 | +0.05% |
| `subsys_etf:run(500)` | 6.633428 | 6.305806 | -4.94% | -0.27% | 164.36 / 170.18 | -0.08% |

Ring, gen_server, short append, external call and ETF have disjoint CPU ranges
in the improving direction. Long append overlaps and is effectively flat.
Ring command peak RSS nearly halves, while the other command peaks increase
modestly; this is not a parked-population or post-peak shrink measurement.
Instructions change far less than CPU. Source and frame inspection support
removed bulk and stack work, but do not isolate their individual timing shares.

## Active native round trips

The unchanged maintained `dreamvm-native` benchmark prices real native mailbox
receives and replies, including the new outer and lower detach admissions for
compound envelopes. Both controls use one VM scheduler, four Tokio workers and
eight concurrent callers. Setup verifies exact replies and normal shutdown;
timed calls require success and decoding but black-box replies. This is an
end-to-end control, not an isolated allocation cost or per-call output oracle.

Build both with `cargo bench --locked -p dreamvm-native --bench native_boundary
--no-run`. Both artifacts have opt-level 3, disabled debug assertions and
overflow checks, and features `beam`, `default`, `native-processes`. Their build
class differs from the CLI. Parent benchmark SHA-256 is
`df31e2321b98832f29bcf7123134b89fa02f7b428b13c772b67e4cdb1ad9101a`;
selected benchmark SHA-256 is
`bd537f793c1408874497b2f8d9ebf600bef2c03a58a37ec341570703b842a3d3`.

Run frozen artifacts directly with `--bench`, using this filter and settings:

```bash
CRITERION_HOME="$WORKDIR/run" TMPDIR="$WORKDIR/tmp" \
  taskset -c "$MEASURE_CPUS" "$BENCHMARK" --bench \
  '^native_boundary_roundtrip_c8/raw_gen_server/(control|copied_binary_64k)$' \
  --noplot --sample-size 100 --warm-up-time 3 --measurement-time 5
```

Create both directories outside the repositories and use a fresh output path
per invocation. Retain the same verified five-core set for both products, with
orchestration elsewhere and no competing heavy work. Two A/A pairs give a
limited same-binary stability check; seven alternating A/B pairs compare the
products. Each process produces both selected rows and completes its setup and
shutdown assertions. Criterion calibration varies iteration counts, so these
are not fixed-work CPU or instruction comparisons.

Each Criterion iteration is a batch of eight concurrent round trips. The table
reports medians of each invocation's estimated mean batch time, not serial
request latency or a pooled per-request mean.

| Native batch | Parent (ms) | Selected (ms) | Change | A/A change |
| --- | ---: | ---: | ---: | ---: |
| `control` | 6.1268 | 6.0033 | -2.02% | -0.10% |
| `copied_binary_64k` | 6.9382 | 6.4890 | -6.47% | +0.54% |

All seven selected estimates are below every parent estimate in each row.
The additional operation allocations do not produce a net round-trip
regression in these controls. This does not price every payload or home,
isolate allocator cost, or establish scheduler scaling.

## Historical reference and acceptance

The same six commands also run directly against the coherent historical
reconstruction, executable SHA-256
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`.
Its original DREAM/erly sources, Rust 1.94.0 and embedded OTP 29.0.1 are recorded
in the [preserved reference](pre-c1-c3-baseline-summary.md). It is not the
original August executable. Both legs use the same frozen inputs and complete
current-OTP answer checks, with the CLI method above.

| Original command | Historical CPU (s) | Selected CPU (s) | CPU cost | Instruction cost |
| --- | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 0.860599 | 3.516188 | 4.09x | 3.99x |
| `ping_pong_bench:run(300000)` | 2.961105 | 15.244310 | 5.15x | 3.87x |
| `callext_bif_loop:run(5000000,[0])` | 0.029028 | 0.171655 | 5.91x | 6.00x |
| `callext_bif_loop:run(200000000,[0])` | 0.530646 | 0.905314 | 1.71x | 1.62x |
| `jit_callext_a:run(100000000,0)` | 0.442747 | 1.092517 | 2.47x | 1.86x |
| `subsys_etf:run(500)` | 0.722232 | 6.308263 | 8.73x | 9.86x |

Every selected CPU range remains above the historical range. A/A CPU drift
spans -3.87% to -0.16%; the largest percentage is the approximately 29 ms short
append control. That duration caveat does not approach its 5.91x product gap.
These are whole-child CPU comparisons; the original startup-subtracted,
wall, throughput, density and scaling metrics still require their own runs.
No original-recovery claim follows from the local gains.

Focused custody, refusal, moving-root, budget-one, transfer, first-panic and
original large-return controls pass. Independent source reviews are clean.
The integrated gate's smaller-box lint is repaired at the original retirement
boundary; all failed stages pass on focused rerun, including complete SDK
consumers, and online/offline transition controls pass. Workspace nextest
completes with one obsolete iterator hash-failure injection target. The repair
injects refusal at actual stored-route admission while retaining terminal
failure, exact results and live collection controls; the focused map family
passes. All other executed workspace tests pass. Final DREAM and erly
preflights, full original metric recovery, density, Young-only collection,
semantic copy debit and wider interop qualification remain open.
