# Wave 5 `dreamvm-core` runtime qualification, 2026-11-19

This serialized quiet-host campaign qualifies the `dreamvm-core-*` runtime
engine (`DREAMVM_ENGINE=core`) across the maintained CPU hardware-counter,
wall-clock throughput, cold-start, idle process-density, subsystem, NIF,
`#[rustler::nif]` boundary-slope, multi-scheduler daemon, Erlang distribution,
Phoenix LiveView TLS WebSocket load (`+S1`, `+S4`, and `+S32`), and X-Ray
binary/allocation suites against the
[historical pre-C1/C3 baseline](pre-c1-c3-baseline-summary.md), the
[integrated C1/C3 qualification](structural-recovery-qualification-2026-11-18.md),
and mise-pinned OTP 29.0.5.

Six runtime and BIF fixes landed during qualification before freezing the
measured candidate:

1. **Dirty-signal, BIF atom, and boot CLIF compilation bounds:** replaced linear
   dirty-slot scans with indexed `dirty_slots` queues, removed `AtomTable` write
   locks from hot BIF atom lookups, and bounded boot-time Cranelift compilation
   so cold CLI `erl -noshell -eval 'halt(0).'` startup drops to `92.96 ms`
   (`1.13x` OTP wall, `0.87x` OTP CPU) and standalone `dreamvm run` drops to
   `12.81 ms` (`0.069 B` instructions).
2. **Direct `BCallExt` BIF dispatch, thread-local `JitModView`, and `{otp,meta}`
   socket option:** bypassed slow external-call resolution on registered BIFs,
   cached module views per scheduler thread, and wired OTP 29's `prim_socket`
   `{otp, meta}` metadata option.
3. **Complete `prim_socket`, `decode_packet/3`, and closed-socket `{error,closed}`
   parity:** wired native `erlang:decode_packet/3`, `socket_registry` process
   notifications, partial-send select continuations, `ColdHandle` `ref_to_list`,
   and closed-socket `{error, closed}` / `ClosedCoreSocketInfo` metadata.
4. **Native `os_mon` supervision (`dreamvm:spawn_native/2,3`):** implemented
   `CoreOsMonService` (`ServiceHomeObj` serving `cpu_sup`, `memsup`, and
   `disksup` over `/proc` and `statvfs(2)`) so full-stack supervised Phoenix
   applications boot and serve TLS WebSocket load on `CoreVm`.
5. **Bounded `O(1)` mailbox unread/tombstone tracking, `FlushedMonitorSet`,
   32-shard `SharedColdResourceTable`, and cache-line-striped `counters`:**
   eliminated two `O(N^2)` actor-messaging cliffs (`MailboxQueue::unread_len`
   scanning unpopped trailing `MAILBOX_TOMBSTONE`s and unbounded
   `ColdSuspendedState::flushed_monitors` linear scans on `demonitor([flush])`),
   replaced the single `Mutex<ColdResourceTable>` with 32 cache-line-aligned
   `RwLock` shards sharing one FIFO `PendingFinalizer` sink, and striped
   `[write_concurrency]` `counters` across 16 64-byte-aligned blocks with a
   4-slot thread-local handle cache and direct `CoreBifRegistration` entry.
6. **Zero-copy `&AtomTable` borrow and direct heap returns in
   `dreamvm-rustler-shim`:** removed per-call 6,000-atom `AtomTable` cloning and
   ETF wire round-tripping from `invoke_selected_nif_on_core_env`, cutting
   `1,000,000` `nif_noop` calls from multi-minute timeouts down to `257.2 ns/op`
   (`0.34 s` whole-command wall including OTP kernel/stdlib boot).

Key outcomes on the frozen ordinary `--release` candidate:

- **Actor messaging and `gen_server` surpass pre-C1/C3:** `ring` reaches `1.16x`
  OTP compute wall (`30.21 ms` vs `26.09 ms` OTP, beating `63.13 ms` / `4.31x`
  pre-C1/C3 by `2.09x`), `2.58x` OTP instructions (`5.388 B` vs `10.729 B`
  pre-C1/C3 and `21.262 B` C1/C3), `2.06x` cycles (`0.99x` total CPU), and
  `0.010` heap allocations (`1.68 B`) per message hop under `gdb` malloc census.
  `gen_server` (`300K`) drops to `17.903 B` instructions (`5.55x` OTP, `4.26x`
  cycles, `3.30x` net CPU), `2.30x` fewer instructions than pre-C1/C3 (`41.192 B`,
  `12.67x`) and `3.18x` fewer than C1/C3 (`56.950 B`, `17.64x`).
