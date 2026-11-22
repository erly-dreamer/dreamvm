# Post-Wave-6 inside-out runtime qualification, 2026-11-22

This serialized quiet-host campaign qualifies the unified `dreamvm-core-*`
runtime after Wave 6 legacy-engine deletion, post-cutover ERTS de-mirroring,
test-oracle normalization, and the `Ring 0` through `Ring 5` (`P1` through
`P12`) inside-out optimization passes. Every maintained suite ran on frozen
ordinary `--release` binaries against the
[historical pre-C1/C3 baseline](pre-c1-c3-baseline-summary.md), the
[integrated C1/C3 qualification](structural-recovery-qualification-2026-11-18.md),
the [Wave 5 `dreamvm-core` qualification](wave5-core-qualification-2026-11-19.md),
and `mise.toml`-pinned OTP 29.0.5.

Five coordinated architectural batches landed between Wave 5 and this
qualification:

1. **Wave 6 single-authority cutover and ERTS de-mirroring:** deleted all 20
   legacy C1/C3 runtime crates and `dreamvm-boot-image`, made `CoreVm` the sole
   CLI and SDK runtime engine, restored native 61-bit signed `TAG_SMALL`,
   deleted `otp_atoms.rs`, `OtpExtent`, `PaidWork`, `pdict_words`,
   `term_to_binary_units`, `stops_before_bif_body`, and `ets_tree`'s C AVL
   static stack, and restored `{kernel, inet_backend} = socket` default, native
   `lists:seq/2,3`, and direct `counters:{add,sub,get,put}` fast paths. The
   ordinary `dreamvm` `--release` binary shrinks `54.9%` (`223.63 -> 100.84 MiB`),
   and `.text` shrinks `69.4%` (`76.07 -> 23.29 MiB`, `3.27x` smaller).
2. **Generational `RegionOwner`, Karatsuba `BigInt`, and lazy actor residency
   (`P5`, `P7`, `P10`):** kept `spare_young`, `MailboxQueue`, and `BeamHome`
   `ic_table` lazy until first use, shrank initial `ActorTable` shard slots to
   `8`, added generational nursery headroom with in-place root-slice minor GC
   and `young_stack_watermark` clamping, and implemented in-place scalar
   `BigInt * u64` plus Karatsuba limb multiplication.
3. **Zero-transcode 32-way `HAMT`, linear `DetachedTerm` slab copying, and
   `ETS` / `BsMatch` fast paths (`P1`, `P6`, `P8`, `P9`):** restored the 32-way
   bitmap `HDR_HAMT_NODE` with in-place `HDR_HEAP_BIN` key hashing and stack
   `[RawWord; 33]` path copies, replaced `DetachedTerm`'s `HashMap` memo with a
   linear two-pass Cheney slab copier, bound `ACTIVE_CORE_ETS` TLS on worker
   threads with flat-tuple `DetachedRow` copies, and inlined `BsStartMatch4` /
   `BsGetBinary2` over `HDR_SUB_BIN`, in-place `HDR_MATCH_CTX` cursors, and
   `preserve_pos` tail slices.
4. **Per-function Cranelift JIT, loop OSR, boot gating, and LIFO background
   queue (`P4`, `P12`):** preserved whole-module compilation up to `512`
   instructions while compiling functions up to `8,192` instructions in modules
   of any size (`FuncJitSlot`, `JIT_FUNC_ENTRY_WEIGHT = 8`,
   `JIT_FUNC_WARMUP_HOTNESS = 256`), added mid-turn backward-jump OSR, inlined
   `i61` `BDiv`/`BRem`/`BBsl`/`BBsr`, core guard BIFs, `MapKeyIC` multi-key
   `BGetMapElements`, and selective-receive instructions (`BRecvMarker`,
   `BLoopRec`, `BLoopRecEnd`, `BRemoveMessage`), suppressed JIT warmup during
   one-shot `init:boot/1` (`CodeServer::boot_in_progress`, cleared by
   `dreamvm_internal:boot_script_done/0`), prioritized small units (`<= 256`
   instructions) LIFO on `dream-jit`, and settled
   `dreamvm_boot:init_is_started/0` inline without spawning a transient watcher
   process.
5. **Multi-scheduler signaling, burst socket readiness, fragmented
   distribution, and `#[rustler::nif]` fast paths (`P2`, `P3`, `P11`, `P12`):**
   widened `DetachedTerm::InlineWords` to `[RawWord; 16]`, folded same-shard
   signals directly, sharded BIF timers per scheduler, removed spurious Shard-0
   doorbell wakeups, hardened `prim_socket` select lock ordering and wakeup
   coalescing over `Arc<OwnedFd>` with TLS `64 KiB` recv scratch and `writev`,
   pre-sized `256 KiB` `DFLAG_FRAGMENTS` reassembly, and added persistent dirty
   NIF worker pools plus TLS callsite/resource caches and stack-inline
   `serde_impl` tuple/struct codecs.

