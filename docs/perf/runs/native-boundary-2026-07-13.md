# Native Rust boundary benchmark, 2026-07-13

These runs validate the maintained `dreamvm-native` boundary benchmark against
the public facade. The first run replaced the old composed native-service
estimate and exposed a typed-service wakeup defect. The second run verified the
fix. Both ran on a shared development host; neither is a quiet-host baseline or
a comparison with C BEAM.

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

### Initial diagnostic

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

### Idle-wake verification rerun

The same optimized command and workload were run after the trusted host-effect
sender began notifying the parked scheduler. Criterion's point estimates were:

| Shape | Codec-only time | Codec-only throughput |
| --- | ---: | ---: |
| control | 621.51 ns | 1.609 million operations/s |
| shared binary, 64 KiB | 744.54 ns | 1.343 million operations/s |

| Service | Shape | Time per eight-call batch | Individual-call throughput |
| --- | --- | ---: | ---: |
| typed gen_server | control | 25.614 us | 312.3 thousand calls/s |
| typed gen_server | shared binary, 64 KiB | 66.458 us | 120.4 thousand calls/s |
| async task | control | 28.406 us | 281.6 thousand calls/s |
| async task | shared binary, 64 KiB | 29.640 us | 269.9 thousand calls/s |
| thread | control | 24.174 us | 330.9 thousand calls/s |
| thread | shared binary, 64 KiB | 22.896 us | 349.4 thousand calls/s |
| fiber | control | 30.170 us | 265.2 thousand calls/s |
| fiber | shared binary, 64 KiB | 32.166 us | 248.7 thousand calls/s |

The host was still shared and several confidence intervals were wide. Changes
among the codec and bare-home rows are noise until reproduced on a quiet host.
The typed-service change is different in scale: the control estimate fell from
1.2688 ms to 25.614 us, about 49.5 times lower, and the shared-binary estimate
fell from 1.7747 ms to 66.458 us, about 26.7 times lower.

## Findings

The benchmark executes every public service path end to end and makes the
codec-only portion visible beside it. The first run's millisecond typed-service
gap was a lost scheduler wake, not an inherent callback-service cost.

The request half already used bounded external ingress and notified the
scheduler. The typed callback ran on a Tokio host task and queued its reply on
the trusted `HostOp` channel, but that sender did not notify the scheduler. If
the callback finished after the scheduler parked, the reply waited for
`SchedulerRuntime`'s one-millisecond backstop. Async, thread, and fiber services
reply through `Node`, whose external-ingress sender already carried the wake.

A deterministic regression holds the typed callback until the scheduler has
entered a multi-second idle park, then releases it and requires the reply before
the backstop. It failed before the notifying trusted sender and passes with it.
The rerun removes the millisecond step and puts the typed control row in the
same range as the bare homes, confirming the traced cause without relying on
benchmark timing alone.

The bare-home results are close enough, and the host noisy enough, that their
ordering is not useful. Choose among those homes for async, blocking, or
straight-line fiber behavior, then measure the application workload. A quiet
run with a latency histogram is still required before making tail-latency or
capacity claims.
