# Inside-out optimization map (`Pass 0` through `Pass 3`, `Ring 0` through `Ring 5`)

This map coordinates post-cutover performance engineering across the unified
`dreamvm-core-*` runtime. Once the single runtime authority replaces the
retiring interpreter, scheduler, heap, and BIF stacks, optimization proceeds
strictly inside-out from `Ring 0` (`dreamvm-core-word` and `dreamvm-core-heap`)
to `Ring 5` (`#[rustler::nif]` and full-stack Elixir/Phoenix applications),
advancing each ring up a four-pass maturity ladder (`Pass 0` through `Pass 3`).

Baseline numbers in this map come from the serialized quiet-host
[Wave 5 `dreamvm-core` runtime qualification](runs/wave5-core-qualification-2026-11-19.md)
against the [historical pre-C1/C3 baseline](runs/pre-c1-c3-baseline-summary.md)
and `mise.toml`-pinned OTP 29.0.5. Wave 6 has now deleted all 20 legacy C1/C3
runtime crates; however, the closing parity sweep on `integration/core-vm` also
introduced several ERTS-mirroring regressions over Wave 5 (`60`-bit
`small_result_out_of_range` clamping on `tailchain` to `5.392 B` ins, a
`2,048`-instruction production JIT tier-up cap excluding `lists`, `erl_eval`,
`Elixir.Enum`, and `Jason`, `PaidWork` and `term_to_binary_units` double-walks
on `etf_roundtrip` to `8.872 B` ins, tail-call `with_synced_env` fallback and
deleted direct `counters:add/3` registration on `counters_add` to `13.23 B` /
`14.60 B` ins, `OtpExtent` shadow heap counters, `ColdCustodyTable` SipHash
`HashMap` lookups, 16-way `otp_hash.rs` map tries, `ets_tree` C AVL static
stacks, and unseeded `{inet_backend, socket}` routing `gen_tcp` to an `O(N)`
`poll(2)` thread). Each ring pass below unwinds its ERTS-mirroring regressions
and normalizes its over-pinned probe tests in the same batch as its `P1` through
`P12` optimizations. Overall status lives in
[performance status](status.md), and tournament rules live in
[performance stewardship](../stewardship/performance.md).

## Why optimize inside-out

Inner-ring representations and instruction counts multiply across every outer
subsystem:

- Shrinking initial `RegionOwner` young/stack reservations or inlining `Young`
  cons allocation in `Ring 0` directly lowers `Ring 3` process-spawn memory,
  `Ring 4` list-mode socket construction, and `Ring 5` Phoenix channel `VmHWM`.
- Eliminating `TurnRead` and `CompatNativeCall` re-entry on `HAMT` lookups in
  `Ring 1` directly accelerates Elixir struct/map dispatch across `Ring 2`
  compiled modules and `Ring 5` LiveView socket assigns.
- Specializing immediate fixnum guards and list intrinsics in `Ring 2`
  (`dreamvm-core-jit`) reduces per-turn instruction counts before `Ring 3`
  tunes cross-shard MPSC wakeups and spin budgets.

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