Key outcomes on the frozen ordinary `--release` candidate:

- **37-probe opcode geometric mean drops `53.1%` vs Wave 5 and `73.8%` vs
  C1/C3 (`2,547.8 -> 1,421.6 -> 667.4` instructions/iteration):** `> 32`-key
  `HAMT` probes drop `29.4x` to `50.9x` (`match_hamt_res` `41,397 -> 814`,
  `get_hamt_res` `41,689 -> 1,120`, `sets_is_element` `73,401 -> 2,335`),
  `spawn_proc` drops `9.14x` (`381,489 -> 41,723`, `47.6x` below C1/C3), and
  `ets_lookup` drops `3.40x` (`6,031 -> 1,773`).
- **Actor messaging, `gen_server`, `tailchain`, and `factorial` advance:**
  `tailchain` reaches `0.99x` OTP instructions (`2.918 B`), `0.78x` cycles, and
  `0.87x` compute wall (`88.62 ms` vs `102.32 ms` OTP). `ring` drops to `2.07x`
  OTP instructions (`4.317 B`, `2.49x` below pre-C1/C3 `10.729 B`) and `1.26x`
  compute wall (`21.22 ms`, raw wall `110.51 ms` vs `137.57 ms` OTP).
  `gen_server` (`300K` / `10K`) drops to `11.620 B` instructions (`3.60x` OTP,
  `3.55x` below pre-C1/C3 `41.192 B`) and `31.85 ms` compute (`4.78x` faster
  than Wave 5's `152.34 ms` and `5.01x` faster than pre-C1/C3's `159.51 ms`,
  with raw wall `121.14 ms` beating OTP's `145.18 ms`). `factorial(50K)` drops
  `3.60x` (`2,923.09 -> 812.26 ms`, `1.62x` OTP, `1.49x` faster than pre-C1/C3's
  `1,211.85 ms`).
- **Multi-scheduler daemon scaling flattens from `+S1` to `+S4`:** `pingpong`
  (`400K`) holds flat at `15.479 B`, `15.491 B`, and `15.489 B` instructions
  across `+S1`, `+S2`, and `+S4` (`3.50x` to `3.52x` OTP, `2.82x` to `2.83x`
  cycles), eliminating Wave 5's `+S4` cross-shard wakeup inflation (`86.018 B`,
  `5.55x` reduction) and beating pre-C1/C3 (`61.592 B`) by `3.98x`. `mixed`
  holds flat at `21.657 B` to `21.485 B` (`3.45x` to `3.48x` OTP, `3.31x` below
  Wave 5 `+S4` `71.222 B`).
- **Idle process density, subsystems, NIFs, and Erlang distribution:**
  `1,000`-worker marginal PSS drops `16.3x` from Wave 5 (`34.260 -> 2.100 KiB`,
  `0.66x` OTP, `3.67x` below pre-C1/C3 `7.700 KiB`), `10,000`-worker PSS drops
  to `6.033 KiB` (`2.15x` OTP), and `100,000`-worker PSS drops to `5.629 KiB`
  (`2.17x` OTP). `socket_recv_list` drops `7.33x` (`106.235 -> 14.498 B` ins,
  `1.93x` OTP, `1.61x` cyc, `25.0x` below pre-C1/C3 `362.725 B`), `binary_parse`
  drops `6.26x` (`71.105 -> 11.361 B` ins, `4.23x` OTP, `3.52x` cyc, `4.15x`
  below pre-C1/C3 `47.174 B`), `tls_record` drops to `1.67x` ins (`1.63x` cyc),
  `etf_roundtrip` drops to `1.69x` ins, `timer_churn` (`200K`) drops to `1.95x`
  ins (`1.72x` cyc), `jiffy_decode` reaches `1.16x` ins (`1.23x` cyc), `zstd_rt`
  reaches `0.57x` ins (`1.01x` cyc), and both Erlang distribution RPC tiers
  pass the `<= 1.5x` bar: small `8 B` RPC reaches `58,536.51 msg/s` (`1.21x`
  OTP, `15/24/30 us` `p50/p95/p99`) and large `256 KiB` fragmented RPC jumps
  `2.34x` over Wave 5 (`7,756.54 -> 18,183.46 msg/s`, `4.77 GB/s`, `1.49x` OTP).
