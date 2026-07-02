# Hot list BIFs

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

## Status

Research candidate. The docs for `dreamvm-interp` already identify
`lists:member/2` as a large share of the qlc parse-transform profile, and
the source has other list BIFs that materialize Rust vectors before
scanning.

## Current shape

`lists:member/2` scans the Erlang list by repeatedly taking an owned term
representation and comparing each head to the target.

The key-search family is more expensive. `keyfind/3`, `keysearch/3`, and
`keymember/3` call `term_to_vec(&list)` before scanning. That allocates a
Rust vector for the whole list even though these functions can stop at the
first match.

This is exactly the kind of overhead that can dominate Erlang library code:
small functions, many calls, and simple linear scans where the interpreter
must avoid adding much overhead per element.

## Candidate experiments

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

The current cost model for `lists:member/2` charges roughly
`len(arg2) / 16`. After optimization, recalibrate the cost against measured
work so schedulers still preempt long scans correctly.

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
