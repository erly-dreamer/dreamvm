# Peripheral socket, TLS, and dispatch comparison, 2026-11-18

This serialized quiet-host A/B campaign evaluates five peripheral compatibility
and hot-path cuts against the [integrated structural recovery parent](structural-recovery-qualification-2026-11-18.md)
and mise-pinned OTP 29.0.5:

1. Synchronous in-slot completion for uncontended native `gen_tcp:send/2` calls
   whose payload fits the kernel socket buffer, preserving async `TrapFuture`
   fallback on writer contention or `WouldBlock`.
2. Owner-targeted per-scheduler home wakers in `SocketDeliveryRegistry` and
   `native_trap` (via `PidDirectory::peek_route_home`), replacing `N`-scheduler
   broadcast wakeups on active socket delivery, passive notices, ownership
   transfers, and trap completions, and skipping empty passive-notice vector
   allocations.
3. Pre-expanded `ring::aead::LessSafeKey` schedules and single-allocation
   `seal_in_place_append_tag` / `open_in_place_separate_tag` fast paths on
   stateful `AeadState` (`crypto:aead_cipher_init_nif/4` and
   `crypto:aead_cipher_nif/4`).
4. Observed-only `Instant::now()` sampling across native dispatcher entry,
   offer, and continuation boundaries when `long_schedule` monitoring is off,
   two-word (`16 B`) `PersistentMapRejection` layout via fallible cold boxing,
   and workspace-free immediate-key probing in
   `PersistentMapStore::lookup_root_checked`.
5. Synchronous linked `tcp_inet` `port_command` completion in
   `settle_original_home_port_command`, `PreparedClassicSocketSend`, and
   `PreparedClassicDatagramCallback::commit`: bounded in-memory caller-tag ETF
   decoding without `1 ms` continuation-retry sleeps, direct `try_lock_owned()`
   writer acquisition without boxing a waiter future, inline completion without
   allocating a oneshot channel or spawning a Tokio task on full nonblocking
   writes or immediate errors, untraced payload flattening without `outputv`
   window arenas, and same-slot `CommandOwned` binding without a root-inventory
   detachment pass on empty option lists.

## Settings and controls

- Executables: frozen ordinary default `--release` builds of `dreamvm`,
  `ws-load-client`, and the locked assembled `dreamvm-phoenix-dev` host for both
  the structural-recovery parent and the candidate (no diagnostic features,
  `RUSTFLAGS`, or profile overrides).
- Reference toolchain: mise-pinned Erlang/OTP 29.0.5 and Elixir 1.20.3 on Linux
  `x86_64` (32 logical CPUs).
- Discipline: serialized quiet-host runs (`0` competing compiler or test
  processes) with behavioral output verification on every row (`0` mismatches,
  `0` request errors). Raw captures remain in external scratch space outside the
  repository.

Replay commands from a clean checkout with `TARGET_DIR` set to the worktree's
Cargo target directory:

```bash
cargo build --release -p dreamvm-cli --bin dreamvm
cargo build --release -p dreamvm-acceptance --bin ws-load-client
"$TARGET_DIR/release/dreamvm" build \
  --manifest acceptance/phoenix-dev.dream.build.toml \
  --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev"

DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" \
  SUBSYSTEM_ROWS="socket_recv_binary,socket_recv_list,tls_record" REPEAT=5 \
  bash scripts/perf-subsystems.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" REPEAT=5 bash scripts/perf-nif.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHEDULERS=4 MODE="pingpong saturation" \
  bash scripts/perf-phoenix-liveview-load.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev" \
  SCHEDULERS=32 MODE="pingpong saturation" \
  bash scripts/perf-phoenix-liveview-load.sh
```

## Results

### Phoenix LiveView TLS WebSocket load (`16` clients, `5,000 ms`, pipeline `8`)