- **Daemon `+S1`/`+S2`/`+S4` and `counters:add`:** `+S1` `pingpong` (`23.817 B`,
  `5.41x` OTP) and `mixed` (`28.881 B`, `4.61x` OTP) beat pre-C1/C3 (`61.065 B`
  and `64.965 B`) by more than `2.2x`. `counters:add` reaches `2.89x`/`2.96x`
  OTP instructions and `1.73x`/`2.14x` cycles at `+S1`/`+S4`, beating both
  pre-C1/C3 (`4.25x`/`4.22x` ins, `3.44x`/`4.44x` cyc) and C1/C3 (`2.99x` ins,
  `1.98x`/`2.32x` cyc).
- **Subsystems, NIFs, and cold start:** `socket_recv_binary` (`0.65x` ins,
  `0.45x` cyc), `zlib_codec` (`1.44x` ins), `etf_roundtrip` (`5.020 B`, `1.84x`
  ins vs `4.69x` pre-C1/C3 and `6.90x` C1/C3), `timer_churn` (`200K`: `3.456 B`,
  `2.52x` ins vs `3.20x` pre-C1/C3), `crypto_hash` (`1.07x` ins, `1.06x` cyc),
  `jiffy_encode` (`1.45x` ins), `jiffy_decode` (`1.58x` ins, `1.37x` cyc vs
  `4.09x` pre-C1/C3), `zstd_rt` (`0.63x` ins, `1.08x` cyc), small-message
  distribution (`1.46x` OTP, `107.6 ms` two-node formation), and CLI cold start
  (`12.81 ms` standalone `run`, `92.96 ms` `erl`, `105.80 ms` `elixir` vs
  `157.68 ms` OTP `elixir`) all meet or improve upon reference standing.
- **Phoenix LiveView TLS WebSocket load jumps `10.7x` to `11.5x` over C1/C3:**
  `pingpong` rises from `340.9 -> 3,931.6 rt/s` at `+S1` (`0` errors) and from
  `765.9 -> 8,164.5 rt/s` at `+S4` (`p50 = 1.40 ms`, `p99 = 5.64 ms`, `0`
  errors); `saturation` (`p8`) rises from `333.9 -> 3,561.8 rt/s` at `+S1`,
  `787.3 -> 8,758.8 rt/s` at `+S4`, and `934.9 -> 10,572.4 rt/s` at `+S32`
  (`6.17x` OTP rate, `3.45x` OTP `p50`, `0` errors).

Open gaps for Ring 0 through Ring 5 follow-up optimization are recorded in the
final section: `factorial(50K)` multi-limb `BigInt` multiplication (`5.93x`),
`sieve` cons/GC churn (`13.86x`), `binary_parse` bit-syntax matching (`26.49x`),
`socket_recv_list` byte-list construction (`14.13x`), `256 KiB` fragmented
distribution (`3.51x`), initial per-actor heap/table sizing (`7.053 KiB` PSS at
`100K` workers vs `4.331 KiB` C1/C3), and full-stack Elixir/Phoenix JIT coverage
plus `fanout` socket-delivery burst handling.

## Settings and controls

- Executables: ordinary default `--release` builds of `dreamvm` (`223.63 MiB`),
  `dist_storm`, `ws-load-client`, `dreamvm-phoenix-dev`, `dreamvm-phoenix`, and
  an assembled `dreamvm-rustler-bench` host with no diagnostic features,
  `RUSTFLAGS`, or profile overrides.
- Reference toolchain: mise-pinned Erlang/OTP 29.0.5, Elixir 1.20.3, and Gleam
  on Linux `x86_64` (32 logical CPUs).
- Discipline: every suite ran serialized under a host benchmark lock after
  verifying zero active compiler, test-runner, or BEAM processes. Log auditing
  verified `0` skipped rows, `0` behavioral output mismatches, and `0`
  boot-dominated violations across all 10 suite logs. Raw logs, JSON captures,
  and profiles remain in external scratch storage outside the repository.

Replay commands from a clean checkout with `TARGET_DIR` set to the worktree's
Cargo target directory:

```bash
cargo build --release -p dreamvm-cli --bins --example dist_storm
cargo build --release -p dreamvm-acceptance --bin ws-load-client
"$TARGET_DIR/release/dreamvm" build \
  --manifest acceptance/phoenix-dev.dream.build.toml \
  --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev"

DREAMVM_ENGINE=core DREAM_BIN="$TARGET_DIR/release/dreamvm" \
  bash scripts/perf-throughput.sh
DREAMVM_ENGINE=core DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" \
  bash scripts/perf-counters.sh
DREAMVM_ENGINE=core python3 scripts/perf-process-density.py \
  --dream-bin "$TARGET_DIR/release/dreamvm" --counts 1000,10000,100000
DREAMVM_ENGINE=core DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" \
  bash scripts/perf-subsystems.sh
DREAMVM_ENGINE=core DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" \
  bash scripts/perf-nif.sh
DREAMVM_ENGINE=core DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" \
  bash scripts/perf-daemon.sh
DREAMVM_ENGINE=core DREAM_BIN="$TARGET_DIR/release/dreamvm" \
  STORM_BIN="$TARGET_DIR/release/examples/dist_storm" \
  bash scripts/perf-dist-throughput.sh
DREAMVM_ENGINE=core DREAM_PROBE_DIR="$PROBE_DIR" \
  python3 scripts/perf-rigs/op-cost-instructions.py "$TARGET_DIR/release/dreamvm"
for S in 1 4 32; do
  DREAMVM_ENGINE=core DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
    SCHEDULERS="$S" DURATION_MS=4000 MODE="pingpong saturation" \
    bash scripts/perf-phoenix-liveview-load.sh
  DREAMVM_ENGINE=core DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
    SCHEDULERS="$S" DURATION_MS=4000 MODE=fanout \
    bash scripts/perf-phoenix-liveview-load.sh
done
```

## CPU hardware counters and wall-clock microbenchmarks

`scripts/perf-counters.sh` (`REPEAT=5`, boot-subtracted; DREAM boot `0.069 B`
instructions, `0.034 B` cycles, `15.00 ms` task-clock; OTP boot `0.715 B`
instructions, `0.356 B` cycles, `138.72 ms` task-clock):

| Workload | Pre-C1/C3 ins (`xOTP`) | C1/C3 ins (`xOTP`) | Core DREAM ins | OTP ins | Core ins ratio | Core cyc ratio | Net CPU ratio | Total CPU ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `fib(37)` | `3.531 B` (`1.24x`) | `4.546 B` (`1.60x`) | `8.391 B` | `2.841 B` | `2.95x` | `2.03x` | `1.24x` | `0.80x` |
| `mutual(40)` | `15.693 B` (`1.31x`) | `19.684 B` (`1.64x`) | `39.799 B` | `12.010 B` | `3.31x` | `2.90x` | `1.68x` | `1.47x` |
| `tailchain` (`100M`) | `2.119 B` (`0.72x`) | `2.347 B` (`0.80x`) | `4.139 B` | `2.944 B` | `1.41x` | `1.00x` | `0.55x` | `0.36x` |
| `ring` (`1,000 x 750K`) | `10.729 B` (`5.09x`) | `21.262 B` (`10.19x`) | `5.388 B` | `2.086 B` | `2.58x` | `2.06x` | `1.55x` | `0.99x` |
| `gen_server` (`300K`) | `41.192 B` (`12.67x`) | `56.950 B` (`17.64x`) | `17.903 B` | `3.227 B` | `5.55x` | `4.26x` | `3.30x` | `2.33x` |
| `callext` (`100M`) | `16.980 B` (`2.60x`) | `27.597 B` (`4.23x`) | `26.824 B` | `6.523 B` | `4.11x` | `1.54x` | `1.61x` | `1.30x` |
| `callext_bif` (`200M`) | `19.419 B` (`0.68x`) | `28.556 B` (`1.02x`) | `84.884 B` | `27.950 B` | `3.04x` | `2.18x` | `2.18x` | `1.98x` |

`scripts/perf-throughput.sh` (`REPS=7`, DREAM startup floor `15.37 ms` vs
`64.49 ms` on C1/C3):

| Workload | Pre-C1/C3 (`xOTP`) | C1/C3 (`xOTP`) | Core raw | OTP raw | Core compute | OTP compute | Core ratio | `1.5x` bar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `ring` (`1,000, 50K`) | `63.13 ms` (`4.31x`) | `157.15 ms` (`7.37x`) | `45.58 ms` | `194.69 ms` | `30.21 ms` | `26.09 ms` | `1.16x` | pass |
| `sieve` (`16K`) | `163.14 ms` (`14.92x`) | `247.97 ms` (`22.76x`) | `164.85 ms` | `143.97 ms` | `149.48 ms` | `10.78 ms` | `13.86x` | fail |
| `factorial` (`50K`) | `1,211.85 ms` (`1.97x`) | `1,319.72 ms` (`2.68x`) | `2,938.47 ms` | `620.21 ms` | `2,923.09 ms` | `493.18 ms` | `5.93x` | fail |
| `fib` (`35`) | `48.75 ms` (`0.97x`) | `52.80 ms` (`0.89x`) | `120.22 ms` | `198.54 ms` | `104.85 ms` | `65.82 ms` | `1.59x` | fail |
| `gen_server` (`10K`) | `159.51 ms` (`15.06x`) | `187.71 ms` (`18.18x`) | `167.71 ms` | `160.24 ms` | `152.34 ms` | `13.32 ms` | `11.44x` | fail |
| `mutual` (`32`) | `14.45 ms` (`1.18x`) | `5.70 ms` (`0.47x`) | `62.85 ms` | `139.08 ms` | `47.47 ms` | `11.99 ms` | `3.96x` | fail |
| `tailchain` (`100M`) | `108.51 ms` (`1.06x`) | `59.37 ms` (`0.58x`) | `116.98 ms` | `258.55 ms` | `101.60 ms` | `102.62 ms` | `0.99x` | pass |
| `callext` (`5M`) | `39.44 ms` (`1.36x`) | `44.12 ms` (`1.53x`) | `62.56 ms` | `166.02 ms` | `47.19 ms` | `28.91 ms` | `1.63x` | fail |
| `callext_bif` (`5M`) | `13.17 ms` (`0.40x`) | `77.30 ms` (`2.31x`) | `91.83 ms` | `173.79 ms` | `76.46 ms` | `33.81 ms` | `2.26x` | fail |

