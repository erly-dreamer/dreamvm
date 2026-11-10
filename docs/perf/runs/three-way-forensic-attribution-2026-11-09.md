# Three-way structural forensic attribution, 2026-11-09

This diagnostic campaign decomposes the full gap between the current runtime,
the reconstructed coherent [pre-C1/C3 product](pre-c1-c3-baseline-summary.md),
and pinned OTP 29.0.5 across the seventeen-command basket (plus three slope
controls) and all thirty-seven `op_cost_probe` primitives. It establishes
code-level mechanisms, struct layouts, cache/TLB stalls, and ABI-level heap
allocation budgets to order structural recovery work; it does not claim
recovery.

## Frozen products and measurement scope

| Arm | Source identity | Ordinary CLI SHA-256 | Toolchain and runtime |
| --- | --- | --- | --- |
| Historical pre-C1/C3 | DREAM `1461a5bf5709fbff8ef985ed188cf004e5c6d568`, erly `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `90248e9faeda0c30c069e8bee34871619adae0af39265a92c4873c5aef54d84a` | Rust 1.94.0 (verified 0.99x to 1.01x codegen parity on 1.95.0), embedded OTP 29.0.1 |
| Current runtime | DREAM `2265be6979b2fe6fd1e12c08b529f5e1f4e38287`, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` | `b0f69d9899e071b573d45e72bed6cd3ec90f750543053ecf739ec95362c1932d` | Rust 1.95.0, embedded OTP 29.0.5 |
| Stock OTP oracle | Pinned OTP 29.0.5 (`erl +S 1:1 +sbwt none -noshell`) | n/a | Pinned OTP 29.0.5 |

Ordinary release timings and PMU counters use `cargo build --release --locked -p
dreamvm-cli --bin dreamvm` on one verified quiet logical core with identical
fixture inputs and complete pinned-OTP stdout agreement. Call-graph profiles,
`-Z print-type-sizes` layouts, and GDB ABI allocation censuses use matched slim
(`--no-default-features`) release-optimized DWARF binaries with
`DREAM_OTP_ROOT` pointed at pinned OTP 29.0.5, verified for `.text` codegen
parity (`< 1.5%` frame-pointer delta). See the
[forensic playbook](../forensic-playbook.md) for replay recipes.

## Cold-boot floor vs steady-state marginal slopes

Minimal CLI execution (`fib:fib(0)`) regressed from `15.9 ms` CPU (`86.3M` user
instructions) in pre-C1/C3 to `147.5 ms` CPU (`3,076.5M` user instructions,
`35.67x` instructions). Slim `--no-default-features` execution still retires
`2,918.1M` user instructions (`130.1 ms` CPU). Call-graph attribution locates
`83.45%` (`2.487B` user instructions) of cold startup in one quadratic loop:
during `BootExecutor::run` `persistent_term` settlement of `erl_prim_loader`'s
568-module archive map, `PersistentSemanticForest` and
`FragmentMapScheduleView::ordered_pair` iterate `0..len` across four passes and
call `FragmentStructuralMapProjection::pair(index)`
(`crates/dreamvm-term/src/execution_word/structural_fragment.rs`), which
instantiates a fresh `FragmentStructuralMapCursor` at zero and advances `index`
times per lookup (`~645,000` HAMT steps).

Subtracting paired `(N_hi - N_lo) / (hi - lo)` runs removes that `+131.6 ms` /
`+2.990B`-instruction startup floor and separates the basket into two regimes:

