# Inside-out optimization map (`Pass 0` through `Pass 3`, `Ring 0` through `Ring 5`)

This map coordinates performance engineering across the unified
`dreamvm-core-*` runtime. With all 20 legacy C1/C3 runtime crates and
`dreamvm-boot-image` deleted, optimization proceeds strictly inside-out from
`Ring 0` (`dreamvm-core-word` and `dreamvm-core-heap`) to `Ring 5`
(`#[rustler::nif]` and full-stack Elixir/Phoenix applications), advancing each
ring up a four-pass maturity ladder (`Pass 0` through `Pass 3`).

Current figures in this map come from the serialized quiet-host
[post-Wave-6 inside-out runtime qualification](runs/post-wave6-inside-out-qualification-2026-11-22.md),
compared against the
[Wave 5 `dreamvm-core` qualification](runs/wave5-core-qualification-2026-11-19.md),
the [historical pre-C1/C3 baseline](runs/pre-c1-c3-baseline-summary.md), and
`mise.toml`-pinned OTP 29.0.5. Post-cutover ERTS-mirroring regressions (`60`-bit
`TAG_SMALL` clamps, `otp_atoms.rs`, `OtpExtent`, `PaidWork`, `pdict_words`,
`term_to_binary_units`, `stops_before_bif_body`, `ets_tree`'s C AVL static
stack, and `16`-way transcoding map tries) are deleted, and the initial `P1`
through `P12` safe-Rust cuts are integrated on the single runtime authority.
Overall standing lives in [performance status](status.md), and tournament rules
live in [performance stewardship](../stewardship/performance.md).

## Why optimize inside-out

Inner-ring representations and instruction counts multiply across every outer
subsystem:

- Shrinking initial `RegionOwner` young/stack reservations or specializing
  minor-GC Cheney copying in `Ring 0` directly lowers `Ring 3` process-spawn
  memory, `Ring 4` list-mode socket construction, and `Ring 5` Phoenix channel
  residency.
- Keeping 32-way bitmap `HAMT` lookups and `BsMatch` cursors inline over
  `RegionOwner` slices in `Ring 1` directly accelerates Elixir struct/map
  dispatch and frame parsing across `Ring 2` compiled modules and `Ring 5`
  LiveView sockets.
- Lowering non-tail calls and hot BIFs natively in `Ring 2` (`dreamvm-core-jit`)
  reduces per-turn instruction counts before `Ring 3` tunes scheduler handoffs.

Optimizing outer rings before inner rings settle either masks inner-ring waste
behind ad-hoc caches or invalidates outer-ring tuning the moment inner costs
drop.

## Maturity ladder (`Pass 0` through `Pass 3`)

Every workload and subsystem advances monotonically through four passes:

| Pass | Name | Entry requirement | Exit criterion |
| --- | --- | --- | --- |
| `Pass 0` | Functional and behavioral parity | Runs solely on the `dreamvm-core-*` authority with zero legacy runtime dependencies | `0` behavioral mismatches against pinned OTP 29.0.5, `0` silent skips, and `0` application errors under load |
| `Pass 1` | Algorithmic and allocation elimination | `Pass 0` green with paired `N_hi - N_lo` instruction and `gdb` heap-allocation census | Zero `O(N^2)` scans, zero unintended per-turn/per-hop heap allocations, and bounded container growth |
| `Pass 2` | Cache-line, register-ABI, and intrinsic specialization | `Pass 1` green with `perf` cycle/instruction attribution and ELF `.text`/stack-frame inspection | Hot structs cache-line aligned, scalar register ABI (`(rax, rdx)`, zero `sret` spills), and hot BIF/JIT fast paths inlined without compatibility-shim indirection |
| `Pass 3` | Quiet-host sub-`1.5x` OTP qualification | `Pass 2` green on ordinary `--release` builds with no diagnostic flags or profile overrides | Meets or beats both the historical pre-C1/C3 metric and the `<= 1.5x` pinned-OTP compute/throughput bar (`<= 2.0x` for stateful/codec NIFs) on a serialized quiet host |

