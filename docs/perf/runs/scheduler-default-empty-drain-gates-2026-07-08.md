# Scheduler default-empty drain gates, 2026-07-08

## Question

After the scheduler observability gate, the hot compute rows still paid for
default-disabled diagnostics and empty scheduler drains on every slot. The
tail profile still showed environment checks, socket and inet drain calls, the
port drain, and the OS-signal drain even when the workload had no such events.

Can those paths become cheap disabled-default gates, and can the scheduler skip
the larger drain calls entirely when no event is queued?

## Change

- Reuse the cached unsafe-arena leak-poison gate in scheduler diagnostics
  instead of calling `std::env::var_os("DREAMVM_GC_LEAK_POISON")` on hot slot
  and GC paths.
- Track registered socket count in `SocketDeliveryRegistry` so compute slots
  skip the registry lock and socket scan when no sockets are registered.
- Track queued completion count in `InetAsyncInbox`, and use that count for
  `len`, `drain`, and `drain_where` empty fast paths.
- Track queued OS-signal events and gate the scheduler call site before
  calling the drain.
- Track pending port owner-delivery messages across OS ports and ram-file
  ports, and gate the scheduler call site before calling `drain_port_messages`.

## Wall Time

Interleaved release A/B against the pre-change scheduler-observability binary,
9 rounds:

| Row | Baseline min | Baseline median | Current min | Current median |
| --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | 393 ms | 399 ms | 383 ms | 387 ms |
| `rec_mutual:mf/1 36` | 239 ms | 240 ms | 232 ms | 234 ms |
| `jit_tailchain:run/1 100000000` | 375 ms | 379 ms | 367 ms | 372 ms |

Outputs matched on every row.

## Counters

`perf stat -r 3 -e cycles,instructions,branches,branch-misses`:

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.9778B | 6.8120B | 1.1996B | 3.8965M |
| `fib:fib/1 37` | current | 1.9024B | 6.6346B | 1.1583B | 3.3648M |
| `rec_mutual:mf/1 36` | baseline | 1.1743B | 4.4819B | 0.7786B | 1.8868M |
| `rec_mutual:mf/1 36` | current | 1.1530B | 4.3654B | 0.7512B | 1.9052M |
| `jit_tailchain:run/1 100000000` | baseline | 1.8925B | 10.0142B | 1.6814B | 1.0741M |
| `jit_tailchain:run/1 100000000` | current | 1.8551B | 9.8720B | 1.6483B | 1.0940M |

## Profile Check

Current `jit_tailchain:run/1 100000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_ping_2_fused_0` | 29.32% |
| `jit_pong_2_fused_1` | 28.30% |
| scheduler `run_one` | 14.71% |
| `CraneliftLeafJit::try_call` | 2.93% |
| `__vdso_clock_gettime` | 1.48% |
| `Dispatcher::try_jit_local_leaf` | 1.34% |
| `Dispatcher::run_slot` | 1.18% |

`getenv` / `CStr`, `PortTable::drain_port_messages`, and
`os_signal_inbox::drain` are no longer in the visible top rows.
`SocketDeliveryRegistry::drain_where` is down to 0.17%, and
`InetAsyncInbox::drain_where` is down to 0.10%.

The remaining slot-boundary rows are generated-code handoff, scheduler
`run_one`, thread-local registry setup and cleanup, `DistInboxReceiver::drain`,
`CrossSched::Receiver::drain`, and remaining clock calls.

## Decision

Keep.

This removes default-empty work across all three compute rows. Wall time and
hardware counters move together, and the profile confirms the target rows have
either disappeared or dropped to noise.
