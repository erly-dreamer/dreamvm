# Performance recovery

Status: active. This plan coordinates post-Wave-6 performance recovery and ERTS
de-mirroring across the unified `dreamvm-core-*` runtime. The
[inside-out optimization map](../perf/inside-out-optimization-map.md) owns the
per-ring baseline tables and `N1` through `N6` continuation queue (`P1` through
`P12` shipped);
[performance status](../perf/status.md) owns qualified numerical claims and
[dated runs](../perf/runs/) retain provenance. Rust interop and performance are
equal shipping requirements under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md).

## Outcome and compatibility boundary

Recover and surpass every row of the coherent pre-C1/C3
[historical baseline](../perf/runs/pre-c1-c3-baseline-summary.md) and reach the
`Pass 3` targets against `mise.toml`-pinned OTP 29.0.5 on each workload's
recorded metric.

Pinned OTP is the oracle for observable BEAM behaviour: results, exceptions,
causal signal and message ordering, wire formats, and bounded cooperative
preemption ([beam-compatibility.md](../stewardship/beam-compatibility.md)).
DREAM is not a port of ERTS and does not copy ERTS internal mechanisms to match
unspecified quantities (map iteration order, crash-dump atom indices, C struct
heap word sizes, GC cadence, exact reduction integers, or internal trap MFAs).
Where an existing differential test asserts exact equality on an unspecified
ERTS quantity, normalize that test to assert the behavioral invariant
([test-discipline.md](../stewardship/test-discipline.md)) in the same batch that
simplifies or optimizes the runtime.

## Inside-out execution standing and next `Pass 3` queue (`Ring 0` through `Ring 5`)