## Ring summary and current standing

| Ring | Owning crates | Scope | Current standing | Rows already at `Pass 3` | Highest-priority open rows |
| --- | --- | --- | --- | --- | --- |
| `Ring 0` | `dreamvm-core-word`, `dreamvm-core-heap` | `RawWord`, `RegionOwner` young/old GC, `BigInt`, `Float`, idle process residency | `Pass 2` -> `Pass 3` | `tailchain` (`0.87x` wall, `0.99x` ins, `0.78x` cyc), `1,000` idle workers (`2.100 KiB` PSS/proc, `0.66x` OTP) | `sieve` (`11.88x` wall), `factorial(50K)` (`1.62x` wall), `100K` idle PSS (`5.629 KiB` vs `2.595 KiB` OTP) |
| `Ring 1` | `dreamvm-core-heap`, `dreamvm-ets`, `dreamvm-bif-{erlang,lists,maps}` | `FlatMap`, `HAMT`, `ETS`, bit-syntax matching, byte-list builders, `phash2` | `Pass 2` | 37-probe op-cost geomean `667.4` ins/iter (`HAMT` probes `814` to `1,976` ins/op, `29.4x` to `50.9x` below Wave 5) | `binary_parse` (`4.23x` ins, `3.52x` cyc), `socket_recv_list` (`1.93x` ins, `1.61x` cyc), `ets_rw` (`4.28x` ins), `ehash` (`3.98x` ins) |
| `Ring 2` | `dreamvm-core-code`, `dreamvm-core-jit`, `dreamvm-core-bif` | `.beam` loader, whole-module + per-function Cranelift JIT, OSR, `CoreBifRegistration` | `Pass 2` | Full OTP `init` boot task-clock (`119.85 ms` vs `135.56 ms` OTP = `0.88x`), `.text` `23.29 MiB` (`-69.4%` vs Wave 5) | `fib` (`2.72x` ins, `2.33x` wall), `mutual` (`3.44x` ins, `3.74x` wall), `callext` (`4.58x` ins, `2.07x` wall), `callext_bif` (`3.47x` ins, `2.67x` wall), `lists_reverse` (`3.91x` ins) |
| `Ring 3` | `dreamvm-core-actor`, `dreamvm-core-exec` | Actor table, mailbox MPSC, timers, `SharedColdResourceTable`, `counters`, multi-scheduler wakeups | `Pass 2` -> `Pass 3` | `ring` (`1.26x` compute wall, `110.51 ms` raw vs `137.57 ms` OTP, `2.07x` ins), flat `+S1..+S4` daemon scaling (`3.50x` `pingpong`, `3.45x` `mixed`) | `gen_server` (`3.60x` ins, `2.93x` compute wall), `timer_churn` (`1.95x` ins, `1.72x` cyc), `counters_add` (`3.58x` to `3.60x` ins) |
| `Ring 4` | `dreamvm-bif-{inet,file,crypto,zstd,jiffy}`, `dreamvm-etf`, `dreamvm-distribution` | `prim_socket`, TLS records, codecs, ETF wire, Erlang distribution, burst socket delivery | `Pass 2` -> `Pass 3` | `socket_recv_binary` (`1.02x` ins, `0.84x` cyc), `zlib_codec` (`1.43x` ins), `crypto_hash` (`1.28x` cyc), `jiffy_encode` (`1.56x` ins), `jiffy_decode` (`1.16x` ins), `zstd_rt` (`0.57x` ins), small RPC (`1.21x`) and `256 KiB` fragmented RPC (`1.49x`), LiveView `fanout` (`0.77x`/`1.04x`/`0.78x` at `+S1`/`+S4`/`+S32`, `0` errors) | `crypto_aead` (`2.85x` ins, `2.94x` cyc), `tls_record` (`1.67x` ins, `1.63x` cyc), `etf_roundtrip` (`1.69x` ins), `json_rt` OTP `json` (`9.92x` ins, `9.24x` wall) |
| `Ring 5` | `dreamvm-rustler-shim`, `dreamvm-host-runtime`, `dreamvm-liveview`, `dreamvm-native` | Unchanged-source `#[rustler::nif]`, native `ServiceHomeObj` supervision, full-stack Phoenix LiveView | `Pass 2` | `+S1`/`+S4`/`+S32` LiveView `fanout` (`0` errors, `<= 1.04x` OTP throughput), `4.21x` `+S1 -> +S32` `pingpong` scaling | Phoenix `+S4` `pingpong` (`19,032.5 rt/s`, `7.47x` OTP), `+S32` `pingpong` (`29,395.7 rt/s`, `7.40x` OTP), `+S32` `saturation` (`26,098.8 rt/s`, `5.71x` OTP) |