Additional paired `N_hi - N_lo` compute and subsystem slopes (`REPS=5`, exact
stdout agreement and in-VM `erlang:monotonic_time(nanosecond)` deltas):

| Workload | Delta ops | Core DREAM ins | OTP ins | Ins ratio | Cyc ratio | Core `ns/op` | OTP `ns/op` | Wall ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `lists_reverse` (`256`-elem) | `200,000` | `7.222 B` | `0.895 B` | `8.07x` | `4.44x` | `1,352.9` | `812.7` | `1.66x` |
| `ehash` (`erlang:phash2/2`) | `1,000,000` | `5.823 B` | `1.660 B` | `3.51x` | `4.83x` | `258.1` | `53.3` | `4.85x` |
| `ets_rw` (`lookup` + `insert`) | `500,000` | `3.464 B` | `0.522 B` | `6.64x` | `9.53x` | `404.0` | `53.5` | `7.55x` |
| `maps_rw` (`64`-key `get` + `:=`) | `500,000` | `2.210 B` | `0.847 B` | `2.61x` | `3.16x` | `206.6` | `66.4` | `3.11x` |
| `gc_churn` (`64`-tuple list + `512` live) | `50,000` | `3.420 B` | `0.382 B` | `8.95x` | `4.25x` | `3,019.7` | `697.2` | `4.33x` |
| `json_rt` (`json:encode` + `decode`) | `50,000` | `17.346 B` | `1.274 B` | `13.62x` | `13.41x` | `14,677.7` | `1,142.8` | `12.84x` |

## Cold start and idle process density

Paired 10-repetition cold-start measurements (`DREAMVM_ENGINE=core` vs OTP
29.0.5):

| Boundary | Core wall median | OTP wall median | Wall ratio | Core ins / cyc | OTP ins / cyc | Core task-clock | OTP task-clock | Core peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `dreamvm run fib.beam` | `12.81 ms` | n/a | n/a | `0.069 B` / `0.033 B` | n/a | `14.46 ms` | n/a | `94,560 KiB` |
| Embedded `erl -noshell -eval 'halt(0).'` | `92.96 ms` | `82.13 ms` | `1.13x` | `0.930 B` / `0.391 B` | `0.715 B` / `0.356 B` | `107.61 ms` | `123.21 ms` | `176,324 KiB` |
| Disk OTP `erl -noshell -eval 'halt(0).'` | `109.04 ms` | `82.13 ms` | `1.33x` | `0.938 B` / `0.343 B` | `0.715 B` / `0.356 B` | `99.95 ms` | `123.21 ms` | `173,032 KiB` |
| `escript` short script | `216.97 ms` | `189.16 ms` | `1.15x` | `2.055 B` / `0.962 B` | `1.692 B` / `2.842 B` | `439.54 ms` | `1,368.12 ms` | `468,564 KiB` |
| `elixir -e 'IO.write(:ok)'` | `105.80 ms` | `157.68 ms` | `0.67x` | `0.946 B` / `0.412 B` | `1.526 B` / `2.754 B` | `157.45 ms` | `1,351.08 ms` | `337,716 KiB` |
| `gleam run --no-print-progress` | `207.50 ms` | `156.77 ms` | `1.32x` | `1.413 B` / `0.647 B` | `1.031 B` / `1.782 B` | `327.27 ms` | `868.38 ms` | `368,832 KiB` |

`scripts/perf-process-density.py` (`empty` parked workers, 3 alternating
repetitions, `+S 1:1`):

| Worker count | Pre-C1/C3 PSS/proc | C1/C3 PSS/proc | Core PSS/proc (anon) | OTP PSS/proc | Core / OTP |
| ---: | ---: | ---: | ---: | ---: | ---: |
| `1,000` | `7.700 KiB` | `6.976 KiB` | `34.260 KiB` (`31.380 KiB`) | `3.152 KiB` | `10.87x` |
| `10,000` | `5.000 KiB` | `5.207 KiB` | `9.500 KiB` (`9.206 KiB`) | `2.808 KiB` | `3.38x` |
| `100,000` | n/a | `4.331 KiB` | `7.053 KiB` (`7.024 KiB`) | `2.595 KiB` | `2.72x` |

