# Macro profiles: mix compile (8.1x) + sieve (5.75x), 2026-07-10

First cycles:u frame-pointer profiles of the two newly-quantified rows,
taken at main `051474a8` on a quiet box right after the re-baseline.
These are the attack lists for the next session; sizes and commands at
the bottom.

## mix compile of the plug_bandit app: 3.01s vs OTP 0.372s (~8.1x)

`scripts/perf-macro.sh` row; profile over one full `dreamvm mix compile`
(app-only, deps warm). Flat self%, both scheduler + main threads:

| symbol | self% | reading |
| --- | ---: | --- |
| arc_swap::debt::Debt::pay_all | 6.4% | TOP ROW; absent from every micro profile |
| Dispatcher::run_slot (all threads) | ~15% | interpreter dispatch, compiler code is interp-bound |
| Term clone+drop+view aggregate | ~15% | message/term churn, same family as gen_server |
| libc malloc/free family (unsymbolized) | ~9% | allocator traffic |
| hashbrown insert/iter | ~2.8% | table churn |
| resolve_export_call_cached + dispatch_cold | ~1.7% | call resolution |
| to_vec / Term::cmp / gc drain | ~2% | misc |

LEAD 1 (new, sized, specific): the arc_swap debt row is the export
call-site cache -- `dreamvm-ir/src/lib.rs:356` `ExportCallCacheEntry:
ArcSwapOption<...>`, LOADED per cross-module call execution. arc-swap's
hybrid strategy charges each uncached load a debt that `pay_all` settles;
under compilation's constant module loading + cross-module calling this
is 6.4% of the whole run (2.7% even on sieve). Contrast: SPAWN_DEFAULTS
(`dreamvm-process/src/process.rs:1594`) wraps its ArcSwap in a
per-thread `arc_swap::cache::Cache` and pays ~nothing. Candidate shapes:
per-thread Cache on the export entries, or replace ArcSwapOption with a
plain atomic + the existing code-load-epoch invalidation the interp
already tracks. Measure on mix-compile AND callext (the cache also
serves the hot callext row -- do not regress it).

LEAD 2: the compiler workload is interp-dispatch + term-churn bound --
the same seam as gen_server (7.57x) and ring (2.98x). The R2/W/process-
row program IS the mix-compile program; use `perf-macro.sh` as its
macro gauge after each seam lane.

LEAD 3: allocator at ~9% + hashbrown ~3% suggests the compiler's
many-short-lived-processes shape stresses spawn/heap setup; the
spawn-intent path and per-process allocation floor are worth a focused
look once LEAD 1-2 land.

## sieve:run/1 8000: 19.2ms vs OTP 3.3ms (5.75x)

Now floor-clean (resized row), so real. Flat profile:

| symbol | self% | reading |
| --- | ---: | --- |
| shim_filter_rem_ne_zero | 10.9% | the landed native list-filter helper -- top row, still shim-shaped |
| tagged::view + Region::bump | 14.8% | list-cell allocation + tag decode |
| Term::drop + gc reclaim_dead + cheney | ~10.8% | list churn GC |
| erly disasm + ir lower | ~7.4% | BOOT share (module loading), not compute -- also relevant to mix compile |
| arc_swap pay_all | 2.7% | LEAD 1 again |
| ForceCloseResourceDropHook::on_term_dropped | 2.6% | a hook consulted on TERM DROPS -- per-drop overhead on a list-churn row |

Reading: sieve is an ALLOCATION/GC-THROUGHPUT row, not a codegen row.
The native helper works but the win now needs (a) fewer/cheaper list
cell allocations (arena bump + view are the cost, not the arithmetic),
(b) the ForceCloseResourceDropHook question -- why does a pure-list
workload consult a resource-drop hook per drop, and can the hook be a
process-level or type-level gate instead of per-term; (c) the OPEN
stack-overflow bug at N>=~9500 (backlog, fix-now class) which caps the
row's sizing.

## Commands

```bash
# mix compile (fixture provisioned per perf-macro.sh recipe)
perf record -e cycles:u --call-graph fp -- \
  target/release/dreamvm mix compile     # in the provisioned fixture dir

perf record -e cycles:u --call-graph fp -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/sieve.beam sieve:run/1 8000
```

Frame-pointer stacks did not resolve pay_all's callers (truncated);
use `--call-graph dwarf` for the LEAD 1 chase if attribution beyond
the static analysis is needed.
