# Large unordered map snapshots

This private direct-crate comparison removes the exact-key schedule prepared
before the existing large unordered producer hashes and sorts every association
again. The candidate changes only `dreamvm-bif-maps` snapshot-order selection;
the original final hash-route and exact-collision ordering remains authoritative.
Ordered/custom-key iteration and small enumeration retain their existing paths.

Build the owning harness-free `map_snapshot` bench with `map-snapshot-bench`.
Only the candidate additionally enables direct
`unordered-map-representation-snapshot`; no facade forwards that decision.
Bind the actual owning maps library and runtime artifacts as ordinary release
(`test=false`, opt3, debug0, assertions/overflow checks off), with no observer
feature anywhere in the runtime artifact graph. The harness is an existing
development dependency, not a new production runtime dependency.

The committed `map_snapshot_perf` BEAM source builds each map inside its actual
process and retains it through every traversal. `mutated` starts with exactly
32 pairs and inserts each missing key through the ordinary point-update path;
`bulk` uses the canonical constructor. Neither name alone proves a physical
representation. A companion qualification law must run the exact same `source/3`
builder, inspect its original live dictionary root through the existing owner
source-kind service, drive traversal and real major GC, and classify it again.
For both scalar-key 1024-entry builders, that law also requires identical full
association order from to_list, next and zipped keys/values on the same map,
before and after collection, retaining the original sequence across collection.
That separate source-specific proof is required before describing a row as HAMT
or flat. Timing contains no representation observer and never exports/reimports
its map through Rust. No synthetic equivalent map substitutes for that law.

The fixed inputs cover complete `maps:to_list` and default `maps:next` traversal
at 33/1024/10000 pairs, compound keys, bulk-constructor controls, and small,
empty, ordered and keys/values controls. Each row declares an exact number of
complete traversals; the first is included in that count. All subsequent
association lists must match its exact order. The first result is checked
against the complete expected association set, and the host checks every
returned key graph and value, uniqueness and population. `association_order`
reports all indices so matched peers can verify their entire output sequence,
not merely a numeric digest. OTP differentials compare observable associations
and exception results, without assuming another VM's default hash order.

Commands include harness/runtime creation, map construction, real traversal,
validation, ETF result projection, output and teardown on one 16 MiB thread.
This is a whole-consumer experiment, not isolated sorting time, concurrent
runtime scaling or application throughput. Scalar and compound key constructors
contain no nested maps. A map is created once per command; constructor cost is
therefore present in both peers. There is no sorting-cost share claim before
measurement and no count of allocations inferred from source.

Qualification uses the existing real `maps_advanced_diff` battery, additional
exact-builder source-kind/GC proof, and the same fixed consumer inputs. Retain
the zip agreement of keys/values/to_list and integer-path round trips. A failure
of exact output, source-kind proof, collection, root retention or retry laws
stops qualification. After reduced semantic smokes, compare seven A/A and seven
interleaved A/B pairs with pinned CPUs and a quiet host. Record instructions,
cycles, total child CPU, RSS and actual artifact sizes, including all controls.
Selection concerns the discarded ordering pass only; small enumeration and
ordered point-query adapters remain separate decisions. Documentation effect:
private maintainer source/measurement contract, no public API change.
