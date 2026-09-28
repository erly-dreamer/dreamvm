# Binary-match ownership repair: 2026-08-02

The checked unique match-context projection removes the copy and re-box work
identified by the first AOT/JIT binary-parse profile. The maintained 1 MiB
`subsys_binparse` workload now retires 44.1% fewer DREAM instructions and its
cycle ratio against OTP is roughly halved. A Criterion A/B over the same field
walk is 5.26 times faster than the former generic copy-on-write projection.

The repair is retained. It clears the ADR 0009 measurement bar and preserves
exact OTP values, reductions, rollback, shared-context behavior, and all three
DREAM execution tiers. The residual profile now points to the shared bit-match
command engine, not term ownership or backend-specific generated code.

## Subject and environment

The acceptance subject is the committed `subsys_binparse.beam` fixture with
SHA-256
`561b291175dc9743d89d3e7b49d4249a0d7b77a7cc51a059ebc7be1dba4d9317`.
It walks a 1 MiB binary as 32-bit unsigned big-endian fields for 200
iterations, then exercises `binary:matches/2` and `binary:split/3`. DREAM and
pinned OTP 29.0.1 returned
`{1048576,33816576,4096,4097,1044480}`.

The host was Linux 7.1.3 on an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. All
CPUs reported the `powersave` governor. The release build completed before the
quiet measurement window. No other build, test, or benchmark ran during the
focused, subsystem, profile, Criterion, or repeated generated-AOT campaigns.
Tool versions were:

- rustc and Cargo 1.94.0;
- Cranelift 0.133.1;
- perf 7.1.1-1; and
- Erlang/OTP 29.0.1.

## Focused field walk

The focused probe loads the real `jit_bitmatch:sum32/2` fixture. Seven rounds
alternated interpreter and JIT order, subtracted a same-mode zero-iteration
control, and required every hardware event to run at least 99% of the time.
Each invocation extracted 16,777,216 fields.

The following command records the original measurement. The legacy probe and
harness were retired with owning-term generated execution; their source remains
in Git history for reproducing this historical run.

```console
cargo build --release -p dreamvm-jit-cranelift \
  --example bitmatch_walk_probe \
  --features unsafe-jit,test-observability
REPEAT=7 scripts/perf_bitmatch_walk.py
```

| Mode | Instructions per field | Cycles per field | Branches per field | Branch misses per field | Task ns per field |
| --- | ---: | ---: | ---: | ---: | ---: |
| Interpreter | 2,197.019 | 490.720 | 385.004 | 0.000626 | 95.995 |
| Live JIT | 659.253 | 159.136 | 106.048 | 0.000292 | 31.148 |

The JIT/interpreter ratio is `0.300067` for instructions and `0.324290` for
cycles. Every JIT round proved cache insertion and native completion. Every
walk reported exactly `N + 1` match attempts, helper entries, and unique
projections, with `N` commits, one terminal rollback, and no shared fallback.

## Criterion ownership A/B

The Criterion benchmark uses the same 1 MiB, 32-bit field-walk shape. Its
checked-unique leg uses the production projection. Its reference leg enters
the generic mutable view that performed the former copy and re-box on every
field under `unsafe-arena`.

```console
cargo bench -p dreamvm-term --features unsafe-arena \
  --bench match_context_projection
```

| Projection | Estimate | Throughput |
| --- | ---: | ---: |
| Checked unique | 1.7264 ms | 151.84 million fields/s |
| Generic COW reference | 9.0749 ms | 28.887 million fields/s |

The checked projection uses 19.02% of the reference time, a 5.26 times
throughput gain and an 81.0% time reduction. The benchmark retained twenty
samples per leg after a two-second warmup.

## Full subsystem sweep

The release subsystem sweep used seven perf repetitions and subtracted matched
DREAM and OTP boot counters at each scheduler setting.

```console
cargo build --release -p dreamvm-cli
REPEAT=7 scripts/perf-subsystems.sh
```

