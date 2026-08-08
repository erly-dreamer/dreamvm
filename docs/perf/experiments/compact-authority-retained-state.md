# Compact-authority retained-state evidence

- **Lever**: Account exact retained owner and collection-capacity bytes for
  each compact code-authority candidate at explicit lifecycle populations.
- **Status**: Landed structural evidence. No candidate is selected.
- **Current state**: The safe RA-7 shadow exposes a checked aggregate packet.
  A focused example constructs all lifecycle observations and prints that
  packet without changing production code.
- **Attribution target**: Accounted retained-state bytes, decomposed into one
  shared table allocation and live authority owners. This is a load-tolerant
  structural denominator, not a wall-clock or host-memory measurement.
- **Safe/unsafe**: Safe Rust under the non-production
  `code-lifetime-tournament` feature.

## Question and boundary

The compact-authority tournament needs a repeatable answer to a narrow
question: for the known Rust values retained by one candidate, how many bytes
belong to the shared table capacities and how many belong to explicit live
authority owners at a stated population?

The packet answers that question from `size_of` layouts, actual vector
capacities, lock-consistent holder ledgers, and checked population
multiplication. It does not sample the host. In particular, its totals are not:

- RSS, proportional set size, or whole-VM memory;
- allocator headers, usable-size rounding, or `Arc` control blocks;
- allocation-time or allocator-transient peaks;
- latency, throughput, lock traffic, cache locality, or reference-count work;
  or
- a production selection, ranking, or winner declaration.

Host load does not affect these structural values, so this experiment does not
require a quiet host. Layout values are target products and should be
recaptured after a relevant Rust layout, target, or representation change.

## Constructed observation

[`compact_authority_tournament_packet.rs`](../../../crates/dreamvm-jit-cranelift/examples/compact_authority_tournament_packet.rs)
creates identical work for `Compact16`, `Wide24`, and `Heap8` VM-local tables:

1. Capture an empty table.
2. Publish two modules.
3. Acquire one active, suspended, exit-record, statepoint, and
   exact-generation authority from the first generation.
4. Reload that module with a second generation.
5. Hard-purge the old generation.
6. Begin close while the five old-generation authorities remain live.
7. Release those authorities and capture the closed table.

The aggregate packet projects four explicit populations. It allocates rows,
not simulated VMs or holders.

| Ordinal | Phase | VMs | Authorities per VM |
| ---: | --- | ---: | --- |
| 0 | empty | 1 | none |
| 1 | reloaded | 1 | one of each authority kind |
| 2 | reloaded | 2 | one of each authority kind |
| 3 | reloaded | 1 | 1,000,000 suspended authorities |

A second capture repeats the same work under another VM identity. Equality of
the population rows, together with distinct table identities, demonstrates
that density accounting is VM-neutral while binding authority stays VM-local.

## Run and read the packet

Run from the workspace root:

```console
cargo run -p dreamvm-jit-cranelift \
  --features code-lifetime-tournament \
  --example compact_authority_tournament_packet
```

No quiet-host preparation is needed. Read the output in this order:

- `packet` states the schema, non-selection posture, quiet-host requirement,
  conservation result, and row cardinality.
- `phase` records the actually constructed table at each lifecycle checkpoint.
  Capacity fields are retained vector extents, not initialized-byte counts or
  RSS.
- `row` is a checked projection for one explicit population. `shared_bytes`
  adds the table payload and segment, slot, free-slot, and route capacities
  once. `holder_bytes` adds outer owner values and unique `Heap8` cell payloads.
  `holder_arc_subset_bytes` is descriptive and is not added again.
- `unavailable` names the two byte categories Rust cannot expose exactly for
  the row. `excluded` names the wider classes the packet intentionally does
  not claim.
- `isolation` proves deterministic replay and separate VM-local binding-table
  identity without turning identity into a density input.

Every packet and phase must report `conserves=true`. The 1,000,000-suspended
row is checked multiplication of one observed layout. It does not construct a
million authorities and does not measure the time needed to do so.

## Recorded x86_64 Linux output

The current x86_64 Linux development host on 2026-08-08 reports:

```text
packet schema=compact_authority_accounted_retained_state_v1 selected=false quiet_host_required=false conserves=true populations=4 candidates=3 rows=12
```

The lifecycle observations are:

