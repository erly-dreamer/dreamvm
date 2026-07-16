# Native Rust boundary comparison, 2026-07-15 and 2026-07-16

This shared-host diagnostic compares the direct typed gen-server boundary with
the raw ETF callback boundary on the same request protocol. It also caught and
verified a fiber wake regression. This is not a quiet-host release baseline or
a comparison with C BEAM.

## Method

The comparison used the maintained benchmark in its optimized bench profile:

```console
cargo bench -p dreamvm-native --bench native_boundary -- --discard-baseline --noplot
```

The host was an AMD Ryzen AI Max+ 395 with 16 cores and 32 hardware threads,
running rustc 1.94.0. Other agent work was active. Each service had a fresh
single-scheduler VM. Eight Tokio caller tasks each kept one call in flight
against one resident service. Boot, spawn, smoke calls, and shutdown were
outside the timed sections.

The raw service was intentionally minimal: it returned the ETF request by value
because the request and reply types have the same wire shape. The typed service
decoded `BoundaryCall`, selected the matching `BoundaryReply`, and encoded it.
Both used the public `ProcessHandle::call` path. The control request was a small
tagged tuple. The binary request carried a 64 KiB binary as `OwnedTerm`.

## Direct-boundary results

Point estimates from the 100-sample diagnostic run:

| Path | Control, eight-call batch | Control throughput | Shared binary, eight-call batch | Shared-binary throughput |
| --- | ---: | ---: | ---: | ---: |
| Codec only | 460.70 ns | 2.171 M operations/s | 752.84 ns | 1.328 M operations/s |
| Raw gen_server | 32.413 us | 246.8 K calls/s | 48.688 us | 164.3 K calls/s |
| Typed gen_server | 29.443 us | 271.7 K calls/s | 29.222 us | 273.8 K calls/s |
| Async task | 25.672 us | 311.6 K calls/s | 34.894 us | 229.3 K calls/s |
| Thread | 27.401 us | 292.0 K calls/s | 28.363 us | 282.1 K calls/s |

Confidence intervals were wide enough that the small control-path ordering is
not meaningful. Raw and typed control calls occupy the same range. The binary
result is large enough to interpret: the raw point estimate is 1.67 times the
typed estimate even though the raw callback does less application work. The
typed binary estimate is effectively flat against its control estimate.

The traced ownership path explains that difference. `ProcessHandle::call`
encodes the request, detaches the alias-form envelope, crosses bounded ingress,
and decodes the detached reply for every row. Mailbox copies retain DREAM
binary backing. The typed service borrows the DREAM request directly; decoding
and re-encoding an `OwnedTerm` retain that backing. The regression test
`owned_binary_keeps_one_arc_backing_across_the_typed_call_path` asserts pointer
identity across a complete typed call.

The raw service recursively converts the inbound DREAM envelope to an ETF tree.
That allocates container vectors and copies binary bytes. Parsing the raw
gen-call envelope clones its ETF request, including another owned binary copy,
and converting the reply back to DREAM copies the binary once more. This work
is inherent in the current raw callback contract, while the typed contract no
longer bakes it in.

The codec-only estimate is under one microsecond while complete service
throughput is around 0.16 to 0.31 million calls per second on this run. Do not
subtract the codec estimate from an eight-caller batch and call the remainder
`Node` latency: the full row also includes caller-task setup, ingress, mailbox
delivery, scheduling, callback dispatch, alias routing, and reply delivery.

## Fiber regression and fix

The first complete run produced 20.679 ms for fiber control and 20.513 ms for
the shared binary, roughly three orders of magnitude outside every other home.
A 30-sample isolated rerun reproduced 25.157 ms and 24.233 ms. Removing local
call-monitor bookkeeping diagnostically did not remove the delay, ruling out
the newly completed monitored-call contract.

The fiber yields after `reply` so its scheduler can apply the send, records an
immediate result continuation, and republishes its trap. At that point the
bytecode run queue is empty, so `run_one` reports `Drained` even though
`Scheduler::has_pollable_traps()` is true. `SchedulerRuntime` ignored that
second signal and entered its one-millisecond idle park. A fiber call crosses
several such scheduler-side effects, compounding the backstop.