- **Phoenix LiveView TLS WebSocket load (`0` errors across all 9 `+S1`/`+S4`/`+S32`
  legs):** `fanout` eliminates all Wave 5 burst errors and passes the `<= 1.5x`
  throughput bar at every scheduler count (`12,505.0 deliv/s` / `0.77x` at
  `+S1`, `9,964.9 deliv/s` / `1.04x` with `1.03x` `p99` at `+S4`, and
  `13,061.3 deliv/s` / `0.78x` at `+S32`, a `306.6x` gain over Wave 5's
  `42.6 deliv/s` at `+S32`). `pingpong` scales monotonically `4.21x` from `+S1`
  to `+S32` (`6,988.8 -> 19,032.5 -> 29,395.7 rt/s`, `3.79x` faster than Wave 5
  at `+S32` and `29.8x` faster than C1/C3), and `saturation` reaches
  `26,098.8 rt/s` at `+S32` (`5.71x` OTP, `2.47x` faster than Wave 5 and `27.9x`
  faster than C1/C3).

## Settings, binary footprint, and replay controls

- Executables: ordinary default `--release` builds of `dreamvm` (`100.84 MiB`,
  `105,737,504 B`), `dist_storm`, `ws-load-client`, and `dreamvm-phoenix-dev`
  (`89.94 MiB`, `94,311,040 B`) with no diagnostic features, `RUSTFLAGS`, or
  profile overrides.
