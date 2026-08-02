# Performance status

This page records the latest maintained performance baseline. Ratios are DREAM
divided by OTP, so lower is better. Measurements compare the default release
build with OTP 29.0.1 at matched scheduler settings.

The complete v0.7 cut record is
[v0.7-cut-2026-07-11.md](runs/v0.7-cut-2026-07-11.md). That remains the latest
full-system baseline. The current quiet-host CPU, subsystem, wall-clock, and
hot-BIF baseline is
[v0.8-pre-aot-baseline-2026-08-01.md](runs/v0.8-pre-aot-baseline-2026-08-01.md).
It does not refresh application, scaling, memory, or cold-start measurements.
The binary-match ownership follow-up and refreshed subsystem rows are in
[bitmatch-ownership-repair-2026-08-02.md](runs/bitmatch-ownership-repair-2026-08-02.md).
The rejected shared-command follow-up is in
[bitmatch-shared-command-rejection-2026-08-02.md](runs/bitmatch-shared-command-rejection-2026-08-02.md).
The retained startup and multi-VM AOT matrix is in
[aot-multivm-startup-2026-08-02.md](runs/aot-multivm-startup-2026-08-02.md).
The bounded native-cost observation is in
[native-cost-encode-hex-2026-08-02.md](runs/native-cost-encode-hex-2026-08-02.md).
The second bounded observation is in
[native-cost-term-to-binary-2026-08-02.md](runs/native-cost-term-to-binary-2026-08-02.md).
The retained shared AOT/JIT counter lowering and refreshed counter baseline are
in
[counters-native-boundary-2026-08-02.md](runs/counters-native-boundary-2026-08-02.md).

## CPU instruction baseline

These quiet-host rows come from `scripts/perf-counters.sh` with boot cost
removed and seven repetitions. The default release build enables the JIT and
jemalloc.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| fib | 3.531 B | 2.841 B | 1.24 | 0.612 B | 0.673 B | 0.91 |
| mutual recursion | 15.729 B | 12.013 B | 1.31 | 2.866 B | 2.649 B | 1.08 |
| tail-call chain | 2.114 B | 2.944 B | 0.72 | 0.515 B | 0.522 B | 0.99 |
| ring | 10.704 B | 2.109 B | 5.08 | 4.093 B | 0.843 B | 4.86 |
| gen_server | 41.170 B | 3.251 B | 12.66 | 14.933 B | 1.249 B | 11.96 |

Native recursion remains near cycle parity with OTP. Ring and gen_server are
still dominated by process and term machinery, and their instruction ratios
have risen from the July 17 v0.8 checks of 4.39 and 11.81.

### External-call paths

The focused counter rows use larger workloads so VM boot is at most 10% of the
raw measurement.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| call_ext | 17.009 B | 6.525 B | 2.61 | 2.203 B | 2.845 B | 0.77 |
| call_ext BIF | 19.419 B | 28.353 B | 0.68 | 2.607 B | 6.544 B | 0.40 |

The `erlang:++/2` call-ext BIF row is materially ahead of OTP by both
counters. The ordinary cross-module Erlang call retires more instructions but
fewer cycles.

## Subsystem instruction baseline

These quiet-host rows come from `scripts/perf-subsystems.sh` with seven
repetitions. The counter rows use the later seven-round interleaved candidate
campaign, with a same-binary boot sample for every workload process.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | Cycle ratio | Note |
| --- | ---: | ---: | ---: | ---: | --- |
| socket receive, binary | 2.329 B | 3.817 B | 0.61 | 0.44 | Boot-sensitive |
| TLS record | 1.665 B | 3.049 B | 0.55 | 0.45 | Boot-sensitive |
| zlib codec | 2.352 B | 2.551 B | 0.92 | 1.03 | Boot-sensitive |
| ETF round trip | 12.796 B | 2.727 B | 4.69 | 7.95 | Term construction and copying |
| timer churn | 4.518 B | 1.376 B | 3.28 | 2.66 | Boot-sensitive, fix retained |
| socket receive, list | 362.702 B | 7.520 B | 48.23 | 31.67 | List construction and GC |
| binary parse | 47.185 B | 2.740 B | 17.22 | 19.05 | Shared bit-match command engine |
| counters add, +S1 | 12.574 B | 2.958 B | 4.25 | 3.50 | Retained direct checked lowering |
| counters add, +S4 | 12.572 B | 2.960 B | 4.25 | 4.90 | Helper and term residual |

