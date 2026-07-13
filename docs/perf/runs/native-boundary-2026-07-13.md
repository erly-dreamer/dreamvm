# Native Rust boundary benchmark, 2026-07-13

This run validates the maintained `dreamvm-native` boundary benchmark against
the public facade. It replaces the old composed native-service estimate with
observed end-to-end calls. It is a diagnostic run on a shared development host,
not a quiet-host baseline or a comparison with C BEAM.

## Method

Command:

```console
cargo bench -p dreamvm-native --bench native_boundary -- --discard-baseline --noplot
```

The benchmark used Cargo's optimized bench profile, rustc 1.94.0, and an AMD
Ryzen AI Max+ 395 host with 16 cores and 32 hardware threads. Other agent work
was present during sampling. The VM and workload configuration was:

- one fresh single-scheduler VM per service row;
- one resident service;
- a four-worker Tokio runtime lent to DREAM;
- eight concurrent caller tasks, each keeping one call in flight;
- the public `ProcessHandle::call` path with a five-second timeout;
- a small control tuple and a 64 KiB binary retained as `OwnedTerm`; and
- an echo handler with no useful work.

Each Criterion sample created and joined the eight caller tasks once, then
amortized that setup across its calls.

Boot, service spawn, smoke calls, and shutdown were outside the timed sections.
The time shown for a service is Criterion's estimate for one steady-state batch
of eight completed calls. Throughput counts individual calls. These numbers do
not contain per-call percentiles.

## Results

Codec-only rows perform request encode/decode and reply encode/decode:

| Shape | Time estimate | Throughput estimate |
| --- | ---: | ---: |
| control | 452.32 ns | 2.211 million operations/s |
| shared binary, 64 KiB | 777.05 ns | 1.287 million operations/s |

Complete resident-service round trips:

| Service | Shape | Time per eight-call batch | Individual-call throughput |
| --- | --- | ---: | ---: |
| typed gen_server | control | 1.2688 ms | 6.305 thousand calls/s |
| typed gen_server | shared binary, 64 KiB | 1.7747 ms | 4.508 thousand calls/s |
| async task | control | 22.419 us | 356.8 thousand calls/s |
| async task | shared binary, 64 KiB | 27.776 us | 288.0 thousand calls/s |
| thread | control | 20.548 us | 389.3 thousand calls/s |
| thread | shared binary, 64 KiB | 19.169 us | 417.3 thousand calls/s |
| fiber | control | 29.825 us | 268.2 thousand calls/s |
| fiber | shared binary, 64 KiB | 32.751 us | 244.3 thousand calls/s |

The shared-binary rows deliberately retain an encoded binary rather than decode
it into `Bytes`, whose owned codec would copy into a `Vec<u8>`. They measure the
term-sharing path and are not a claim that every binary protocol is independent
of payload size.

## Findings

The benchmark executes every public service path end to end and makes the
codec-only portion visible beside it. The typed gen_server row is separated
from the three bare homes by roughly the scheduler's millisecond idle-park
scale. That is large enough to investigate, but this run does not prove the
wakeup path is the cause. The follow-up is recorded in the interop backlog.

The bare-home results are close enough, and the host noisy enough, that their
ordering is not useful. Choose among those homes for async, blocking, or
straight-line fiber behavior, then measure the application workload. A quiet
run with a latency histogram is still required before making tail-latency or
capacity claims.