The runtime now parks only when the bytecode queue is drained *and* no trap is
pollable. A deterministic regression gives the runtime a 500 ms idle backstop
and requires a fiber reply within 250 ms. After the fix, a 50-sample isolated
run measured:

| Shape | Time per eight-call batch | Individual-call throughput | Improvement from first run |
| --- | ---: | ---: | ---: |
| control | 31.740 us | 252.1 K calls/s | 651x |
| shared binary, 64 KiB | 37.805 us | 211.6 K calls/s | 543x |

These estimates return the fiber to the same broad range as the other homes.
The ordering inside that range remains host noise; choose a home for its
scheduling contract and measure the application workload.

## Lifecycle rerun and profile

The benchmark was rerun after the monitored-call lifecycle work on July 16.
Point estimates from the first complete run were:

| Path | Control, eight-call batch | Shared binary, eight-call batch |
| --- | ---: | ---: |
| Codec only | 483.74 ns | 796.84 ns |
| Raw gen_server | 28.521 us | 31.956 us |
| Typed gen_server | 26.195 us | 29.908 us |
| Async task | 26.430 us | 28.642 us |
| Thread | 23.095 us | 28.163 us |
| Fiber | 35.594 us | 40.912 us |

The raw and typed control confidence intervals overlapped. The typed path had
no separate ordinary-call penalty to explain; the useful target was machinery
shared by every `ProcessHandle::call`.

Ten-second `perf` profiles of the raw and typed control rows used Criterion's
profiling mode and DWARF call graphs:

```console
perf record -F 999 -g --call-graph dwarf -- \
  target/release/deps/native_boundary-<hash> --bench \
  typed_gen_server/control --profile-time 10 --noplot --discard-baseline
```

Term copying and destruction, atom lookup, reference-count operations, and
callback dispatch were the largest named costs. The local monitored-alias
lifecycle was real but small: inserting, consuming, and removing its monitor
indexes accounted for roughly 2–3% of self samples in each profile. The raw
profile also contained ETF conversion and envelope parsing that the typed path
does not perform.

The alias registry kept the same monitor relationship in three places: the
alias-to-channel table, an alias-to-target table, and a target-to-aliases table.
The forward monitor table duplicated both the alias key and target already
associated with the one-shot channel. It also required another hash-table
insert and removal on every successful call.

The forward target now lives as private bookkeeping on `CompletionSender`; the
reverse target-to-aliases index remains for process-exit fan-out. Reply lookup
also removes the channel in one alias-table probe instead of probing and then
removing it. A focused Criterion A/B recreated the old two-index shape beside
the current implementation and timed monitored insert followed by reply
consumption. Two runs, with the order reversed, measured:

| Run | Previous two-index shape | Target beside sender | Change |
| --- | ---: | ---: | ---: |
| Previous first | 299.87 ns | 245.89 ns | -18.0% |
| Current first | 292.78 ns | 231.27 ns | -21.0% |

The diagnostic benchmark was removed after the comparison; the maintained
end-to-end benchmark and lifecycle correctness tests remain. This is a narrow
shared-call improvement, not a new public boundary. `CompletionSender`
constructors and behavior, the typed codec, direct-term
ownership, reply capabilities, timeout behavior, and server-down result remain
unchanged.

A second complete boundary run was not usable as an end-to-end before/after:
even the codec-only rows, which do not touch the alias registry, slowed by
16–32%, and all process homes showed similarly broad contention. The focused
result supports the data-structure change, while the profile bounds its likely
complete-call effect to the low single digits. A quiet-host run is still
required before making an overall throughput claim.

## Decision

Keep the direct typed design. It removes avoidable ETF allocation and binary
copying without a measurable control-message penalty, preserves the public
protocol and lifecycle contracts, and keeps shared terms shared. Keep the raw
surface for code that genuinely needs ETF access. Keep the simpler monitored
alias representation because it removes duplicate state and improves the
isolated lifecycle without changing those contracts. Do not complicate the
typed API to chase router-clone or tuple-wrapper costs that remain below the
noise of the complete boundary.