| Workload (`N_lo -> N_hi`) | Unit | OTP 29.0.5 | Pre-C1/C3 | Current | Cur/Pre CPU | Cur/Pre Insns | Cur/OTP CPU |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `jit_tailchain` (`1M -> 100M`) | hop | `29.4 ins` (`1.02 ns`) | `21.1 ins` (`1.01 ns`) | `22.5 ins` (`0.61 ns`) | `0.60x` | `1.07x` | `0.60x` |
| `rec_mutual` (`mf(40) - boot`) | run | `12.00B` (`516 ms`) | `15.69B` (`570 ms`) | `19.57B` (`573 ms`) | `1.004x` | `1.25x` | `1.11x` |
| `fib` (`fib(37) - fib(35)`) | delta | `1.75B` (`80.4 ms`) | `2.18B` (`70.1 ms`) | `2.77B` (`79.5 ms`) | `1.13x` | `1.27x` | `0.99x` |
| `callext_bif` (`5M -> 200M`) | `++` | `139.7 ins` (`6.50 ns`) | `97.1 ins` (`2.71 ns`) | `145.6 ins` (`3.93 ns`) | `1.45x` | `1.50x` | `0.60x` |
| `subsys_counters` (`500K -> 3M` x4) | `add` | `227.4 ins` (`15.0 ns`) | `1,012.6 ins` (`49.7 ns`) | `1,676.9 ins` (`86.9 ns`) | `1.75x` | `1.66x` | `5.80x` |
| `jit_callext` (`5M -> 100M`) | call | `65.1 ins` (`5.53 ns`) | `169.7 ins` (`4.23 ns`) | `294.7 ins` (`9.93 ns`) | `2.35x` | `1.74x` | `1.79x` |
| `subsys_binparse` (`20 -> 200`, 1 MiB) | pass | `12.60M` (`0.46 ms`) | `233.9M` (`10.45 ms`) | `551.1M` (`28.96 ms`) | `2.77x` | `2.36x` | `62.4x` |
| `ring` (`100K -> 750K`, 1,000 procs) | hop | `2,774 ins` (`218 ns`) | `14,272 ins` (`1.04 us`) | `49,606 ins` (`4.11 us`) | `3.93x` | `3.48x` | `18.8x` |
| `gen_server` (`10K -> 300K`) | call | `10,829 ins` (`821 ns`) | `137.4K ins` (`9.96 us`) | `478.9K ins` (`42.0 us`) | `4.21x` | `3.48x` | `51.2x` |
| `subsys_etf` (`10 -> 500`) | iter | `5.13M` (`0.16 ms`) | `24.89M` (`1.38 ms`) | `165.25M` (`8.08 ms`) | `5.86x` | `6.64x` | `51.2x` |

Intra-SCC integer loops (`jit_tailchain`, `rec_mutual`, `fib`, and
`op_cost_probe:add` at `22.7` vs `54.0` instructions) already match or beat both
pre-C1/C3 and OTP; `90%` to `100%` of their apparent whole-command regressions
are the fixed startup floor. Steady-state regressions concentrate where work
crosses term-staging, process/scheduler, or non-SCC native boundaries.

## Phase-isolated subsystem attribution

### ETF round trip (`subsys_etf`, 3,000-record corpus)

| Phase | OTP Insns | Pre-C1/C3 Insns | Current Insns | Cur/Pre Insns | Cur/Pre Cycles | Share of Current |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `term_to_binary(Term)` | `2.544M` | `4.319M` | `72.521M` | `16.79x` | `13.42x` | `43.8%` |
| `binary_to_term(Bin)` | `1.947M` | `14.799M` | `56.242M` | `3.80x` | `3.15x` | `34.0%` |
| `Back =:= Term` | `1.067M` | `5.467M` | `33.879M` | `6.20x` | `5.67x` | `20.5%` |
| `erlang:crc32(Bin)` | `1.062M` | `~0.00M` | `0.004M` | `~1.0x` | n/a | `0.0%` |
| Phase sum vs full slope | `6.62M / 6.66M` | `24.59M / 24.93M` | `162.65M / 165.56M` | `6.64x` | `5.69x` | `98.2%` |

Heap allocation volume per iteration rose `12.49x` (`1.49 MiB` to `18.58 MiB`),
driving L1D load misses up `5.96x` (`147.8K` to `881.0K`) and dTLB misses up
`22.6x` (`1.3K` to `29.4K`):