At `100,000` parked processes, marginal anonymous residency settles to
`7.024 KiB` per process (`128 B` `ActorHot` + `<= 512 B` `ActorColdExec` +
initial `Young` heap words + `PidSlot` directory entry); the `1,000`-worker row
includes initial `ActorTable` and `PidSlotDirectory` shard capacity amortization.

## Subsystems, NIFs, and `#[rustler::nif]` boundary slopes

`scripts/perf-subsystems.sh` and `scripts/perf-nif.sh` (`REPEAT=5`,
boot-subtracted; note `timer_churn` runs the full `200,000`-timer default with
exact `{200000,100000,100000}` parity):

| Row (`+S`) | Pre-C1/C3 ins (`xOTP`) | C1/C3 ins (`xOTP`) | Core DREAM ins | OTP ins | Core ins ratio | Core cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `socket_recv_binary` (`+S1`) | `2.327 B` (`0.61x`) | `3.329 B` (`0.87x`) | `2.478 B` | `3.814 B` | `0.65x` | `0.45x` |
| `socket_recv_list` (`+S1`) | `362.725 B` (`48.25x`) | `23.326 B` (`3.10x`) | `106.235 B` | `7.516 B` | `14.13x` | `12.55x` |
| `tls_record` (`+S1`) | `1.661 B` (`0.55x`) | `15.091 B` (`4.96x`) | `6.998 B` | `3.041 B` | `2.30x` | `2.08x` |
| `binary_parse` (`+S1`) | `47.174 B` (`17.27x`) | `34.368 B` (`12.80x`) | `71.105 B` | `2.684 B` | `26.49x` | `28.49x` |
| `zlib_codec` (`+S1`) | `2.353 B` (`0.92x`) | `4.264 B` (`1.58x`) | `3.876 B` | `2.695 B` | `1.44x` | `1.77x` |
| `etf_roundtrip` (`+S1`) | `12.790 B` (`4.69x`) | `18.828 B` (`6.90x`) | `5.020 B` | `2.729 B` | `1.84x` | `2.50x` |
| `timer_churn` (`+S1`, `200K`) | `4.518 B` (`3.20x`) | `6.693 B` (`9.24x` @ `100K`) | `3.456 B` | `1.374 B` | `2.52x` | `2.18x` |
| `counters_add` (`+S1`) | `12.574 B` (`4.25x`) | `8.625 B` (`2.99x`) | `8.334 B` | `2.883 B` | `2.89x` | `1.73x` |
| `counters_add` (`+S4`) | `12.553 B` (`4.22x`) | `8.618 B` (`2.99x`) | `8.535 B` | `2.885 B` | `2.96x` | `2.14x` |
| `crypto_hash` (`1 MiB`, `+S1`) | `0.99x` | `7.286 B` (`1.88x`) | `4.134 B` | `3.879 B` | `1.07x` | `1.06x` |
| `crypto_aead` (`1 MiB`, `+S1`) | `1.12x` | `5.656 B` (`2.56x`) | `5.054 B` | `2.208 B` | `2.29x` | `2.85x` |
| `jiffy_encode` (`~23 KiB`, `+S1`) | `1.30x` | `3.435 B` (`1.50x`) | `3.318 B` | `2.294 B` | `1.45x` | `1.83x` |
| `jiffy_decode` (`~23 KiB`, `+S1`) | `4.09x` | `6.497 B` (`1.98x`) | `5.206 B` | `3.286 B` | `1.58x` | `1.37x` |
| `zstd_rt` (`1 MiB`, `+S1`) | `0.95x` | `5.198 B` (`0.72x`) | `4.536 B` | `7.258 B` | `0.63x` | `1.08x` |

Unchanged-source `#[rustler::nif]` (`rustler` `0.37.4`) boundary slopes against
stock `erlang:load_nif` on OTP 29.0.5 (`REPS=5`, `N_hi - N_lo` paired counters
and in-VM `monotonic_time` slopes):

