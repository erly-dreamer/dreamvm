# Lazy call-pattern fallback keys

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted

`selected_covering_call_pattern` borrows the exact MFA key, skips empty
surfaces, and constructs function/module/all wildcard keys only when earlier
probes miss. The first disable tombstone ends that surface’s search; local
selection still precedes global selection. Registry references and retained
match-program identity remain unchanged.

The interpreter reaches this owner through the BIF registry snapshot at each
eligible traced call. Previously each surface constructed all four owned keys
before its first lookup, including eight String copies on an exact local hit
and another eight when an empty local surface preceded a global hit.

## Matched release comparison

The private `registry::perf::call_routes_fixed_work` driver publishes real
tracee memberships and live custom handles in the canonical SessionMap,
checks route order, destination, flags and surface before timing, and consumes
and retires the complete `selected_call_routes` result every iteration. Both
peers share the same driver and setup. Short and 240-character name suffixes
stay inside BEAM’s atom-width limit. Populated maps cover exact, every wildcard,
miss, tombstones, two surfaces and 1/8/64/256 sessions.

Every comparison runs seven alternating A/A pairs then seven alternating A/B
pairs, pinned to CPU 2. The shared-reader driver instead pins two workers to
CPUs 2 and 3 under one registry RwLock, retaining and retiring routes after its
read loan. It also checks module-tracer destinations with a retained portable
atom state. Counter units, >=99.5% scheduling, matching digests, exact iterations,
executable hashes and host evidence are retained by `perf-fixed-compare.py`.
No Rust compilation ran during measurement; mostly idle background services
remain visible in the snapshots. These measure owning route snapshots, not
application throughput or tracer callback execution.

`s` denotes sessions and `n` denotes the module/function name suffix width.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| empty-s1-n8 | +0.166 | -74.570 | -73.053 | -71.440 |
| exact-s1-n8 | +0.662 | -40.306 | -41.685 | -40.474 |
| global-exact-s1-n8 | +0.068 | -58.292 | -57.719 | -56.498 |
| function-s1-n8 | +0.408 | -24.642 | -26.188 | -25.183 |
| module-s1-n8 | -0.363 | -14.779 | -17.750 | -17.580 |
| all-s1-n8 | +0.784 | -8.524 | -11.830 | -11.772 |
| miss-s1-n8 | +1.148 | -10.147 | -16.546 | -16.936 |
| local-disabled-s1-n8 | +0.182 | -49.619 | -49.961 | -48.139 |
| global-disabled-s1-n8 | -0.072 | -62.015 | -60.639 | -59.175 |
| both-surfaces-s1-n8 | +0.218 | -14.779 | -17.297 | -16.763 |
| exact-s1-n240 | +0.716 | -28.645 | -29.975 | -29.766 |
| module-s1-n240 | +0.166 | -8.412 | -9.054 | -9.262 |
| miss-s1-n240 | -0.316 | -5.827 | -8.336 | -7.692 |
| exact-s8-n240 | -0.055 | -30.459 | -31.681 | -31.363 |
| exact-s64-n240 | +0.320 | -30.564 | -31.144 | -30.581 |
| exact-s256-n240 | +0.591 | -30.402 | -31.276 | -30.666 |
| miss-s64-n8 | -0.162 | -10.673 | -17.222 | -16.565 |
| miss-s256-n8 | +0.301 | -10.672 | -16.758 | -16.353 |
| local-disabled-s8-n8 | -0.171 | -51.624 | -52.544 | -51.316 |
| untraced-s1-n8-control | -3.590 | +0.000 | +4.725 | +1.579 |
| untraced-s256-n8-control | -0.730 | +0.001 | +0.243 | +1.463 |
| module-tracer-s1-n8-control | -0.777 | -40.267 | -37.977 | -36.973 |
| module-tracer-s64-n240-control | -0.050 | -30.547 | -31.526 | -30.965 |
| exact-s1-n240-threaded | -0.392 | -28.523 | -23.033 | -22.672 |
| exact-s64-n240-threaded | -0.235 | -30.579 | -26.104 | -26.511 |
| exact-s256-n240-threaded | -1.544 | -30.270 | -27.146 | -26.819 |
| miss-s64-n8-threaded | -0.527 | -10.674 | -21.975 | -21.174 |
| module-tracer-s64-n8-threaded | +0.198 | -44.460 | -31.681 | -30.908 |
| untraced-s64-n8-threaded | -0.554 | -0.001 | -0.699 | -1.093 |
| untraced-s1-extended | +0.066 | +0.000 | +1.448 | +0.522 |
| untraced-s256-extended | -0.120 | -0.000 | +0.137 | -0.120 |