| Candidate | Phase | Routes | Bindings | Holders | Segment cap | Slot cap | Free-slot cap | Route cap | Holder bytes | Accounted bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| compact16 | empty | 0 | 0 | 0 | 48 | 0 | 64 | 128 | 0 | 840 |
| compact16 | published | 2 | 2 | 0 | 48 | 544 | 64 | 128 | 0 | 1,384 |
| compact16 | reloaded | 2 | 3 | 5 | 48 | 544 | 64 | 128 | 88 | 1,472 |
| compact16 | purging | 2 | 3 | 5 | 48 | 544 | 64 | 128 | 88 | 1,472 |
| compact16 | closing | 2 | 1 | 5 | 48 | 544 | 64 | 128 | 88 | 1,472 |
| compact16 | closed | 2 | 0 | 0 | 48 | 544 | 64 | 128 | 0 | 1,384 |
| wide24 | empty | 0 | 0 | 0 | 48 | 0 | 64 | 192 | 0 | 912 |
| wide24 | published | 2 | 2 | 0 | 48 | 544 | 64 | 192 | 0 | 1,456 |
| wide24 | reloaded | 2 | 3 | 5 | 48 | 544 | 64 | 192 | 128 | 1,584 |
| wide24 | purging | 2 | 3 | 5 | 48 | 544 | 64 | 192 | 128 | 1,584 |
| wide24 | closing | 2 | 1 | 5 | 48 | 544 | 64 | 192 | 128 | 1,584 |
| wide24 | closed | 2 | 0 | 0 | 48 | 544 | 64 | 192 | 0 | 1,456 |
| heap8 | empty | 0 | 0 | 0 | 48 | 0 | 64 | 128 | 0 | 840 |
| heap8 | published | 2 | 2 | 0 | 48 | 544 | 64 | 128 | 0 | 1,384 |
| heap8 | reloaded | 2 | 3 | 5 | 48 | 544 | 64 | 128 | 104 | 1,488 |
| heap8 | purging | 2 | 3 | 5 | 48 | 544 | 64 | 128 | 104 | 1,488 |
| heap8 | closing | 2 | 1 | 5 | 48 | 544 | 64 | 128 | 104 | 1,488 |
| heap8 | closed | 2 | 0 | 0 | 48 | 544 | 64 | 128 | 0 | 1,384 |

All byte columns are bytes. Accounted bytes include each candidate's table
payload, which is 600 for `Compact16` and `Heap8` and 608 for `Wide24`, in
addition to the displayed shared capacities and holder bytes.

The explicit population rows are:

| Ordinal | Candidate | VMs | Routes | Bindings | Live holders | Table payload | Segment cap | Slot cap | Free-slot cap | Route cap | Shared bytes | Outer bytes | Heap-cell bytes | Arc subset | Holder bytes | Accounted bytes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | compact16 | 1 | 0 | 0 | 0 | 600 | 48 | 0 | 64 | 128 | 840 | 0 | 0 | 0 | 0 | 840 |
| 0 | wide24 | 1 | 0 | 0 | 0 | 608 | 48 | 0 | 64 | 192 | 912 | 0 | 0 | 0 | 0 | 912 |
| 0 | heap8 | 1 | 0 | 0 | 0 | 600 | 48 | 0 | 64 | 128 | 840 | 0 | 0 | 0 | 0 | 840 |
| 1 | compact16 | 1 | 2 | 3 | 5 | 600 | 48 | 544 | 64 | 128 | 1,384 | 88 | 0 | 32 | 88 | 1,472 |
| 1 | wide24 | 1 | 2 | 3 | 5 | 608 | 48 | 544 | 64 | 192 | 1,456 | 128 | 0 | 32 | 128 | 1,584 |
| 1 | heap8 | 1 | 2 | 3 | 5 | 600 | 48 | 544 | 64 | 128 | 1,384 | 72 | 32 | 32 | 104 | 1,488 |
| 2 | compact16 | 2 | 4 | 6 | 10 | 1,200 | 96 | 1,088 | 128 | 256 | 2,768 | 176 | 0 | 64 | 176 | 2,944 |
| 2 | wide24 | 2 | 4 | 6 | 10 | 1,216 | 96 | 1,088 | 128 | 384 | 2,912 | 256 | 0 | 64 | 256 | 3,168 |
| 2 | heap8 | 2 | 4 | 6 | 10 | 1,200 | 96 | 1,088 | 128 | 256 | 2,768 | 144 | 64 | 64 | 208 | 2,976 |
| 3 | compact16 | 1 | 2 | 3 | 1,000,000 | 600 | 48 | 544 | 64 | 128 | 1,384 | 16,000,000 | 0 | 8,000,000 | 16,000,000 | 16,001,384 |
| 3 | wide24 | 1 | 2 | 3 | 1,000,000 | 608 | 48 | 544 | 64 | 192 | 1,456 | 24,000,000 | 0 | 8,000,000 | 24,000,000 | 24,001,456 |
| 3 | heap8 | 1 | 2 | 3 | 1,000,000 | 600 | 48 | 544 | 64 | 128 | 1,384 | 8,000,000 | 16,000,000 | 8,000,000 | 24,000,000 | 24,001,384 |

Each row reports the unavailable byte categories
`AllocatorHeadersAndUsableSizeRounding` and
`ArcControlBlockAndAlignment`. The packet separately excludes:

```text
AllocatorHeadersAndUsableSizeRounding
ArcControlBlockAndAlignment
AllocatorTransientPeak
CallerOwnedTableHandles
PublicationTokensWithoutLiveCensus
BindingReferencesWithoutLiveCensus
WholeVmOrSystemMemory
HostGlobalRssTimingAndThroughput
```

The VM-isolation tail is:

```text
isolation deterministic=true same_populations=true same_rows=true
isolation candidate=compact16 first_table_vm=501 second_table_vm=502 distinct_table=true
isolation candidate=wide24 first_table_vm=501 second_table_vm=502 distinct_table=true
isolation candidate=heap8 first_table_vm=501 second_table_vm=502 distinct_table=true
```

These values establish a retained-state baseline for later design work. Any
selection still requires the separate correctness, throughput, contention,
and production-ownership gates in the
[code-lifetime protocol tournament](code-lifetime-tournament.md).