## Detailed per-ring standing and next optimization levers

### `Ring 0`: Word, `RegionOwner` heap, `BigInt`, and process density

| Metric / workload | Pre-C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| `1,000` idle workers PSS/proc | `7.700 KiB` | `34.260 KiB` | `2.100 KiB` (`2.096 KiB` anon) | `3.192 KiB` | `0.66x` | `Pass 3` | Retain lazy `8`-slot shard sizing and lazy `spare_young` / `MailboxQueue` |
| `10,000` idle workers PSS/proc | `5.000 KiB` | `9.500 KiB` | `6.033 KiB` (`6.033 KiB` anon) | `2.809 KiB` | `2.15x` | `Pass 2` | Trim `ActorColdExec` and cold link/monitor headers for parked processes |
| `100,000` idle workers PSS/proc | n/a (`4.331 KiB` C1/C3) | `7.053 KiB` | `5.629 KiB` (`5.629 KiB` anon) | `2.595 KiB` | `2.17x` | `Pass 2` | Pack `Actor` cold execution state (`<= 256 B` when idle) and `PidSlot` directory entries toward `<= 3.0 KiB` |
| `factorial(50,000)` compute wall | `1,211.85 ms` (`1.97x`) | `2,923.09 ms` | `812.26 ms` | `501.46 ms` | `1.62x` | `Pass 2` | Reuse thread-local Karatsuba scratch buffers and tune schoolbook-to-Karatsuba limb threshold to cross `<= 1.5x` |
| `sieve(16,000)` compute wall | `163.14 ms` (`14.92x`) | `149.48 ms` | `127.11 ms` | `10.70 ms` | `11.88x` | `Pass 2` | Specialize `TAG_CONS` spine Cheney evacuation in `RegionOwner::collect_minor` and reduce minor-GC frequency on ephemeral cons streams |
| `gc_churn` (`64`-tuple list + `512` live) | n/a | `3.420 B` ins (`3,019.7 ns/op`) | `0.258 B` ins (`134.9 ns/op`) | `0.018 B` ins (`16.6 ns/op`) | `8.11x` wall (`22.4x` vs W5) | `Pass 2` | Combine cons/tuple contiguous span copying with `sieve` minor-GC specialization |

### `Ring 1`: `HAMT`, `ETS`, bit-syntax, and byte-list builders

