# Process-table boxing

Status: rejected as a standalone process-table representation (historical
pre-Wave-6 `dreamvm-process` experiment; `dreamvm-core-actor` now owns actor
slots).

The resident-process design considered storing each `Process` behind a `Box`
so hash-table growth would move pointers rather than full process records. The
prototype changed only `LocalPidMap`; public behavior and the scheduler path
were otherwise identical.

Criterion table-admission measurements showed the tradeoff clearly:

| Spawn batch | By value | Boxed | Result |
| --- | ---: | ---: | --- |
| 1 | 284 ns | 746 ns | 2.6× elapsed time |
| 64 | 12.0 µs | 14.4 µs | 20% slower |
| 256 | 51.8 µs | 51.5 µs | neutral |
| 1024 | 224 µs | 210 µs | 6.2% faster |

Moving smaller values during hash-table growth could explain the large-batch
crossover, but the benchmark did not isolate growth from allocation and cache
effects. Every process does pay a separate allocation, and ordinary access
adds a pointer indirection. Matched release counter runs also moved in the
wrong direction: ring executed 9.397 billion net instructions boxed versus
9.360 billion by value, while `gen_server` was effectively flat at 36.653
billion versus 36.620 billion. Cycle readings were noisy and did not show a
repeatable win. A 1,000-process RSS probe was below page-level measurement
stability and was not used for the verdict.

The admission medians came from:

```bash
cargo bench -p dreamvm-process --bench spawn_footprint -- process_table_spawn
```

The release counters used the same source tree and toolchain, one by-value and
one boxed release binary, with:

```bash
WORKLOADS="ring gen_server" REPEAT=3 \
  DREAM_CLI_BIN=/path/to/dreamvm scripts/perf-counters.sh
```

The mechanical prototype changed `LocalPidMap`'s value from `Process` to
`Box<Process>`, boxed on insertion, moved the value out on removal, and mapped
all borrowed accessors through `Box::as_ref` or `Box::as_mut`. It was never
committed because the acceptance workloads rejected it; these steps reproduce
the complete representation change.

DREAM keeps the by-value table. A later safe resident-checkout prototype moved
the running `Process` out of the hash map at slot entry, kept it visible through
the table facade, and restored it at slot exit. The complete process and
scheduler suites passed, but matched release counters rejected the transfer:

| Workload | By-value table | Resident checkout | Change |
| --- | ---: | ---: | ---: |
| `fib` | 3.529B instructions | 3.530B | neutral |
| ring | 9.360B instructions | 10.847B | 15.9% worse |
| `gen_server` | 36.614B instructions | 36.786B | 0.5% worse |

These are boot-subtracted `REPEAT=5` counter medians from otherwise matched
release binaries. The ring result is large and repeatable: moving the roughly
856-byte lifecycle record out of and back into the map on every short process
slot costs much more than the current-process probes it avoids. Cycle readings
also moved in the wrong direction for ring, but instruction counts are the
verdict because they are stable on this host.

Neither boxing nor per-slot by-value checkout should be reintroduced without a
materially different ownership representation and new workload evidence. Work
on this boundary should prefer small slot snapshots, fewer table calls, or a
dense/indexed representation that does not copy the lifecycle record twice per
slot.
