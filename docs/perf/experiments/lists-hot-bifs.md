# Hot list BIFs

## Status (implemented on `perf/lists-hot-bifs`)

Implemented: borrowed cons iteration for the named targets, plus a
criterion bench (`crates/dreamvm-bif-lists/benches/lists_search.rs`)
exercising `member/2` and the `keyfind` family across sizes 10/100/1000.

The cleanest wins from this doc landed:

- `lists:member/2` avoids whole-list materialisation and now consumes the spine
  through a process-owned continuation, retaining the element and unvisited
  tail across OTP-shaped bounded slices.
- `lists:keyfind/3`, `lists:keysearch/3`, `lists:keymember/3` no longer
  call `term_to_vec` (which materialised a `Vec<Term>` of every tuple
  head before scanning). They stream the cons spine and test each tuple in
  place; a hit now pays O(match_pos), a miss pays no intermediate collection.
  `keyfind/3` and `keymember/3` additionally use process-owned continuations
  capped at the shared OTP key loop's 40,000 cells per activation;
  `keysearch/3` remains an eager borrowed scan.
- `lists:keytake/3` runs a two-pass scan: borrow-only to locate the
  match, then a bounded prefix-rebuild walk. On miss it allocates
  nothing (was N head-clones via `term_to_vec`).

Criterion signal (criterion `--baseline baseline`, p<0.05, default
pool path, powersave governor):

```
keyfind_3/hit_front/1000  -98.5%  (3.84 us -> 56 ns)
keyfind_3/hit_front/100   -90.1%  (576 ns -> 57 ns)
keyfind_3/miss/N          -27..-30%
keysearch_3/miss/N        -12..-35%
keymember_3/miss/N        -23..-33% (1000 case in the noise band)
keytake_3/miss/1000       ~16 us -> ~12 us (in line with keymember)
member_2/miss/N           -7..-15%
```

The `keyfind_3/hit_front` win is the qlc-attribution target from the
triage note: a match at position 0 of a 1000-element row list no longer
pays the full O(n) materialisation. The `member/2` and `keymember_3` at
N=1000 land in criterion's noise band on the pool path; the
`needs quiet-host A/B` flag below applies.

BEAM-compat verdict: the lists oracle (`lists_oracle_passes`, 122 entries
dispatched through `BifTable`) is byte-identical, including the
`function_clause` vs `badarg` split between the pure-Erlang key ops and
the C-BIF keyfind family. Workspace `nextest` 9550/9550 green; `just
gate` clean.

## Follow-on: delete/subtract (implemented on `perf/lists-delete-subtract`)

Follow-on coverage was added to
`crates/dreamvm-bif-lists/benches/lists_search.rs`:

- `lists:delete/2`: hit_front, hit_back, miss at sizes 10/100/1000.
- `lists:subtract/2`: empty_rhs, miss, remove_front, remove_back,
  remove_spread at sizes 10/100/1000.

The retained implementation keeps BEAM-observable behaviour unchanged for
the current crate:

- `lists:delete/2` does a borrow-only full-list validation and first-match
  scan. A miss returns the original list. A hit rebuilds only the prefix
  before the matched cell and reuses the suffix after it.
- `lists:subtract/2` validates both spines incrementally, builds an indexed
  exact-equality multiset for the removals, and sweeps the left list once. The
  length, set-build, sweep, and result-build stages retain explicit GC roots
  and yield between bounded slices. An empty right side returns the validated
  left list unchanged; satisfying every removal shares the untouched suffix.
  A miss rebuilds the result instead of performing repeated `Vec::remove`
  shifts.

Measurement commands, powersave governor:

```bash
SAMPLE_SIZE=40 MEASUREMENT_TIME=1 WARM_UP_TIME=1 \
  /home/devuser/dreamvm-test-perf/scripts/perf-lists-search-ab.sh \
  save lists-delete-subtract-before

cargo bench -p dreamvm-bif-lists --bench lists_search -- lists_delete_2 \
  --sample-size 40 --measurement-time 1 --warm-up-time 1 \
  --baseline-lenient lists-delete-subtract-before

cargo bench -p dreamvm-bif-lists --bench lists_search -- lists_subtract_2 \
  --sample-size 40 --measurement-time 1 --warm-up-time 1 \
  --baseline-lenient lists-delete-subtract-before
```

Clean sequential criterion signal, p<0.05 unless noted:

```
delete_2/hit_front/1000       -91.5%
delete_2/hit_back/1000        -1.1%  (p=0.00, within noise threshold)
delete_2/miss/1000            -76.2%
subtract_2/empty_rhs/1000     -91.2%
subtract_2/miss/1000          -75.5%
subtract_2/remove_front/1000  -86.2%
subtract_2/remove_back/1000   no change (p=0.14)
subtract_2/remove_spread/1000 -9.7%
```

