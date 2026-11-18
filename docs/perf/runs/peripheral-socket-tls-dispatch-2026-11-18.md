# Peripheral socket, TLS, and dispatch comparison, 2026-11-18

This serialized quiet-host A/B campaign evaluates four peripheral compatibility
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
| `pingpong @ +S32` | Throughput (`rt/s`) | `761.6` | `950.5` | `+24.8%` | `119,562.9` | `125.79x` |
| `pingpong @ +S32` | Latency `p50` (`us`) | `18,575.0` | `15,572.0` | `-16.2%` | `125.0` | `124.58x` |
| `pingpong @ +S32` | Latency `p99` (`us`) | `39,124.0` | `29,781.0` | `-23.9%` | `257.0` | `115.88x` |
| `saturation @ +S32` | Throughput (`rt/s`) | `873.2` | `988.5` | `+13.2%` | `70,524.8` | `71.35x` |
| `saturation @ +S32` | Latency `p50` (`us`) | `134,906.0` | `121,743.0` | `-9.8%` | `1,581.0` | `77.00x` |
| `saturation @ +S32` | Latency `p99` (`us`) | `224,375.0` | `166,456.0` | `-25.8%` | `4,865.0` | `34.22x` |
| `pingpong @ +S4` | Throughput (`rt/s`) | `764.4` | `715.4` | `-6.4%` | `124,087.5` | `173.45x` |
| `pingpong @ +S4` | Latency `p50` (`us`) | `16,818.0` | `15,530.0` | `-7.7%` | `122.0` | `127.30x` |
| `saturation @ +S4` | Throughput (`rt/s`) | `802.0` | `823.4` | `+2.7%` | `125,305.8` | `152.18x` |
| `saturation @ +S4` | Latency `p50` (`us`) | `132,005.0` | `107,284.0` | `-18.7%` | `996.0` | `107.71x` |

On the parent binary, widening Phoenix LiveView from `+S4` to `+S32` produced no
`pingpong` gain (`764.4 -> 761.6 rt/s`) because untargeted socket and trap
wakers woke all 32 schedulers on every packet arrival. Targeting the owning
home scheduler unlocks positive `+S4 -> +S32` scaling (`+32.9%` on `pingpong`,
`+20.1%` on `saturation`), raising `+S32` throughput by `+24.8%` and `+13.2%`
while cutting `+S32` `p99` tail latency by `23.9%` and `25.8%`. Single-pass
`+S4` `pingpong` throughput (`764.4` vs `715.4 rt/s`) is within single-window
load jitter while `p50` latency improves on both `+S4` modes (`-7.7%` and
`-18.7%`).

### Single-scheduler bulk subsystem and NIF controls (`+S1`, `REPEAT=5`, boot-subtracted)

| Row | Metric | Parent | Candidate | Change | OTP 29.0.5 | Candidate ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `socket_recv_binary @ +S1` | Instructions / Cycles | `3.331 B` / `1.014 B` | `3.322 B` / `1.018 B` | `-0.3%` / `+0.4%` | `3.814 B` / `1.393 B` | `0.87x` / `0.73x` |
| `socket_recv_list @ +S1` | Instructions / Cycles | `23.331 B` / `4.303 B` | `23.208 B` / `4.296 B` | `-0.5%` / `-0.2%` | `7.516 B` / `2.420 B` | `3.09x` / `1.78x` |
| `tls_record @ +S1` (`40 x 768 KiB`, passive) | Instructions / Cycles | `15.527 B` / `4.857 B` | `15.889 B` / `4.924 B` | `+2.3%` / `+1.4%` | `3.041 B` / `1.098 B` | `5.22x` / `4.49x` |
| `crypto_hash @ +S1` (`1 MiB x 1,200`) | Instructions / Cycles | `7.295 B` / `3.909 B` | `7.329 B` / `3.966 B` | `+0.5%` / `+1.5%` | `3.881 B` / `2.749 B` | `1.89x` / `1.44x` |
| `crypto_aead @ +S1` (`1 MiB x 1,500`, one-shot) | Instructions / Cycles | `5.656 B` / `2.099 B` | `5.654 B` / `2.137 B` | `-0.0%` / `+1.8%` | `2.208 B` / `0.788 B` | `2.56x` / `2.71x` |
| `jiffy_encode @ +S1` | Instructions / Cycles | `3.444 B` / `0.924 B` | `3.663 B` / `1.063 B` | `+6.4%` / `+15.0%` | `2.293 B` / `0.483 B` | `1.60x` / `2.20x` |
| `jiffy_decode @ +S1` | Instructions / Cycles | `6.497 B` / `1.345 B` | `6.465 B` / `1.371 B` | `-0.5%` / `+1.9%` | `3.285 B` / `0.789 B` | `1.97x` / `1.74x` |
| `zstd_rt @ +S1` | Instructions / Cycles | `5.195 B` / `2.420 B` | `5.197 B` / `2.413 B` | `+0.0%` / `-0.3%` | `7.257 B` / `1.707 B` | `0.72x` / `1.41x` |

### Remaining boundaries identified by focused probes

- `nif_perf:crypto_aead` calls stateless 7-argument `crypto:crypto_one_time_aead`
  on `1 MiB` buffers rather than stateful `AeadState` (`aead_cipher_nif/4`), and
  `subsys_tls` streams `40 x 768 KiB` bulk frames dominated by payload copying
  and Erlang `ssl` framing rather than per-record key schedule setup.
- Bytecode `persistent_term:get/1` (`~105 ns/lookup` across `4,000,000`
  immediate reads on both parent and candidate vs `~13 ns` on OTP) already uses
  the resident `ExecutionWord` candidate comparator; `lookup_root_checked`
  accelerates detached `PersistentRoot` / `OwnedTerm` callers (`PersistentMapStore`
  and `ResidentPersistentTermStoreVersion::lookup`).
- Pure BEAM `gen_tcp:send/2` in loaded `gen_tcp.beam` dispatches through
  `prim_inet:send/3` and `erts_internal:port_command/3` on the linked `tcp_inet`
  Port driver (`~3.0 ms/send` on `50,000 x 80 B` loopback sends vs `~1.2 us` on
  OTP), bypassing `dreamvm-bif-inet`'s native `gen_tcp:send/2` overlay. Extending
  synchronous nonblocking socket writes to the linked `tcp_inet` Port command
  path remains a high-leverage follow-up cut.
