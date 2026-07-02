# List sort and term-ordering costs

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). The core find: the
non-HOF sort family's comparator does a deep `==` walk THEN a second deep
ordering walk per non-equal compound compare -- up to 2x on the comparator for
tuple/record/map sorts under lists:sort/usort/keysort/merge, qlc, and Elixir
Enum.sort. COMPAT-SENSITIVE (numeric ties, float zero, map-key order are
observable through sorted output): gate on exhaustive differential tests vs
OTP across term shapes; put the single-pass comparator in `dreamvm-term` so
all consumers share ONE audited implementation. Start keysort decoration with
CLONED keys (Schwartzian) -- the index variant risks unsafe under borrow
pressure; only escalate with ADR-0009 evidence.

## Status

Research candidate. This is adjacent to [[experiments/lists-hot-bifs]], but it
targets sorting, merging, key-tuple mutation, and the shared term comparator
rather than linear membership and key-search scans.

## Current shape

`lists:sort/1`, `lists:usort/1`, and `lists:keysort/2` first convert the whole
input list to a `Vec<Term>`, sort it, and rebuild an Erlang list
(`crates/dreamvm-bif-lists/src/sort.rs:62`,
`crates/dreamvm-bif-lists/src/sort.rs:94`,
`crates/dreamvm-bif-lists/src/sort.rs:150`). `merge/2` and `umerge/2` also
convert both input lists to vectors before merging
(`crates/dreamvm-bif-lists/src/sort.rs:176`,
`crates/dreamvm-bif-lists/src/sort.rs:202`).

The comparator used by the non-higher-order sort family is `cmp_equiv`. It calls
`Term::cmp_equiv_eq` first and returns `Equal` on BEAM `==` equality. Otherwise
it calls `Term::cmp` for the total term order
(`crates/dreamvm-bif-lists/src/sort.rs:38`). For most non-numeric terms,
`cmp_equiv_eq` falls through to strict equality
(`crates/dreamvm-term/src/term.rs:1488`). A non-equal tuple, list, map, binary,
or fun can therefore pay one deep equality walk and then a second deep ordering
walk. The full ordering path is large and includes tuple, list, map, binary, and
bitstring cases (`crates/dreamvm-term/src/term.rs:3491`,
`crates/dreamvm-term/src/term.rs:3607`,
`crates/dreamvm-term/src/term.rs:3628`,
`crates/dreamvm-term/src/term.rs:3646`).

`lists:keysort/2` validates all tuple elements once, but the sort comparator
reopens both tuple terms and extracts the Nth key on every comparator call
(`crates/dreamvm-bif-lists/src/sort.rs:120`). `keydelete/3`,
`keyreplace/4`, `keystore/4`, and `keytake/3` materialize the whole list into a
vector even though they only need the first matching tuple and then rebuild a
single result list (`crates/dreamvm-bif-lists/src/key.rs:45`,
`crates/dreamvm-bif-lists/src/key.rs:73`,
`crates/dreamvm-bif-lists/src/key.rs:109`,
`crates/dreamvm-bif-lists/src/key.rs:142`).

Bitstring comparison is another shared subcase. Sub-byte bitstrings compare one
bit at a time through `compare_bits`
(`crates/dreamvm-term/src/bit_binary.rs:151`). It is correct, but it can become
visible when terms containing bitstrings are sorted, used as ordered keys, or
compared repeatedly.

## Candidate experiments

### Sort comparator attribution

Add disabled-default counters for:

- sort, usort, keysort, merge, and umerge call count
- input lengths and result lengths
- comparator call count per operation
- `cmp_equiv` equality-first hit and miss counts
- non-numeric `cmp_equiv_eq` fallthroughs to strict equality
- tuple, list, map, binary, bitstring, and fun comparison counts
- repeated tuple-key extraction count in `keysort/2`
- HAMT sorted-pair materializations during comparison
- bitstring compare bits walked before first difference

Expected upside: high for prioritization. Sort cost depends heavily on term
shape, not only list length.

Risk: low if counters are feature-gated and avoid recording term content.

### Single-pass BEAM loose ordering

Introduce a comparator helper that produces the ordering needed by
`lists:sort/1`, `lists:usort/1`, `merge/2`, and `umerge/2` in one pass:

- preserve BEAM `==` equality for numeric ties
- preserve stable sort behavior for numeric-equivalent integer and float terms
- avoid a strict equality traversal before total ordering for compound terms
- keep `Ord` unchanged for map keys and Rust containers
- isolate the helper in `dreamvm-term` so list, map, and QLC surfaces can share it

Expected upside: medium for sort-heavy Erlang and Elixir code, higher for lists
of records, maps, tuples, and nested lists.

Risk: medium. Numeric equality, float zero, NaN ordering, map ordering, and fun
ordering are observable through sorted results.

### Keysort decoration

For `keysort/2`, pre-extract key references or shallow key terms before sorting:

- validate tuple shape exactly once
- decorate each element with its sort key and original term
- sort the decorated vector by key
- preserve stable ordering for equal keys
- rebuild the original terms in sorted order

The conservative version clones key terms. That may still win if tuple reopening
and key extraction dominate. A more aggressive version could store indexes into
the element vector, but it must not make borrow-checker pressure drive the design
into unsafe code prematurely.

Expected upside: medium for property lists, record lists, QLC keysort, and
library code that sorts tuples by one field.

Risk: medium. OTP's `[]` and one-element `keysort/2` clauses deliberately skip
tuple validation, while two-or-more elements validate through `element/2`.

### Streaming key mutation BIFs

Replace whole-list vectorization in `keydelete/3`, `keyreplace/4`,
`keystore/4`, and `keytake/3` with a streaming scan:

- walk the list until the first matching tuple
- retain a reversed prefix only until a match is known
- on match, rebuild prefix plus remaining tail
- on miss, either return the original list when observably legal or rebuild from
  the retained prefix
- preserve improper-list and non-list error classes

Expected upside: medium. These functions are common in proplist and option-list
code, and early hits should avoid most allocation.

Risk: medium. The exact point where improper lists fail is visible through error
classes and partial evaluation behavior.

### Bitstring compare word path

Specialize `compare_bits` for byte-aligned or mostly byte-aligned spans:

- compare aligned full-byte prefixes with slice comparison
- handle leading and trailing partial bits with the existing bit reader
- keep the bit-by-bit fallback for offset-heavy cases
- count bitstring comparison length distribution before changing the code

Expected upside: low to medium. It is narrow, but it improves a shared term
ordering primitive.

Risk: low to medium. Bit ordering is exact and easy to get subtly wrong at
offset boundaries.

## Fastest maintainable track

Start with safe Rust:

- comparator attribution counters
- single-pass loose-order helper with exhaustive differential tests
- `keysort/2` key decoration using cloned key terms
- streaming key mutation BIFs after error-timing tests are pinned
- byte-aligned `compare_bits` fast path only if counters show enough volume

## Fastest-period track

Potential gated or higher-risk variants:

- decorate `keysort/2` with indices or borrowed key views instead of cloned keys
- use a scratch allocation for sort decoration and merge buffers
- add specialized immediate-term comparators for atom and small-int lists
- use optional unchecked indexing in inner sort decoration loops only after a
  measured safe baseline

Unsafe is not needed for the first useful version. If unchecked inner loops ever
show a material win, they should be feature-gated under ADR 0009.

## Attribution plan

Bench:

- `lists:sort/1` on atoms, small ints, mixed ints and floats, tuples, records,
  nested tuples, maps, binaries, and bitstrings
- `lists:usort/1` with dense duplicate runs
- `lists:keysort/2` over property lists and record-shaped tuples
- `lists:merge/2` and `lists:umerge/2` over already-sorted inputs
- QLC sort and keysort probes from [[experiments/qlc-composite-workload]]
- map and ordered-set workloads that indirectly use term ordering

Success criteria:

- fewer comparator sub-walks per sort
- fewer tuple key extractions in `keysort/2`
- less allocation in key mutation BIFs
- unchanged numeric tie, stability, error class, and ordering behavior
- visible improvement in QLC and proplist-heavy library workloads

## Notes

This is one of the stronger remaining safe-Rust candidates because it attacks
shared work below several Erlang library surfaces. It should stay separate from
[[experiments/lists-hot-bifs]] so linear scan work and sort/comparator work can
be measured independently.