The TLS row is not a bulk-throughput claim: one short connection gives the
handshake a large share of the sample. Use a sustained transfer workload before
making a TLS throughput decision.

The timer signal-queue fix retains its July 17 result. Socket-list remains an
open repeated-GC-evacuation problem. The checked unique match-context
projection reduces the binary-parse row by 44.1% of DREAM instructions and
improves its cycle ratio by 52.8% from the August 1 baseline. Its Criterion A/B
is 5.26 times faster than the former generic copy-on-write projection. Small
shifts in boot-sensitive rows are not regression evidence.

### AOT and JIT attribution

The first matched [AOT and JIT binary-parse
attribution](runs/aot-jit-binparse-attribution-2026-08-01.md) joined one exact
`subsys_binparse:walk/2` definition across retained AOT and live JIT. Both
tiers used the same source identity, ordinary recipe, semantic decisions, and
canonical completed CLIF. The generated body accounted for only 0.65% of AOT
samples and 1.22% of JIT samples. The larger costs were bit-match helpers,
match-context handling, and term copying, cloning, and dropping.

Five alternating pairs put AOT at 0.997620 times JIT instructions and 0.992743
times JIT wall time. This is neutral for product and backend decisions. It
rejects a new guard or type-fact consumer for this subject because even the
complete generated-body ceiling does not clear the two-percent opportunity
gate. Future binary-parse work belongs at the bit-match context and term
ownership boundary, not in speculative native specialization.

The ownership repair validates that routing. A repeated generated campaign
put retained AOT at `0.999943` times matched generated fallback instructions
for binary parsing. Its startup-to-ready median was 43.960 ms versus 41.585 ms
for fallback, so AOT does not improve that startup boundary. Post-repair
profiles remove `copy_into` and `clone_leaf` from the reported hot set and put
the shared command engine at 57.58% of AOT and 45.62% of JIT samples. The next
exact shared-Rust specialization saved only 0.05% of interpreter instructions
and 0.15% of JIT instructions, so it is rejected. Its 12.79% JIT cycle
improvement does not satisfy the retain rule's independent instruction gate.
Backend-specific fixed-field lowering and an SSA cursor remain closed for this
subject.

The retained startup and multi-VM matrix separates native execution value from
boot. At N=20 with the minimal runtime, AOT uses 77.93% fewer instructions and
49.01% fewer cycles than interpretation by the warm boundary. At ready, it is
within 0.09% of interpreter instructions. The OTP profile instead pays 4.53%
more AOT instructions and 7.00% more cycles at ready. The same overhead appears
in the dynamic-JIT and process-per-VM controls. Current AOT is a hot-code win,
not a time-to-first-boot accelerator. Clone versus fresh bundle construction
does not clear a reuse gate, so archive and catalog reuse remain unimplemented.
Exactly 636 dynamic native completions and 9 cache insertions recur per VM
before OTP ready, which opens diagnostic boot-closure coverage and
publication-contract research. Loader-integrated runtime AOT remains gated on
that inventory.

The exact counter follow-up is the first large positive shared-code-generation
result from this cycle. One compiler-produced `counters:add(Ref, 1, 1)`
self-tail window now calls the shared checked semantic seam directly. Relative
to matched pre-candidate binaries, it removes 79.38% of JIT instructions and
78.93% to 78.94% of AOT instructions. Median cycles improve by 71.38% to
76.17%. The exact observer records one completing native Entry after eight
interpreter warmup calls, with no deoptimization or interpreter trampoline.
The linked AOT executable retains and executes the same Entry shape.