| Ring | Owning crates | Scope | Wave 5 standing | Rows already at `Pass 3` | Highest-priority open rows |
| --- | --- | --- | --- | --- | --- |
| `Ring 0` | `dreamvm-core-word`, `dreamvm-core-heap` | `RawWord`, `RegionOwner` young/old GC, `BigInt`, `Float`, idle process residency | `Pass 1` -> `Pass 2` | `tailchain` (`0.99x` wall, `0.55x` net CPU), cold `dreamvm run` (`12.81 ms`, `0.069 B` ins) | `sieve` (`13.86x` wall), `factorial(50K)` (`5.93x` wall), `gc_churn` (`8.95x` ins, `4.33x` wall), `100K` idle PSS (`7.053 KiB` vs `2.595 KiB` OTP) |
| `Ring 1` | `dreamvm-core-heap`, `dreamvm-ets`, `dreamvm-bif-{erlang,lists,maps}` | `FlatMap`, `HAMT`, `ETS`, bit-syntax matching, byte-list builders, `phash2` | `Pass 1` | FlatMap/tuple/cons/literal op-cost probes (`33` to `269` ins/op, `5x` to `108x` below C1/C3) | `binary_parse` (`26.49x` ins), `socket_recv_list` (`14.13x` ins), `> 32`-key `HAMT` probes (`41K` to `48K` ins/op), `ets_rw` (`6.64x` ins, `7.55x` wall), `ehash` (`3.51x` ins) |
| `Ring 2` | `dreamvm-core-code`, `dreamvm-core-jit`, `dreamvm-core-bif` | `.beam` loader, Cranelift JIT lowering, direct `CoreBifRegistration` dispatch | `Pass 1` -> `Pass 2` | Embedded `erl` cold start (`92.96 ms`, `1.13x` OTP), `elixir -e` cold start (`105.80 ms`, `0.67x` OTP) | `fib(35)` (`1.59x` wall, `2.95x` ins), `callext` (`1.63x` wall, `4.11x` ins), `callext_bif` (`2.26x` wall, `3.04x` ins), `mutual(32)` (`3.96x` wall), `lists_reverse` (`8.07x` ins, `1.66x` wall) |
| `Ring 3` | `dreamvm-core-actor`, `dreamvm-core-exec` | Actor table, mailbox MPSC, timers, `SharedColdResourceTable`, `counters`, multi-scheduler wakeups | `Pass 2` (`+S1`), `Pass 1` (`+S4`) | `ring` (`1.16x` wall, `0.99x` total CPU, `0.010` allocs/hop), `counters_add` `+S1` (`1.73x` cyc) | `gen_server` `300K` (`5.55x` ins, `3.30x` net CPU), `timer_churn` `200K` (`2.52x` ins), daemon `+S4` `pingpong` (`19.48x` ins vs `5.41x` at `+S1`) and `mixed` (`11.44x` ins vs `4.61x` at `+S1`) |
| `Ring 4` | `dreamvm-bif-{inet,file,crypto,zstd,jiffy}`, `dreamvm-etf`, `dreamvm-distribution` | `prim_socket`, TLS records, codecs, ETF wire, Erlang distribution, burst socket delivery | `Pass 2` -> `Pass 3` (`0` -> `1` on `fanout`) | `socket_recv_binary` (`0.65x` ins, `0.45x` cyc), `zlib_codec` (`1.44x` ins), `crypto_hash` (`1.07x` ins), `jiffy_encode` (`1.45x` ins), `jiffy_decode` (`1.58x` ins), `zstd_rt` (`0.63x` ins), small-RPC dist (`1.46x` OTP, `107.6 ms` formation) | LiveView `fanout` (`7` burst errors at `+S4`, `2` at `+S32`), `256 KiB` fragmented dist (`3.51x` OTP), `tls_record` (`2.30x` ins), `crypto_aead` (`2.29x` ins), `etf_roundtrip` (`1.84x` ins), `json_rt` OTP `json` (`12.84x` wall) |
| `Ring 5` | `dreamvm-rustler-shim`, `dreamvm-host-runtime`, `dreamvm-liveview`, `dreamvm-native` | Unchanged-source `#[rustler::nif]`, native `ServiceHomeObj` supervision, full-stack Phoenix LiveView | `Pass 1` -> `Pass 2` | `nif_binary` (`1.65x` wall, `1.67x` cyc), `+S1`/`+S4`/`+S32` LiveView `pingpong` and `saturation` parity (`0` errors, positive `+S1 -> +S32` scaling) | `nif_noop` (`257.2 ns/op` vs `12.2 ns` OTP), `nif_arith` (`7.96x` wall), `nif_ResourceArc` (`8.71x` wall), `nif_serde` (`19.73x` wall), `nif_dirty_cpu` (`3.00x` wall), Phoenix `+S4` `pingpong` (`8,164.5 rt/s`, `15.07x` OTP) and `+S32` `saturation` (`10,572.4 rt/s`, `6.17x` OTP) |

## Detailed per-ring baselines and optimization levers

### `Ring 0`: Word, `RegionOwner` heap, `BigInt`, and process density