All nineteen initial eligible/surface cases improve CPU by 7.692–71.440%.
Module-tracer controls improve 30.965–36.973%; the five eligible threaded
controls improve 21.174–30.908%. No fixed percentage threshold decides adoption.

The first call-ineligible controls were only 1.9–4.2 ms, so their approximately
+1.5% CPU medians were not used as evidence of a regression. Longer matched
runs keep instruction counts unchanged, with CPU +0.522% for one session and
-0.120% for 256. CPU ranges overlap: 28.37–30.84 versus 28.40–31.64 ms, and
32.91–33.59 versus 33.03–33.91 ms. They support comparable work on the path that
never calls the changed lookup, rather than claiming it improved.

## Allocations and retained output

Heaptrack observes the frozen initial release peers with 100 loop operations
plus one pre-loop correctness snapshot. Saved allocation-call totals agree
exactly with the string probes removed at each participating session:

| Pattern | Sessions | Name suffix | Saved allocation calls | Returned Vec capacity bytes, both peers |
| --- | ---: | ---: | ---: | ---: |
| empty | 1 | 8 | 1,616 | 0 |
| exact | 1 | 8 | 808 | 448 |
| global-exact | 1 | 240 | 1,616 | 448 |
| function | 1 | 8 | 606 | 448 |
| module | 1 | 240 | 404 | 448 |
| all | 1 | 8 | 202 | 448 |
| miss | 1 | 8 | 404 | 0 |
| exact | 256 | 240 | 206,848 | 28,672 |
| miss | 256 | 8 | 103,424 | 0 |

An exact local probe saves eight allocations per session; global exact and
empty surfaces save sixteen. Function/module/all fallback saves six/four/two;
a miss over both populated surfaces saves four. Call-lookup allocation stacks
attribute each full difference to the changed route boundary. Output capacity
remains identical, including 28,672 bytes for 256 routes. These capacity bytes
cover the returned Vec backing, not a total heap or transitive owner census.
Module state, destination and program owners retain their original semantics.
Profiler peak/RSS and timings include its injected overhead and are not product
claims.

## Validation and replay

Complete trace tests, formatter and all-target clippy pass. Constructed unit
invariants cover every precedence level, disable tombstones on both surfaces,
registry value pointer identity, exact retained match-program Arc identity,
ordered multiple sessions and retained module state. Focused real-BEAM call and
session trace oracles preserve the complete consumer behavior: all 20 tests in
`dbg_trace_smoke_oracle`, `trace_session_smoke_oracle` and
`selected_call_trace_oracle` pass under `cargo nextest run -p dreamvm-sched
--features test-observability` with those three `--test` selections.

The initial combined `cargo test` invocation passed the legacy call oracle and
five session cases but failed `trace_session_info_matches_otp_29`, observing
weak ID 2 rather than its fresh-process expected 0. A serial combined run saw
ID 16; the isolated case passed. The existing process-wide
`NEXT_SELECTED_WEAK_ID` monotonically advances across test-created runtimes.
Nextest’s prescribed fresh-process isolation avoids that fixture assumption.
No oracle or identity semantics were changed. Fresh-eyes source,
ownership and measurement review found no blocking issue.

`perf/trace-call-pattern/final-baseline` and `final-candidate` freeze the initial
matrix and allocation peers; `control-baseline` and `control-candidate` freeze
identical expanded controls on both kernels. The
[packet](trace-call-pattern-2026-10-14.json) retains all commands, compiler,
source tags, samples, digests, counters, environments, allocation summaries and
lookup stacks. The raw heaptrack paths are retained in each profiling leg.

Replay with `scripts/perf-fixed-compare.py --baseline <baseline> --candidate
<candidate> --cpu 2 --output <packet>` and environment variables
`DREAM_TRACE_CASE`, `DREAM_TRACE_SESSIONS`, `DREAM_TRACE_NAME_WIDTH` and
`DREAM_TRACE_ITERS`, followed by `-- --ignored --exact
registry::perf::call_routes_fixed_work --nocapture`. Shared-reader replay uses
`--cpu 2,3` and `registry::perf::call_routes_threaded_fixed_work`; worker affinity
setup is Linux-only. Allocation legs retain exact heaptrack commands.

Documentation effect: internal lookup and maintainer performance contract.
Public BEAM/Rust behavior and the learning path remain unchanged. Trace F1 is
resolved.
