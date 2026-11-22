# Performance status

Performance recovery remains incomplete until every original row meets its
recorded metric on the retained workload and input. Ownership correctness and
component improvements do not establish recovery. The coherent August 2
product, including retained counter lowering, is the reference; do not select
per-row minima from incompatible products. The
[historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves its workloads
and settings. Current pinned OTP separately owns semantic correctness.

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
(`5.71x` OTP). Remaining `Pass 3` rows (`sieve`, `factorial` `1.62x`, cross-call
`fib`/`mutual`/`callext`/`callext_bif`, `binary_parse` `4.23x`, `crypto_aead`
`2.85x`, `100K` density `5.629 -> <= 3.0 KiB`, and Phoenix `pingpong`/`saturation`
throughput) are tracked in the
[inside-out optimization map](inside-out-optimization-map.md).

## Wave 5 `dreamvm-core` runtime qualification

The [Wave 5 `dreamvm-core` runtime qualification](runs/wave5-core-qualification-2026-11-19.md)
evaluates the `dreamvm-core-*` engine (`DREAMVM_ENGINE=core`) on ordinary
`--release` binaries against the historical pre-C1/C3 baseline, the C1/C3
structural-recovery baseline, and mise-pinned OTP 29.0.5 across all 10
serialized benchmark suites and X-Ray binary/allocation audits (`0` skipped
rows, `0` correctness mismatches).

Actor messaging and `gen_server` surpass pre-C1/C3: `ring` reaches `1.16x` OTP
compute wall (`30.21 ms` vs `63.13 ms` pre-C1/C3), `2.58x` OTP instructions
(`5.388 B` vs `10.729 B` pre-C1/C3), `2.06x` cycles (`0.99x` total CPU), and
`0.010` heap allocations (`1.68 B`) per hop; `gen_server` (`300K`) drops to
`17.903 B` instructions (`5.55x` OTP, `4.26x` cycles vs `41.192 B` / `12.67x`
pre-C1/C3). Daemon `+S1` `pingpong` (`23.817 B`, `5.41x` OTP) and `mixed`
(`28.881 B`, `4.61x` OTP) beat pre-C1/C3 (`61.065 B` and `64.965 B`) by more
than `2.2x`. Striped `[write_concurrency]` `counters:add` reaches `2.89x`/`2.96x`
OTP instructions and `1.73x`/`2.14x` cycles at `+S1`/`+S4`. Subsystem and NIF
highlights include `socket_recv_binary` (`0.65x` ins, `0.45x` cyc), `zlib_codec`
(`1.44x` ins), `etf_roundtrip` (`1.84x` ins vs `4.69x` pre-C1/C3), `timer_churn`
(`200K`: `2.52x` ins vs `3.20x` pre-C1/C3), `crypto_hash` (`1.07x` ins, `1.06x`
cyc), `jiffy_encode` (`1.45x` ins), `jiffy_decode` (`1.58x` ins, `1.37x` cyc),
`zstd_rt` (`0.63x` ins), small-message distribution (`1.46x` OTP, `107.6 ms`
formation), and CLI cold start (`12.81 ms` `dreamvm run`, `92.96 ms` embedded
`erl`, `105.80 ms` `elixir` vs `157.68 ms` OTP `elixir`). Phoenix LiveView TLS
WebSocket throughput rises `10.7x` to `11.5x` over C1/C3 across `+S1`, `+S4`,
and `+S32`, reaching `8,164.5 rt/s` on `+S4` `pingpong` (`p50 = 1.40 ms`,
`p99 = 5.64 ms`, `0` errors) and `10,572.4 rt/s` on `+S32` `saturation` (`6.17x`
OTP, `0` errors). Open Ring 0 through Ring 5 optimization targets (`BigInt`
`factorial`, `sieve`, `HAMT` probes, `binary_parse`, `socket_recv_list`,
`256 KiB` fragmented distribution, `7.053 KiB` `100K` idle PSS, `fanout` burst
socket pressure, and `#[rustler::nif]` `SerdeTerm` document allocation) remain
tracked in the dated report and sequenced across `Pass 0` through `Pass 3` in
the [inside-out optimization map](inside-out-optimization-map.md).

## Peripheral socket, TLS, and dispatch comparison

The [peripheral socket, TLS, and dispatch comparison](runs/peripheral-socket-tls-dispatch-2026-11-18.md)
adds synchronous uncontended native `gen_tcp:send/2` completion, synchronous
linked `tcp_inet` `port_command` completion (eliminating three `1 ms` caller-tag
decode sleeps plus per-send waiter boxing, oneshot allocation, Tokio task spawn,
and untraced `outputv` window arenas), owner-targeted per-scheduler wakers in
`SocketDeliveryRegistry` and `native_trap`, pre-expanded `ring::aead::LessSafeKey`
schedules with single-allocation `seal_in_place_append_tag` on stateful `AeadState`,
observed-only `long_schedule` native slot timing, two-word (`16 B`) fallibly boxed
`PersistentMapRejection`, and workspace-free immediate-key lookups in
`PersistentMapStore::lookup_root_checked`.

Against the matched structural-recovery parent on a quiet host, pure-BEAM
`gen_tcp:send(Sock, <<80 B>>)` latency across `50,000` loopback frames drops
`84.3%` (`6.38x`, `153.04 -> 23.98 s`, `3,060.8 -> 479.5 us/send`), while `+S32`
Phoenix LiveView TLS WebSocket throughput rises `+29.7%` on `pingpong`
(`761.6 -> 987.5 rt/s`, `p50` `-17.5%`, `p99` `-35.0%`) and `+7.1%` on
`saturation` (`873.2 -> 934.9 rt/s`, `p50` `-5.0%`, `p99` `-12.7%`), turning
`+S4 -> +S32` scaling positive (`+32.8%` and `+22.8%` vs `0%` on the parent).
Single-scheduler bulk subsystem and stateless `1 MiB` NIF rows remain within
noise (`socket_recv_binary` `0.87x` OTP instructions, `socket_recv_list` `3.09x`,
`zstd` `0.72x`). Full-basket pre-C1/C3 recovery remains open.

## Integrated structural recovery qualification

The [integrated structural recovery qualification](runs/structural-recovery-qualification-2026-11-18.md)
refreshes the complete serialized benchmark matrix on ordinary release binaries
against the historical pre-C1/C3 baseline and mise-pinned OTP 29.0.5, with zero
skipped rows, zero behavioral mismatches, and zero application request errors.

Idle BEAM process density recovers to `6.976`, `5.207`, and `4.331` KiB PSS per
process at `1,000`, `10,000`, and `100,000` workers (`2.26x`, `1.86x`, and
`1.67x` OTP), beating the historical `7.7` KiB `1,000`-worker row and matching
the `5.0` KiB `10,000`-worker class. Small-message Erlang distribution reaches
`58,948` round trips/s (`1.17x` OTP, `16/20/28 us` p50/p95/p99 RTT, `108.0 ms`
two-node formation), exceeding pre-C1/C3 (`44,295` msg/s, `21/27/36 us` RTT,
`110.0 ms` formation). Passive list-mode socket receive drops `93.6%` against
pre-C1/C3 (`362.725 B -> 23.326 B` instructions, `3.10x` OTP, `1.80x` cycles);
binary-mode socket receive runs at `0.87x` OTP instructions (`0.73x` cycles).
Bit-syntax binary parsing drops `27.1%` below pre-C1/C3 (`47.174 B -> 34.368 B`,
`12.80x` OTP). Atomic `counters:add` reaches `2.99x` OTP instructions and
`1.98x`/`2.32x` cycles at `+S1`/`+S4` (down from `4.25x`/`4.22x` and
`3.44x`/`4.44x`). `jiffy` JSON encode (`1.50x` instructions, `1.99x` cycles)
and decode (`1.98x` instructions, `1.72x` cycles) both clear the `2.0x` NIF
budget; `zstd` runs at `0.72x` OTP instructions and `crypto:hash` at `1.42x`
cycles. Recursive and external-call compute rows (`fib`, `mutual`, `tailchain`,
`callext_bif`) run at or ahead of OTP in CPU time, Rust `send_owned` drops to
`408-833 ns`, and Phoenix LiveView `+S1 -> +S4` scaling turns positive (`2.25x`
on `pingpong`, `2.36x` on `saturation`) in place of the historical `0.03x`
migration reversal.

Full-basket recovery remains open: `ring` (`5.12x` net CPU, `7.37x` wall),
`gen_server` (`10.07x` net CPU, `18.18x` wall), `etf_roundtrip` (`6.90x`
instructions), `sieve` (`22.76x` wall), `50,000!` `factorial` (`2.68x` wall),
`tls_record` (`4.96x` instructions), `zlib_codec` (`1.58x` instructions),
`timer_churn` (`9.24x` instructions at `100K`), `crypto_aead` (`2.56x`
instructions), `256 KiB` fragmented distribution (`3.56x` OTP), fresh-VM Mix
rebuild (`8.727 s` vs `0.532 s` OTP), and full-stack Phoenix channel throughput
still exceed their pre-C1/C3 or `1.5x` OTP bars. A `56,000`-sample `+S4`
Phoenix cycle profile attributes steady-state work across interpreted
Elixir/Phoenix bytecode (`5.17%` packed loop plus `1.51%` boundary dispatch),
`FragmentStorage` detachment and validation (`4.05%`), scheduler slot service
(`2.36%`), minor-GC buffer relocation (`2.23%`), and map projections (`1.67%`),
with no single lock bottleneck.

## Collector workspace

The [collector workspace comparison](runs/gc-workspace-comparison-2026-11-14.md)
qualifies zero requests across warmed fitting Term and running-scheduler
collection boundaries, with bounded cleared worker storage. Against the matched
predecessor, real Minor loops use 6.0%-6.4% fewer instructions and 2.8%-5.2%
less CPU. Ring CPU instead rises 2.4%; its cause remains unproven. gen_server,
compiler and ETF CPU ranges overlap. The original 10K parked probe reaches
16.33 KB per worker, only 0.945% below its predecessor, missing the forecast.
Process counts reclaim and live bytes plateau above boot; physical post-peak
reclamation remains unqualified. These local results do not establish original
benchmark recovery or final release acceptance.

## Compact interpreter

The [compact interpreter comparison](runs/compact-interpreter-comparison-2026-11-13.md)
qualifies an eight-byte activation stream and interior execution under the
original term scope. Against matched M7, marginal instructions fall 57% for
traversal, 64% for local calls, 44% for exported self-calls, 34% for map updates
and 16% for forms compilation. The compiler and interpreter forecasts remain
unmet. The original parallel control has eight workers; its corrected capture
uses a shared twelve-core set and does not qualify sixteen-physical-core
scaling or the proposed latency target. The report preserves uncertainty,
rejected reader costs and the repaired pending-trace admission boundary.
Integrated gate and workspace tests pass. These local gains do not establish
original full-basket recovery or final release acceptance.

## Permanent call links

The [permanent call-link comparison](runs/permanent-call-links-comparison-2026-11-13.md)
replaces per-instruction remote caches and repeated intercept-family selection
with weak current-generation links and compact import routes. Against its
matched predecessor, marginal instructions fall 7.39% for remote calls, 2.63%
for actual dynamic local funs and 1.07% for dynamic external funs. Compiler
forecasts remain unmet, and generated call controls are effectively unchanged.
The original fun probe uses direct calls; its CPU effect remains unresolved
across repeated captures. Fresh M7 controls qualify cumulative changes
separately. No original full-basket recovery or release acceptance is claimed.

## Young construction

The [young construction comparison](runs/young-construction-comparison-2026-11-12.md)
qualifies fitting cursor construction, borrowed ETF events and checked map
updates against a frozen post-M7 control. Whole-command instructions fall
18.60% for the retained ETF input, 5.26% for parsing and 6.77% for compilation.
Map marginal instructions improve 2.03%; marginal CPU does not establish a
gain. The candidate remains substantially slower than the retained
historical-source control. These local gains do not establish full-basket
recovery or release acceptance.

## Native wake and fitting local sends

The [native wake and fitting-send comparison](runs/native-wake-and-fitting-send-2026-11-11.md)
removes timer-delayed local native phases, eager fitting-send holders and
quiet alias-signal detours. Off-thread calls and sends now share the accepted
arrival frontier, preserving earlier info and cast messages when their host
phases complete together.

Matched ordinary gen_server rows use about 14% to 16% less whole-command CPU,
with separated ranges, and about 11% to 13% fewer instructions. Ring uses fewer
instructions and one fewer allocation per diagnostic hop; CPU repeats do not
qualify a general ring gain. Warm native estimates are below 0.2 ms in the
measured cases. The dated report distinguishes host controls, the allocation
probe, native estimates and their limits. These local results do not establish
original benchmark recovery or final release acceptance.

## Native binary and sibling sends

The [native binary and sibling-send comparison](runs/native-binary-and-sibling-send-2026-11-12.md)
reduces the matched 64 KiB codec estimate from 1.18 ms to 35.96 us and typed
binary C8 from 15.77 ms to 2.45 ms. C8 covers eight concurrent calls. Both
forecasts remain unmet. Four/eight-scheduler fixed-work instructions fall
9.43%/13.52%, but four schedulers still retire 2.20x one scheduler's total
instructions. No reliable wall-scaling gain is established. Typed RSS rises
in the bounded screen; long-run retention stability remains unqualified.
A reviewed incoming graph-tail experiment does not reach these host calls,
which publish Owned messages; its binary estimates remain unchanged and it is
removed. An independent fitting incoming-tuple placement fix is retained.
The [core-heap scope](../crates/dreamvm-core-heap.md)
owns the actual leased-binary append and accounting boundary. The report owns
metric boundaries, profiles, A/A variation and replay.

## Live pending-work enforcement

The [cached-policy consumer cut](runs/live-pending-policy-2026-10-30.md) reuses
ProcessState's existing generation cache at actual BEAM, taskless, Fiber,
RustHost and native-only enforcement boundaries. Local constraints and live
updates retain their original owners. Taskless relaxation preserves a valid
unbounded resident result instead of restoring an older finite fallback.
Affected tests, strict lint and independent reviews pass.

Three ordinary-product pairs lower ring CPU 3.095% and instructions 0.506%,
with separated CPU ranges and every pair faster. Requests improve in all
three pairs, but overlapping ranges limit their precise CPU claim. ETF is
unchanged within noise. Parser CPU falls 1.075% with separated ranges and
nearly unchanged instructions; its precise CPU cause is not isolated. These
are local comparisons against the selected ABI 2.2 parent, not original
recovery, startup or density results.

## Current execution attribution

Ordinary-release profiles of the selected ABI 2.2 parent, before the cache
consumer cut, cover the original ring and request commands. Complete outputs
match pinned OTP. The captures have no lost samples; corrected DWARF decoding supplies useful
callchains, with some short or unresolved stacks. These are user-cycle
profiles, not timing comparisons or new recovery claims.

Across all entry-thread sample periods, instruction dispatch is present in
43.99% of ring and 58.84% of request work; fitting local effects in 17.73% and
17.09%. These inclusive shares overlap and include necessary work. Frozen
assembly identifies the largest slot copy as the already rejected 184-byte
native-debit transport. A separate 472-byte copy returns the canonical
instruction result, including real move-only custody; samples do not identify
its outcome variant. The [same-frame settlement experiment](rejected/dreamvm-interp.md#same-frame-instruction-settlement)
retains a full copy and is removed after repeated ETF CPU loss. The original
dispatch and settlement remain; no new allocating error holder is selected.

Shared pending-work policy reads also appeared through enforcement
callers that bypassed ProcessState's existing generation-validated defaults
cache. The cut above closes those consumers. Identity and code-publication
snapshots retain their distinct required visibility boundaries.
The [dated report](runs/scalar-binary-match-2026-10-30.md#selected-product-attribution)
records the profile limits. Earlier parser attribution nominated the scalar
start/match boundary; its old shares no longer describe the selected parser.
The [selected scalar callback](runs/scalar-binary-match-2026-10-30.md) removes
the recurring start/match host boundary through the original evaluator.
Its frozen ordinary-default comparisons against the published parent lower
whole-command CPU by 43.08% on the retained parser workload and 52.74% on the
scalar field walk, with 36.10% and 44.54% fewer instructions. Their CPU ranges
are separated. Ring costs about 1.7% CPU; startup costs about 0.9% (4.5 ms).
Server screens and repeats both have medians near +0.7%, but mixed directions
and overlap leave its precise cost unresolved. This is an explicit selection
trade, not neutrality or a general application speedup.

ABI 2.2 is the sole selected integer product; the experiment feature and ABI
2.1 executable alternatives are deleted. Independent reviews, selected and
compiler-only checks, Miri, the pinned-OTP CLI differential and all seventeen
integration-gate stages pass. Workspace nextest reports 11,019 passes and one
stale fixture projection; canonical pinned-OTP regeneration and its focused
rerun pass without changing assertions. No runtime failure is found. This does
not reopen the rejected canonical-state helper graph, establish density gains
or close original startup-subtracted benchmark recovery.

## Canonical instruction results

The [canonical-result comparison](runs/canonical-results-2026-10-29.md) removes
duplicate dispatch outcome translation and carries completed stateless requests
in their published phase. Ring CPU falls 1.223% with separated ranges in three
pairs; instructions fall 1.781%. Request and ETF repeats improve in eight of
nine pairs each, with overlapping CPU ranges. Request A/A drifts, so neither
repeat establishes a universal precise CPU percentage. Their instruction changes
are about -1.356% and -0.015%, respectively.

Short call controls do not show a reproducible regression, but their repeats
have overlapping CPU ranges and A/A drift. No precise gain is qualified there.
The source and native-observer correction have independent reviews; affected
strict lint and 754 default interpreter/scheduler library tests pass. The
integrated gate passes. These are local comparisons, not original
benchmark recovery, population density or full release acceptance.

The latest [canonical-state native run](runs/scoped-transaction-2026-10-28.md#canonical-state-run-rejection-2026-10-29)
is rejected and removed. Against matched ordinary releases, ring CPU rises
33.766% and instructions 24.156%; gen_server CPU rises 46.904% and instructions
28.079%. Both original workloads have separated ranges and every pair is slower
in five A/B pairs, with overlapping A/A controls and low sibling activity.
Its semantic and source controls pass, but the result fails the ordinary-default
selection fence. Shared ordinary execution costs take priority over another
helper-protocol extension. This does not change selected-product standing or
establish historical recovery.

The earlier default-off [ABI 3.5 transaction checkpoint](runs/scoped-transaction-2026-10-28.md#matched-source-coverage-comparison-2026-10-29)
remains unpromoted. The adjacent projection and compact-boundary experiments
are also rejected. Their dated report retains distinct sources and methods.

The subsequent [borrowed native-debit transport](rejected/dreamvm-interp.md#borrowed-native-debit-retirement-transport)
is also removed. Request and ETF CPU improve in the initial screen, but a
fifteen-pair ring repeat has fourteen slower pairs and +1.277% median CPU,
despite lower instructions. The result is mixed, with an unexplained ring
regression; it does not replace selected-product standing below.

The [seated fitting-send loan](rejected/dreamvm-sched.md#seated-fitting-send-peer-loan)
is rejected and removed. Ring instructions fall about 0.9%, but eleven of
twelve pairs use more CPU. The selected stopped-peer path remains; useful
queue and accepted-publication failure controls are retained. This result does
not change the selected standing below.

The [shared current-process Cell](rejected/dreamvm-process.md#shared-current-process-cell)
is unselected. Its modest ring CPU gain over the encoder parent comes with
more instructions; the nine-pair pre-encoder ring control is slower in every
pair. Source review finds no need for mutable Process access through a shared
facade. The direct-owner callback cut below removes that layer.

## Direct current-process ownership

The [direct-owner candidate](runs/direct-current-ownership-2026-10-29.md) passes
the original exclusive Process borrow through resident-dependent callbacks.
Against the encoder parent, ring uses less CPU in all twelve pairs across two
campaigns; the nine-pair repeat median changes -2.200%, with narrowly overlapping
extreme ranges. Instructions fall about 0.52%. ETF uses more CPU in all twelve
pairs; the nine-pair repeat median changes +0.522%. gen_server CPU ranges overlap
and its A/A drifts, so no CPU gain is qualified there.

The pre-encoder ring control initially regresses, then overlaps in a larger
repeat. Neither that repeat nor a gain over the encoder parent establishes
pre-encoder or historical recovery. Source reviews, affected strict lint,
focused semantic controls and native-only compositions pass. The integrated
gate passes. Workspace nextest finds only a callback-diagnostic snapshot mismatch;
the reviewed snapshot correction passes the focused UI suite. The dated report
keeps the full sweep result and correction distinct.

## Streaming non-string lists

The selected [streaming encoder](runs/streaming-lists-2026-10-29.md) removes
redundant list-length prescans from sizing and output. Its original ETF screen
uses 5.677% less CPU and 4.741% fewer instructions, with separated CPU ranges
in three pairs. Ring uses more CPU in eight of nine pairs; the median change
is +2.725% with unchanged instructions and overlapping extreme ranges. The
initial prototype has an independent separated ring regression as well. The
codec improvement is accepted as an intermediate trade; no net win or
historical recovery follows. gen_server ranges overlap.
Keep the pre-encoder parent as a control for shared-execution work.

## Cold map holders

The selected [map operation holders](runs/cold-map-holders-2026-10-29.md) are
admitted fallibly only while active. Three campaigns show 100,000 empty parked BEAM workers at 34.84-34.87 KiB PSS per
worker for the parent and 24.63-24.65 for the candidate. After map work and
full collection, the 10,000-worker ranges are 47.79-48.25 and 37.50-37.55.
These are same-child marginal PSS, not type attribution or native/Fiber density.
The active wide-query repeat costs about 0.9% CPU while using fewer instructions;
the density and active cost trade is accepted.
Original ring and ETF CPU ranges improve; gen_server ranges overlap with larger
A/A drift. The integrated gate and workspace nextest pass.
Historical recovery remains open.

## Earlier focused comparison

The [completed scheduler result comparison](runs/completed-slot-results-2026-10-28.md)
reduces whole-child CPU for ring, gen_server and ETF in all five pairs, with
separated ranges. ETF instructions increase slightly despite lower CPU.
Append and external-call CPU ranges overlap. Command RSS ranges overlap; the
unchanged parent has lower residency than in the preceding campaign, so the
earlier increase is not established as a fixed heap cost. This candidate passes
the integrated gate and focused checks, not a new workspace sweep or full
preflight. A direct historical whole-child comparison costs 4.048x for ring,
4.641x for gen_server and 6.127x for ETF against the reconstruction. Density
and original recovery remain open.

## Earlier empty-seat comparison

The [empty materialization seat comparison](runs/empty-materialization-2026-10-28.md)
checks the existing seat before moving its large value. Five-pair whole-child
CPU ranges improve without overlap for ETF and short append; ring, gen_server
and external-call ranges overlap. Command peak RSS rises by roughly 18-21 MiB;
a held-startup probe observes increased executable mapping residency without
establishing its cause or a heap attribution. Source reviews and focused
scheduler checks pass; the candidate has not repeated the full gate or
workspace sweep. Original recovery and population density remain open.

## Earlier retained-Young comparison

The retained-Young collector has completed private
geometry controls and an ordinary CLI fixed-work GC comparison. Large-Old
256-round CPU falls 12.84% with separated ranges. A fifteen-pair repeat of
the smaller rows has overlapping CPU ranges but consistent paired improvements
and separated lower instruction ranges; median CPU changes are descriptive.
The private dense-fresh control has overlapping CPU ranges, with eight of nine
pairs slower; its collection-clock ranges also overlap. The [dated report](runs/young-only-collection-2026-10-27.md#retained-young-backing)
separates test-build and whole-child results. An initial original-workload
screen has overlapping ring and gen_server CPU ranges. An ETF repeat confirms
lower separated CPU ranges, with all twelve pairs improving; short external
call separates in the initial screen. Direct historical whole-child CPU costs
are 4.185x for ring, 4.686x for gen_server and 6.286x for ETF against the
reconstruction. The integrated gate and workspace nextest pass; broader
qualification remains pending. No original recovery claim follows.

## Earlier scalar tuple-copy and cold ACCEPT comparison

The [scalar tuple-copy and cold ACCEPT comparison](runs/selected-send-copy-2026-10-28.md#scalar-tuple-copy-and-cold-accept-storage)
uses an initial five-pair screen and an independent seven-pair repeat for ring,
gen_server and ETF. Ring CPU improves in all twelve pairs, with overlapping
repeat ranges; instructions decrease about 2.44% with separated ranges in both.
Gen_server CPU ranges overlap while instructions decrease about 0.146%. ETF
CPU is slower in eleven of twelve pairs, with overlapping ranges; the repeated
median increase indicates a small cost without qualifying a precise percentage.
Short append and external-call CPU ranges overlap in the initial screen. These
are whole-child measurements and do not establish original recovery.
A direct historical comparison of this product costs 4.141x CPU for ring and
4.668x for gen_server against the reconstruction. Other historical rows and
the original startup-subtracted metrics are not refreshed.

## Earlier compact construction comparison

The [compact construction comparison](runs/selected-send-copy-2026-10-28.md#compact-result-construction)
reduces original gen_server instructions by 3.387% against the rootless
process-BIF product, confirmed by independent five-pair and seven-pair
campaigns with disjoint instruction ranges. CPU medians are 2.075% and 1.663%
lower; ten of twelve paired CPU observations improve, but ranges overlap.
This suggests a modest CPU benefit without qualifying a precise percentage.
Ring CPU ranges overlap in both campaigns; no ring CPU change is qualified.
Its instruction cost increases about 0.011%. Command RSS ranges overlap and
population density remains unqualified.

A direct historical comparison costs 4.499x CPU and 3.982x instructions for
ring, and 4.673x CPU and 3.594x instructions for gen_server. These are
whole-child costs against the coherent reconstruction, not original
startup-subtracted metrics. Other historical and native rows have not been
refreshed for this product.

The compact source is published, with strict owning lint, independent reviews,
affected semantic controls and the integrated gate passing. Its simplified
gen-call diagnostic reports about 42.1 allocations per round, and the law now
enforces the original ceiling of 52. These are optimized-test counts, separate
from release timing. Full S3 transaction and resource acceptance remain open.

The preceding [rootless process-BIF comparison](runs/selected-send-copy-2026-10-28.md#rootless-process-bif-results)
qualifies its own frozen product: gen_server CPU decreases 11.037% and
instructions 5.807% against its selected-send parent, with disjoint ranges.
Its ring CPU ranges overlap. These gains are not multiplied into a current
recovery claim; each product has its own direct comparison.

## Earlier selected-send comparison

The [selected-send comparison](runs/selected-send-copy-2026-10-28.md) measures
the copy-accounting and ordering cut against the borrowed-context parent.
Independent repeats confirm higher whole-child CPU: ring +2.753% and gen_server
+3.055%, with disjoint ranges. Instructions increase about 0.71% and 0.48%.
Command peak RSS rises by about 20 MiB. A held-startup probe attributes most of
that difference to executable file-backed residency; it does not establish
per-process heap growth or a cause in message storage.

This earlier native comparison also finds separated, slower raw and typed
service rows and Fiber control. Other native ranges overlap; no native gain
is qualified. Its historical CPU comparison costs 4.043x for ring and 5.362x
for gen_server against the reconstruction. The dated report preserves each
product and method; full transaction, density, scaling and original-metric
recovery remain required.

## Earlier focused comparisons

The [borrowed dispatcher context comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-borrowed-dispatcher-context)
measures a later product than the complete screen below. Ring uses 3.240% less
whole-child CPU than its matched parent, with disjoint ranges and all paired
observations improving. gen_server and external-call CPU ranges overlap, so
their median changes do not qualify gains. Instruction ranges are disjoint in
the improving direction for all three. No historical comparison was measured
for this candidate; command peak RSS is not density.

The preceding [joined ETF list comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-etf-list-traversal)
and [ETF frame admission comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-etf-frame-admission)
qualify their own frozen products. Their focused gains and historical ETF
comparisons do not refresh the complete basket. The joined-list product's
direct historical ETF comparison costs 6.307x CPU; that row has not been
remeasured on the context product.

The preceding [Young-only collection control](runs/young-only-collection-2026-10-27.md)
compares the published collector with its preceding ordinary release. For 256
confirmed Minor requests with fixed 32-cell temporary batches, whole-child CPU
falls 14.72%, 70.36% and 87.27% at 1,024, 32,768 and 262,144 retained Old
list cells. In a separate matched comparison, removing redundant vacant-tail
validation reduces CPU by a further 12.24%, 14.18% and 36.54% against that
collector. Setup CPU ranges overlap in both campaigns. Remaining work grows
with the retained list; Young capacity, initialization and per-round overhead
need further attribution. These are whole-child controls, not isolated GC
latency or proof of Old-size independence. The latest historical CPU basket
remains above its reference; recovery is not established.

The preceding [cold detach storage comparison](runs/cold-detach-operation-core-2026-10-27.md)
found lower whole-child CPU for ring, gen_server, external call and ETF against
its own parent, and lower native batch time on its maintained controls. Its
matched historical controls still exceed the pre-C1/C3 CPU reference: ring
4.09x, gen_server 5.15x, ETF 8.73x, external call 2.47x, long append 1.71x
and short append 5.91x. These describe that older frozen product, not the new
collector. Command peak RSS is not parked-process density.

The published scalar tuple-copy and cold ACCEPT storage cuts pass independent
reviews, affected checks and the complete workspace sweep: 10,952 passed,
165 skipped, no failures. The integration gate's generated-lock failure is
resolved by actual application assemblies and a passing focused lock check;
its other stages pass. The transaction-law target enforces all original
allocation ceilings: ring 2.2 against 2.5, self-send 1.8 against 5, gen-call
42.1 against 52. These are optimized-test controls. The active classic ACCEPT
control has overlapping CPU ranges for one and 32 calls. At 100,000 empty parked BEAM workers, same-child marginal PSS falls
from 41.811 to 34.881 KiB per worker against the compact parent across three
paired campaigns. At 10,000 workers, retained-float and mixed-tuple PSS also
falls with disjoint ranges. Native, post-peak and historical density remain
open. Final DREAM/erly preflights, wider lifecycle qualification and original
recovery remain open.

## Latest complete CPU screen

The [October 27 refresh](runs/runtime-cost-refresh-2026-10-27.md) compares the
published vacant-tail deletion product with the reconstructed pre-C1/C3 product.
All seventeen retained CPU commands cost more than the historical product. Each
uses seven A/A pairs and seven alternating A/B pairs, complete pinned-OTP output
agreement and full counter coverage. Every historical/current CPU range is
disjoint, with higher current cost.

| Selected workload | CPU cost vs historical |
| --- | ---: |
| Ring, 1,000 x 750K | 4.117x |
| gen_server, 300K | 5.347x |
| Append, 200M with `[0]` | 1.691x |
| External call, 100M | 2.447x |
| ETF roundtrip, 500 | 7.829x |
| Mutual recursion, 40 | 1.212x |

Cost is current divided by historical; lower is better. No measured command
reaches historical CPU parity. The dated report contains all seventeen rows,
frozen product and input identities, and the method.

The historical executable is a source/build-class reconstruction, not the
original August executable. Whole-child CPU includes startup and shutdown;
user hardware counters include the common wrapper and child. Neither is the
original startup-subtracted metric. Pinned OTP supplies the complete correctness
answer here, not a timed performance leg. Command peak RSS is not density.

## Attributed work

An earlier ordinary-release gen_server profile identified unconditional
stack probing in owner-transfer service, before it tests for actual custody.
Source and debug-layout inspection also find large repeated detach state in
inactive operation holders and terminal cleanup. The reviewed and measured ownership cut
admits shared operation storage once and preserves typed transfer and
post-lease cancellation. A private service leaf keeps its large frame behind
the actual migration-home check. Preserve quiet online acknowledgements, halt, refusal, panic containment
and actual migration behavior in further changes.

The [earlier append forwarding](runs/reader-bound-forwarding-2026-10-24.md)
and [native-child](runs/native-child-body-2026-10-25.md) improvements qualify
their frozen products. Their numbers do not describe the newer ownership
batch, cancel its regressions, or establish recovery.

## Remaining coverage

The [post-Wave-6 inside-out runtime qualification](runs/post-wave6-inside-out-qualification-2026-11-22.md)
refreshes startup-subtracted CPU counters, wall microbenchmarks, paired compute
slopes, opcode slopes, idle process memory density, socket/TLS, compression,
timers, NIF surfaces, daemon multi-scheduler counters, Erlang distribution, and
Phoenix LiveView TLS WebSocket load across `+S1`, `+S4`, and `+S32` on the
unified `dreamvm-core-*` release binary.

Remaining recovery work centers on the open `Pass 3` gaps: cons-spine minor-GC
scanning (`sieve` `11.88x` wall), closing the remaining `factorial(50K)` margin
(`1.62x -> <= 1.5x` wall) and `100,000`-worker idle density (`5.629 -> <= 3.0 KiB`
PSS), fused multi-segment `BsMatch` bounds checks (`binary_parse` `4.23x` ins),
native-to-native Cranelift call conventions so non-tail `fib`, `mutual`,
`callext`, and `callext_bif` avoid `StepOutcome` / `RAW_KIND_MODULE_SWITCH`
trampolines, inline `ActorHot` monitor/demonitor allocation (`gen_server`
`2.93x` wall) and Cranelift `counters:add/3` lowering, stateless AES-GCM key
schedule reuse (`crypto_aead` `2.85x` ins), and compounding those inner-ring
gains across Elixir/Phoenix LiveView `pingpong` and `saturation` (`5.71x` to
`7.47x` OTP). Same-VM warm Mix rebuilds and physical post-peak allocator shrink
remain separate boundaries. The [recovery lessons](c1-c3-recovery-lessons.md),
[performance plan](../plans/otp-performance-gap-closure.md), and
[inside-out optimization map](inside-out-optimization-map.md) own the next work.