The improvement moves the remaining owner. Post-candidate JIT profiles put the
checked helper closure, `Term::clone`, and `drop_word` at 85.70% to 86.50% of
instruction self. `dispatch_resolved_mfa` falls from roughly 12% to below
0.1%. Further counter work belongs at checked-helper validation, atomic work,
and term ownership, not the resolved-MFA transition that this candidate
removes.

## Wall-clock microbenchmarks

The maintained throughput harness reported these boot-subtracted DREAM to OTP
compute ratios with eleven repetitions. Every workload returned the same
result on both VMs.

| Workload | DREAM compute | OTP compute | Ratio | 1.5x bar |
| --- | ---: | ---: | ---: | --- |
| ring | 57.04 ms | 14.70 ms | 3.88 | fail |
| sieve | 153.49 ms | 11.01 ms | 13.94 | fail |
| factorial | 1,044.33 ms | 530.83 ms | 1.97 | fail |
| fib | 44.37 ms | 49.89 ms | 0.89 | pass |
| gen_server | 153.12 ms | 10.53 ms | 14.55 | fail |
| mutual recursion | 16.16 ms | 12.30 ms | 1.31 | pass |
| tail-call chain | 103.16 ms | 102.97 ms | 1.00 | pass |
| call_ext | 34.92 ms | 29.04 ms | 1.20 | pass |
| call_ext BIF | 9.02 ms | 32.99 ms | 0.27 | pass |

The BIF wall row is close to DREAM's 50.69 ms start-up subtraction floor, so
the larger counter row is the authoritative signal. The full run record also
contains current DREAM-only Criterion anchors for BIF dispatch, list search,
and map iteration.

## Memory and startup

- `scripts/perf-spawn-rss.sh` measured about 4.0 KiB of resident memory per
  process, compared with about 2.4 KiB on OTP.
- The current quiet-host
  [OTP boot archive and BootImage closeout](runs/boot-image-cold-start-2026-07-22.md)
  measured the historical synthetic kernel row at 105.69-106.04 ms, still above
  its `<100 ms` bar. The public integrated boundary is separate.
- The follow-up
  [selector-free production-default spot](runs/production-default-cold-start-spot-2026-07-22.md)
  measured 113.49 ms at the integrated image-detached boundary and a 415.434 ms
  production-process median. It confirmed 202 Stored / 1,326 Deflated entries,
  no archive selector, and zero accepted, zero raw-fallback, and 74
  not-considered image admissions. This spot did not run the historical row,
  so that bar remains open.
- Storing the exact 202 BEAM entries selected by OTP's no-dot boot script
  improved the primary embedded CLI median by 3.25% and integrated boot by
  8.00%, for a 2,028,592-byte larger archive. This bounded policy is now the
  production default; an explicit `deflated` selector retains the compact
  all-Deflated alternative.
- Current BootImage activation regressed the same-binary primary row by 3.50%
  to 3.58%, added 17.13% to 18.78% instructions, and raised peak RSS by 10.89%
  to 11.46%. Production bundles no longer attach it. Deterministic producer
  and carriage remain dormant pending cleanup or a separately evidenced
  redesign; do not describe it as an accelerator or extend it on this design.

Startup and process-memory figures remain host-sensitive. The closeout uses a
warm page cache and is not a first-access or public latency guarantee.

## Scheduler scaling

The latest retained Phoenix saturation curve used 32 clients and matched
scheduler counts. It verifies that the serving path scales across schedulers;
the remaining gap to OTP is throughput per scheduler.

| Schedulers | DREAM requests/s | Scale from DREAM +S1 | OTP requests/s | OTP/DREAM throughput |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 1,584 | 1.00x | 45,947 | 29.0x |
| 4 | 7,562 | 4.77x | 139,961 | 18.5x |
| 8 | 11,214 | 7.08x | 183,619 | 16.4x |
| 16 | 13,407 | 8.47x | 202,070 | 15.1x |

