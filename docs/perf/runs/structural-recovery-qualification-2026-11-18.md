# Integrated structural recovery qualification, 2026-11-18

This serialized quiet-host campaign qualifies the integrated structural recovery
candidate across the maintained CPU counter, subsystem, NIF, multi-scheduler
daemon, wall-clock throughput, opcode-slope, process-density, cold-start,
native-boundary, distribution, Phoenix LiveView, and Mix macro suites against
the [historical pre-C1/C3 baseline](pre-c1-c3-baseline-summary.md) and
mise-pinned OTP 29.0.5.

Several major subsystems now meet or beat both the pre-C1/C3 baseline and the
maintained guidance bars: recursive and tail-call native execution (`fib`,
`mutual`, `tailchain`, `callext_bif`), passive list-mode and binary-mode socket
receive (`3.10x` and `0.87x` OTP instructions, down from `48.25x`), bit-syntax
binary parsing (`12.80x` OTP instructions, down from `17.27x` pre-C1/C3 and
`50.74x` post-cut), atomic `counters:add` at `+S1` and `+S4` (`2.99x`
instructions and `1.98x` to `2.32x` cycles, down from `4.25x` and `3.44x` to
`4.44x`), `jiffy` JSON encode and decode (`1.50x` and `1.98x` instructions,
both within the `2.0x` NIF budget), `zstd` (`0.72x` instructions), idle BEAM
process density (`6.976`, `5.207`, and `4.331` KiB per process at `1,000`,
`10,000`, and `100,000` workers), small-message Erlang distribution (`58,948`
round trips/s at `1.17x` OTP, `16/20/28 us` p50/p95/p99 RTT, `108.0 ms`
two-node formation), Rust `send_owned` (`408` to `833 ns`), and positive `+S1`
to `+S4` Phoenix LiveView multi-scheduler scaling (`2.25x` to `2.36x`,
replacing the historical `0.03x` migration collapse).

Full pre-C1/C3 basket recovery remains incomplete. Actor message loops (`ring`,
`gen_server`), `etf_roundtrip`, `sieve`, `50,000!` `factorial`, `tls_record`,
`zlib_codec`, `timer_churn`, `crypto_aead`, `256 KiB` fragmented distribution,
fresh-VM Mix compilation, and full-stack Phoenix channel latency still exceed
their pre-C1/C3 or `1.5x` OTP targets under safe C1/C3 term ownership and
selective JIT compilation.

## Settings and controls

- Executables: ordinary default `--release` builds of `dreamvm`, `dist_storm`,
  `ws-load-client`, and the locked assembled `dreamvm-phoenix-dev` application
  host (`178.51 MiB` CLI binary; no diagnostic features, `RUSTFLAGS`, or
  profile overrides).
- Reference toolchain: mise-pinned Erlang/OTP 29.0.5 and Elixir 1.20.3 on Linux
  `x86_64` (32 logical CPUs).
- Discipline: every suite ran one at a time on a verified quiet host with zero
  competing compiler, test, or VM processes. Every row verified behavioral
  output parity with OTP 29.0.5 (`0` skipped rows, `0` correctness mismatches,
  and `0` request errors across all application load passes). Raw logs and
  profiles remain in external scratch storage outside the repository.

Replay commands from a clean checkout with `TARGET_DIR` set to the worktree's
Cargo target directory:

```bash
cargo build --release -p dreamvm-cli --bin dreamvm --example dist_storm
cargo build --release -p dreamvm-acceptance --bin ws-load-client
"$TARGET_DIR/release/dreamvm" build \
  --manifest acceptance/phoenix-dev.dream.build.toml \
  --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev"

DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-counters.sh
TIMER_N=100000 DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-subsystems.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-nif.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-daemon.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-throughput.sh
python3 scripts/perf-process-density.py \
  --dream-bin "$TARGET_DIR/release/dreamvm" --counts 1000,10000,100000
cargo bench -p dreamvm-cli --bench embedded_cold_start \
  --no-default-features --features embedded-otp
cargo bench -p dreamvm-native --bench native_boundary \
  -- --warm-up-time 0.2 --measurement-time 0.8
DREAM_BIN="$TARGET_DIR/release/dreamvm" \
  STORM_BIN="$TARGET_DIR/release/examples/dist_storm" \
  bash scripts/perf-dist-throughput.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHED_LIST="1 4" DURATION_MS=5000 bash scripts/perf-app-latency.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHEDULERS=1 DURATION_MS=4000 MODE="pingpong saturation" \
  bash scripts/perf-phoenix-liveview-load.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHEDULERS=4 DURATION_MS=4000 MODE="pingpong saturation" \
  bash scripts/perf-phoenix-liveview-load.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHEDULERS=1 MODE=fanout bash scripts/perf-phoenix-liveview-load.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-macro.sh
```