- ELF section footprint (`size -A` on `dreamvm`): `.text` `23.29 MiB`
  (`24,421,889 B`, down `69.4%` from Wave 5's `76.07 MiB`), `.rodata` `61.77 MiB`
  (`64,765,908 B`, down `27.2%` from `84.87 MiB`), `.data.rel.ro` `833.5 KiB`,
  `.data` `613.4 KiB`, `.bss` `34.54 MiB` (`36,217,968 B`).
- Reference toolchain: `mise.toml`-pinned Rust `1.100.0`, Erlang/OTP `29.0.5`,
  Elixir `1.20.3-otp-29`, and Gleam `1.16.0` on Linux `x86_64` (32 logical
  CPUs).
- Boot symmetry: with `CoreVm` as the sole CLI runtime, `dreamvm` boots the
  same full OTP `init` script as `erl` (`0.862 B` vs `0.715 B` boot
  instructions, `119.85 ms` vs `135.56 ms` task-clock = `0.88x` OTP CPU, and an
  `89.29 ms` wall floor on `perf-throughput.sh`), whereas Wave 5's
  `DREAMVM_ENGINE=core` selector ran a minimal `15.37 ms` (`0.069 B` ins)
  pre-cutover harness on the single-module microbenchmarks.
- Discipline: every suite ran serialized on a verified quiet host (`0` active
  compiler, test-runner, or competing VM processes) with `0` skipped rows, `0`
  output mismatches, and `0` LiveView request or fanout errors across all 9
  legs. Raw logs and JSON captures remain in external scratch storage outside
  the repository.

Replay commands from a clean checkout with `TARGET_DIR` set to an on-disk Cargo
target directory:

```bash
cargo build --release -p dreamvm-cli --bins --example dist_storm
cargo build --release -p dreamvm-acceptance --bin ws-load-client
"$TARGET_DIR/release/dreamvm" build \
  --manifest acceptance/phoenix-dev.dream.build.toml \
  --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev"

DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-counters.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-throughput.sh
python3 scripts/perf-process-density.py \
  --dream-bin "$TARGET_DIR/release/dreamvm" --counts 1000,10000,100000
DREAM_PROBE_DIR="$PROBE_DIR" \
  python3 scripts/perf-rigs/op-cost-instructions.py "$TARGET_DIR/release/dreamvm"
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-subsystems.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-nif.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-daemon.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm" \
  STORM_BIN="$TARGET_DIR/release/examples/dist_storm" \
  bash scripts/perf-dist-throughput.sh
for S in 1 4 32; do
  DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
    SCHEDULERS="$S" DURATION_MS=4000 MODE="pingpong saturation" \
    bash scripts/perf-phoenix-liveview-load.sh
  DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
    SCHEDULERS="$S" DURATION_MS=4000 MODE=fanout \
    bash scripts/perf-phoenix-liveview-load.sh
done
```

## CPU hardware counters and wall-clock microbenchmarks

`scripts/perf-counters.sh` (`REPEAT=5`, boot-subtracted; DREAM OTP-init boot
`0.862 B` instructions, `0.381 B` cycles, `119.85 ms` task-clock; OTP boot
`0.715 B` instructions, `0.360 B` cycles, `135.56 ms` task-clock):

| Workload | Pre-C1/C3 ins (`xOTP`) | Wave 5 ins (`xOTP`) | DREAM ins | OTP ins | Ins ratio | Cyc ratio | Net CPU ratio | Total CPU ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `fib(37)` | `3.531 B` (`1.24x`) | `8.391 B` (`2.95x`) | `7.729 B` | `2.839 B` | `2.72x` | `1.84x` | `1.96x` | `1.35x` |
| `mutual(40)` | `15.693 B` (`1.31x`) | `39.799 B` (`3.31x`) | `41.280 B` | `12.009 B` | `3.44x` | `2.73x` | `2.90x` | `2.46x` |
| `tailchain` (`100M`) | `2.119 B` (`0.72x`) | `4.139 B` (`1.41x`) | `2.918 B` | `2.943 B` | `0.99x` | `0.78x` | `0.52x` | `0.73x` |
| `ring` (`1,000 x 750K`) | `10.729 B` (`5.09x`) | `5.388 B` (`2.58x`) | `4.317 B` | `2.085 B` | `2.07x` | `1.60x` | `1.65x` | `1.28x` |
| `gen_server` (`300K`) | `41.192 B` (`12.67x`) | `17.903 B` (`5.55x`) | `11.620 B` | `3.226 B` | `3.60x` | `2.89x` | `2.73x` | `2.10x` |
| `callext` (`100M`) | `16.980 B` (`2.60x`) | `26.824 B` (`4.11x`) | `29.873 B` | `6.522 B` | `4.58x` | `1.83x` | `1.90x` | `1.69x` |
| `callext_bif` (`200M`) | `19.419 B` (`0.68x`) | `84.884 B` (`3.04x`) | `96.864 B` | `27.949 B` | `3.47x` | `2.47x` | `2.52x` | `2.36x` |

`scripts/perf-throughput.sh` (`REPS=7`, DREAM full OTP-boot floor `89.29 ms`):

| Workload | Pre-C1/C3 (`xOTP`) | Wave 5 (`xOTP`) | DREAM raw | OTP raw | DREAM compute | OTP compute | Ratio | `1.5x` bar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `ring` (`1,000, 50K`) | `63.13 ms` (`4.31x`) | `30.21 ms` (`1.16x`) | `110.51 ms` | `137.57 ms` | `21.22 ms` | `16.83 ms` | `1.26x` | pass |
| `sieve` (`16K`) | `163.14 ms` (`14.92x`) | `149.48 ms` (`13.86x`) | `216.40 ms` | `135.65 ms` | `127.11 ms` | `10.70 ms` | `11.88x` | fail |
| `factorial` (`50K`) | `1,211.85 ms` (`1.97x`) | `2,923.09 ms` (`5.93x`) | `901.55 ms` | `622.61 ms` | `812.26 ms` | `501.46 ms` | `1.62x` | fail |
| `fib` (`35`) | `48.75 ms` (`0.97x`) | `104.85 ms` (`1.59x`) | `206.56 ms` | `179.31 ms` | `117.27 ms` | `50.31 ms` | `2.33x` | fail |
| `gen_server` (`10K`) | `159.51 ms` (`15.06x`) | `152.34 ms` (`11.44x`) | `121.14 ms` | `145.18 ms` | `31.85 ms` | `10.86 ms` | `2.93x` | fail |
| `mutual` (`32`) | `14.45 ms` (`1.18x`) | `47.47 ms` (`3.96x`) | `134.40 ms` | `133.43 ms` | `45.10 ms` | `12.06 ms` | `3.74x` | fail |
| `tailchain` (`100M`) | `108.51 ms` (`1.06x`) | `101.60 ms` (`0.99x`) | `177.91 ms` | `222.95 ms` | `88.62 ms` | `102.32 ms` | `0.87x` | pass |
| `callext` (`5M`) | `39.44 ms` (`1.36x`) | `47.19 ms` (`1.63x`) | `150.21 ms` | `164.45 ms` | `60.92 ms` | `29.43 ms` | `2.07x` | fail |
| `callext_bif` (`5M`) | `13.17 ms` (`0.40x`) | `76.46 ms` (`2.26x`) | `178.15 ms` | `153.87 ms` | `88.86 ms` | `33.31 ms` | `2.67x` | fail |

Notice that on raw whole-process wall time (`D-raw` vs `C-raw`), DREAM now
finishes faster than OTP on `ring` (`110.51` vs `137.57 ms`), `gen_server`
(`121.14` vs `145.18 ms`), `tailchain` (`177.91` vs `222.95 ms`), and `callext`
(`150.21` vs `164.45 ms`).

Paired `N_hi - N_lo` compute and subsystem slopes (`REPS=5`, exact stdout
agreement and in-VM `erlang:monotonic_time(nanosecond)` deltas):

| Workload | Delta ops | Wave 5 DREAM ins (`ns/op`) | DREAM ins | OTP ins | Ins ratio | DREAM `ns/op` | OTP `ns/op` | Wall ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `lists_reverse` (`256`-elem) | `200,000` | `7.222 B` (`1,352.9`) | `3.489 B` | `0.892 B` | `3.91x` | `1,023.7` | `315.0` | `3.25x` |
| `ehash` (`erlang:phash2/2`) | `1,000,000` | `5.823 B` (`258.1`) | `6.252 B` | `1.571 B` | `3.98x` | `276.7` | `50.3` | `5.50x` |
| `ets_rw` (`lookup` + `insert`) | `500,000` | `3.464 B` (`404.0`) | `2.055 B` | `0.481 B` | `4.28x` | `163.9` | `32.5` | `5.05x` |
| `maps_rw` (`64`-key `get` + `:=`) | `500,000` | `2.210 B` (`206.6`) | `2.242 B` | `0.848 B` | `2.64x` | `158.6` | `60.4` | `2.63x` |
| `gc_churn` (`64`-tuple list + `512` live) | `50,000` | `3.420 B` (`3,019.7`) | `0.258 B` | `0.018 B` | `14.48x` | `134.9` | `16.6` | `8.11x` |
| `json_rt` (`json:encode` + `decode`) | `50,000` | `17.346 B` (`14,677.7`) | `8.290 B` | `0.835 B` | `9.92x` | `6,836.3` | `740.2` | `9.24x` |

Against Wave 5, `gc_churn` retires `13.3x` fewer instructions (`3.420 -> 0.258 B`)
and runs `22.4x` faster (`3,019.7 -> 134.9 ns/op`), `ets_rw` runs `2.46x` faster
(`404.0 -> 163.9 ns/op`), `json_rt` retires `2.09x` fewer instructions
(`17.346 -> 8.290 B`) and runs `2.15x` faster (`14,677.7 -> 6,836.3 ns/op`), and
`lists_reverse` retires `2.07x` fewer instructions (`7.222 -> 3.489 B`).

## Idle process density

`scripts/perf-process-density.py` (`empty` parked workers, 3 alternating
repetitions, `+S 1:1`, `status: complete`):

| Worker count | Pre-C1/C3 PSS/proc | C1/C3 PSS/proc | Wave 5 PSS/proc | DREAM PSS/proc (anon) | OTP PSS/proc | DREAM / OTP |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `1,000` | `7.700 KiB` | `6.976 KiB` | `34.260 KiB` | `2.100 KiB` (`2.096 KiB`) | `3.192 KiB` | `0.66x` |
| `10,000` | `5.000 KiB` | `5.207 KiB` | `9.500 KiB` | `6.033 KiB` (`6.033 KiB`) | `2.809 KiB` | `2.15x` |
| `100,000` | n/a | `4.331 KiB` | `7.053 KiB` | `5.629 KiB` (`5.629 KiB`) | `2.595 KiB` | `2.17x` |

Shrinking initial shard slot capacity to `8` and keeping `spare_young`,
`MailboxQueue`, and `BeamHome` `ic_table` lazy cuts the `1,000`-worker row by
`16.3x` vs Wave 5 (`0.66x` OTP, `3.67x` below pre-C1/C3) and reduces `100,000`
parked-worker PSS by `20.2%` (`7.053 -> 5.629 KiB`).

## Subsystems and NIFs

`scripts/perf-subsystems.sh` and `scripts/perf-nif.sh` (`REPEAT=5`,
boot-subtracted per `+S` level):

| Row (`+S`) | Pre-C1/C3 ins (`xOTP`) | Wave 5 ins (`xOTP`) | DREAM ins | OTP ins | Ins ratio | Cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `socket_recv_binary` (`+S1`) | `2.327 B` (`0.61x`) | `2.478 B` (`0.65x`) | `3.894 B` | `3.813 B` | `1.02x` | `0.84x` |
| `socket_recv_list` (`+S1`) | `362.725 B` (`48.25x`) | `106.235 B` (`14.13x`) | `14.498 B` | `7.516 B` | `1.93x` | `1.61x` |
| `tls_record` (`+S1`) | `1.661 B` (`0.55x`) | `6.998 B` (`2.30x`) | `5.076 B` | `3.041 B` | `1.67x` | `1.63x` |
| `binary_parse` (`+S1`) | `47.174 B` (`17.27x`) | `71.105 B` (`26.49x`) | `11.361 B` | `2.684 B` | `4.23x` | `3.52x` |
| `zlib_codec` (`+S1`) | `2.353 B` (`0.92x`) | `3.876 B` (`1.44x`) | `3.857 B` | `2.693 B` | `1.43x` | `1.90x` |
| `etf_roundtrip` (`+S1`) | `12.790 B` (`4.69x`) | `5.020 B` (`1.84x`) | `4.626 B` | `2.729 B` | `1.69x` | `2.25x` |
| `timer_churn` (`+S1`, `200K`) | `4.518 B` (`3.20x`) | `3.456 B` (`2.52x`) | `2.668 B` | `1.368 B` | `1.95x` | `1.72x` |
| `counters_add` (`+S1`) | `12.574 B` (`4.25x`) | `8.334 B` (`2.89x`) | `10.366 B` | `2.883 B` | `3.60x` | `2.67x` |
| `counters_add` (`+S4`) | `12.553 B` (`4.22x`) | `8.535 B` (`2.96x`) | `10.330 B` | `2.884 B` | `3.58x` | `2.88x` |
| `crypto_hash` (`1 MiB`, `+S1`) | `0.99x` | `4.134 B` (`1.07x`) | `5.873 B` | `3.880 B` | `1.51x` | `1.28x` |
| `crypto_aead` (`1 MiB`, `+S1`) | `1.12x` | `5.054 B` (`2.29x`) | `6.292 B` | `2.207 B` | `2.85x` | `2.94x` |
| `jiffy_encode` (`~23 KiB`, `+S1`) | `1.30x` | `3.318 B` (`1.45x`) | `3.586 B` | `2.294 B` | `1.56x` | `1.95x` |
| `jiffy_decode` (`~23 KiB`, `+S1`) | `4.09x` | `5.206 B` (`1.58x`) | `3.796 B` | `3.286 B` | `1.16x` | `1.23x` |
| `zstd_rt` (`1 MiB`, `+S1`) | `0.95x` | `4.536 B` (`0.63x`) | `4.146 B` | `7.257 B` | `0.57x` | `1.01x` |

## Daemon multi-scheduler counters and Erlang distribution

`scripts/perf-daemon.sh` (`REPEAT=5`, boot-subtracted per `+S` level):

| Workload | `+S` | Pre-C1/C3 ins | Wave 5 ins (`xOTP`) | DREAM ins | OTP ins | Ins ratio | Cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`400K`) | `1` | `61.065 B` | `23.817 B` (`5.41x`) | `15.479 B` | `4.406 B` | `3.51x` | `2.83x` |
| `pingpong` (`400K`) | `2` | n/a | `69.314 B` (`15.76x`) | `15.491 B` | `4.400 B` | `3.52x` | `2.82x` |
| `pingpong` (`400K`) | `4` | `61.592 B` | `86.018 B` (`19.48x`) | `15.489 B` | `4.421 B` | `3.50x` | `2.82x` |
| `fib(36)` | `1` | `2.585 B` | `5.691 B` (`2.99x`) | `5.661 B` | `1.902 B` | `2.98x` | `2.34x` |
| `fib(36)` | `2` | n/a | `5.674 B` (`2.99x`) | `5.827 B` | `1.900 B` | `3.07x` | `2.38x` |
| `fib(36)` | `4` | `2.590 B` | `5.677 B` (`2.99x`) | `5.809 B` | `1.901 B` | `3.06x` | `2.36x` |
| `mixed` | `1` | `64.965 B` | `28.881 B` (`4.61x`) | `21.657 B` | `6.266 B` | `3.46x` | `2.68x` |
| `mixed` | `2` | n/a | `28.472 B` (`4.58x`) | `21.649 B` | `6.217 B` | `3.48x` | `2.67x` |
| `mixed` | `4` | `65.466 B` | `71.222 B` (`11.44x`) | `21.485 B` | `6.224 B` | `3.45x` | `2.66x` |