- `term_to_binary/1` (`16.79x`): unconditional yielding slice admission
  (`SELECTED_ETF_WORK_PER_SLICE = 256`), per-node `RegionSetTermReadLoan`
  coordinate checks, `9,000+` segmented chunk allocations in
  `SelectedEtfChunkVisitor`, segment flattening, and a redundant full-buffer
  copy (`EncodeTerminalCopy` in `crates/dreamvm-bif-erlang/src/term_to_binary.rs`).
- `binary_to_term/1` (`3.80x`, `8.40x` L1D misses): four-stage materialization
  (`DecodeCopy` into `Box<[u8]>`, `SelectedEtfTermBuildRecipe`, double binary
  cloning into `GraphTermBuilder` / `PreparedTermBuildPlan`, and
  `try_install_prepared_term_tail` plus `10.36%` `RegionSet` minor collection).
- `Back =:= Term` (`6.20x`, `31.8x` OTP): `exact_equality::equal` (`7.38%` self)
  projects every field through `ExactSource -> SocketMessageSource ->
  LiveRegionSemanticSource` rather than comparing same-owner direct words in
  place.

### Binary parsing (`subsys_binparse`, per `64 KiB` pass; `1 MiB` scales by `16x`)

| Phase (`64 KiB` input) | OTP Insns | Pre-C1/C3 Insns | Current Insns | Cur/Pre Insns | Cur/Pre Cycles | Share of Current |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `walk/2` (16,384 x 32-bit `bs_match`) | `0.752M` | `10.493M` | `15.132M` | `1.44x` | `1.19x` | `45.3%` |
| `binary:matches` + `length/1` (256 hits) | `0.560M` | `0.520M` | `4.795M` | `9.22x` | `22.64x` | `14.4%` |
| `binary:split` `[global]` + `length/1` (257 parts) | `0.538M` | `0.784M` | `7.862M` | `10.03x` | `48.46x` | `23.5%` |
| `lists:foldl(byte_size, Parts)` | `~0.12M` | `0.898M` | `5.603M` | `6.24x` | `3.66x` | `16.8%` |
| Phase sum vs full slope | `~1.97M / 1.95M` | `12.70M / 12.67M` | `33.39M / 33.39M` | `2.64x` | `3.28x` | `100.0%` |

- `walk/2` (`924` retired instructions/field vs OTP BeamAsm's inline `movbe` at
  `46`/field): Cranelift invokes `scalar_binary_callback` on every 4-byte field,
  running `catch_unwind`, an `Ordering::SeqCst` epoch load plus three observer
  atomics, instruction re-lookup, and a `136 B`
  `SmallVec<[PreparedResidentBinaryMatchValue; 4]>` (`NumBigInt` variant makes
  `SmallVec::push` and drop `34%` of `walk/2`).
- `binary:split/3` (`48.46x` cycles): `SplitContinuation::prepend_part`
  (`crates/dreamvm-bif-erlang/src/binary_mod.rs`) calls `prepend_binary_part`
  once per part, executing `257` separate `GraphTermBuilder::prepare` (four
  `Vec` allocations each) + `try_install_prepared_term_tail` root-inventory
  transactions (`~2,840` heap allocations per `64 KiB` pass; `~45,400` per
  `1 MiB` pass).

## Six cross-cutting structural root causes

1. **Multi-stage `RegionSet` build/read protocols (`dreamvm-term`):** Staging
   intermediate node graphs (`Recipe -> GraphTermBuilder -> PreparedTermBuildPlan
   -> try_install_prepared_term_tail`) and generic semantic-source read traits
   dominate `subsys_etf`, `binary:split`, `binary:matches`, `gen_server` message
   expansion (`+25` `Vec`s/call), and `tuple`/`cons`/`setelement`/`reverse8`.
