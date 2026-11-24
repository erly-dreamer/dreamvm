# Performance status

Qualified performance standing on the single-authority `dreamvm-core-*`
runtime comes from the
[post-Wave-6 inside-out runtime qualification](runs/post-wave6-inside-out-qualification-2026-11-22.md).
Historical pre-Wave-6 runs and pre-C1/C3 baseline summaries remain in Git
history; per-ring targets and open `Pass 3` items live in the
[inside-out optimization map](inside-out-optimization-map.md) and
[performance plan](../plans/otp-performance-gap-closure.md). Current pinned OTP
remains the semantic oracle.

## Post-Wave-6 inside-out runtime qualification

The [post-Wave-6 inside-out runtime qualification](runs/post-wave6-inside-out-qualification-2026-11-22.md)
evaluates the single-authority `dreamvm-core-*` runtime on ordinary `--release`
binaries after Wave 6 legacy-crate deletion, post-cutover ERTS de-mirroring, and
the `Ring 0` through `Ring 5` (`P1` through `P12`) inside-out optimization
passes (`0` skipped rows, `0` correctness mismatches, and `0` LiveView errors
across all 9 `+S1`/`+S4`/`+S32` legs). Deleting the 20 legacy C1/C3 runtime
crates and `dreamvm-boot-image` shrinks the `dreamvm` release binary by `54.9%`
(`223.63 -> 100.84 MiB`) and `.text` by `69.4%` (`76.07 -> 23.29 MiB`).

Across all 37 `op-cost-instructions.py` probes, the geometric mean drops `53.1%`
below Wave 5 (`1,421.6 -> 667.4` instructions/iteration) and `73.8%` below C1/C3
(`2,547.8 -> 667.4`), led by `29.4x` to `50.9x` reductions on `> 32`-key 32-way
bitmap `HAMT` probes (`match_hamt_res` `41,397 -> 814`, `get_hamt_res`
`41,689 -> 1,120`), `9.14x` on `spawn_proc` (`381,489 -> 41,723`), and `3.40x`
on `ets_lookup` (`6,031 -> 1,773`). `tailchain` runs ahead of OTP (`0.99x`
instructions, `0.78x` cycles, `0.87x` compute wall). `ring` improves to `2.07x`
OTP instructions (`4.317 B` vs `10.729 B` pre-C1/C3) and `1.26x` compute wall
(`21.22 ms`), `gen_server` (`300K` / `10K`) drops to `11.620 B` instructions
(`3.60x` OTP vs `12.67x` pre-C1/C3) and `31.85 ms` compute (`4.78x` faster than
Wave 5 and `5.01x` faster than pre-C1/C3), and `factorial(50K)` drops `3.60x`
to `812.26 ms` (`1.62x` OTP vs `1.97x` pre-C1/C3). Multi-scheduler daemon
`pingpong` (`15.479` to `15.491 B`, `3.50x` to `3.52x` OTP) and `mixed`
(`21.485` to `21.657 B`, `3.45x` to `3.48x` OTP) stay flat from `+S1` to `+S4`,
cutting Wave 5's `+S4` `pingpong` instructions by `5.55x`.

Idle process residency drops to `2.100 KiB` PSS/proc at `1,000` workers (`0.66x`
OTP), `6.033 KiB` at `10,000` (`2.15x` OTP), and `5.629 KiB` at `100,000`
(`2.17x` OTP). Subsystem, NIF, and distribution highlights include
`socket_recv_binary` (`1.02x` ins, `0.84x` cyc), `socket_recv_list` (`14.498 B`,
`1.93x` ins, `1.61x` cyc vs `14.13x` Wave 5 and `48.25x` pre-C1/C3),
`binary_parse` (`11.361 B`, `4.23x` ins, `3.52x` cyc vs `26.49x` Wave 5 and
`17.27x` pre-C1/C3), `tls_record` (`1.67x` ins, `1.63x` cyc), `zlib_codec`
(`1.43x` ins), `etf_roundtrip` (`1.69x` ins), `timer_churn` (`1.95x` ins,
`1.72x` cyc), `jiffy_encode` (`1.56x` ins), `jiffy_decode` (`1.16x` ins, `1.23x`
cyc), `zstd_rt` (`0.57x` ins), small `8 B` RPC (`58,536.51 msg/s`, `1.21x` OTP,
`15/24/30 us` RTT), and `256 KiB` fragmented RPC (`18,183.46 msg/s`, `4.77 GB/s`,
`1.49x` OTP). Phoenix LiveView TLS WebSocket `fanout` clears the `<= 1.5x`
throughput bar at `+S1` (`0.77x`), `+S4` (`1.04x`, `1.03x` `p99`), and `+S32`
(`0.78x`) with `0` errors, while `pingpong` scales `4.21x` from `+S1` to `+S32`
(`6,988.8 -> 29,395.7 rt/s`) and `saturation` reaches `26,098.8 rt/s` at `+S32`
(`5.71x` OTP).

## Remaining coverage

Remaining recovery work centers on the open `Pass 3` gaps tracked in the
[inside-out optimization map](inside-out-optimization-map.md) (`N1` through `N6`):
cons-spine minor-GC scanning (`sieve` `11.88x` wall), closing the remaining
`factorial(50K)` margin (`1.62x -> <= 1.5x` wall) and `100,000`-worker idle
density (`5.629 -> <= 3.0 KiB` PSS), fused multi-segment `BsMatch` bounds checks
(`binary_parse` `4.23x` ins), native-to-native Cranelift call conventions so
non-tail `fib`, `mutual`, `callext`, and `callext_bif` avoid `StepOutcome` /
`RAW_KIND_MODULE_SWITCH` trampolines, inline `ActorHot` monitor/demonitor
allocation (`gen_server` `2.93x` wall) and Cranelift `counters:add/3` lowering,
stateless AES-GCM key schedule reuse (`crypto_aead` `2.85x` ins), and
compounding those inner-ring gains across Elixir/Phoenix LiveView `pingpong`
and `saturation` (`5.71x` to `7.47x` OTP). Same-VM warm Mix rebuilds and
physical post-peak allocator shrink remain separate boundaries. The
[recovery lessons](c1-c3-recovery-lessons.md),
[performance plan](../plans/otp-performance-gap-closure.md), and
[inside-out optimization map](inside-out-optimization-map.md) own the next work.