| Metric / workload | Pre-C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| `get_hamt_res` / `absent_hamt_res` probes | n/a (`6,038` / `3,478` C1/C3) | `41,689` / `48,282` ins/op | `1,120` / `1,302` ins/op | n/a | `37.2x` / `37.1x` below W5 | `Pass 3` | Inline single-key `HDR_HAMT_NODE` `popcnt` lookup in Cranelift `BGetMapElements` |
| `maps_rw` (`64`-key `get` + `:=`) | n/a | `2.210 B` ins (`206.6 ns/op`) | `2.242 B` ins (`158.6 ns/op`) | `0.848 B` ins (`60.4 ns/op`) | `2.64x` ins / `2.63x` wall | `Pass 2` | Specialize in-place `Young`-owned `HDR_HAMT_NODE` mutation within the same turn |
| `ets_rw` (`lookup` + `insert`, `500K`) | n/a | `3.464 B` ins (`404.0 ns/op`) | `2.055 B` ins (`163.9 ns/op`) | `0.481 B` ins (`32.5 ns/op`) | `4.28x` ins / `5.05x` wall | `Pass 2` | Add direct `CoreBifRegistration` entrypoints for `ets:lookup/2` and `ets:insert/2` on `set` tables without `BifArgs` boxing |
| `binary_parse` (`+S1`) | `47.174 B` (`17.27x`) | `71.105 B` (`26.49x`) | `11.361 B` ins | `2.684 B` ins | `4.23x` ins / `3.52x` cyc | `Pass 2` | Fuse consecutive `BsGetInteger2` / `BsGetBinary2` bit-offset bounds checks per basic block and keep match-context `bit_offset` in a Cranelift SSA register |
| `socket_recv_list` (`+S1`) | `362.725 B` (`48.25x`) | `106.235 B` (`14.13x`) | `14.498 B` ins | `7.516 B` ins | `1.93x` ins / `1.61x` cyc | `Pass 2` | Construct passive-recv byte lists directly into the caller's `RegionOwner::young` without intermediate `DetachedTerm` slab staging when synchronous |
| `ehash` (`erlang:phash2/2`, `1M`) | n/a | `5.823 B` ins (`258.1 ns/op`) | `6.252 B` ins (`276.7 ns/op`) | `1.571 B` ins (`50.3 ns/op`) | `3.98x` ins / `5.50x` wall | `Pass 2` | Inline immediate/2-tuple `erlang:phash2/1,2` fast paths in `dreamvm-core-jit` |

### `Ring 2`: `dreamvm-core-code` and `dreamvm-core-jit` codegen and call ABI

| Metric / workload | Pre-C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| `fib(37)` / `fib(35)` | `3.531 B` (`1.24x`) / `0.97x` wall | `8.391 B` ins / `104.85 ms` | `7.729 B` ins / `117.27 ms` | `2.839 B` ins / `50.31 ms` | `2.72x` ins / `1.84x` cyc / `2.33x` wall | `Pass 2` | Emit direct x86-64 `call` / `ret` across intra-module recursive calls with `X[0..3]` in registers instead of `BReturn` dispatch switches |
| `mutual(40)` / `mutual(32)` | `15.693 B` (`1.31x`) / `1.18x` wall | `39.799 B` ins / `47.47 ms` | `41.280 B` ins / `45.10 ms` | `12.009 B` ins / `12.06 ms` | `3.44x` ins / `2.73x` cyc / `3.74x` wall | `Pass 2` | Share the same native near-call ABI across mutually recursive functions |
| `callext` (`100M` / `5M`) | `16.980 B` (`2.60x`) / `1.36x` wall | `26.824 B` ins / `47.19 ms` | `29.873 B` ins / `60.92 ms` | `6.522 B` ins / `29.43 ms` | `4.58x` ins / `1.83x` cyc / `2.07x` wall | `Pass 2` | Jump directly through `ExportIC.rx_entry_ptr` from JIT code when `code_epoch` matches instead of returning `RAW_KIND_MODULE_SWITCH` to Rust |
| `callext_bif` (`200M` / `5M`) | `19.419 B` (`0.68x`) / `0.40x` wall | `84.884 B` ins / `76.46 ms` | `96.864 B` ins / `88.86 ms` | `27.949 B` ins / `33.31 ms` | `3.47x` ins / `2.47x` cyc / `2.67x` wall | `Pass 2` | Lower `erlang:++/2` (`BAppend`) directly as a dedicated JIT helper over `(ActorHot, X0, X1)` without `BifIC` wrapper setup |
| `lists_reverse` (`256`-elem, `200K`) | n/a | `7.222 B` ins (`1,352.9 ns/op`) | `3.489 B` ins (`1,023.7 ns/op`) | `0.892 B` ins (`315.0 ns/op`) | `3.91x` ins / `3.25x` wall | `Pass 2` | Specialize `lists:reverse/2` as a direct `CoreBifRegistration` writing `2 * N` words into `RegionOwner::young` |