All 20 legacy C1/C3 runtime crates, `dreamvm-boot-image`, and the post-cutover
ERTS internal mirrors (`otp_atoms.rs`, `60`-bit `TAG_SMALL` clamps, `OtpExtent`,
`PaidWork`, `pdict_words`, `term_to_binary_units`, `stops_before_bif_body`, and
`ets_tree`'s C AVL static stack) are deleted. The initial `P1` through `P12`
safe-Rust (`#![forbid(unsafe_code)]`) cuts are integrated and qualified in
[post-wave6-inside-out-qualification-2026-11-22.md](../perf/runs/post-wave6-inside-out-qualification-2026-11-22.md),
cutting the `dreamvm` release binary by `54.9%` (`100.84 MiB`, `.text`
`23.29 MiB`), dropping the 37-probe opcode geometric mean to `667.4`
instructions/iteration (`-53.1%` vs Wave 5, `-73.8%` vs C1/C3), flattening
multi-scheduler daemon `pingpong` and `mixed` from `+S1` to `+S4` (`3.50x` and
`3.45x` OTP), and qualifying `tailchain` (`0.87x` wall), `ring` (`1.26x` wall),
`1,000`-worker density (`2.100 KiB`, `0.66x` OTP), `socket_recv_binary` (`0.84x`
cyc), `zlib_codec` (`1.43x` ins), `crypto_hash` (`1.28x` cyc), `jiffy_encode` /
`jiffy_decode` (`1.56x` / `1.16x` ins), `zstd_rt` (`0.57x` ins), small and
`256 KiB` fragmented distribution (`1.21x` and `1.49x` OTP), and Phoenix
LiveView `fanout` (`0.77x`, `1.04x`, and `0.78x` OTP at `+S1`, `+S4`, and `+S32`
with `0` errors).

Active inside-out continuation (`N1` through `N6` in
[inside-out-optimization-map.md](../perf/inside-out-optimization-map.md)) owns
the remaining `Pass 3` rows:

1. **`Ring 0` (`dreamvm-core-word`, `dreamvm-core-heap` - `N2`, `N3`):**
   - Specialize `TAG_CONS` spine evacuation in `RegionOwner::collect_minor` to
     close `sieve(16K)` (`11.88x` wall).
   - Reuse thread-local Karatsuba scratch buffers and tune the schoolbook
     crossover in `bigint.rs` to move `factorial(50K)` from `1.62x` below the
     `<= 1.5x` wall bar.
   - Split cold execution fields out of `ActorColdExec` and compact `PidSlot`
     entries to move `100,000`-worker idle residency from `5.629 KiB` to
     `<= 3.0 KiB` PSS/proc.
2. **`Ring 1` (`dreamvm-core-heap`, `dreamvm-ets`, `dreamvm-core-jit` - `N4`):**
   - Keep `BsMatch` `bit_offset` in a Cranelift SSA register across consecutive
     `BsGetInteger2` / `BsGetBinary2` segments (`binary_parse` `4.23x -> <= 1.5x`
     ins) and build synchronous passive-recv byte lists directly in caller
     `young` space (`socket_recv_list` `1.93x -> <= 1.5x`).
   - Add direct `CoreBifRegistration` entrypoints for `ets:lookup/2` and
     `ets:insert/2` (`ets_rw` `4.28x` ins) and inline immediate `phash2` fast
     paths (`ehash` `3.98x` ins).
3. **`Ring 2` (`dreamvm-core-code`, `dreamvm-core-jit` - `N1`):**
   - Introduce a native-to-native Cranelift call convention (`call` / `ret`
     with `X[0..3]` in registers) across intra-module functions and
     `ExportIC`-cached cross-module targets so `fib` (`2.72x` ins), `mutual`
     (`3.44x` ins), `callext` (`4.58x` ins), `json_rt` (`9.92x` ins), and
     Elixir/Phoenix call chains avoid `StepOutcome` / `RAW_KIND_MODULE_SWITCH`
     trampolines, plus a dedicated `BAppend` (`erlang:++/2`) helper for
     `callext_bif` (`3.47x` ins) and direct `lists:reverse/2` (`3.91x` ins).
4. **`Ring 3` (`dreamvm-core-actor`, `dreamvm-core-exec` - `N5`):**
   - Inline uncontended `[alias]` `monitor/2` and `demonitor([flush])` fast
     paths (`gen_server` `2.93x -> <= 1.5x` compute wall) and emit direct
     Cranelift helpers for `counters:add/3` (`counters_add` `3.58x -> <= 1.5x`
     ins) and indexed timer cancellation (`timer_churn` `1.95x -> <= 1.5x` ins).
5. **`Ring 4` and `Ring 5` (`dreamvm-bif-crypto`, `dreamvm-bif-inet`,
   `dreamvm-liveview` - `N6`):**
   - Cache expanded stateless AES-GCM key schedules per thread and write AEAD /
     TLS output `RefcBin` payloads in place (`crypto_aead` `2.85x -> <= 1.5x`,
     `tls_record` `1.67x -> <= 1.5x`).
   - Compound `Ring 2` native cross-module calls, `Ring 1` fused `BsMatch`
     frame decoding, and `Ring 3` inline monitor/alias hops to bring full-stack
     Phoenix LiveView `pingpong` (`6.94x` to `7.47x`) and `saturation` (`5.71x`
     to `7.38x`) within the `<= 1.5x` bar.

## Resident footprint

Parked-process density (`P5`) targets `<= 3.0 KiB` PSS per idle worker at
`100,000` processes on `scripts/perf-process-density.py` by keeping cold per-actor
buffers lazy until first use: `spare_young` (`Vec::new_in`, `0 B` until first
Minor GC), `MailboxQueue::new()`, right-sized `ActorExec.x_ext` via `XRegFile`
(`0 B` while live registers fit in `ActorHot::x`), `64`-word initial unhinted
`young` capacity, `CodeModule`-owned inline-cache tables, and single-allocation
`Actor::new_beam_with_heap` construction.

## Acceptance and measurement

For each ring batch:

- Verify crate-wide release assembly (`_RNv` symbols: `0` `sret` stack-return
  spills and `0` `panic_bounds_check` calls on hot paths) and delete the
  superseded code path in the same change.
- Preserve pinned-OTP observable results, errors, causal ordering, and
  cooperative preemption across interpreter and Cranelift JIT, alongside all
  supported Rust process homes (`Async`, `Thread`, `Fiber`, `Service`,
  `Node::with_process`) and Rustler `0.37.4` callbacks.
- Measure frozen `--release` binaries on a quiet host (`0` competing `cargo`,
  `rustc`, `nextest`, or BEAM processes) with interleaved runs and hardware
  counters per [quiet-host-measurement.md](../perf/quiet-host-measurement.md).
  Instructions (`instructions:u`) attribute executed work; cycles, wall latency,
  and resident PSS (`perf-process-density.py`) qualify contention and memory.

Final release acceptance requires every benchmark basket row to meet its
`Pass 3` standing without averaging away a miss, passing `just gate`, workspace
`nextest`, `just preflight`, and `just acceptance`.