Measured-null / not pursued here: the "exact-match fast paths" lever
(atom-vs-atom / small-int vs small-int fast paths before falling back
to full term equality) is left for a separate lever. The streaming-scan
change already removes the dominant per-element allocation, so the
fast-path specialisation would be attacking the comparison cost itself,
which is a different attribution target.

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). Anchor: `lists:member/2`
is already a NAMED share of the qlc parse-transform profile
(`docs/crates/dreamvm-interp.md`), and keyfind/keysearch/keymember materialize
the whole list via `term_to_vec` before an early-exit scan. Sharpening:
(1) recalibrate the `member/2` reduction-cost model (~len/16) against the
post-fix cost so long-scan preemption stays fair; (2) keep equality fast paths
conservative -- only immediates provably identical to the general `Term` eq;
(3) pin improper-list error TIMING with differential tests; (4) acceptance
signal is the qlc microbench re-run, not just an isolated member bench.

## Original research state (historical)

Before the implemented work above, the docs for `dreamvm-interp` identified
`lists:member/2` as a large share of the qlc parse-transform profile, and
the source had other list BIFs that materialized Rust vectors before scanning.

## Pre-experiment shape

At the time of the experiment, `lists:member/2` scanned the Erlang list by
repeatedly taking an owned term representation and comparing each head to the
target.

The key-search family was more expensive. `keyfind/3`, `keysearch/3`, and
`keymember/3` called `term_to_vec(&list)` before scanning. That allocated a
Rust vector for the whole list even though these functions could stop at the
first match. The status section above records the retained implementation.

This is exactly the kind of overhead that can dominate Erlang library code:
small functions, many calls, and simple linear scans where the interpreter
must avoid adding much overhead per element.

## Candidate experiments (historical plan)

### Borrowed cons iteration

Add a borrowed list iterator that yields `&Term` heads and a tail reference
without cloning each cons cell. Use it in list BIFs whose semantics are
linear scans.

Initial targets:

- `lists:member/2`
- `lists:keyfind/3`
- `lists:keysearch/3`
- `lists:keymember/3`
- `lists:keytake/3` for the scan part, even if rebuilding the result still
  needs allocation

Expected upside: medium for Erlang library workloads. The qlc profile
makes `member/2` a named attribution target.

Risk: low to medium. The main risk is accidentally changing improper-list
error behavior.

### Exact-match fast paths

Specialize equality checks for common immediate cases before falling back
to full term equality:

- atom against atom
- small integer against small integer
- nil and cons tags
- tuple arity and first element for key-search functions

This can stay local to list BIFs if the generic equality helper should
remain conservative.

Expected upside: medium when scanning atom-heavy or tuple-tagged protocol
lists. Low for complex structural comparisons.

### Avoid vector materialization in key BIFs

Replace `term_to_vec` in key-search functions with streaming scans. Each
element is checked as it is visited, and the function returns immediately
on match.

Expected upside: high for long lists where the match is early, and medium
for all valid lists because the allocation disappears.

Risk: low. This is a contained safe-Rust change if error behavior is locked
down with tests.

### BIF cost-model calibration

`lists:member/2` now reports the cells it actually examines at OTP's
16-cells-per-reduction rate. It slices long scans after 64,000 cells (4,000
reductions), retaining the search term and unvisited tail in a process-owned
continuation. Keep future equality or representation optimizations calibrated
against that completed-work accounting so long misses remain preemptible and
early hits do not pay for the unvisited suffix.

Expected upside: indirect. Better reductions accounting helps latency even
when total throughput is unchanged.

## Fastest-period track

If borrowed scans are still too expensive, add representation-aware list
iteration over cons arena cells so the loop can avoid `Term` conversion
and branch directly on the cons representation. That may require exposing
a narrower internal API from `dreamvm-term`.

This should remain safe unless a future per-process heap introduces raw
tagged-word list iteration.

## Attribution plan

Add a small `dreamvm-bif-lists` benchmark suite:

- `member_atom_hit_front`
- `member_atom_hit_back`
- `member_atom_miss`
- `member_tuple_tag_miss`
- `keyfind_hit_front`
- `keyfind_hit_back`
- `keyfind_miss`
- `keymember_miss_improper_tail_error`

Then re-run the qlc parse-transform microbench called out in
`docs/crates/dreamvm-interp.md`.

Success criteria:

- lower per-element nanoseconds for `member/2`
- no allocation in key-search scans before a result is constructed
- visible reduction in the qlc attribution slice

## Notes

This is one of the most concrete safe-Rust opportunities found in the
deep dive. It is small enough to prototype independently and has a direct
connection to an existing interpreter profile.