#### Module and per-function admission architecture

`dreamvm-core-jit` splits native compilation across two granularities so small
tightly coupled modules keep zero-frame intra-module SSA jumps while large OTP
and Elixir modules compile without quadratic register-allocation cliffs:

1. **Whole-module units (`<= 512` instructions, `JIT_WHOLE_MODULE_INSN_LIMIT`):**
   lowered into one Cranelift function with a `br_table` entry switch so local
   tail calls (`BCallOnly`) and mutual recursion stay inside a single SSA
   register-allocation domain.
2. **Per-function units (`<= 8,192` instructions per function,
   `JIT_FUNC_INSN_LIMIT`, in modules of any total size):** each function owns a
   lock-free `FuncJitSlot` (`state`, `hotness`, `rx_entry_ptr`). Function
   entries add `JIT_FUNC_ENTRY_WEIGHT` (`8`) and backward loop branches add `1`
   toward `JIT_FUNC_WARMUP_HOTNESS` (`256`). Once warm, the interpreter claims
   compilation on the background `dream-jit` thread and supports mid-turn
   backward-jump OSR as soon as `rx_entry_ptr` is published. This admits `lists`
   (`6,648` insns), `string` (`7,324`), `Elixir.String.Unicode` (`7,620`),
   `erl_eval` (`8,121`), `Elixir.Enum` (`9,318`), `Elixir.Jason.*`, and hot
   functions inside `unicode_util` (`21,668`) without compiling cold sibling
   functions.
3. **Boot suppression and small-unit-first LIFO scheduling:**
   `CodeServer::boot_in_progress` suppresses tier-up claims while one-shot
   `init:boot/1` runs (cleared via `dreamvm_internal:boot_started/0`), and
   `BackgroundCompiles` pops small units (`<= 256` instructions) LIFO ahead of
   large background functions so post-boot hot loops enter native code within a
   few milliseconds.

Historical whole-module compile cost by module size (`instructions:u`, compile
run minus load-only run), illustrating why whole-module compilation is capped
while per-function compilation handles larger modules:

| Module | Instructions | Whole-module compile `instructions:u` | Per instruction | Wall |
| --- | ---: | ---: | ---: | ---: |
| `Elixir.BadBooleanError` | 100 | 0.113 B | 1.13 M | 9 ms |
| `pg` | 1,001 | 1.266 B | 1.26 M | 114 ms |
| `elixir_module` | 1,995 | 2.677 B | 1.34 M | 282 ms |
| `shell_docs` | 2,993 | 4.096 B | 1.37 M | 462 ms |
| `erl_pp` | 4,997 | 6.954 B | 1.39 M | 685 ms |
| `erl_scan` | 6,462 | 10.156 B | 1.57 M | 1,041 ms |
| `beam_ssa_type` | 7,947 | 13.205 B | 1.66 M | 1,195 ms |
| `beam_ssa_codegen` | 9,421 | 19.847 B | 2.11 M | 1,541 ms |
| `beam_ssa_opt` | 11,087 | 25.260 B | 2.28 M | 2,060 ms |
| `xmerl_sax_parser_utf16be` | 13,621 | 46.863 B | 3.44 M | 3,564 ms |
| `erl_lint` | 17,364 | 52.179 B | 3.00 M | 4,056 ms |
| `unicode_util` | 21,668 | 232.467 B | 10.73 M | 13,199 ms |

Replay: `crates/dreamvm-core-jit/tests/compile_size_curve.rs` (ignored)
documents the curve harness.

### `Ring 3`: `dreamvm-core-actor` and `dreamvm-core-exec` scheduler, MPSC, and atomics

