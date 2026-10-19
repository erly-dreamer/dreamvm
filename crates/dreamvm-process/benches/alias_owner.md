# Shared process-alias owner cleanup

`alias_owner` runs fixed standalone process-layer work against one actual VM
PID directory and alias registry. It does not execute BEAM, run a scheduler
exit pipeline, or measure application throughput. Each worker constructs and
destroys its own `ProcessTable` on its pinned final 16 MiB-stack thread. A private
benchmark-only child module composes the original table fields with the existing
`ProcessState` shared-directory/shared-lease constructor. It claims no new term
domain or runtime ownership. `set_alias_registry` shares the original registry.
Pointer/domain/lease assertions check that topology. A parent table alone retains
the background residents and VM owners until all workers stop. The public
convenience sibling-table constructor claims a fresh term owner and is therefore
not used inside this already-established term domain.

The fixed inputs are in `alias_owner_inputs.json`. `total` is aggregate across
workers, not per worker. A four-worker row executes the same total work as its
one-worker peer. Environment inputs are:

| Variable prefix `DREAM_ALIAS_OWNER_` | Meaning |
| --- | --- |
| `WORK` | `halt` or `reply` |
| `CPUS` | One or four distinct allowed CPU IDs, comma separated |
| `TOTAL` | Aggregate operations, divisible by workers, maximum 65536 |
| `RETAINED` / `PREFILL` | Surviving and initial background process-alias counts |
| `TARGET_ALIASES` | Zero, one or 64 aliases for each halting target; one for reply |
| `RETAINED_OWNERS` | One (fixed matrix) or 64 (separate memory diagnostics) |

The production alias registry keeps an exact reverse process-owner cohort, so
exit and halt visit only aliases belonging to that owner. A reduced semantic
run can set `WORK=halt`, `CPUS=2`, `TOTAL=8`, `RETAINED=4096`,
`PREFILL=65536`, and `TARGET_ALIASES=0`, with the variable prefix above. Build
the normal-library bench with:

```sh
cargo build -p dreamvm-process --release --bench alias_owner --features alias-owner-bench
```
The owning entry rejects library `cfg(test)` and `test-observability`; Cargo artifact receipts must independently
prove the owning libraries are normal, optimized release libraries. The bench
driver's own Cargo test classification is not a library-profile proof.

Every background alias owner and halting/churning target is an actually reserved
and published bare standalone process. `halt` includes reserve/publication,
optional priority/reply alias admission, actual `remove_process_halted`, exact
resident/LiveSet retirement checks and per-target alias absence checks. `reply`
keeps a published target, repeatedly performs actual invisible reservation,
allocation-free commit, shared lookup and first-reply consumption, then really
halts that target. Four threads share the same read/write lock and admission
authority; these are not independent-VM scaling rows.

Two actual channel aliases, including one monitored route, coexist throughout
the work. Final validation checks every retained process alias against its
original resident, takes both channels, invokes their real completion routes
outside the lock, and then halts the background residents. No channel may be
consumed by unrelated process cleanup. Each worker drops its table before its
Done receipt; parent Ready/Done phases have separate absolute 60-second bounds,
and workers receive the same work deadline. The external runner must also bound
the whole command, retain failures and verify CPU affinity readback, actual
binary/source/features/profiles, file-descriptor limit and runtime environment.

Whole-command counters include setup, prefill/removal, all validation and cleanup.
The sparse rows remove the suffix from a real formerly large table; no capacity
or iteration-order equivalence is assumed across peers. The triangular
`work_digest` checks aggregate operation counts independently of randomized
hash order and actual PID allocation interleaving. Per-operation route and
retirement assertions establish the result, rather than timing a fake cleanup.
Reduced runs prove semantics only; they cannot substitute for the fixed totals
in paired measurements.

The index changes insertion work, per-owner/per-alias retained storage and lock
hold times. Future A/A then seven interleaved A/B pairs must report instructions,
cycles, CPU and RSS for all 16 rows, including small/empty and reply-churn costs.
Separate actual allocator profiles should retain requested allocation counts,
bytes and peak-live storage for dense, sparse, many-aliases-per-owner and
many-owner populations. No numeric allocation or memory-saving claim follows
from the scalar index schema alone. Generation/domain/occupied refusal and
stale-reservation laws live in owning tests; no allocator-failure injection or
moving-root stress is claimed by this workload.
