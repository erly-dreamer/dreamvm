# Inline map queries and compound exact equality, 2026-10-18

Lead 1 of the [boundary operation design](boundary-op-fast-paths-design.md):
map queries and compound `=:=` decide inside one read loan when they fit a
fixed work bound, and otherwise fall back to the unchanged resumable engine.
This record is the before and after of that change.

## Method

- Executables: two `--release` builds of `dreamvm-cli`, default features, one
  separate target directory. Before is the tree at the start of the series
  (`d289370d3`, tests only on top of the design commit). After is the tree with
  the term and interpreter changes (`1e286e10e`). Later commits touch tests
  only.
- Per-operation cost: `instructions:u` from `perf stat`, difference between a
  startup control (`N = 1000`) and a larger `N` chosen for at least 1.5G
  instructions, divided by the extra iterations. Driver:
  `scripts/perf-rigs/op-cost-instructions.py` with the kinds added to
  `scripts/perf-rigs/op_cost_probe.erl` in this change. Counts do not depend on
  host load; the host was loaded by other builds, so wall times are not quoted.
- Slot exits and reductions: `statistics(context_switches)` and
  `process_info(self(), reductions)` around 1000 iterations, minus a control
  loop, from `map_query_corpus:loops/0`
  (`crates/dreamvm-cli/tests/support/map_query_corpus.erl`).
- Compile workload: `compile:file("orddict.erl", [to_kernel, binary])` on the
  614-line OTP `orddict.erl`, slot count from `statistics(context_switches)`,
  instructions from `perf stat` over the whole process.

## Per-operation cost

Maps below hold 65 or 66 entries unless noted. "lit" is a key the compiler
folds into a module literal; "res" is a key built at run time and held in a
register. Every probe key is a nested tuple `{v, {3, a}}`.

| Operation | Before | After | Ratio |
|---|---:|---:|---:|
| `maps:is_key/2`, small integer key, 3-entry map | 82,676 | 6,944 | 11.9x |
| `maps:get/2`, atom key, 3-entry map | 7,146 | 6,780 | 1.05x |
| `maps:is_key/2`, compound lit key, 66-entry map | 2,082,307 | 293,933 | 7.1x |
| `maps:is_key/2`, compound res key, 66-entry map | 2,216,735 | 244,426 | 9.1x |
| `maps:is_key/2`, compound res key, 3-entry map | 92,310 | 17,667 | 5.2x |
| `maps:get/2`, compound res key | 2,236,216 | 244,194 | 9.2x |
| `#{K := _}` match, compound res key | 2,212,676 | 243,843 | 9.1x |
| `maps:is_key/2`, absent compound res key | 2,289,366 | 243,171 | 9.4x |
| `=:=`, runtime compound pair | 358,049 | 23,413 | 15.3x |
| `=:=`, nested pair of three records | 728,965 | 42,799 | 17.0x |
| `sets:is_element/2`, version 2 set, res key | 2,224,452 | 255,254 | 8.7x |

The 66-entry maps are Flat descriptors in DREAM, so those rows are a complete
scan: about 3.5K instructions per stored compound key, in
`SocketMessageSource::word_value` and `semantic_values_equal_bounded`.

## Slot exits and reductions

Extra slot openings and extra reductions over 1000 iterations of a control
loop. OTP reports 0 slot openings and 0 reductions for every row.

| Loop | Slots before | Slots after | Reductions before | Reductions after |
|---|---:|---:|---:|---:|
| `maps:is_key`, Flat map | 4,000 | 0 | 23,000 | 0 |
| `maps:is_key`, from_list map | 7,000 | 0 | 34,000 | 0 |
| `maps:is_key`, put-built map | 7,000 | 0 | 34,000 | 0 |
| `erlang:is_map_key` | 7,000 | 0 | 34,000 | 0 |
| `maps:get` (from_list, put-built) | 7,000 | 0 | 34,000 | 0 |
| `#{K := _}` match | 7,000 | 0 | 34,000 | 0 |
| absent key | 3,000 | 0 | 20,000 | 0 |
| resident-key `is_key`, `get`, match | 7,000 | 0 | 34,000 | 0 |
| `sets:is_element`, from_list set | 11,992 | 0 | 351,996 | 0 |
| `sets:is_element`, add_element set | 7,992 | 0 | 33,996 | 0 |
| `=:=` compound | 9,000 | 0 | 63,000 | 0 |
| `=/=` compound | 9,000 | 0 | 47,000 | 0 |
| `=:=` nested records | 14,000 | 0 | 150,000 | 0 |

## Compile workload

| | Before | After | Change |
|---|---:|---:|---:|
| slot openings (`orddict.erl`) | 321,859 | 41,945 | -87.0% |
| user instructions | 54.82G | 42.88G | -21.8% |

41,945 slot openings remain. Some of them come from the causes below.

## What changed

- `RegionSetTermRef::exact_equal_bounded` and `exact_equal_activated_bounded`
  decide `=:=` with a fixed pending stack and a 4096-unit shared work budget.
- `RegionSetTermRef::exact_map_query_bounded` scans Flat maps completely and
  routes HAMT maps through a bounded hash that equals the engine hash, then the
  overlay-first and Store base collision routes.
- The interpreter calls them before any holder, barrier or debit exists, from
  `is_eq_exact`/`is_ne_exact`, the `=:=`/`=/=` BIF bodies, `maps:is_key/2`,
  `erlang:is_map_key/2`, `maps:get/2,3`, `erlang:map_get/2`, `has_map_fields` and
  `get_map_elements`. The two found-only immediate blocks and
  `project_immediate_flat_map_field_into` are gone.
- Declined, and left to the engine: map-valued keys, work past the bound,
  `badkey`, a value held in a Store base, a literal map operand, `maps:find/2`
  and `maps:take/2`.

## Residual costs found on the way

- Passing a runtime-built compound term as an argument to a function costs
  about 33 reductions per call, and so a slot opening per 110 calls, on a
  function that does nothing with it (`c(_, _) -> ok`). It is identical before
  and after this change, and a map argument alone does not show it. The sets
  rows therefore use a same-shape call to a no-op as their control.
- Moving a compound literal into a register materializes a copy through the
  engine (about 24 reductions per call for a literal map argument). OTP shares the
  literal.
- A Flat scan of compound keys costs about 3.5K instructions per stored key. A
  prefilter on key class and arity would remove most of it for maps that mix
  key shapes.

## Erratum: the first "resident key" slot rows used a literal

The slot-exit rows `is_key_resident`, `get_resident`, `match_resident` and both
`sets:is_element` rows were meant to query with a run-time key. The corpus built
that key as `{v, {list_to_integer("3"), a}}`, which the compiler folds into a
module literal, so those calls named a literal operand. The operation-cost rows
(`*_res` in `op_cost_probe.erl`) were already run-time terms, because they build
the key through a call the compiler cannot fold. The corpus key is now a
`binary_to_term(term_to_binary(...))` copy, and the semantics corpus passes every
probe key through the same copy. Re-run on the same two release binaries, every
resident row still shows 0 slot openings and 0 reductions after the change and
the same counts as the table above before it; the per-operation instruction
counts are unchanged to within 0.1%.