| Metric / workload | Pre-C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| `ring` (`1,000 x 50K` / `750K`) | `63.13 ms` (`4.31x`) / `10.729 B` ins | `30.21 ms` / `5.388 B` ins | `21.22 ms` / `4.317 B` ins | `16.83 ms` / `2.085 B` ins | `1.26x` wall / `2.07x` ins / `1.60x` cyc | `Pass 3` | Inline `BSend` local same-shard immediate/small-tuple delivery in JIT helper |
| `gen_server` (`300K` / `10K`) | `41.192 B` (`12.67x`) / `159.51 ms` | `17.903 B` ins / `152.34 ms` | `11.620 B` ins / `31.85 ms` | `3.226 B` ins / `10.86 ms` | `3.60x` ins / `2.89x` cyc / `2.93x` wall | `Pass 2` | Inline `[alias]` `monitor/2` and `demonitor([flush])` fast paths without cold-table locking when uncontested |
| `timer_churn` (`200,000`) | `4.518 B` (`3.20x`) | `3.456 B` (`2.52x`) | `2.668 B` ins | `1.368 B` ins | `1.95x` ins / `1.72x` cyc | `Pass 2` | Replace per-shard timer map/heap cancellation with indexed slot handles |
| `counters_add` (`+S1` / `+S4`) | `4.25x` / `4.22x` ins | `8.334 B` / `8.535 B` ins | `10.366 B` / `10.330 B` ins | `2.883 B` / `2.884 B` ins | `3.60x` / `3.58x` ins, `2.67x` / `2.88x` cyc | `Pass 2` | Emit inline Cranelift helper for `counters:add/3` on cached `ColdHandle` refs |
| Daemon `pingpong` (`400K`, `+S1` -> `+S4`) | `61.065 B` -> `61.592 B` | `23.817 B` -> `86.018 B` | `15.479 B` -> `15.489 B` | `4.406 B` -> `4.421 B` | `3.51x` -> `3.50x` ins (`2.82x` cyc) | `Pass 2` | Combine `Ring 2` direct `ExportIC` jumps with inline local-shard message enqueue |
| Daemon `mixed` (`+S1` -> `+S4`) | `64.965 B` -> `65.466 B` | `28.881 B` -> `71.222 B` | `21.657 B` -> `21.485 B` | `6.266 B` -> `6.224 B` | `3.46x` -> `3.45x` ins (`2.66x` cyc) | `Pass 2` | Same `Ring 2` + `Ring 3` call and enqueue fast path |

### `Ring 4`: Socket/TLS, fragmented distribution, and codecs

| Metric / workload | Pre-C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| LiveView `fanout` (`+S1` / `+S4` / `+S32`) | n/a | `7,132.5` / `42.6 deliv/s` (`7` / `2` errs) | `12,505.0` / `9,964.9` / `13,061.3 deliv/s` (`0` errs) | `9,613.3` / `10,320.9` / `10,160.4 deliv/s` | `0.77x` / `1.04x` / `0.78x` | `Pass 3` | Lower `p50` broadcast tail latency via `Ring 2` Elixir `Phoenix.PubSub` / `LiveView` native call lowering |
| Large fragmented RPC (`256 KiB`, `1,000` rts) | `12,766.35 msg/s` (`2.01x`) | `7,756.54 msg/s` (`3.51x`) | `18,183.46 msg/s` (`4.77 GB/s`) | `27,091.46 msg/s` | `1.49x` | `Pass 3` | Retain pre-sized `DFLAG_FRAGMENTS` reassembly and vectored socket writes |
| Small RPC (`8 B`, `10,000` rts) | `44,294.86 msg/s` (`1.56x`) | `48,260.69 msg/s` (`1.46x`) | `58,536.51 msg/s` (`15 us` `p50`) | `70,799.97 msg/s` (`14 us` `p50`) | `1.21x` | `Pass 3` | Retain direct `TurnRead` wire encoding |
| `tls_record` (`+S1`) | `1.661 B` (`0.55x`) | `6.998 B` (`2.30x`) | `5.076 B` ins | `3.041 B` ins | `1.67x` ins / `1.63x` cyc | `Pass 2` | Allocate output `RefcBin` once and seal/open TLS records in place without temporary `Vec<u8>` copy |
| `crypto_aead` (`1 MiB`, `+S1`) | `1.12x` | `5.054 B` (`2.29x`) | `6.292 B` ins | `2.207 B` ins | `2.85x` ins / `2.94x` cyc | `Pass 2` | Thread-local 1-entry `(alg, key_bytes) -> LessSafeKey` cache + uninitialized/in-place `RefcBin` destination buffer |
| `etf_roundtrip` (`+S1`) | `12.790 B` (`4.69x`) | `5.020 B` (`1.84x`) | `4.626 B` ins | `2.729 B` ins | `1.69x` ins / `2.25x` cyc | `Pass 2` | Specialize `TAG_TUPLE` / `TAG_SMALL` / `HDR_HEAP_BIN` tight loop in `etf_wire` |
| `jiffy_decode` / `jiffy_encode` (`+S1`) | `4.09x` / `1.30x` | `1.58x` / `1.45x` | `3.796 B` / `3.586 B` ins | `3.286 B` / `2.294 B` ins | `1.16x` / `1.56x` ins | `Pass 3` | Within `<= 2.0x` NIF budget on both instructions and cycles (`1.23x` / `1.95x`) |