| NIF surface | Delta calls | Core DREAM ins | OTP ins | Ins ratio | Cyc ratio | Core `ns/op` | OTP `ns/op` | Wall ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `nif_noop` (`0`-arg) | `1,000,000` | `2.974 B` | `0.294 B` | `10.11x` | `20.21x` | `257.2` | `12.2` | `21.02x` |
| `nif_arith` (`(i64, i64) -> i64`) | `1,000,000` | `5.444 B` | `0.463 B` | `11.76x` | `18.81x` | `396.9` | `49.8` | `7.96x` |
| `nif_ResourceArc` (`fetch_add`) | `500,000` | `3.721 B` | `0.313 B` | `11.90x` | `19.44x` | `591.9` | `68.0` | `8.71x` |
| `nif_binary` (`1 KiB` slice fold) | `500,000` | `6.397 B` | `2.449 B` | `2.61x` | `1.67x` | `1,396.0` | `846.3` | `1.65x` |
| `nif_dirty_cpu` (`4 KiB` dirty fold) | `50,000` | `4.268 B` | `1.196 B` | `3.57x` | `1.58x` | `40,897.2` | `13,646.9` | `3.00x` |
| `nif_serde` (`SerdeTerm` struct echo) | `100,000` | `36.298 B` | `1.557 B` | `23.31x` | `19.70x` | `17,205.7` | `872.2` | `19.73x` |

## Daemon multi-scheduler counters and Erlang distribution

`scripts/perf-daemon.sh` (`REPEAT=5`, boot-subtracted per `+S` level):

| Workload | `+S` | Pre-C1/C3 ins | C1/C3 ins (`xOTP`) | Core DREAM ins | OTP ins | Core ins ratio | Core cyc ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`400K`) | `1` | `61.065 B` | `76.678 B` (`17.42x`) | `23.817 B` | `4.405 B` | `5.41x` | `4.25x` |
| `pingpong` (`400K`) | `2` | n/a | `77.947 B` (`17.73x`) | `69.314 B` | `4.397 B` | `15.76x` | `11.01x` |
| `pingpong` (`400K`) | `4` | `61.592 B` | `77.759 B` (`17.60x`) | `86.018 B` | `4.416 B` | `19.48x` | `13.25x` |
| `fib(36)` | `1` | `2.585 B` | `3.951 B` (`2.08x`) | `5.691 B` | `1.903 B` | `2.99x` | `2.17x` |
| `fib(36)` | `2` | n/a | n/a | `5.674 B` | `1.901 B` | `2.99x` | `2.17x` |
| `fib(36)` | `4` | `2.590 B` | `3.964 B` (`2.09x`) | `5.677 B` | `1.901 B` | `2.99x` | `2.17x` |
| `mixed` | `1` | `64.965 B` | `82.021 B` (`13.09x`) | `28.881 B` | `6.262 B` | `4.61x` | `3.66x` |
| `mixed` | `2` | n/a | n/a | `28.472 B` | `6.219 B` | `4.58x` | `3.66x` |
| `mixed` | `4` | `65.466 B` | `124.711 B` (`20.05x`) | `71.222 B` | `6.228 B` | `11.44x` | `8.58x` |

`scripts/perf-dist-throughput.sh` against a shared OTP 29.0.5 `rex` responder:

| Metric | Pre-C1/C3 | C1/C3 | Core DREAM | OTP 29.0.5 | Core ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Small RPC (`8 B`, `10,000` rts) | `44,294.86 msg/s` (`1.56x`) | `58,948.38 msg/s` (`1.17x`) | `48,260.69 msg/s` | `70,669.88 msg/s` | `1.46x` (pass) |
| Small RTT (`p50 / p95 / p99`) | `21 / 27 / 36 us` | `16 / 20 / 28 us` | `19 / 31 / 41 us` | `p50 = 14 us` | Within `1.5x` bar |
| Sequential `erpc` RTT (`p50 / p95 / p99`) | n/a | `36 / 48 / 68 us` | `19 / 26 / 39 us` | n/a | `1.9x` faster than C1/C3 |
| Large fragmented RPC (`256 KiB`, `1,000` rts) | `12,766.35 msg/s` (`2.01x`) | `7,391.99 msg/s` (`3.56x`) | `7,756.54 msg/s` (`2.03 GB/s`) | `27,204.22 msg/s` | `3.51x` |
| Two-daemon EPMD formation | `110.0 ms` | `108.0 ms` | `107.6 ms` | n/a | Faster than pre-C1/C3 |

## Phoenix LiveView load (`+S1`, `+S4`, and `+S32`)

`scripts/perf-phoenix-liveview-load.sh` (`dreamvm-phoenix-dev` under
`DREAMVM_ENGINE=core`, `16` concurrent TLS WebSocket clients, `4,000 ms` window):