| Workload | Metric | Parent | Candidate | Change | OTP 29.0.5 | Candidate vs OTP |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `pingpong @ +S32` | Throughput (`rt/s`) | `761.6` | `987.5` | `+29.7%` | `119,455.1` | `120.97x` |
| `pingpong @ +S32` | Latency `p50` (`us`) | `18,575.0` | `15,329.0` | `-17.5%` | `127.0` | `120.70x` |
| `pingpong @ +S32` | Latency `p99` (`us`) | `39,124.0` | `25,426.0` | `-35.0%` | `218.0` | `116.63x` |
| `saturation @ +S32` | Throughput (`rt/s`) | `873.2` | `934.9` | `+7.1%` | `67,307.6` | `71.99x` |
| `saturation @ +S32` | Latency `p50` (`us`) | `134,906.0` | `128,210.0` | `-5.0%` | `1,650.0` | `77.70x` |
| `saturation @ +S32` | Latency `p99` (`us`) | `224,375.0` | `195,955.0` | `-12.7%` | `4,998.0` | `39.21x` |
| `pingpong @ +S4` | Throughput (`rt/s`) | `764.4` | `743.7` | `-2.7%` | `54,218.8` | `72.90x` |
| `pingpong @ +S4` | Latency `p50` (`us`) | `16,818.0` | `13,901.0` | `-17.3%` | `284.0` | `48.95x` |
| `saturation @ +S4` | Throughput (`rt/s`) | `802.0` | `761.6` | `-5.0%` | `55,349.1` | `72.67x` |
| `saturation @ +S4` | Latency `p50` (`us`) | `132,005.0` | `141,836.0` | `+7.4%` | `2,294.0` | `61.83x` |

On the parent binary, widening Phoenix LiveView from `+S4` to `+S32` produced no
`pingpong` gain (`764.4 -> 761.6 rt/s`) because untargeted socket and trap
wakers woke all 32 schedulers on every packet arrival. Combining targeted home
wakers with synchronous `tcp_inet` `port_command` completion unlocks positive
`+S4 -> +S32` scaling (`+32.8%` on `pingpong`, `+22.8%` on `saturation`),
raising `+S32` `pingpong` throughput by `+29.7%` (`761.6 -> 987.5 rt/s`) while
cutting `+S32` `pingpong` `p99` tail latency by `35.0%` (`39,124 -> 25,426 us`)
and `+S32` `saturation` `p99` by `12.7%` (`224,375 -> 195,955 us`). Single-pass
`+S4` throughput remains within `5%` window jitter while `+S4` `pingpong` `p50`
latency drops `17.3%` (`16,818 -> 13,901 us`).

### Pure-BEAM `gen_tcp:send/2` loopback micro-control (`50,000 x 80 B`, 3-rep median)

| Workload | Metric | Parent | Candidate | Change | OTP 29.0.5 |
| --- | --- | ---: | ---: | ---: | ---: |
| `gen_tcp:send(Sock, <<80 B>>) @ +S2` | Total wall (`50,000` frames) | `153.04 s` | `23.98 s` | `-84.3%` (`6.38x`) | `0.0667 s` |
| `gen_tcp:send(Sock, <<80 B>>) @ +S2` | Per-send latency | `3,060.8 us` | `479.5 us` | `-84.3%` (`6.38x`) | `1.33 us` |

Loaded `gen_tcp.beam` routes `gen_tcp:send/2` through `prim_inet:send/3` and
`erts_internal:port_command/3` on the linked `tcp_inet` Port driver. On the
parent binary, `settle_original_home_port_command` advanced the 24-byte
`Mref` caller-tag ETF decoder one edge per scheduler turn, arming a `1 ms`
native-continuation retry sleep on each of three edges (`Start`, `Decode`, and
`Effect::Atom`), then spawned a Tokio continuation task even when `admit_classic`
had already written the full payload synchronously. Advancing caller-tag edges
in-memory and completing uncontended `tcp_inet` writes inline cuts `50,000 x 80 B`
loopback send time from `153.04 s` (`3.06 ms/send`) to `23.98 s` (`479.5 us/send`,
`6.38x` faster).