### `Ring 5`: `#[rustler::nif]` shim and full-stack Phoenix LiveView

| Metric / workload | C1/C3 | Wave 5 | Post-Wave-6 | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | ---: | :---: | --- |
| Phoenix LiveView `pingpong` (`+S1`) | `340.9 rt/s` | `3,931.6 rt/s` | `6,988.8 rt/s` (`p50 = 2.05 ms`) | `48,474.9 rt/s` (`p50 = 0.32 ms`) | `6.94x` | `Pass 2` | Driven by `Ring 2` direct `ExportIC` / intra-module native calls across `Bandit`/`ThousandIsland`, `Phoenix.Socket`, and `Jason` |
| Phoenix LiveView `pingpong` (`+S4`) | `765.9 rt/s` | `8,164.5 rt/s` | `19,032.5 rt/s` (`p50 = 0.86 ms`) | `142,188.2 rt/s` (`p50 = 0.11 ms`) | `7.47x` | `Pass 2` | Same `Ring 2` native call ABI plus `Ring 1` fused `BsMatch` WebSocket frame decoding |
| Phoenix LiveView `pingpong` (`+S32`) | `987.5 rt/s` | `7,759.7 rt/s` | `29,395.7 rt/s` (`p50 = 0.51 ms`) | `217,420.7 rt/s` (`p50 = 0.07 ms`) | `7.40x` | `Pass 2` | Monotonic `4.21x` `+S1 -> +S32` scaling established; next gain comes from per-request CPU instruction reduction |
| Phoenix LiveView `saturation` (`+S32`, `p8`) | `934.9 rt/s` | `10,572.4 rt/s` | `26,098.8 rt/s` (`p50 = 3.35 ms`) | `149,057.3 rt/s` (`p50 = 0.75 ms`) | `5.71x` | `Pass 2` | Compounds `Ring 2` cross-module native call jumps, `Ring 3` inline monitor/alias hops, and `Ring 4` in-place TLS record buffers |

## Shipped `P1` through `P12` cuts and next continuation queue

The initial twelve traced root causes from Wave 5 (`P1` 32-way `HAMT` and
single-sort `FlatMap`, `P2` persistent dirty-NIF pools and stack-inline
`serde_impl`, `P3` `[RawWord; 16]` `InlineWords`, local signal fold, sharded BIF
timers, and Shard-0 doorbell fix, `P4` per-function JIT, OSR, inline `i61`
div/shift, guard BIFs, and `MapKeyIC`, `P5` lazy `spare_young`/`MailboxQueue`/
`ic_table` and `8`-slot shards, `P6` inline `HDR_SUB_BIN`/`HDR_MATCH_CTX`/
`preserve_pos` `BsMatch` and `memchr::memmem`, `P7` generational nursery
headroom and `young_stack_watermark`, `P8` worker `ACTIVE_CORE_ETS` TLS and flat
`DetachedRow` copies, `P9` linear two-pass `DetachedTerm` slab copier and
streaming checksums, `P10` in-place scalar and Karatsuba `BigInt` multiply,
`P11` `Arc<OwnedFd>` socket reactor, TLS `64 KiB` recv scratch, and `writev`,
and `P12` pinned `y_top`, scoped `BReturn` switches, and pre-sized `256 KiB`
distribution fragment reassembly) are integrated and qualified in
[post-wave6-inside-out-qualification-2026-11-22.md](runs/post-wave6-inside-out-qualification-2026-11-22.md).