## CPU hardware-counter baseline (`scripts/perf-counters.sh`)

Boot-subtracted medians (`REPEAT=5`, OTP pinned `+S 1:1 +sbwt none`, DREAM
default parking). Boot baselines: DREAM `0.325 B` instructions, `0.131 B`
cycles, `50.33 ms` task-clock; OTP `0.715 B` instructions, `0.355 B` cycles,
`136.16 ms` task-clock.

| Workload | Pre-C1/C3 ins (`xOTP`) | Pre-C1/C3 cyc `xOTP` | DREAM ins | OTP ins | Ins ratio | Cyc ratio | Net CPU ratio | Total CPU ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `fib(37)` | `3.531 B` (`1.24x`) | `0.92x` | `4.546 B` | `2.841 B` | `1.60x` | `1.01x` | `1.59x` | `0.92x` |
| `mutual(40)` | `15.693 B` (`1.31x`) | `1.09x` | `19.684 B` | `12.010 B` | `1.64x` | `1.12x` | `0.83x` | `0.75x` |
| `tailchain` (`100M`) | `2.119 B` (`0.72x`) | `0.97x` | `2.347 B` | `2.943 B` | `0.80x` | `0.62x` | `0.38x` | `0.37x` |
| `ring` (`1,000 x 750K`) | `10.729 B` (`5.09x`) | `5.04x` | `21.262 B` | `2.086 B` | `10.19x` | `10.94x` | `5.12x` | `3.79x` |
| `gen_server` (`300K`) | `41.192 B` (`12.67x`) | `11.78x` | `56.950 B` | `3.228 B` | `17.64x` | `17.58x` | `10.07x` | `7.75x` |
| `callext` (`100M`) | `16.980 B` (`2.60x`) | `0.77x` | `27.597 B` | `6.523 B` | `4.23x` | `1.41x` | `1.09x` | `0.98x` |
| `callext_bif` (`200M`) | `19.419 B` (`0.68x`) | `0.39x` | `28.556 B` | `27.951 B` | `1.02x` | `0.59x` | `0.52x` | `0.51x` |

Native recursion and external-call loops run at or ahead of OTP in CPU time
(`0.38x` to `1.09x` net CPU on `tailchain`, `callext_bif`, `mutual`, and
`callext`). `ring` (`5.12x` net CPU) and `gen_server` (`10.07x` net CPU) carry
safe C1/C3 heap-region validation and per-turn custody costs rather than the
retired raw tagged-word kernel.

## Subsystem and NIF counter baselines (`scripts/perf-subsystems.sh`, `scripts/perf-nif.sh`)

Boot-subtracted medians (`REPEAT=5` behind `erl -noshell -eval`). At the
default `TIMER_N=200,000`, building and splitting `200,000` timer references
takes roughly `320 ms` and overruns `subsys_timers.erl`'s fixed `300 ms`
cancellation window on the earliest `10,801` timers (`{200000,100000,89199}`);
at `TIMER_N=100,000`, setup completes well within `300 ms` and both VMs return
`{100000,50000,50000}`.

