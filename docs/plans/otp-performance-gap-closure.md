# Performance recovery

Status: active. This plan coordinates post-Wave-6 performance recovery and ERTS
de-mirroring across the unified `dreamvm-core-*` runtime. The
[inside-out optimization map](../perf/inside-out-optimization-map.md) owns the
per-ring baseline tables and `P1` through `P12` root-cause queue;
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

## Inside-out execution sequence (`Ring 0` through `Ring 5`)

All 20 legacy C1/C3 runtime crates and `dreamvm-boot-image` are retired. Rather
than redesigning outer layers around inner-layer bottlenecks, work proceeds
strictly inside-out from `Ring 0` to `Ring 5`, combining ERTS-costume removal
with the traced `P1` through `P12` safe-Rust (`#![forbid(unsafe_code)]`) cuts in
[inside-out-optimization-map.md](../perf/inside-out-optimization-map.md):

1. **`Ring 0` (`dreamvm-core-word`, `dreamvm-core-heap` - `P1`, `P5`, `P7`, `P10`):**
   - Restore native 61-bit signed `TAG_SMALL` (`-(1 << 60)..=(1 << 60) - 1`) and
     compact DREAM bootstrap atoms (deleting `otp_atoms.rs`).
   - Delete shadow ERTS word-size accounting (`OtpExtent`, `LayoutRecount`,
     `place_message_as_otp`, `S_REDZONE`, `S_RESERVED`, fake `persistent_term`
     C-table bytes) in favor of truthful `RegionOwner` and `OriginAlloc`
     physical word/byte accounting.
   - Restore the zero-transcode 32-way bitmap `HDR_HAMT_NODE` with zero-alloc
     `HDR_HEAP_BIN` key hashing, stack `[RawWord; 33]` path copies, and stack
     `[RawWord; 32]` single-sort `FlatMap` construction (`P1`).
   - Replace `ColdCustodyTable`'s SipHash `HashMap` with flat zero-hash custody.
   - Make `spare_young` and `MailboxQueue` lazy and shrink unhinted initial
     `young` to `64` words (`P5` `100K` density); pass `&mut [&mut [RawWord]]`
     root slices in place to `collect_minor` with `young_stack_watermark` and
     generational nursery headroom (`P7`); add in-place scalar `BigInt * u64`
     and Karatsuba multiplication (`P10`).
2. **`Ring 1` (`dreamvm-core-code`, `dreamvm-core-jit`, `dreamvm-core-exec` - `P4`, `P6`, `P12`):**
   - Delete `small_result_out_of_range` (`tailchain` recovery), per-`BReturn`
     `FCALLS` checks (`fib` and `mutual` recovery), `emit_stack_words`,
     `stops_before_bif_body`, per-callout `refresh_raw_views` dummy resizing,
     `staged_export_stubs`, and `pdict_words`.
   - Lift the `2,048`-instruction production JIT cap by compiling per BEAM
     function (`FuncJitSlot`) on the background `dream-jit` thread with `calls +
     backedges` hotness and loop-backedge OSR entry so `lists`, `string`,
     `erl_eval`, `json`, `Elixir.Enum`, `Elixir.Jason.*`, and `Elixir.Plug.Conn`
     execute natively.
   - Support tail-called BIFs in `rt_call_ext` and wire
     `try_eval_jit_core_bif_fast` into `rt_call_bif_site` (`counters_add`
     recovery); inline `BRem`, `BDiv`, `BBsl`, `BBsr`, core guard BIFs, and
     multi-key `BGetMapElements` (`P4`); inline `bs_get_tail` (`preserve_pos`)
     and reuse `HDR_SUB_BIN` / `HDR_MATCH_CTX` in place (`P6`); propagate local
     `TAG_SMALL` proofs, pin `y_top` in SSA, and scope `BReturn` switches (`P12`).
3. **`Ring 2` (`dreamvm-core-actor`, multi-scheduler `+S<N>` - `P3`, `P9`):**
   - Delete `send_copy_reductions` second walks, `otp_signal_count`, and
     `gc_on_schedule_in`.
   - Expand `DetachedTerm::InlineWords` to `[RawWord; 16]` with internal
     `SPACE_DETACHED` relative pointers and replace `SlabCopy.memo: HashMap`
     with a linear two-pass slab copier (`P9`).
   - Fold same-shard signals directly, spawn locally when `run_queue.len() <= 1`,
     shard BIF timers per scheduler, delete the spurious Shard-0 doorbell notify,
     compute `PidSlot` `current_function` lazily, and add bounded micro-spin
     before `Condvar` parking (`P3`).
4. **`Ring 3` (`dreamvm-core-bif`, `dreamvm-bif-*`, `dreamvm-ets` - `P8`):**
   - Delete `PaidWork` post-hoc fake trap parking, C-`qsort` curve fits, and
     `TAIL_BIF_RETURNED` / `hbif` tables; apply uniform `1`-per-call baseline
     reductions, `O(1)` inline work charges from already-known sizes, and
     pre-work `CoreYieldingBif` chunking only above real throughput thresholds.
   - Restore native `lists:seq/2,3` and direct `counters:{add,sub,get,put}` fast
     paths, SIMD `memchr::memmem` binary search, and zero-`Vec` `lists:reverse`.
   - Replace `ets_tree`'s C AVL static stack with an `O(log N)` Rust B-tree
     (retaining `ets:repair_continuation/2`'s tuple boundary), bind
     `ACTIVE_CORE_ETS` TLS on worker threads, read `host_hooks` lazily, and add
     flat-tuple zero-alloc `DetachedRow` copies (`P8`).
5. **`Ring 4` and `Ring 5` (`dreamvm-etf`, `dreamvm-bif-inet`, `dreamvm-port`, `dreamvm-distribution`, `dreamvm-rustler-shim` - `P2`, `P9`, `P11`, `P12`):**
   - Delete `core_wire::term_to_binary_units` so `term_to_binary` streams in a
     single pass (`etf_roundtrip` recovery).
   - Restore `{kernel, inet_backend} = socket` default while keeping a lean,
     non-`O(N)` `tcp_inet` / `udp_inet` driver for explicit `{inet_backend,
     inet}` callers; land `Arc<OwnedFd>` socket reactor registration, TLS `64
     KiB` recv scratch, `writev` `nif_sendv` (`P11`), pre-grown `binary_to_list`,
     streaming `crc32` (`P9`), and zero-copy `DFLAG_FRAGMENTS` framing (`P12`).
   - Finish `P2` in `dreamvm-rustler-shim`: bulk `alloc_flatmap_pairs_raw` and
     borrowed atom `&str` views in `serde_impl`, plus a persistent bounded dirty
     NIF worker pool.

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