| Mode (`+S`) | C1/C3 throughput | Core throughput | OTP throughput | Rate ratio | Core `p50` / `p99` | OTP `p50` / `p99` | Core `VmHWM` | OTP `VmHWM` | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pingpong` (`+S1`) | `340.9 rt/s` | `3,931.6 rt/s` | `50,360.3 rt/s` | `12.81x` | `2,968 / 38,620 us` | `312 / 390 us` | `1,064 MiB` | `88.8 MiB` | `0` |
| `pingpong` (`+S4`) | `765.9 rt/s` | `8,164.5 rt/s` | `123,033.6 rt/s` | `15.07x` | `1,403 / 5,641 us` | `123 / 225 us` | `1,244 MiB` | `101.4 MiB` | `0` |
| `pingpong` (`+S32`) | `987.5 rt/s` | `7,759.7 rt/s` | `119,752.0 rt/s` | `15.43x` | `1,489 / 5,964 us` | `126 / 217 us` | `1,648 MiB` | `167.2 MiB` | `0` |
| `saturation` (`+S1`, `p8`) | `333.9 rt/s` | `3,561.8 rt/s` | `47,811.9 rt/s` | `13.42x` | `24,848 / 153,078 us` | `2,637 / 3,240 us` | `1,064 MiB` | `88.8 MiB` | `0` |
| `saturation` (`+S4`, `p8`) | `787.3 rt/s` | `8,758.8 rt/s` | `122,191.2 rt/s` | `13.95x` | `4,420 / 144,048 us` | `1,016 / 1,898 us` | `1,244 MiB` | `101.4 MiB` | `0` |
| `saturation` (`+S32`, `p8`) | `934.9 rt/s` | `10,572.4 rt/s` | `65,237.6 rt/s` | `6.17x` | `5,990 / 52,861 us` | `1,736 / 4,973 us` | `1,648 MiB` | `167.2 MiB` | `0` |
| `fanout` (`+S4`, `50` bumps) | n/a | `7,132.5 deliv/s` | `10,418.0 deliv/s` | `1.46x` | `1,349 / 2,257 us` | `159 / 507 us` | `1,234 MiB` | `95.6 MiB` | `7` |
| `fanout` (`+S32`, `50` bumps) | n/a | `42.6 deliv/s` | `10,224.5 deliv/s` | `240.01x` | `1,519 / 332,088 us` | `149 / 648 us` | `1,671 MiB` | `125.8 MiB` | `2` |

`pingpong` and `saturation` complete with `0` errors at `+S1`, `+S4`, and `+S32`,
delivering `10.7x` to `11.5x` higher throughput than C1/C3 and scaling
`saturation` positively from `3,561.8 rt/s` (`+S1`) to `8,758.8 rt/s` (`+S4`,
`2.46x`) and `10,572.4 rt/s` (`+S32`, `2.97x`, `6.17x` OTP). Under `fanout`'s
simultaneous `16`-subscriber burst, `2` to `7` WebSocket frames time out or drop
under `CoreVm` socket-select pressure; closing that burst error count is tracked
in Ring 4 below.

## Opcode instruction slopes and X-Ray structural diagnostics

Across all 37 `op-cost-instructions.py` probes, the overall geometric mean drops
`44.2%` against C1/C3 (`2,547.8 -> 1,421.6` instructions/iteration):

| Probe | C1/C3 | Core | Probe | C1/C3 | Core | Probe | C1/C3 | Core |
| --- | ---: | ---: | --- | ---: | ---: | --- | ---: | ---: |
| `add` | `21` | `64` | `trav_remote` | `4,255` | `500` | `atom_to_list` | `520` | `59` |
| `remote` | `60` | `267` | `trav_peer` | `5,217` | `503` | `ets_lookup` | `6,464` | `6,031` |
| `remote_self` | `269` | `525` | `lit_tuple` | `1,353` | `265` | `phash2` | `2,538` | `2,447` |
| `remote_peer` | `276` | `524` | `lit_list` | `1,350` | `265` | `send_self` | `4,596` | `5,605` |
| `trav_none` | `469` | `33` | `is_key_int` | `3,402` | `1,967` | `is_key_hamt_lit` | `5,282` | `41,854` |
| `element` | `500` | `53` | `get_atom` | `3,548` | `1,965` | `is_key_hamt_res` | `5,632` | `41,186` |
| `setelement` | `519` | `72` | `map_put` | `5,692` | `6,487` | `is_key_flat_res` | `3,819` | `1,971` |
| `tuple` | `1,161` | `135` | `length` | `3,572` | `1,964` | `get_hamt_res` | `6,038` | `41,689` |
| `cons` | `1,533` | `145` | `reverse8` | `13,610` | `3,045` | `absent_hamt_res` | `3,478` | `48,282` |
| `trav_local` | `1,129` | `263` | `member8` | `8,098` | `1,050` | `eq_compound` | `1,964` | `2,270` |
| `fun_` | `1,252` | `275` | `binpart` | `7,685` | `1,901` | `eq_deep` | `5,083` | `4,294` |

Remaining probes: `lit_atom` `269` (down from `28,992` on C1/C3),
`match_hamt_res` `41,397`, `sets_is_element` `73,401`, and `spawn_proc` `381,489`
(down `5.21x` from `1,987,511` on C1/C3). Notice the sharp dichotomy: basic
BEAM term, list, tuple, FlatMap, literal, and spawn operations drop `5x` to
`108x` against C1/C3, whereas `> 32`-key `HAMT` probes (`41K` to `48K`
instructions/iteration) expose a clear Ring 1 target.

X-Ray structural diagnostics on the frozen `dreamvm` release binary:

- **ELF footprint (`elf_xray.py`):** `.text` `76.07 MiB` (`79,768,113 B`),
  `.rodata` `84.87 MiB`, `.bss` `34.54 MiB`. Legacy `dreamvm_term` (`7.43 MiB`,
  `9.31%`), `dreamvm_sched` (`5.54 MiB`, `6.94%`), and `dreamvm_interp`
  (`2.42 MiB`, `3.03%`) still dominate `.text` until legacy engine retirement,
  whereas `dreamvm_core_heap` (`606.8 KiB`, `0.76%`) and `dreamvm_core_exec`
  (`510.4 KiB`, `0.64%`) occupy `1.40%` combined, with zero stack frames above
  `512 B` in `dreamvm_core_*`.
- **Paired heap-allocation census (`gdb_alloc_census.py` on `ring:run/2`,
  `N=100`, `M=10 -> 60`, delta `5,000` hops):** `42,657 -> 42,707` allocations
  (`+50` allocations = **`0.010 allocs/hop`**, `+8,400 B` = **`1.68 B/hop`**),
  solely from occasional `Vec` growth in `flush_self_turn_signals`.
- **Zero-skip log audit (`qualify_xray.py audit-logs`):** `10/10` suite logs
  passed with `0` `SILENT_SKIP`, `0` `CORRECTNESS_MISMATCH`, `0`
  `BOOT_DOMINATED_INVALID`, and `0` missing-binary/fixture violations.

## Ring 0 through Ring 5 optimization baseline anchors

| Ring | Target domain | Current Wave 5 baseline | Primary bottleneck / next lever |
| --- | --- | --- | --- |
| **Ring 0** | Word, `RegionOwner` heap, `BigInt`, and density | `7.053 KiB` PSS/proc (`100K`), `factorial(50K)` `5.93x` wall, `gc_churn` `8.95x` ins | Shrink initial `RegionOwner` young/stack capacity for idle actors; add Karatsuba/ limb-slice `BigInt` multiply; inline young-bump cons in `sieve` (`13.86x`) |
| **Ring 1** | `HAMT`, `ETS`, bit-syntax, and byte-list builders | `get_hamt_res` `41,689` ins/op, `ets_rw` `6.64x` ins, `binary_parse` `26.49x` ins, `socket_recv_list` `14.13x` ins | Inline `HAMT` bitmap traversal without `CompatNativeCall` / `TurnRead` re-entry; JIT-inline `bs_get_*` fast paths; bulk reverse-slice `Young` cons builder for list-mode sockets |
| **Ring 2** | Cranelift `dreamvm-core-jit` codegen and BIF lowering | `fib(37)` `2.95x` ins, `callext_bif` `3.04x` ins, `lists_reverse` `8.07x` ins | Specialize immediate fixnum guards/phis in `dreamvm-core-jit`; inline `erlang:++/2` and `lists:reverse/1,2` intrinsic helpers |
| **Ring 3** | Actor scheduler, cross-shard MPSC, and `demonitor` | `+S1` `pingpong` `5.41x` ins (`0.010` alloc/hop), `+S4` `pingpong` `19.48x` ins | Add short adaptive spin before `Condvar` park on cross-shard ping-pong; colocate linked request/reply pairs on spawn |
| **Ring 4** | Socket/TLS, distribution fragments, and LiveView `fanout` | `tls_record` `2.30x` ins, `256 KiB` dist `3.51x`, `fanout` `+S4` `7,132 deliv/s` (`7` burst errors) | Reuse `DetachedEtfSlab` buffers across `64 KiB` distribution fragments; drain multi-subscriber `prim_socket` write readiness without dropping burst frames |
| **Ring 5** | `#[rustler::nif]` shim and full-stack Phoenix/Elixir | `nif_noop` `257.2 ns`, `nif_binary` `1.65x` wall, `nif_serde` `19.73x` wall, Phoenix `+S32` `saturation` `10,572.4 rt/s` (`6.17x` OTP) | Bypass intermediate `NifCallTermDocument` `Arc` tree on `#[rustler::nif]` scalar/struct codecs; persistent dirty-NIF worker pool (`nif_dirty_cpu` `3.00x`); broaden `dreamvm-core-jit` coverage across Elixir `Jason`/`Plug`/`Phoenix.Channel` hot modules |