`scripts/perf-dist-throughput.sh` against a shared OTP 29.0.5 `rex` responder:

| Metric | Pre-C1/C3 | Wave 5 | DREAM | OTP 29.0.5 | Ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Small RPC (`8 B`, `10,000` rts) | `44,294.86 msg/s` (`1.56x`) | `48,260.69 msg/s` (`1.46x`) | `58,536.51 msg/s` | `70,799.97 msg/s` | `1.21x` (pass) |
| Small RTT (`p50 / p95 / p99`) | `21 / 27 / 36 us` | `19 / 31 / 41 us` | `15 / 24 / 30 us` | `p50 = 14 us` | Within `1.5x` bar |
| Sequential `erpc` RTT (`p50 / p95 / p99`) | n/a | `19 / 26 / 39 us` | `21 / 32 / 41 us` | n/a | Stable low-latency `erpc` |
| Large fragmented RPC (`256 KiB`, `1,000` rts) | `12,766.35 msg/s` (`2.01x`) | `7,756.54 msg/s` (`3.51x`) | `18,183.46 msg/s` (`4.77 GB/s`) | `27,091.46 msg/s` | `1.49x` (pass) |

## Phoenix LiveView TLS WebSocket load (`+S1`, `+S4`, and `+S32`)

`scripts/perf-phoenix-liveview-load.sh` (`dreamvm-phoenix-dev`, `16` concurrent
TLS WebSocket clients, `4,000 ms` window, `0` errors across all 9 cells):

