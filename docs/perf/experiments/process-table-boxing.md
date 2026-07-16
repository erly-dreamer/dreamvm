# Process-table boxing

Status: rejected as a standalone process-table representation.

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

DREAM keeps the by-value table. Resident checkout remains worth prototyping,
but it must be measured as a complete transfer-and-use path that removes the
repeated table probes. Boxing alone is not a prerequisite and should not be
reintroduced without new evidence from that complete path.