Next continuation priorities (`N1` through `N6`) to close the remaining `Pass 3`
rows:

1. **`N1` (`Ring 2` native-to-native call ABI):** emit direct native calls
   across intra-module functions and `ExportIC`-cached cross-module targets so
   `fib`, `mutual`, `callext`, `json_rt`, and Elixir/Phoenix call chains stop
   unwinding to Rust `StepOutcome` / `RAW_KIND_MODULE_SWITCH` trampolines on
   every non-tail call.
2. **`N2` (`Ring 0` `sieve` cons-spine minor GC and `factorial` scratch):**
   specialize `TAG_CONS` spine evacuation in `RegionOwner::collect_minor` and
   reuse thread-local Karatsuba scratch buffers (`factorial` `1.62x -> <= 1.5x`).
3. **`N3` (`Ring 0` `100K` idle actor compaction):** split rarely used cold
   fields out of `ActorColdExec` so `100,000`-worker residency drops from
   `5.629 KiB` to `<= 3.0 KiB` PSS/proc.
4. **`N4` (`Ring 1` fused `BsMatch` SSA cursor and direct `ETS` BIFs):** keep
   `bit_offset` in a Cranelift SSA value across consecutive `BsGet*` segments
   (`binary_parse` `4.23x -> <= 1.5x`) and bypass `BifArgs` staging on
   `ets:lookup/2` and `ets:insert/2`.
5. **`N5` (`Ring 3` inline `ActorHot` monitor/alias and JIT `counters:add/3`):**
   close `gen_server` (`2.93x -> <= 1.5x` wall) and `counters_add` (`3.58x ->
   <= 1.5x` ins).
6. **`N6` (`Ring 4` in-place `RefcBin` AEAD/TLS output and key-schedule cache):**
   close `crypto_aead` (`2.85x -> <= 1.5x`) and `tls_record` (`1.67x -> <= 1.5x`).

## Measurement and tournament discipline

Every optimization batch on this map follows [performance stewardship](../stewardship/performance.md):

1. **One ring, one named lever per batch:** change one concrete data structure,
   codegen rule, or fast path with a stated hypothesis and stop condition.
2. **Deletion-first binary and hot-path hygiene:** keep inner layers free of
   shadow ERTS counters, double-walks, or compatibility wrappers; delete what a
   cut replaces in the same change.
3. **Quiet-host serialized replay:** verify zero competing compiler, test, or
   BEAM processes (`pgrep -ax 'cargo|rustc|cargo-nextest|nextest|beam.smp'`),
   build ordinary `--release` artifacts into `TARGET_DIR`, and run only the
   affected ring's benchmark script during iteration, reserving the full
   10-suite campaign for ring milestones:

```bash
cargo build --release -p dreamvm-cli --bins --example dist_storm
cargo build --release -p dreamvm-acceptance --bin ws-load-client

DREAM_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-throughput.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-counters.sh
python3 scripts/perf-process-density.py \
  --dream-bin "$TARGET_DIR/release/dreamvm" --counts 1000,10000,100000
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-subsystems.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-nif.sh
DREAM_CLI_BIN="$TARGET_DIR/release/dreamvm" bash scripts/perf-daemon.sh
DREAM_BIN="$TARGET_DIR/release/dreamvm" \
  STORM_BIN="$TARGET_DIR/release/examples/dist_storm" \
  bash scripts/perf-dist-throughput.sh
```