2. **Per-process resident state inflation (`1,344 B -> 15,864 B`) and seat
   churn:** `ProcessImpl` is `12,208 B` (`191` cache lines) with 18 cold
   continuation holders placed ahead of `.x_regs` (`+10,880`) and `.ip`
   (`+11,920`); `Task` is `13,304 B`; `ColdSlot` is `80 B` (75% cache-line
   split); `RegionSetCore::prepare` allocates 8 zeroed vectors on spawn
   (`spawn_proc` `9.89x`). Across 1,000 `ring` processes (`~25 MiB` working
   set), L1D misses rose `31.1x` (`1,523/hop`) and dTLB misses rose `376.8x`
   (`124.3/hop`). In addition, `run_one_slot` allocates and frees a `6,496 B`
   `ResidentMaterializationSeat` via `DirectProvider::allocate_direct` on every
   quantum (`+1.00/hop` in `ring`, `+2.05/call` in `gen_server`), accounting for
   the gap between internal `transaction-law` counts (`2.2` / `42.1`) and full
   ABI allocation counts (`4.15` allocs / `7,585 B` per `ring` hop; `52.55`
   allocs / `23,128 B` per `gen_server` call).
3. **Scheduler trampolining, `480 B` `Result<_, InterpError>` copies, and wakeup
   bookkeeping:** `InterpError` is `472 B` (`9.37%` of `ring` self instructions
   in `libc` AVX-512 `memcpy`). Synchronous operations exit `run_slot` via
   `Err(InterpError::*Requested)`: `map_put` (`112.43x`), `length/1` (`33.08x`),
   `ets:lookup/2` (`22.57x`), and literal-map `is_key`/`get` (`22.05x`/`25.93x`,
   because `Dispatcher::inline_map_query` rejects `Fragment`-backed literal maps
   and hashes `"true"`/`"false"` in `atom_table.existing` on resident hits).
   Outside `run_slot` (`41.5%` of `ring`), `drain_pending_resident_services`
   takes `9.47%` of `gen_server`, `to_owned_module_owner` re-boxes
   `Arc<ExecutionModuleOwnerRecord>` (`+0.95/hop`, `+5.0/call`, `+258/split`),
   and `schedule_timer_wake` spawns an uncancelled `tokio::spawn(sleep(5000ms))`
   on every `gen_server:call`.
4. **Narrow integer-SCC native boundary and call/helper seams
   (`dreamvm-jit-cranelift`):** Non-integer parameters and even intra-module
   non-SCC `Call` (`NonmemberCall`: `op_cost_probe:remote` regressed `25.62x` to
   `7,124` instructions vs `272` for external `remote_self`) fall back to the
   interpreter (`trav_none` `12.65x`, `lit_*` `20x` to `23x`, `setelement`
   `34.28x`). Outbound native `CallExt` emits 23 guard branches + `256 B` stores
   (`jit_callext` `2.35x` CPU, `2,453x` L1D misses), `emit_argument_forwarding`
   reloads 12 fields + 3 atomics (`callext_bif` `1.45x`), and `subsys_counters`
   spends `37.12%` in `BifTable::reduction_cost` + `external_call_entry_cost`.
5. **Quadratic `O(N^2)` `Fragment` map cursor during cold boot:** `83.45%`
   (`2.487B` instructions) of startup in `FragmentStructuralMapProjection::pair`.
6. **Binary `.text`, `drop_in_place`, and static `.bss` growth:** Full CLI grew
   `141.3 -> 202.3 MiB`; slim `.text` grew `35.1 -> 68.8 MiB` (`dreamvm-term`
   `13.6x` to `12.38 MiB`, `dreamvm-sched` `10.0x` to `8.84 MiB`,
   `drop_in_place` `21.30 MiB` = `31.0%` of `.text`); `.bss` grew `2.0 -> 34.5
   MiB` (`32 MiB` static `ChunkMap` in `dreamvm-alloc`).

## Structural recovery outcomes and blind-spot verification