| Mode (`+S`) | C1/C3 throughput | Wave 5 throughput (errs) | DREAM throughput | OTP throughput | Rate ratio | DREAM `p50` / `p99` | OTP `p50` / `p99` | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`+S1`) | `340.9 rt/s` | `3,931.6 rt/s` (`0`) | `6,988.8 rt/s` | `48,474.9 rt/s` | `6.94x` | `2,049 / 4,416 us` | `315 / 479 us` | `0` |
| `pingpong` (`+S4`) | `765.9 rt/s` | `8,164.5 rt/s` (`0`) | `19,032.5 rt/s` | `142,188.2 rt/s` | `7.47x` | `857 / 1,872 us` | `106 / 199 us` | `0` |
| `pingpong` (`+S32`) | `987.5 rt/s` | `7,759.7 rt/s` (`0`) | `29,395.7 rt/s` | `217,420.7 rt/s` | `7.40x` | `508 / 1,143 us` | `66 / 136 us` | `0` |
| `saturation` (`+S1`, `p8`) | `333.9 rt/s` | `3,561.8 rt/s` (`0`) | `7,414.4 rt/s` | `48,710.3 rt/s` | `6.57x` | `16,555 / 39,320 us` | `2,594 / 3,077 us` | `0` |
| `saturation` (`+S4`, `p8`) | `787.3 rt/s` | `8,758.8 rt/s` (`0`) | `20,268.9 rt/s` | `149,566.6 rt/s` | `7.38x` | `6,136 / 10,382 us` | `845 / 1,289 us` | `0` |
| `saturation` (`+S32`, `p8`) | `934.9 rt/s` | `10,572.4 rt/s` (`0`) | `26,098.8 rt/s` | `149,057.3 rt/s` | `5.71x` | `3,349 / 19,375 us` | `754 / 2,144 us` | `0` |
| `fanout` (`+S1`, `50` bumps) | n/a | n/a | `12,505.0 deliv/s` | `9,613.3 deliv/s` | `0.77x` (pass) | `2,865 / 6,466 us` | `367 / 2,718 us` | `0` |
| `fanout` (`+S4`, `50` bumps) | n/a | `7,132.5 deliv/s` (`7`) | `9,964.9 deliv/s` | `10,320.9 deliv/s` | `1.04x` (pass) | `756 / 2,944 us` | `213 / 2,857 us` | `0` |
| `fanout` (`+S32`, `50` bumps) | n/a | `42.6 deliv/s` (`2`) | `13,061.3 deliv/s` | `10,160.4 deliv/s` | `0.78x` (pass) | `1,872 / 3,635 us` | `157 / 1,203 us` | `0` |