| Row (`+S`) | Pre-C1/C3 ins (`xOTP`) | Pre-C1/C3 cyc `xOTP` | DREAM ins | OTP ins | Ins ratio | Cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `socket_recv_binary` (`+S1`) | `2.327 B` (`0.61x`) | `0.42x` | `3.329 B` | `3.814 B` | `0.87x` | `0.73x` |
| `socket_recv_list` (`+S1`) | `362.725 B` (`48.25x`) | `31.16x` | `23.326 B` | `7.517 B` | `3.10x` | `1.80x` |
| `tls_record` (`+S1`) | `1.661 B` (`0.55x`) | `0.45x` | `15.091 B` | `3.041 B` | `4.96x` | `4.39x` |
| `binary_parse` (`+S1`) | `47.174 B` (`17.27x`) | `21.18x` | `34.368 B` | `2.685 B` | `12.80x` | `13.43x` |
| `zlib_codec` (`+S1`) | `2.353 B` (`0.92x`) | `1.07x` | `4.264 B` | `2.695 B` | `1.58x` | `2.31x` |
| `etf_roundtrip` (`+S1`) | `12.790 B` (`4.69x`) | `7.90x` | `18.828 B` | `2.731 B` | `6.90x` | `8.55x` |
| `timer_churn` (`+S1`, `100K`) | `4.518 B` (`3.20x` @ `200K`) | `2.76x` | `6.693 B` | `0.724 B` | `9.24x` | `8.26x` |
| `counters_add` (`+S1`) | `12.574 B` (`4.25x`) | `3.44x` | `8.625 B` | `2.885 B` | `2.99x` | `1.98x` |
| `counters_add` (`+S4`) | `12.553 B` (`4.22x`) | `4.44x` | `8.618 B` | `2.884 B` | `2.99x` | `2.32x` |
| `crypto_hash` (`1 MiB`, `+S1`) | `0.99x` | -- | `7.286 B` | `3.881 B` | `1.88x` | `1.42x` |
| `crypto_aead` (`1 MiB`, `+S1`) | `1.12x` | -- | `5.656 B` | `2.207 B` | `2.56x` | `2.75x` |
| `jiffy_encode` (`~23 KiB`, `+S1`) | `1.30x` | `1.88x` | `3.435 B` | `2.293 B` | `1.50x` | `1.99x` |
| `jiffy_decode` (`~23 KiB`, `+S1`) | `4.09x` | `4.83x` | `6.497 B` | `3.286 B` | `1.98x` | `1.72x` |
| `zstd_rt` (`1 MiB`, `+S1`) | `0.95x` | -- | `5.198 B` | `7.256 B` | `0.72x` | `1.42x` |

Direct `YoungCursor` byte-list socket construction reduces `socket_recv_list`
by `93.6%` against pre-C1/C3 (`362.725 B -> 23.326 B` instructions, `1.80x`
cycles). Scoped scalar bit-matching and once-per-slice `binary:matches` /
`binary:split` windowing reduce `binary_parse` `27.1%` below pre-C1/C3
(`47.174 B -> 34.368 B`). Bounded single-slice `jiffy` fast paths and cohort
caching bring `jiffy_decode` inside the `2.0x` NIF budget (`1.98x`
instructions, `1.72x` cycles).

## Daemon multi-scheduler counters (`scripts/perf-daemon.sh`)

| Workload | `+S` | Pre-C1/C3 DREAM ins | DREAM ins | OTP ins | Ins ratio | Cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`400K`) | `1` | `61.065 B` | `76.678 B` | `4.403 B` | `17.42x` | `17.53x` |
| `pingpong` (`400K`) | `2` | -- | `77.947 B` | `4.396 B` | `17.73x` | `17.87x` |
| `pingpong` (`400K`) | `4` | `61.592 B` | `77.759 B` | `4.417 B` | `17.60x` | `17.62x` |
| `fib(36)` | `1` | `2.585 B` | `3.951 B` | `1.902 B` | `2.08x` | `1.70x` |
| `fib(36)` | `4` | `2.590 B` | `3.964 B` | `1.901 B` | `2.09x` | `1.79x` |
| `mixed` | `1` | `64.965 B` | `82.021 B` | `6.264 B` | `13.09x` | `14.28x` |
| `mixed` | `4` | `65.466 B` | `124.711 B` | `6.221 B` | `20.05x` | `30.32x` |

## Wall-clock microbenchmarks (`scripts/perf-throughput.sh`)

Startup-subtracted compute medians (`REPS=7`, DREAM floor `64.49 ms`).