This is a saturation diagnostic, not the mixed application-latency gate. The
last complete application basket was recorded on 2026-06-30 in
[app-latency-2026-06-30.md](runs/app-latency-2026-06-30.md); it predates the
v0.7 scheduler and JIT work and must be rerun before publication.

## Distribution

`scripts/perf-dist-throughput.sh` measured small-message round trips between
about 1.15x and 1.46x OTP. The result was sensitive to host noise. Wire-format
coverage across the 64 KiB fragmentation boundary is a correctness test, not a
throughput measurement.

## Rust interop boundary

The latest dedicated native-boundary record is
[native-boundary-2026-07-15.md](runs/native-boundary-2026-07-15.md). It compares
raw and typed gen_servers on the same protocol, records the fiber idle-wake
fix, and profiles the shared monitored-call lifecycle. Use
`just native-boundary-bench` for the maintained smoke measurement. The codec,
resident service, and cross-runtime comparison rules are described in
[Performance at the Rust and BEAM boundary](../rust-interop/15-performance.md).

The observational native-cost campaign classifies `binary:encode_hex/1` as
growing physical work: about 648 fixed instructions plus 23.303 instructions
per input byte over the tested range, with R squared `0.9999998908`. Its
explicit authoritative reduction policy remains unchanged, and the evidence
packet emits no policy recommendation.

The second campaign classifies `erlang:term_to_binary/1` as growing over
proper lists: about 3,360 fixed instructions plus 248.826 instructions per
list cell over 0 through 4,000 cells, with R squared `0.9999868238`. The 0
through 1,024-cell sensitivity fit also passes at `0.9998339904`. Its explicit
authoritative cost of 1 remains unchanged, and the evidence packet emits no
policy recommendation.

## Jiffy native path

The current split record is
[Jiffy encode and decode, measured separately](runs/jiffy-split-2026-07-15.md).
At roughly 23 KiB, encode is 1.30x OTP instructions and 1.88x cycles, within the
2x Jiffy guidance. The latest decode follow-up is 4.09x instructions and 4.83x
cycles. Batching parser phases to the existing scheduler-slice limit reduced
the current-tree 23 KiB row by 12.31% in instructions and 17.07% in cycles.
The earlier small-call loaded-module lookup problem is fixed; current profiles
point to general term construction, result ownership, and GC live-box tracking.
The old combined Jiffy ratio predates the direct parser and should not be used.

## Application compiler workload

The current instruction baseline is in
[Elixir compiler correctness baseline](runs/elixir-compiler-correctness-baseline-2026-07-16.md).
EEx-200 retires 81.174 billion instructions and Plug.Debugger retires 287.154
billion after switching the collector's private pointer sets to deterministic
pointer-key hashing. That removes 1.34% and 3.05%, respectively, from the
post-correctness baseline.

The earlier 3.982-second EEx and 15.85-second Plug medians predate real
system-task execution and physical-word arena accounting. They remain useful
history in [the closure ownership run](runs/elixir-compiler-closure-borrow-2026-07-15.md),
but are not current runtime baselines. Compiler throughput remains an open
release concern rather than a performance claim.

## Open performance work

The current measured gaps are:

- process and message machinery in ring and gen-server workloads;
- term construction and copying in ETF, list socket delivery, and the retained
  counters helper boundary;
- Jiffy decode term construction, result ownership, and GC live-box tracking;
- binary parsing remains above OTP, but the tested shared-command
  specialization does not clear its instruction gate;
- native-tier setup adds roughly 4.5% instructions and 7% cycles to the
  measured OTP ready boundary for both AOT and dynamic JIT;
- a fresh mixed-application latency run on the v0.8 codebase; and
- a full release basket covering application, scaling, memory, and startup.

Implementation work belongs in [the backlog](../process/backlog.md). Experiment
notes should explain a measured decision; this page should remain a compact
description of the latest baseline.