## Opcode instruction slopes (`op-cost-instructions.py`)

Across all 37 `op-cost-instructions.py` probes, the geometric mean drops `53.1%`
against Wave 5 (`1,421.6 -> 667.4` instructions/iteration) and `73.8%` against
C1/C3 (`2,547.8 -> 667.4`):

| Probe | C1/C3 | Wave 5 | Current | Probe | C1/C3 | Wave 5 | Current | Probe | C1/C3 | Wave 5 | Current |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |
| `add` | `21` | `64` | `97` | `lit_atom` | `28,992` | `269` | `500` | `spawn_proc` | `1,987,511` | `381,489` | `41,723` |
| `element` | `500` | `53` | `59` | `lit_tuple` | `1,353` | `265` | `342` | `send_self` | `4,596` | `5,605` | `3,073` |
| `setelement` | `519` | `72` | `30` | `lit_list` | `1,350` | `265` | `269` | `is_key_hamt_lit` | `5,282` | `41,854` | `1,976` |
| `tuple` | `1,161` | `135` | `123` | `is_key_int` | `3,402` | `1,967` | `943` | `is_key_hamt_res` | `5,632` | `41,186` | `1,399` |
| `cons` | `1,533` | `145` | `131` | `get_atom` | `3,548` | `1,965` | `958` | `is_key_flat_res` | `3,819` | `1,971` | `767` |
| `fun_` | `1,252` | `275` | `472` | `map_put` | `5,692` | `6,487` | `2,354` | `get_hamt_res` | `6,038` | `41,689` | `1,120` |
| `remote` | `60` | `267` | `528` | `length` | `3,572` | `1,964` | `1,003` | `match_hamt_res` | n/a | `41,397` | `814` |
| `remote_self` | `269` | `525` | `548` | `reverse8` | `13,610` | `3,045` | `2,398` | `absent_hamt_res` | `3,478` | `48,282` | `1,302` |
| `remote_peer` | `276` | `524` | `608` | `member8` | `8,098` | `1,050` | `1,025` | `eq_compound` | `1,964` | `2,270` | `2,098` |
| `trav_none` | `469` | `33` | `48` | `binpart` | `7,685` | `1,901` | `1,172` | `eq_deep` | `5,083` | `4,294` | `2,778` |
| `trav_local` | `1,129` | `263` | `514` | `atom_to_list` | `520` | `59` | `46` | `sets_is_element` | n/a | `73,401` | `2,335` |
| `trav_remote` | `4,255` | `500` | `581` | `ets_lookup` | `6,464` | `6,031` | `1,773` | `trav_peer` | `5,217` | `503` | `401` |
| `phash2` | `2,538` | `2,447` | `2,383` | -- | -- | -- | -- | -- | -- | -- | -- |