| Workload | DREAM instructions | OTP instructions | Instruction ratio | Cycle ratio |
| --- | ---: | ---: | ---: | ---: |
| Socket receive, binary | 2.329 B | 3.817 B | 0.61 | 0.44 |
| TLS record | 1.665 B | 3.049 B | 0.55 | 0.45 |
| Zlib codec | 2.352 B | 2.551 B | 0.92 | 1.03 |
| ETF round trip | 12.796 B | 2.727 B | 4.69 | 7.95 |
| Timer churn | 4.518 B | 1.376 B | 3.28 | 2.66 |
| Socket receive, list | 362.702 B | 7.520 B | 48.23 | 31.67 |
| Binary parse | 47.185 B | 2.740 B | 17.22 | 19.05 |
| Counters add, +S1 | 60.647 B | 2.960 B | 20.49 | 14.22 |
| Counters add, +S4 | 60.646 B | 2.960 B | 20.49 | 16.66 |

The prior binary-parse row was 84.369 billion DREAM instructions, a 30.80
instruction ratio and a 40.34 cycle ratio. The repair removes 44.1% of DREAM
instructions, improves the instruction ratio by 44.1%, and improves the cycle
ratio by 52.8%. The other subsystem rows remain stable enough to attribute the
large movement to binary matching rather than a broad build or host shift.

## Retained AOT and matched fallback

The generated measurement added this binary-parse subject to the production
`dreamvm build` boundary. Ten startup pairs alternated AOT and matched fallback
order. Instruction rows used seven repetitions at 100% event runtime. The
fallback uses the same generated crate, archives, dependencies, features,
release profile, main program, and workload, with only its static catalog and
link plan emptied. Its ordinary dynamic JIT policy remains enabled.

```console
PYTHONDONTWRITEBYTECODE=1 python3 scripts/perf-aot-generated.py \
  --skip-cli-build \
  --reuse-generated \
  --repetitions 10 \
  --perf-repetitions 7 \
  --report <on-disk-report>
```

| Boundary | Retained AOT | Matched fallback | AOT/fallback |
| --- | ---: | ---: | ---: |
| Net binary-parse instructions | 46,726,372,020 | 46,729,056,808 | 0.999943 |
| Ready median | 43.960 ms | 41.585 ms | 1.057114 |
| Ready MAD | 2.121 ms | 0.884 ms | |
| Ready RSS median | 275,880 KiB | 277,554 KiB | 0.993968 |
| Ready RSS MAD | 5,434 KiB | 2,456 KiB | |

Pinned OTP retired 2,580,873,084 net instructions in the generated rig, so
the retained-AOT to OTP instruction ratio was `18.104870`. Boot was 0.19% of
the generated binary-parse instruction row. Retained AOT adds 46,112 bytes to
the matched generated executable.

AOT is neutral for binary-parse instructions and does not improve this
startup boundary. The small RSS difference is below the observed dispersion
and is not an AOT memory claim.

## Residual profiles

User-cycle profiles sampled at 1,999 Hz with frame-pointer call graphs. The
live JIT profile retained 5,213 samples and the AOT profile retained 4,317;
neither lost samples.

| Self cost | Retained AOT | Live JIT |
| --- | ---: | ---: |
| Shared `run_bs_match_commands` | 57.58% | 45.62% |
| `shim_bs_match` | 9.51% | 21.02% |
| Fixed-width read | 1.87% | 1.84% |
| Selected generated body | 1.06% | 0.22% |
| Arena bump | 0.21% | 0.27% |
| `copy_into` | below 0.10% | below 0.10% |
| `clone_leaf` | below 0.10% | below 0.10% |

The prior profiles put `copy_into` at 29.18% and 22.96%, arena access at
15.84% and 17.47%, `clone_leaf` at 6.26% and 6.75%, and boxed-term drop near
9%. Those ownership descendants have disappeared or become cold background
work. The command engine and its shared helper boundary now dominate both
native products.

## Decision and routing

- Retain the checked unique projection. Its focused Criterion result and full
  acceptance workload both clear the ADR 0009 threshold.
- Keep the generic mutable view unchanged for callers that lack an exact
  uniqueness proof.
- Defer broad binary-opcode conversion until a maintained workload shows one
  of those operations materially in profile evidence.
- Proceed to one safe-Rust specialization of the exact aligned unsigned
  big-endian 32-bit command shape in the shared command engine.
- Do not begin backend-specific lowering. The selected AOT and JIT bodies
  remain below the opportunity gate, and AOT remains neutral against matched
  generated fallback on this subject.
- Re-measure the focused walk, full subsystem row, retained AOT, live JIT, and
  residual profiles after the shared specialization. Retain it only if it
  clears the arc's isolated and end-to-end gates.
