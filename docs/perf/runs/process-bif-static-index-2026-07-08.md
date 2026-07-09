# Process BIF Static Index - 2026-07-08

## Question

After the monitor option fast path, the focused gen_server profile still showed
generic process-BIF dispatch work under `op_call_ext`. Direct `call_ext` sites
already carry a cached `process_bif_index`, but dynamic dispatch fallbacks still
called `ProcessBifTable::lookup`. That lookup used an owned
`(String, String, u32)` key, allocating two strings per lookup.

OTP's BIF dispatch is indexed by atoms and export entries, not by allocating
module/function strings on hot lookup. DREAM can keep the existing dispatch
contract while making the process-BIF index use static registration names.

## Change

`ProcessBifTable` now stores a nested static-string index:

```text
module -> function -> arity -> slot
```

The registry entries already carry `&'static str` module and function names, so
table construction stores those names directly and `lookup(&str, &str, u32)`
does not allocate. The dispatch API and cached `process_bif_index` behavior are
unchanged.

## Focused A/B

Baseline is the committed monitor-fast release binary saved as
`/tmp/dreamvm-before-demonitor-flush-empty-gates`. Current is the rebuilt
release binary with frame pointers.

Wall checks used `hyperfine`.

| Workload | Binary | Mean | Range |
| --- | --- | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 776.3 ms +/- 7.9 ms | 763.5-791.1 ms |
| `ping_pong_bench:run/1 100000` | current | 752.9 ms +/- 12.3 ms | 736.2-775.9 ms |
| `ring:run/2 1000 50000` | before | 68.6 ms +/- 9.9 ms | 61.3-93.9 ms |
| `ring:run/2 1000 50000` | current | 71.1 ms +/- 8.7 ms | 62.2-87.5 ms |
| `rec_mutual:mf/1 40` | before | 864.6 ms +/- 11.1 ms | 849.7-882.5 ms |
| `rec_mutual:mf/1 40` | current | 880.7 ms +/- 29.0 ms | 856.8-945.5 ms |

Hardware counters used
`perf stat -x, -r 7 -e cycles,instructions,branches,branch-misses`.

| Workload | Binary | Cycles | Instructions | Branches | Branch misses | Elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 3.8204B | 11.1764B | 1.9331B | 2.026M | 780.34 ms |
| `ping_pong_bench:run/1 100000` | current | 3.7179B | 10.9485B | 1.8748B | 1.951M | 758.15 ms |
| `ring:run/2 1000 50000` | before | 303.150M | 803.800M | 136.493M | 453.4K | 74.86 ms |
| `ring:run/2 1000 50000` | current | 308.351M | 802.430M | 136.325M | 441.0K | 83.40 ms |
| `rec_mutual:mf/1 40` | before | 4.3454B | 21.4815B | 4.0328B | 10.566M | 877.29 ms |
| `rec_mutual:mf/1 40` | current | 4.3690B | 21.4447B | 4.0245B | 10.320M | 886.92 ms |

## Profile Check

Fresh current profile:

```text
/tmp/dreamvm-genserver100k-process-bif-index.data
```

`ProcessBifTable::lookup` still samples because it now performs nested
allocation-free map lookups, but the counter signal shows the removed work:
`ping_pong_bench:run/1 100000` retires about 228M fewer instructions and 58M
fewer branches.

## Decision

Keep.

The intended gen_server row improves clearly by both runtime and counters.
`ring` and `rec_mutual` are mixed on cycles and wall time, but both retire fewer
instructions/branches. This should stay because it removes an allocation shape
that OTP does not have, and the clear process-row win is larger than the noisy
control movement.

## Validation

- `cargo test -p dreamvm-bif-erlang process_bif_table_lookup`
- `cargo test -p dreamvm-bif-erlang process_bif_index_resolution_matches_process_table_slots`
- `cargo check -p dreamvm-bif-erlang`
- `RUSTFLAGS='-Cforce-frame-pointers=yes' cargo build --release -p dreamvm-cli`