## Remaining `Pass 3` continuation targets

| Ring | Open workload / metric | Current standing | Next architectural lever |
| --- | --- | --- | --- |
| `Ring 0` | `sieve(16K)` (`11.88x` wall), `factorial(50K)` (`1.62x` wall), `100K` density (`5.629 KiB` PSS/proc) | Faster than pre-C1/C3 and Wave 5, above `1.5x` / `3.0 KiB` bars | Specialize Cheney cons-spine minor-GC scanning for `sieve`; tune Karatsuba scratch reuse to close `1.62x -> <= 1.5x` on `factorial`; shrink `ActorColdExec` and cold mailbox headers toward `<= 3.0 KiB` at `100K` |
| `Ring 1` | `binary_parse` (`4.23x` ins, `3.52x` cyc), `ets_rw` (`4.28x` ins), `ehash` (`3.98x` ins) | `6.26x` and `1.68x` fewer instructions than Wave 5 | Fuse `BsGetInteger2` + `BsGetBinary2` bounds checks per match header in Cranelift; add direct immediate-key `ets:lookup_element` / `ets:insert` bypasses |
| `Ring 2` | `fib` (`2.72x` ins), `mutual` (`3.44x` ins), `callext` (`4.58x` ins), `callext_bif` (`3.47x` ins) | `1.83x` to `2.73x` cycles, above pre-C1/C3 native call-frame baseline | Introduce a native-to-native internal Cranelift call convention (`call` / `ret` with `X[0..3]` in registers) instead of bouncing non-tail calls through `StepOutcome` / `RAW_KIND_MODULE_SWITCH` |
| `Ring 3` | `gen_server` (`3.60x` ins, `2.93x` compute wall), `counters_add` (`3.58x` to `3.60x` ins) | `3.55x` fewer `gen_server` ins than pre-C1/C3; raw wall faster than OTP | Inline `monitor/2` + `demonitor/2` handle allocation on `ActorHot` and lower `counters:add/3` directly in Cranelift |
| `Ring 4` | `crypto_aead` (`2.85x` ins, `2.94x` cyc), `tls_record` (`1.67x` ins, `1.63x` cyc) | `tls_record` down from `2.30x` Wave 5; `256 KiB` dist now `1.49x` (pass) | Cache expanded AES-GCM key schedules across stateless `crypto:crypto_one_time_aead` calls when key bytes repeat and write output `RefcBin` payloads in place |
| `Ring 5` | Phoenix LiveView `pingpong` (`6.94x` to `7.47x`) and `saturation` (`5.71x` to `7.38x`) | `2.47x` to `3.79x` faster than Wave 5, `27.9x` to `29.8x` faster than C1/C3, `fanout` `0.77x` to `1.04x` (pass) | Compounds `Ring 2` native-to-native calls across `Phoenix.Channel`, `Plug`, and `Jason`, `Ring 1` `binary_parse` frame codecs, and `Ring 3` `gen_server` monitor/alias hops |