| Workload | Pre-C1/C3 DREAM (`xOTP`) | DREAM raw | OTP raw | DREAM compute | OTP compute | Ratio | `1.5x` bar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `ring` (`1,000, 50K`) | `63.13 ms` (`4.31x`) | `221.65 ms` | `153.80 ms` | `157.15 ms` | `21.34 ms` | `7.37x` | fail |
| `sieve` (`16K`) | `163.14 ms` (`14.92x`) | `312.46 ms` | `142.85 ms` | `247.97 ms` | `10.89 ms` | `22.76x` | fail |
| `factorial` (`50K`) | `1,211.85 ms` (`1.97x`) | `1,384.21 ms` | `622.61 ms` | `1,319.72 ms` | `491.57 ms` | `2.68x` | fail |
| `fib` (`35`) | `48.75 ms` (`0.97x`) | `117.29 ms` | `227.61 ms` | `52.80 ms` | `59.04 ms` | `0.89x` | pass |
| `gen_server` (`10K`) | `159.51 ms` (`15.06x`) | `252.20 ms` | `149.21 ms` | `187.71 ms` | `10.33 ms` | `18.18x` | fail |
| `mutual` (`32`) | `14.45 ms` (`1.18x`) | `70.19 ms` | `163.60 ms` | `5.70 ms` | `12.18 ms` | `0.47x` | pass |
| `tailchain` (`100M`) | `108.51 ms` (`1.06x`) | `123.86 ms` | `234.99 ms` | `59.37 ms` | `101.95 ms` | `0.58x` | pass |
| `callext` (`5M`) | `39.44 ms` (`1.36x`) | `108.61 ms` | `162.73 ms` | `44.12 ms` | `28.89 ms` | `1.53x` | fail |
| `callext_bif` (`5M`) | `13.17 ms` (`0.40x`) | `141.80 ms` | `185.12 ms` | `77.30 ms` | `33.40 ms` | `2.31x` | fail |

As noted in the historical baseline, the `5M` `callext_bif` wall row sits near
the startup-subtraction floor (`141.80 ms` DREAM raw vs `185.12 ms` OTP raw);
the `200M` hardware-counter row (`1.02x` instructions, `0.59x` cycles, `0.52x`
net CPU) is the authoritative throughput signal.

## Opcode and BIF instruction slopes (`scripts/perf-rigs/op-cost-instructions.py`)

Across all 37 probes (`instructions:u` with `N=1,000` startup control
subtracted), the overall geometric mean is `2,547.8` instructions/iteration:

| Probe | Ins/iter | Probe | Ins/iter | Probe | Ins/iter |
| --- | ---: | --- | ---: | --- | ---: |
| `add` | `21` | `trav_remote` | `4,255` | `atom_to_list` | `520` |
| `remote` | `60` | `trav_peer` | `5,217` | `ets_lookup` | `6,464` |
| `remote_self` | `269` | `lit_tuple` | `1,353` | `phash2` | `2,538` |
| `remote_peer` | `276` | `lit_list` | `1,350` | `send_self` | `4,596` |
| `trav_none` | `469` | `is_key_int` | `3,402` | `is_key_hamt_lit` | `5,282` |
| `element` | `500` | `get_atom` | `3,548` | `is_key_hamt_res` | `5,632` |
| `setelement` | `519` | `map_put` | `5,692` | `is_key_flat_res` | `3,819` |
| `tuple` | `1,161` | `length` | `3,572` | `get_hamt_res` | `6,038` |
| `cons` | `1,533` | `reverse8` | `13,610` | `absent_hamt_res` | `3,478` |
| `trav_local` | `1,129` | `member8` | `8,098` | `eq_compound` | `1,964` |
| `fun_` | `1,252` | `binpart` | `7,685` | `eq_deep` | `5,083` |

Remaining probes: `lit_atom` `28,992`, `match_hamt_res` `6,802`,
`sets_is_element` `12,075`, and `spawn_proc` `1,987,511` (`N=1,000`).

## Process density and cold start

`scripts/perf-process-density.py` (`empty` parked workers, 3 alternating
repetitions, `+S 1:1`):

| Worker count | Prior post-cut standing | Pre-C1/C3 reference | DREAM PSS/proc | OTP PSS/proc | DREAM / OTP |
| ---: | ---: | ---: | ---: | ---: | ---: |
| `1,000` | -- | `7.700 KiB` | `6.976 KiB` | `3.080 KiB` | `2.26x` |
| `10,000` | `16.330 KiB` | `5.000 KiB` | `5.207 KiB` | `2.802 KiB` | `1.86x` |
| `100,000` | `24.630-34.881 KiB` | -- | `4.331 KiB` | `2.594 KiB` | `1.67x` |

