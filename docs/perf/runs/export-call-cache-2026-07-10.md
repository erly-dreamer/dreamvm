# Export call-site cache: arc-swap -> seqlock-of-integers, 2026-07-10

Lane A of the scheduler-seam wave. Attacks LEAD 1 of
`macro-profiles-2026-07-10.md`: `arc_swap::debt::Debt::pay_all` was the top
self row (6.4%) of the `dreamvm mix compile` macro profile, charged by the
per-callsite export-call cache.

## Hypothesis

`ExportCallCacheSlot` held an `ArcSwapOption<ExportCallCacheEntry>` per
instruction offset (`dreamvm-ir/src/lib.rs`). The entry carried
`{code_epoch, module_table_id, Weak<DreamModule>, entry_ip}`. Every
cross-module `call_ext` did an arc-swap `load_full` (debt slot + entry
refcount + `Weak::upgrade`); every re-resolution did an `Arc::new` +
`store`, whose `wait_for_readers` drives `Debt::pay_all` across the global
debt list. Under `mix compile`, each module load bumps the global code-load
epoch, invalidating every cached entry, so callsites re-resolve and re-store
constantly -- that store churn is what `pay_all` measures.

Profiling confirmed the split: `pay_all` is called from arc-swap's
`wait_for_readers` (the **store** path, `hybrid.rs:205`), not the load path.
On the pure-hit `callext` micro row arc-swap was only ~1.4% of cycles; the
6.4% lives on the store-heavy compile workload.

## Change

Replace the per-slot `ArcSwapOption` with a seqlock over three plain
integers -- `{seq, code_epoch, module_table_id, entry_ip}` -- storing only the
resolved **entry offset**, no module reference. On a hit the caller
(`resolve_export_call_cached`) re-derives the target `Arc<DreamModule>` from
its own module-table snapshot (a matching `module_table_id` guarantees the
same snapshot, hence the same target generation and a still-valid offset).

Consequences:

- **No arc-swap, no `pay_all`, no per-store `Arc` allocation.** The store is
  a CAS-guarded seqlock write of three integers; the load is two `seq`
  observations bracketing three relaxed loads.
- **Cannot pin purged code.** The old entry held the target as a `Weak` to
  avoid keeping purged code alive; the new slot holds no module reference at
  all, so the hazard is dissolved rather than managed.
- **Invalidation is byte-identical.** The `(code_epoch, module_table_id)`
  keys and their AND-gate are unchanged; only the storage of the offset
  changed. A reload bumps both keys (`ModuleRegistry::register` swaps the
  dispatch-table `Arc` and calls `bump_code_load_epoch`), so a stale entry
  still misses on either axis.

The payload is POD, so the torn-read hazard a seqlock cannot handle for smart
pointers does not arise. `dreamvm-ir` no longer depends on `arc-swap` (its
only user).

## Method

- Binaries: `main` baseline (`b32rhialy`, pre-edit) vs the seqlock build,
  both release, compared by `perf stat -e instructions:u` (deterministic
  keep/reject signal) with interleaved before/after rounds to cancel drift on
  the shared box. Cycles reported as a secondary, noisier read.
- Gauges: `callext` micro (`jit_callext_a:run/2 5000000 0 --pa`, must-not-
  regress) and the `mix compile` macro row (`scripts/perf-macro.sh` recipe:
  plug_bandit app-only recompile, `_build/dev/lib/plug_bandit` removed each
  round).

## Results

callext (5M cross-module calls), instructions:u interleaved, min of 6:

| variant | min instructions:u |
| --- | ---: |
| before | 807.68 M |
| after  | 803.94 M |

No regression -- flat-to-marginally-better (removed arc-swap load offsets the
added `module_table.get` on the hit path).

mix compile (app-only), instructions:u interleaved, min of 6:

| variant | min instructions:u |
| --- | ---: |
| before | 41.64 G |
| after  | 41.15 G |

~1.2% fewer instructions, with clean separation (every after round bar one
outlier below every before round). Cycles interleaved (noisier): before min
18.16 G vs after min 17.64 G (~2.9% min-to-min, ~4% median) -- the cycle win
exceeds the instruction win because `pay_all` was cycle-heavy (atomic RMW +
cache-missing debt-list walk, few instructions).

AFTER `mix compile` profile (`perf record -e cycles:u`): **no `arc_swap`,
`pay_all`, or `debt` rows remain.** The whole export-resolution area is now
~1.4% (`resolve_export_call_cached` ~1.0% + `resolve_exported_function`
~0.36%), down from the 6.4% `pay_all` top row alone.

## Verdict

KEEP. The named 6.4% top row is eliminated; mix-compile drops ~1.2%
instructions / ~3-4% cycles; callext does not regress; the implementation is
simpler (no arc-swap dependency, no per-store allocation) and strictly safer
(cannot pin purged code).

## Tests

- `dreamvm-ir` unit: `export_call_cache_validates_epoch_and_module_table`
  (epoch/mtid gate), `export_call_cache_misses_before_first_write`,
  `export_call_cache_seqlock_reads_are_never_torn` (4 writer + 4 reader
  threads hammering one slot; readers assert every hit's `entry_ip` matches
  the keys it validated -- catches torn reads).
- `dreamvm-ir` integration `tests/export_call_cache_reload.rs`: real-`.beam`
  reload regression. `xcache_caller` calls `xcache_target:val/0`; two committed
  target generations resolve `val/0` to different offsets (gen2 exports `pad/0`
  ahead), so a cache that failed to invalidate on reload would serve the stale
  offset. Drives the public cache API with the real offsets a reload produces.

## Leads observed (reported, not chased)

- **`code_load_epoch` shim is ~15% of the callext row.** On the JIT-compiled
  callext path, `shim_code_load_epoch` (8.4%) + `dreamvm_interp::code_load_epoch`
  (6.7%) dominate everything except the JIT body itself (`jit_run_2_1`, 46%) --
  two non-inlinable function calls per iteration to read one global atomic. A
  far larger lever on that row than the export cache ever was; worth an inline /
  batched-epoch-read look.