### Single-scheduler bulk subsystem and NIF controls (`+S1`, `REPEAT=5`, boot-subtracted)

| Row | Metric | Parent | Candidate | Change | OTP 29.0.5 | Candidate ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `socket_recv_binary @ +S1` | Instructions / Cycles | `3.331 B` / `1.014 B` | `3.316 B` / `1.008 B` | `-0.5%` / `-0.6%` | `3.814 B` / `1.354 B` | `0.87x` / `0.74x` |
| `socket_recv_list @ +S1` | Instructions / Cycles | `23.331 B` / `4.303 B` | `23.200 B` / `4.448 B` | `-0.6%` / `+3.4%` | `7.516 B` / `2.429 B` | `3.09x` / `1.83x` |
| `tls_record @ +S1` (`40 x 768 KiB`, passive) | Instructions / Cycles | `15.527 B` / `4.857 B` | `15.825 B` / `4.916 B` | `+1.9%` / `+1.2%` | `3.041 B` / `1.089 B` | `5.20x` / `4.52x` |
| `crypto_hash @ +S1` (`1 MiB x 1,200`) | Instructions / Cycles | `7.295 B` / `3.909 B` | `7.329 B` / `3.966 B` | `+0.5%` / `+1.5%` | `3.881 B` / `2.749 B` | `1.89x` / `1.44x` |
| `crypto_aead @ +S1` (`1 MiB x 1,500`, one-shot) | Instructions / Cycles | `5.656 B` / `2.099 B` | `5.654 B` / `2.137 B` | `-0.0%` / `+1.8%` | `2.208 B` / `0.788 B` | `2.56x` / `2.71x` |
| `jiffy_encode @ +S1` | Instructions / Cycles | `3.444 B` / `0.924 B` | `3.663 B` / `1.063 B` | `+6.4%` / `+15.0%` | `2.293 B` / `0.483 B` | `1.60x` / `2.20x` |
| `jiffy_decode @ +S1` | Instructions / Cycles | `6.497 B` / `1.345 B` | `6.465 B` / `1.371 B` | `-0.5%` / `+1.9%` | `3.285 B` / `0.789 B` | `1.97x` / `1.74x` |
| `zstd_rt @ +S1` | Instructions / Cycles | `5.195 B` / `2.420 B` | `5.197 B` / `2.413 B` | `+0.0%` / `-0.3%` | `7.257 B` / `1.707 B` | `0.72x` / `1.41x` |

### Remaining boundaries identified by focused probes

- `nif_perf:crypto_aead` calls stateless 7-argument `crypto:crypto_one_time_aead`
  on `1 MiB` buffers rather than stateful `AeadState` (`aead_cipher_nif/4`), and
  `subsys_tls` streams `40 x 768 KiB` bulk frames dominated by payload copying
  and Erlang `ssl` framing rather than per-record key schedule setup or small-frame
  `port_command` latency.
- Bytecode `persistent_term:get/1` (`~105 ns/lookup` across `4,000,000`
  immediate reads on both parent and candidate vs `~13 ns` on OTP) already uses
  the resident `ExecutionWord` candidate comparator; `lookup_root_checked`
  accelerates detached `PersistentRoot` / `OwnedTerm` callers (`PersistentMapStore`
  and `ResidentPersistentTermStoreVersion::lookup`).
- Each pure-BEAM `prim_inet:send/3` still executes `monitor(port, S)`,
  `term_to_binary(Mref, [local])`, `PortHome` command detachment, `{inet_reply, S, Status, Mref}`
  mailbox delivery, and `demonitor(Mref, [flush])`, accounting for the remaining
  `~480 us/send` (`23.98 s` for `50,000` frames vs `1.33 us` on OTP).