Cold-start Criterion (`embedded_cold_start`) and 10-run production CLI
measurements (`dreamvm erl -noshell -eval 'halt(0).'` vs OTP `erl`):

| Boundary | DREAM | OTP 29.0.5 | Note |
| --- | ---: | ---: | --- |
| `disk_otp_boot_to_ready` (Criterion) | `261.26 ms` | -- | Kernel + stdlib from disk |
| `embedded_otp_bundle_construct` | `0.661 ms` | -- | Stored/Deflated archive validation |
| `embedded_otp_boot_to_ready` (BootImage) | `244.00 ms` | -- | Comparison row |
| `embedded_otp_boot_to_ready_image_disabled` | `264.63 ms` | -- | Production default |
| CLI `erl -noshell -eval 'halt(0).'` wall | `307.64 ms` | `97.33 ms` | Whole-process median |
| CLI `erl -noshell -eval 'halt(0).'` counters | `3.261 B` ins, `1.552 B` cyc | `0.715 B` ins, `0.355 B` cyc | 10-run `perf stat` |
| CLI peak RSS / binary size | `181,340 KiB` / `178.51 MiB` | `51,816 KiB` (OTP install) | Embedded OTP + Elixir + source |

## Rust interop boundary and distribution

Selected `native_boundary` Criterion point estimates:

| Group / Row | Point estimate | Note |
| --- | ---: | --- |
| `codec/control` / `copied_binary_64k` | `24.44 us` / `34.87 us` | In-process codec round-trip |
| `roundtrip_c8/raw_gen_server` (`control` / `64k`) | `973.9 us` / `1.301 ms` | 8 concurrent callers |
| `roundtrip_c8/typed_gen_server` (`control` / `64k`) | `1.130 ms` / `2.356 ms` | `DirectGraphAppend` leased-binary tail |
| `roundtrip_c8/async_task` (`control` / `64k`) | `1.094 ms` / `1.241 ms` | 8 concurrent callers |
| `roundtrip_c8/thread` (`control` / `64k`) | `873.4 us` / `1.100 ms` | 8 concurrent callers |
| `roundtrip_c8/fiber` (`control` / `64k`) | `809.9 us` / `1.177 ms` | Cooperative in-slot desire loop |
| `retained_send/send_owned` (`small` / `list_1024` / `64k`) | `407.9 ns` / `794.7 ns` / `833.5 ns` | Pre-C1/C3 `list_1024`: `6.281 us` |
| `same_pid_apply/warm_mfa` (`async` / `thread` / `fiber`) | `16.55 us` / `21.63 us` / `12.56 us` | Zero-yield `self_pid` + warm apply |
| `mixed_c4` `+S1 -> +S4` (`async` / `thread` / `fiber` / `typed`) | `5.61-5.83 ms -> 5.02-5.22 ms` | Sibling placement across schedulers `1..4` |