| Metric / workload | Pre-C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| `1,000` idle workers PSS/proc | `7.700 KiB` | `34.260 KiB` (`31.380 KiB` anon) | `3.152 KiB` | `10.87x` | `Pass 1` | Lazily size `ActorTable` and `PidSlotDirectory` shards so low-process runtimes do not pre-pay high-shard table capacity |
| `10,000` idle workers PSS/proc | `5.000 KiB` | `9.500 KiB` (`9.206 KiB` anon) | `2.808 KiB` | `3.38x` | `Pass 1` | Shrink initial `RegionOwner` young-heap and stack-frame word reservations for freshly spawned actors (matching OTP's `233`-word `min_heap_size` tier) |
| `100,000` idle workers PSS/proc | n/a (`4.331 KiB` C1/C3) | `7.053 KiB` (`7.024 KiB` anon) | `2.595 KiB` | `2.72x` | `Pass 1` | Compact `ActorColdExec` (`<= 512 B`) + lazy overflow slab allocation until first GC survival |
| `factorial(50,000)` compute wall | `1,211.85 ms` (`1.97x`) | `2,923.09 ms` | `493.18 ms` | `5.93x` | `Pass 1` | Add stack-scratch schoolbook fast path + Karatsuba crossover on `u64` `BigInt` limb slices in `dreamvm-core-heap::bigint`, avoiding intermediate `Vec` limb allocations |
| `sieve(16,000)` compute wall | `163.14 ms` (`14.92x`) | `149.48 ms` | `10.78 ms` | `13.86x` | `Pass 1` | Inline `Young` bump-pointer cons/test_heap in JIT-emitted list loops and specialize single-generation minor-GC Cheney root sweeps |
| `gc_churn` (`64`-tuple list + `512` live) | n/a | `3.420 B` ins (`3,019.7 ns/op`) | `0.382 B` ins (`697.2 ns/op`) | `8.95x` ins / `4.33x` wall | `Pass 1` | Specialize contiguous tuple/cons span copying in `RegionOwner` minor GC and skip mature-region promotion checks when `old` is empty |

### `Ring 1`: `HAMT`, `ETS`, bit-syntax, and byte-list builders

| Metric / workload | Pre-C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| `get_hamt_res` / `absent_hamt_res` probes | n/a (`6,038` / `3,478` C1/C3) | `41,689` / `48,282` ins/op | n/a | `6.9x` to `13.9x` vs C1/C3 | `Pass 1` | Lower `maps:get/2,3`, `maps:is_key/2`, and `get_map_elements` on `HDR_HAMT_NODE` directly over `RegionOwner` slices (`phash2` bit-stride + `popcnt`), bypassing `CompatNativeCall` |
| `maps_rw` (`64`-key `get` + `:=`) | n/a | `2.210 B` ins (`206.6 ns/op`) | `0.847 B` ins (`66.4 ns/op`) | `2.61x` ins / `3.11x` wall | `Pass 1` | Path-copy `HDR_HAMT_NODE` spines directly into `Young` bump space without rebuilding sorted pair vectors |
| `ets_rw` (`lookup` + `insert`, `500K`) | n/a | `3.464 B` ins (`404.0 ns/op`) | `0.522 B` ins (`53.5 ns/op`) | `6.64x` ins / `7.55x` wall | `Pass 1` | Add direct `CoreBifRegistration` fast paths for `ets:lookup/2` and `ets:insert/2` on uncontended `set` shards, copying tuples straight between `RegionOwner` and `EtsTable` slab |
| `binary_parse` (`+S1`) | `47.174 B` (`17.27x`) | `71.105 B` ins | `2.684 B` ins | `26.49x` ins | `Pass 1` | Emit inline Cranelift byte/integer loads for byte-aligned `BsStartMatch` / `BsGetInteger2` / `BsGetBinary2` instead of calling generic match-context helpers per segment |
| `socket_recv_list` (`+S1`) | `362.725 B` (`48.25x`) | `106.235 B` ins | `7.516 B` ins | `14.13x` ins | `Pass 1` | Pre-reserve `2 * len` words in `RegionOwner::young` and write `[TAG_SMALL(byte), next_cons]` pairs in one reverse pass during list-mode socket delivery |
| `ehash` (`erlang:phash2/2`, `1M`) | n/a | `5.823 B` ins (`258.1 ns/op`) | `1.660 B` ins (`53.3 ns/op`) | `3.51x` ins / `4.85x` wall | `Pass 1` | Register `erlang:phash2/1,2` as a direct `v2` `BifCtx` BIF (zero `CompatNativeCall` wrapper) with immediate-word fast path |

### `Ring 2`: `dreamvm-core-code` and `dreamvm-core-jit` codegen and BIF lowering

| Metric / workload | Pre-C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| `fib(37)` / `fib(35)` | `3.531 B` (`1.24x`) / `0.97x` wall | `8.391 B` ins / `104.85 ms` | `2.841 B` ins / `65.82 ms` | `2.95x` ins / `1.59x` wall | `Pass 2` | Propagate known-`TAG_SMALL` types across `IsLt`/`GcBif2(+/-)` basic blocks in `dreamvm-core-jit` and keep `X[0..3]` in Cranelift SSA values across local calls |
| `mutual(40)` / `mutual(32)` | `15.693 B` (`1.31x`) / `1.18x` wall | `39.799 B` ins / `47.47 ms` | `12.010 B` ins / `11.99 ms` | `3.31x` ins / `3.96x` wall | `Pass 1` | Emit direct intra-module near-call / tail-jump targets inside `JitModule` instead of dispatching local calls through `StepOutcome` trampolines |
| `callext` (`100M` / `5M`) | `16.980 B` (`2.60x`) / `1.36x` wall | `26.824 B` ins / `47.19 ms` | `6.523 B` ins / `28.91 ms` | `4.11x` ins / `1.63x` wall | `Pass 2` | Cache resolved `(code_epoch, target_fn_ptr)` inline in export entries so cross-module calls avoid `JitModView` hash lookups when `code_epoch` is unchanged |
| `callext_bif` (`200M` / `5M`) | `19.419 B` (`0.68x`) / `0.40x` wall | `84.884 B` ins / `76.46 ms` | `27.950 B` ins / `33.81 ms` | `3.04x` ins / `2.26x` wall | `Pass 1` | Lower pure guard/scalar `erlang:*` BIFs (`byte_size/1`, `tuple_size/1`, `element/2`, `hd/1`, `tl/1`, `abs/1`) inline in `BCallExt` too, not only `BGcBif*` |
| `lists_reverse` (`256`-elem, `200K`) | n/a | `7.222 B` ins (`1,352.9 ns/op`) | `0.895 B` ins (`812.7 ns/op`) | `8.07x` ins / `1.66x` wall | `Pass 1` | Implement `lists:reverse/2` as a direct `v2` `CoreBifRegistration` copying `2 * N` words straight into `RegionOwner::young` |
| `elixir -e` hello: background tier-up | n/a | about `0.6 B` ins of Cranelift on the `dream-jit` thread when tier-up compiles land before exit; timing-dependent, wall-neutral | n/a (BeamAsm compiles at load) | n/a | `Pass 1` | Defer background tier-up for a short window (reductions or milliseconds) after boot, or run the `dream-jit` thread at lower priority, so short-lived VMs stop compiling modules they will not run again |

#### Module admission bound

`dreamvm-core-jit` lowers a whole module into one Cranelift function, with a
`br_table` dispatch over every entry point, so register allocation sees the
whole module at once. `JIT_MODULE_INSN_LIMIT` (12,000 loaded instructions) is
the compiler's hard bound: `get_or_compile` refuses a larger module with
`NotAdmitted`, and the eager drivers the dual-engine test harness uses, which
compile whatever module a turn enters, keep such a module interpreted. The
production tiered path is stricter. `CodeModule::try_claim_cluster_tierup`
claims a background compile only for a module of at most 2,048 instructions,
and above 192 instructions only after the module has been entered four times
per instruction. So in a running VM no module over 2,048 instructions runs
native, and a turn that enters an interpreted module interprets it for the
rest of its slice. The scheduler's turn start also skips native entry for a
module over 8,192 instructions, a check the 2,048 cap now makes redundant.

Compile cost by module size, measured 2026-11-21 in a release build with
`instructions:u` (compile run minus a load-only run), one module per process:

| Module | Instructions | Compile `instructions:u` | Per instruction | Wall |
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

The cost per instruction is near flat to about 8,000 instructions and then
climbs. A test build, with debug assertions and the Cranelift verifier,
multiplies it again: `unicode_util` took about 192 s there. Of 842 OTP
(`stdlib`, `kernel`, `compiler`, `ssl`, `public_key`, `crypto`, `inets`, `ssh`,
`asn1`, `xmerl`, `syntax_tools`, `tools`) and Elixir modules, the median is 662
instructions and the 99th percentile 13,636. The 13 over the bound are compiler
passes (`v3_core`, `erl_lint`, `asn1ct_check`), generated parsers and tables
(`unicode_util`, `elixir_parser`, `erl_parse`, the xmerl SAX parsers,
`xmerl_scan`, `xmerl_xsd`) and `Elixir.Module.Types.Descr`. The largest ordinary
runtime modules stay under it: `Elixir.Enum` (9,318), `erl_eval` (8,121),
`Elixir.String.Unicode` (7,620), `string` (7,324) and `lists` (6,648). They are
under the compiler's bound but over the production tier-up cap, so today they
run interpreted. Every `perf-counters.sh` and `perf-subsystems.sh` row has the
same `instructions:u` before and after the 12,000 bound to within 0.7%, as
expected: those rows run the production tiered path, whose 2,048-instruction
cap already excluded every module the bound refuses.

Replay: `crates/dreamvm-core-jit/tests/compile_size_curve.rs` (ignored)
documents the command.

Candidate tournament: per-function compile units. Compiling each function as
its own Cranelift function would bound regalloc2's input by the largest
function rather than the module, and could admit the excluded modules. The
question is whether the cross-function local-call and return dispatch it needs
costs less on ordinary modules than it saves. The stop condition is no
`instructions:u` gain on the `Ring 2` rows with the bound lifted.

Boot-cost measurements count every thread, so `instructions:u` on a short run
includes whichever background JIT compiles finish before exit. Compare boot
paths on the scheduler threads only (`perf stat --per-thread`, or a `perf
record` sorted by `comm`), and pin the OTP the CLI boots from with
`DREAM_OTP_ROOT`: the embedded archive and an installed OTP change the boot's
timing, and so how much tier-up work lands.

### `Ring 3`: `dreamvm-core-actor` and `dreamvm-core-exec` scheduler, MPSC, and atomics

| Metric / workload | Pre-C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| `ring` (`1,000 x 50K` / `750K`) | `63.13 ms` (`4.31x`) / `10.729 B` ins | `30.21 ms` / `5.388 B` ins (`0.010` alloc/hop) | `26.09 ms` / `2.086 B` ins | `1.16x` wall / `2.58x` ins | `Pass 3` | Pre-size `flush_self_turn_signals` small buffer to eliminate the last `0.010` `Vec` growth allocs/hop |
| `gen_server` (`300K` / `10K`) | `41.192 B` (`12.67x`) / `15.06x` wall | `17.903 B` ins / `152.34 ms` | `3.227 B` ins / `13.32 ms` | `5.55x` ins / `11.44x` wall | `Pass 1` | Implement OTP's `recv_mark` / `recv_set` selective-receive save cursor around `erlang:monitor/2` so `gen:do_call/4` skips already-queued messages in `O(1)` and inline `monitor`/`demonitor` fast paths |
| `timer_churn` (`200,000`) | `4.518 B` (`3.20x`) | `3.456 B` ins | `1.374 B` ins | `2.52x` ins / `2.18x` cyc | `Pass 2` | Replace binary-heap timer cancellation lookups with hierarchical hashed-wheel slot indices per scheduler shard |
| `counters_add` (`+S1` / `+S4`) | `4.25x` / `4.22x` ins | `8.334 B` / `8.535 B` ins | `2.883 B` / `2.885 B` ins | `1.73x` / `2.14x` cyc | `Pass 2` | Inline `counters:add/3` lookup via `CoreBifRegistration` without re-checking atom string equality on TLS hits |
| Daemon `pingpong` (`400K`, `+S1` -> `+S4`) | `61.065 B` -> `61.592 B` | `23.817 B` (`5.41x`) -> `86.018 B` (`19.48x`) | `4.405 B` -> `4.416 B` | `5.41x` -> `19.48x` ins | `Pass 1` | Add bounded adaptive spin (`32` to `64` `pause` iterations) and atomic `parked_mask` check before `Condvar::notify_one` / `futex` syscalls on cross-shard MPSC wakeups; colocate newly spawned linked actors on caller shard until steal |
| Daemon `mixed` (`+S1` -> `+S4`) | `64.965 B` -> `65.466 B` | `28.881 B` (`4.61x`) -> `71.222 B` (`11.44x`) | `6.262 B` -> `6.228 B` | `4.61x` -> `11.44x` ins | `Pass 1` | Share the same adaptive park/unpark gate and batch cross-shard MPSC signal drains per turn |

### `Ring 4`: Socket/TLS, fragmented distribution, and codecs

| Metric / workload | Pre-C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| LiveView `fanout` (`+S4` / `+S32`, `50` bumps) | n/a | `7,132.5` / `42.6 deliv/s` (`7` / `2` errors) | `10,418.0` / `10,224.5 deliv/s` (`0` errors) | `1.46x` (`+S4`), errors > `0` | `Pass 0` (blocked on `7`/`2` burst errors) | Fix `prim_socket` multi-subscriber write-readiness queuing and `EAGAIN` `{select, SelectInfo}` re-arming so simultaneous `16`-subscriber broadcast bursts complete with `0` dropped/timed-out frames at `+S1`, `+S4`, and `+S32` |
| Large fragmented RPC (`256 KiB`, `1,000` rts) | `12,766.35 msg/s` (`2.01x`) | `7,756.54 msg/s` (`2.03 GB/s`) | `27,204.22 msg/s` | `3.51x` | `Pass 1` | Reuse pooled `64 KiB` fragment buffers and assemble fragmented `DDEP` payloads directly into a single refc binary without intermediate `Vec<u8>` concatenation |
| `tls_record` (`+S1`) | `1.661 B` (`0.55x`) | `6.998 B` ins | `3.041 B` ins | `2.30x` ins / `2.08x` cyc | `Pass 1` | Port stateful `AeadState` (`LessSafeKey` in-place `seal_in_place_append_tag` / `open_in_place`) to a direct `v2` `CoreBifRegistration` without `CompatNativeCall` byte staging |
| `crypto_aead` (`1 MiB`, `+S1`) | `1.12x` | `5.054 B` ins | `2.208 B` ins | `2.29x` ins / `2.85x` cyc | `Pass 1` | Borrow `HeapBin`/`RefcBin` input slices directly via `TurnRead` and allocate output `RefcBin` buffer in place before sealing |
| `etf_roundtrip` (`+S1`) | `12.790 B` (`4.69x`) | `5.020 B` ins | `2.729 B` ins | `1.84x` ins / `2.50x` cyc | `Pass 2` | Stream `term_to_binary` / `binary_to_term` directly between `RegionOwner` and byte cursor without intermediate `erly_etf::Term` AST allocation |
| `json_rt` (OTP `stdlib` `json`, `50K`) | n/a | `17.346 B` ins (`14,677.7 ns/op`) | `1.274 B` ins (`1,142.8 ns/op`) | `13.62x` ins / `12.84x` wall | `Pass 1` | Driven automatically by `Ring 1` (`binary_parse` inline `bs_get_*` + `maps_rw` `HAMT`) and `Ring 2` (`callext` / `lists_reverse`) |

### `Ring 5`: `#[rustler::nif]` zero-staging shim and full-stack Phoenix LiveView

| Metric / workload | C1/C3 | Wave 5 `dreamvm-core` | OTP 29.0.5 | Ratio | Pass | Next lever |
| --- | ---: | ---: | ---: | ---: | :---: | --- |
| `nif_noop` (`0`-arg, `1M`) | timeout before Wave 5 fix | `2.974 B` ins (`257.2 ns/op`) | `0.294 B` ins (`12.2 ns/op`) | `10.11x` ins / `21.02x` wall | `Pass 1` | Dispatch `#[rustler::nif]` directly from `CoreBifEnv` via a stack-allocated `Env` cursor over `&mut RegionOwner`, bypassing `CoreRustlerRuntimeAdapter` per-call `Vec` argument staging |
| `nif_arith` (`(i64, i64) -> i64`, `1M`) | n/a | `5.444 B` ins (`396.9 ns/op`) | `0.463 B` ins (`49.8 ns/op`) | `11.76x` ins / `7.96x` wall | `Pass 1` | Decode/encode `TAG_SMALL` / `i64` / `Atom` / `Tuple` directly from `RawWord` in `rustler::Term` without materializing `NifCallTermDocument` nodes |
| `nif_ResourceArc` (`fetch_add`, `500K`) | n/a | `3.721 B` ins (`591.9 ns/op`) | `0.313 B` ins (`68.0 ns/op`) | `11.90x` ins / `8.71x` wall | `Pass 1` | Read `HDR_COLD_HANDLE` directly from `RegionOwner` into `SharedColdResourceTable::with_resource` |
| `nif_serde` (`SerdeTerm` echo, `100K`) | n/a | `36.298 B` ins (`17,205.7 ns/op`) | `1.557 B` ins (`872.2 ns/op`) | `23.31x` ins / `19.73x` wall | `Pass 1` | Stream `rustler::serde::Deserializer` / `Serializer` straight over `TurnRead` and `RegionOwner` builders without allocating intermediate `NifCallTermDocument` `Arc` trees |
| `nif_dirty_cpu` (`4 KiB`, `50K`) | n/a | `4.268 B` ins (`40,897.2 ns/op`) | `1.196 B` ins (`13,646.9 ns/op`) | `3.57x` ins / `3.00x` wall | `Pass 1` | Replace per-call OS thread spawn in dirty NIF execution with a bounded persistent dirty-CPU / dirty-IO worker pool |
| Phoenix LiveView `pingpong` (`+S4`) | `765.9 rt/s` | `8,164.5 rt/s` (`p50 = 1.40 ms`) | `123,033.6 rt/s` (`p50 = 0.12 ms`) | `15.07x` | `Pass 1` | Compounds `Ring 0` (`RegionOwner` density: `1,244 MiB` -> `< 250 MiB` `VmHWM`), `Ring 1` (`HAMT` + `binary_parse`), `Ring 2` (full Cranelift lowering for `Jason`/`Plug`/`Phoenix.Channel`/`LiveView` modules), `Ring 3` (`gen_server` `recv_mark` + cross-shard wakeup), and `Ring 4` (`tls_record`) |
| Phoenix LiveView `saturation` (`+S32`, `p8`) | `934.9 rt/s` | `10,572.4 rt/s` (`p50 = 5.99 ms`) | `65,237.6 rt/s` (`p50 = 1.74 ms`) | `6.17x` | `Pass 1` | Same inner-ring cascade plus `Ring 3` `+S32` work-stealing/doorbell contention reduction |

## Traced root-cause priority queue (`P1` through `P12`)

Source-level profiling of the Wave 5 baseline identified twelve concrete,
safe-Rust (`#![forbid(unsafe_code)]`) root causes behind the remaining `Pass 0`
and `Pass 1` rows above:

| Priority | Ring | Traced mechanism | Safe-Rust remediation |
| --- | --- | --- | --- |
| `P1` | `Ring 0` / `Ring 1` | `map_get_general` fixed `collect_map_pairs` on `HAMT`, but the 16-way `otp_hash.rs` trie allocates `Vec<u8>` on every `<= 64 B` `HDR_HEAP_BIN` key lookup and `2 * depth` `Vec`s per insert/remove, while `exec_put_map` and `alloc_flatmap_pairs_raw` still triple-sort `FlatMap` updates. | Restore the zero-transcode 32-way `popcnt` `HDR_HAMT_NODE` with in-place `[RawWord]` hashing for `HDR_HEAP_BIN` and stack `[RawWord; 33]` path copies, and build/update `FlatMap`s over stack `[RawWord; 32]` buffers with a single sort. |
| `P2` | `Ring 5` | Normal `#[rustler::nif]` calls now run directly on `CoreBifEnv`, but dirty NIFs still spawn a fresh OS thread per call (`runtime.rs`) and `serde_impl` constructs structs via `N` repeated `map_put` copies (`O(N^2)`) plus per-field `String` allocation. | Emit one bulk `alloc_flatmap_pairs_raw` with borrowed `FlatMap` slices and `AtomTable` `&str` views in `serde_impl`, and execute dirty NIFs on a persistent bounded worker pool. |
| `P3` | `Ring 3` | Unconditional round-robin spawn placement, missing same-shard signal bypass, spurious Shard-0 `doorbell.notify()` calls on cross-shard sends, a global `bif_timers` `Mutex<HashMap>` scanned twice per turn, `4`-word immediate-only `InlineWords`, and immediate `Condvar` parking. | Widen `InlineWords` to `[RawWord; 16]` with relative `SPACE_DETACHED` pointers, fold same-shard signals directly, spawn locally when `run_queue.len() <= 1`, shard BIF timers per scheduler with an `AtomicU64` earliest deadline, remove the Shard-0 wake bug, and add bounded micro-spin plus lazy `PidSlot` MFA updates. |
| `P4` | `Ring 2` | `with_synced_env` resizes frame `Vec`s on helper callouts (it now syncs only `X0..X5`; `X6..` stay in the scheduler's `XRegFile`); `rt_call_bif_site` skips `try_eval_jit_core_bif_fast`; `compiler.rs` omits inline `BRem`/`BDiv`/`BBsl`/`BBsr`, core guard BIFs, multi-key `BGetMapElements`, `BPutMapExact`, `BBsSetPosition`, and modules above `JIT_MODULE_INSN_LIMIT` (12,000 instructions). | Inline `BRem`/`BDiv`/`BBsl`/`BBsr` and core guard BIFs, wire `try_eval_jit_core_bif_fast` into `rt_call_bif_site`, emit looped IC probes for multi-key `BGetMapElements`, add `rt_put_map_exact_1` and inline `BBsGetPosition`/`BBsSetPosition`, and compile large Elixir modules per function. |
| `P5` | `Ring 0` | Freshly spawned actors eagerly zero-fault `spare_young` (`2,048 B` unused on idle processes), `young` (`2,048 B`), and `MailboxQueue(8)` (`ActorExec.x_ext` is now right-sized and empty while a process's register window fits in `ActorHot::x`), round `slots` to powers of two, and allocate `RegionOwner` twice in `build_closure_actor`. | Keep `spare_young` and `MailboxQueue` lazy until first use, start unhinted `young` at `64` to `128` words, move `ic_table` to `CodeModule`, and pass `temp_heap` directly into `Actor::new_beam_with_heap`. |
| `P6` | `Ring 1` | `beam_loader` sets `preserve_pos: true` on `bs_get_tail`, punting tail binary loops to `rt_exec_complex`; `emit_inline_bs_start_match` rejects `HDR_SUB_BIN` and `HDR_MATCH_CTX` (`64 B` allocated per iteration); `binary:matches/2` and `binary:split/3` clone `Vec<u8>` without SIMD search. | Accept `HDR_SUB_BIN` and reuse `HDR_MATCH_CTX` cursors in place in `emit_inline_bs_start_match`, support `preserve_pos` in `emit_inline_bs_get_binary_all`, and run `memchr::memmem::Finder` over borrowed `TurnRead` byte slices. |
| `P7` | `Ring 0` | Nursery `young` stays pinned at `233` words after mature data promotes to `Old`, Minor GC allocates a temporary `roots: Vec` while scanning dead `X` registers and deep old `Y` stacks, and `BCons` re-checks `young_limit` immediately after `BTestHeap`. | Apply generational nursery headroom (`max(min_free, (young + old / 4) * 3)`), pass `&mut [&mut [RawWord]]` root slices in place to `collect_minor`, maintain a `young_stack_watermark`, pass exact `live` arities from JIT, and track `block_verified_slack` after `BTestHeap`. |
| `P8` | `Ring 1` | `on_scheduler_thread_start` omits `ACTIVE_CORE_ETS` TLS on worker threads, `core_rehost` clones `host_hooks` on every call, and `ets_full` allocates `HashMap` and `Vec` structures even for flat immediate tuples. | Bind `ACTIVE_CORE_ETS` TLS on scheduler threads, read `host_hooks` lazily on control operations only, index `HDR_LOCAL_REF` table handles via a generational slot vector, and copy flat immediate tuples in one slice operation in `DetachedRow`. |
| `P9` | `Ring 1` / `Ring 3` | `DetachedTerm` maintains a `memo: HashMap` across every cons cell (`240M` hash operations in `socket_recv_list`), `binary_to_list` spills large lists through `OverflowScratch`, and `crc32` flattens lists byte-by-byte into `Vec<u8>`. | Replace `memo: HashMap` in `DetachedTerm` with a linear two-pass Cheney slab copier, pre-grow `young` in `binary_to_list`, and stream `crc32` and `adler32` through a `[u8; 4096]` stack buffer. |
| `P10` | `Ring 0` | `bigint.rs` allocates `vec![0u64; alen + blen]` per multiply, places the multi-thousand-limb `BigInt` on the outer loop for `Big * Small`, and uses schoolbook multiplication at all sizes. | Write `BigInt * u64` scalar products directly into `heap.young` in place, canonicalize `alen >= blen` over limb slices, and switch to Karatsuba above `40` limbs with one reusable scratch buffer. |
| `P11` | `Ring 4` | `run_core_socket_reactor` calls `sock.try_clone()` (`dup`) and `close()` on every open socket per wakeup, `nif_recv_4` zero-allocates a `64 KiB` `Vec<u8>` before `WouldBlock`, and `nif_sendv_3` flattens iovecs instead of `writev`. | Retain `Arc<OwnedFd>` plus an `AtomicU8` interest summary on `CoreSocketResource`, read into a thread-local `[u8; 65536]` buffer before allocating the exact result binary, and use `send_vectored` (`IoSlice`) in `nif_sendv_3`. |
| `P12` | `Ring 2` / `Ring 4` | JIT `BReturn` jumps to a module-wide `br_table` with unpinned `y_top`, and `256 KiB` distribution framing grows `FragmentFramer` from `128 B` across four intermediate slabs. | Pin `y_top` and `cf_len` in SSA, scope `BReturn` switches to local call-return PCs with a direct `ExportIC` jump table, route remote sends via `send_dop_send_turn_read`, reuse `FragmentFramer` scratch buffers with `writev`, and reserve `frag_id * 64 KiB` on reassembly. |

## Measurement and tournament discipline

Every optimization batch on this map follows [performance stewardship](../stewardship/performance.md):

1. **One ring, one named lever per batch:** change one concrete data structure,
   codegen rule, or fast path with a stated hypothesis and stop condition.
2. **Deletion-first binary and hot-path hygiene:** with the 20 legacy C1/C3
   crates removed, delete post-cutover ERTS-mirroring overhead (`OtpExtent`,
   `60`-bit `small_result_out_of_range`, per-return `FCALLS` checks,
   `emit_stack_words`, `PaidWork`, `term_to_binary_units`, `pdict_words`, and
   `ets_tree`'s static stack) alongside each ring's optimization pass so inner
   layers settle once without carrying dead accounting.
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