Applying the structural cuts identified above across `dreamvm-term`,
`dreamvm-etf`, `dreamvm-gc`, `dreamvm-process`, `dreamvm-atom-table`,
`dreamvm-bif-traits`, `dreamvm-bif-lists`, `dreamvm-bif-erlang`,
`dreamvm-interp`, `dreamvm-sched`, and `dreamvm-jit-cranelift` yields the
following verified outcomes on the same quiet core with complete pinned-OTP
stdout parity:

| Workload (`N_lo -> N_hi`) | Unit | OTP 29.0.5 | Pre-C1/C3 | Baseline | Recovered | Rec/Base CPU | Rec/Base Insns | Rec/Pre CPU |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `boot_fib0` (whole command) | cmd | `78.3 ms` | `15.9 ms` | `147.5 ms` | `63.3 ms` | `0.43x` | `0.21x` | `3.97x` (`0.81x` OTP) |
| `jit_tailchain` (`1M -> 100M`) | hop | `29.4 ins` (`1.02 ns`) | `21.1 ins` (`1.01 ns`) | `22.5 ins` (`0.61 ns`) | `22.9 ins` (`0.61 ns`) | `0.99x` | `1.02x` | `0.60x` |
| `rec_mutual` (`mf(40) - boot`) | run | `12.00B` (`516 ms`) | `15.69B` (`570 ms`) | `19.57B` (`573 ms`) | `19.52B` (`577 ms`) | `1.01x` | `1.00x` | `1.01x` |
| `fib` (`fib(37) - fib(35)`) | delta | `1.75B` (`80.4 ms`) | `2.18B` (`70.1 ms`) | `2.77B` (`79.5 ms`) | `2.67B` (`77.4 ms`) | `0.97x` | `0.97x` | `1.10x` |
| `callext_bif` (`5M -> 200M`) | `++` | `139.7 ins` (`6.50 ns`) | `97.1 ins` (`2.71 ns`) | `145.6 ins` (`3.93 ns`) | `145.2 ins` (`3.93 ns`) | `1.00x` | `1.00x` | `1.45x` |
| `subsys_counters` (`500K -> 3M` x4) | `add` | `227.4 ins` (`15.0 ns`) | `1,012.6 ins` (`49.7 ns`) | `1,676.9 ins` (`86.9 ns`) | `1,015.6 ins` (`43.6 ns`) | `0.50x` | `0.61x` | `0.88x` |
| `jit_callext` (`5M -> 100M`) | call | `65.1 ins` (`5.53 ns`) | `169.7 ins` (`4.23 ns`) | `294.7 ins` (`9.93 ns`) | `294.3 ins` (`9.72 ns`) | `0.98x` | `1.00x` | `2.30x` |
| `subsys_binparse` (`20 -> 200`, 1 MiB) | pass | `12.60M` (`0.46 ms`) | `233.9M` (`10.45 ms`) | `551.1M` (`28.96 ms`) | `356.9M` (`15.54 ms`) | `0.54x` | `0.65x` | `1.49x` |
| `ring` (`100K -> 750K`, 1,000 procs) | hop | `2,774 ins` (`218 ns`) | `14,272 ins` (`1.04 us`) | `49,606 ins` (`4.11 us`) | `47,388 ins` (`3.98 us`) | `0.97x` | `0.96x` | `3.81x` |
| `gen_server` (`10K -> 300K`) | call | `10,829 ins` (`821 ns`) | `137.4K ins` (`9.96 us`) | `478.9K ins` (`42.0 us`) | `449.5K ins` (`36.8 us`) | `0.88x` | `0.94x` | `3.70x` |
| `subsys_etf` (`10 -> 500`) | iter | `5.13M` (`0.16 ms`) | `24.89M` (`1.38 ms`) | `165.25M` (`8.08 ms`) | `140.82M` (`6.51 ms`) | `0.81x` | `0.85x` | `4.72x` |

Whole-command CPU times improve across all twenty basket rows (`0.42x` to
`0.94x` of baseline), retiring `2.37B` to `41.38B` fewer user instructions per
command:

- **Cold boot and flat maps:** Linear HAMT leaf indexing in
  `FragmentStructuralMapProjection::pair` and cached `DirectFlatMap` key order
  cut `boot_fib0` from `147.5 ms` (`3,076.5M` instructions) to `63.3 ms`
  (`638.7M` instructions, `0.43x` baseline and `0.81x` OTP 29.0.5). Single-pass
  physical-slot and `ImmediateKey` flat-map lookup plus bounded literal-map
  queries cut `op_cost_probe:is_key_int` (`35,161 -> 12,170`, `0.35x`),
  `get_atom` (`34,991 -> 12,245`, `0.35x`), and `is_key_flat_res`
  (`20,511 -> 11,340`, `0.55x`).
- **Process footprint, scheduler seat churn, and error transport:** Cold-boxing
  nineteen parked continuation holders shrinks `ProcessImpl` `7.00x`
  (`12,208 -> 1,744 B`) and `Task` `6.52x` (`13,304 -> 2,040 B`, moving from the
  `16 KiB` to the `2 KiB` allocator bin) and cuts `10,000`-process parked PSS
  by `40.3%` (`29,454 -> 17,592 B/proc`, `-115.8 MiB`). Reusing
  `SlotContextCache::materialization_spare`, pooling `SharedOwnerRecord`,
  deduplicating same-millisecond `schedule_timer_wake` sleepers (`-96%`), and
  replacing `480 B` `Result<_, InterpError>` returns with register-sized
  `Result<DispatchStep, DispatchStop>` (`16 B`) plus `O(1)` rootless signal/trap
  publication cut `ring` heap churn by `80.6%` (`7,585 -> 1,474 B/hop`),
  `gen_server` heap churn by `62.6%` (`23,128 -> 8,655 B/call`), and `5,000`-timer
  cancel/set pairs by `4.85x` (`2.374M -> 489.2K` instructions/pair).
- **Binary parsing, lists, and float/numeric fast paths:** Direct scalar
  `bs_match` evaluation (`get_unsigned_small_be` and
  `evaluate_scalar_match_into_scratch`), `Ordering::Acquire` in
  `scalar_binary_callback`, batched `SplitContinuation::build_slice`, and SIMD
  `memchr` / `memmem` scanning cut `walk/2` by `40.6%` (`19.99M -> 11.87M`
  instructions/pass, `2.09x` faster than baseline and `2.20x` faster than
  pre-C1/C3), `binary:split` by `2.83x`, and `binparse_200` from `5,959.3 ms` to
  `3,197.6 ms` (`0.54x`, `-41.38B` instructions). In-slot `fmove` and unary
  numeric/size BIFs (`byte_size`, `bit_size`, `tuple_size`, `abs`, `trunc`,
  `round`, `floor`, `ceil`, `float`, `bnot`), inline `0..=39` `lists:reverse/2`,
  and `64`-cell continuation batching cut `float` churn `2.05x` (`45.9K -> 22.3K`
  instructions/op) and `reverse8` `1.48x` (`153.7K -> 103.6K` instructions/op).
- **Counters, ETF, and exact equality:** Constant-cost `BifTable::reduction_cost`
  and retained `PreparedCountersAddEffect::apply_retained` in
  `try_fixed_counter_add` cut `counters_3m` from `1,201.1 ms` to `592.9 ms`
  (`0.49x` baseline, `0.97x` pre-C1/C3; `0.88x` pre-C1/C3 marginal slope).
  Single-buffer `scalar_bytes` ETF encoding, streamlined `SelectedEtfDecode`,
  hoisted `try_commit_prepared_term_tail` root-pinning, `FxBuildHasher` fragment
  detaching, and same-source/tail-loop `exact_equality::equal` cut `etf_10` to
  `0.61x` (`272.7 -> 166.6 ms`) and `etf_500` by `14.68B` instructions
  (`4,233.4 -> 3,355.2 ms`, `0.79x`).