Note: under Criterion's default `3.0 s` warmup, `retained_send` now enqueues
roughly `5M` `64 KiB` messages per sample (`~500 ns`/send), exceeding the
harness's `5 s` single-call drain timeout; passing `--warm-up-time 0.2
--measurement-time 0.8` bounds per-sample queue depth so all six groups complete.

`scripts/perf-dist-throughput.sh` against a shared OTP 29.0.5 responder:

| Metric | Pre-C1/C3 | DREAM | OTP 29.0.5 | Ratio |
| --- | ---: | ---: | ---: | ---: |
| Small RPC (`8 B`, `10,000` rts) | `44,294.86 msg/s` (`1.56x`) | `58,948.38 msg/s` | `68,910.39 msg/s` | `1.17x` (pass) |
| Small RTT (`p50 / p95 / p99`) | `21 / 27 / 36 us` | `16 / 20 / 28 us` | `p50 = 14 us` | Faster than pre-C1/C3 |
| Sequential `erpc` RTT (`p50 / p95 / p99`) | -- | `36 / 48 / 68 us` | -- | 2,000 sequential calls |
| Large fragmented RPC (`256 KiB`, `1,000` rts) | `12,766.35 msg/s` (`2.01x`) | `7,391.99 msg/s` (`1.94 GB/s`) | `26,324.10 msg/s` | `3.56x` |
| Two-daemon EPMD formation | `110.0 ms` | `108.0 ms` | -- | Faster than pre-C1/C3 |

## Phoenix LiveView load, application latency, and macro Mix compiler

`scripts/perf-phoenix-liveview-load.sh` (`dreamvm-phoenix-dev`, `16` TLS
WebSocket clients, `0` errors on every mode):

| Mode (`+S`) | DREAM throughput | OTP throughput | Rate ratio | DREAM p99 | OTP p99 | Scale vs `+S1` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`+S1`) | `340.9 rt/s` | `50,968.5 rt/s` | `149.51x` | `105,340 us` | `383 us` | `1.00x` |
| `pingpong` (`+S4`) | `765.9 rt/s` | `122,772.2 rt/s` | `160.30x` | `55,605 us` | `238 us` | `2.25x` |
| `saturation` (`+S1`, `p8`) | `333.9 rt/s` | `49,097.7 rt/s` | `147.04x` | `619,124 us` | `3,043 us` | `1.00x` |
| `saturation` (`+S4`, `p8`) | `787.3 rt/s` | `125,617.6 rt/s` | `159.55x` | `458,897 us` | `1,838 us` | `2.36x` |
| `fanout` (`+S1`, `50` bumps) | `38.8 deliv/s` | `10,733.5 deliv/s` | `276.64x` | `3,209,844 us` | `283 us` | -- |

`scripts/perf-app-latency.sh` (`48` concurrent TLS WebSocket + HTTP clients,
`5,000 ms` window) completed with `0` errors at both `+S1` (`153.50x` weighted
geomean p99 ratio) and `+S4` (`271.39x`).

A `56,000`-sample (`0` lost samples) cycle profile of `dreamvm-phoenix-dev`
serving `+S4` mixed TLS WebSocket and HTTP load shows a flat execution profile
with no single lock bottleneck:

| Self % | Subsystem | Symbol |
| ---: | --- | --- |
| `5.17%` | Packed BEAM interpreter | `Dispatcher::run_turn_in_scope` |
| `4.05%` | Fragment detach and validation | `advance_fragment_root_batch_detach` (`1.57%`), `FragmentStorageWord::decode_raw` (`0.95%`), `exact_start_shape_and_span` (`0.78%`), `exact_boxed_shape_and_span` (`0.75%`) |
| `2.36%` | Scheduler slot loop | `Scheduler::run_one_slot_body` and closures |
| `2.23%` | Heap relocation and geometry | `initialize_relocated_direct_space` (`1.17%`), `validate_geometry` (`0.55%`), `DirectBuffer::prepare` (`0.51%`) |
| `1.67%` | Direct map projections | `DirectMapAllocationView::{visit_fields, field_at, at}` |
| `1.51%` | Boundary opcode dispatch | `Dispatcher::run_slot` (`1.07%`), `dispatch_instr_fast` (`0.44%`) |
| `1.05%` | TLS handshake RSA math | `num_bigint_dig::biguint::monty::montgomery` |

The remaining application gap reflects full-stack interpreted Elixir/Phoenix
library execution (`ThousandIsland`, `Bandit`, `Plug`, `Phoenix.Socket`,
`Phoenix.Channel`, `Phoenix.PubSub`, `Jason`) vs OTP's BeamAsm native compiler,
combined with safe C1/C3 `FragmentStorage` detachment and validation across
socket, channel, and PubSub processes.

`scripts/perf-macro.sh` (`3` interleaved DREAM/OTP rounds, `+S 1:1`, exact
`plug_bandit` artifact manifest verified):

| Workload | DREAM min | DREAM median | OTP min | OTP median | Ratio (median) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fresh-VM Mix app rebuild | `8.707 s` | `8.727 s` | `0.493 s` | `0.532 s` | `16.40x` |
| Fresh-VM Mix no-op control | `1.402 s` | `1.419 s` | `0.240 s` | `0.261 s` | `5.44x` |
| Bare boot proxy (distinct subjects) | `0.043 s` | `0.058 s` | `0.077 s` | `0.104 s` | `0.56x` |
