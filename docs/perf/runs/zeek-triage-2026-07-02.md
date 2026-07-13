# Zeek perf-ideas triage -- 2026-07-02 (full verdict record)

A sibling agent ("zeek", branch `origin/zeek/perf-ideas`, cut 2026-07-01 17:00)
brainstormed 135 perf-idea docs under docs/perf/experiments/. This is the FULL
triage record against the 2026-07-02 measured state, so the branch never needs
re-triaging: every doc has a verdict here. Four independent reviewers, each
grounded on status.md + investigate-later.md + the in-flight-branch facts.

Verdict key: PULL (actionable now -- copied into our experiments/ with a triage
header) | MAYBE (plausible, needs a trigger/attribution we don't have) | SKIP
(stale premise / negligible ceiling / out of scope / ADR-0018-exhausted /
v0.9-profile-contract territory) | DONE (duplicates shipped or in-flight work).

PULLED (9 docs copied to our tree, see each file's triage note):
binary-bif-borrowed-inputs, decode-packet-borrowed-parse, allocator-and-arenas
(allocator-A/B sub-idea only), lists-hot-bifs, list-sort-and-term-ordering,
rand-seed-virtual-pdict, process-bif-context-setup,
password-hashing-dirty-and-marshalling, scheduler-task-process-slot-join.
Plus: wakeup-queue-batching's capacity-preserving-drain leg was folded into the
in-flight papercut bundle (the dedup leg stays gated on a storm-attribution
counter).

Cross-cutting corrections to zeek's premises (applies to many docs):
- "dev box has no perf" is STALE -- perf + frame-pointer attribution works
  in-sandbox since 2026-07-02; bespoke internal counters are not needed.
- arc-A (per-box Rc/Arc refcount) and arc-B (Arc<[u8]> binaries) SHIPPED;
  docs premised on "every boxed clone is an atomic RMW" are half-stale.
- The profile-contract / research-VM cluster (typed kernels, no-deopt JIT,
  monomorphic workers, frozen code, deployment subsets, message-only workers)
  is v0.9 "beyond BEAM" material -- it trades the additive-extension
  stewardship rule for throughput; not v0.7-actionable.
- One reviewer note referenced the inline-SmallVec-tuple attempt as "reverted";
  it RE-LANDED later that day (TupleElems = SmallVec<[Term;4]> is the tree).
  Verdicts affected (small-result-tuple-builders SKIP, tuple-update MAYBE,
  boxed-term-ownership DONE) do not change -- if anything the SKIP strengthens.

The four reviewer reports follow verbatim.


===================================================================
== REVIEWER CHUNK 00
===================================================================

# Zeek perf-idea triage -- chunk 00 verdicts

Triaged against current measured state (docs/perf/status.md,
investigate-later.md) as of 2026-07-02. Rubric: DONE / SKIP / MAYBE / PULL.

## One line per doc

- allocator-and-arenas.md — PULL — the global-allocator (mimalloc/jemalloc) A/B is a genuinely-novel, cheap, feature-gated experiment against the known per-term-malloc residual; the arena sub-ideas are already arc-A/boxed-payload-arena.
- application-resource-env-seeding.md — SKIP — cold-path .app/env parse micro-opt; boot is dispatch-cliff-bound (~0.7s embedded), not env-parse-bound; negligible steady-state ceiling.
- application-shaped-bench-gaps.md — MAYBE — bench-scaffolding note, not a runtime change; the record/map-state-worker + socket-protocol benches are the attribution meters arc-A and the binary levers actually need.
- atom-table-name-access.md — MAYBE — borrowed name access + index-vs-text compares are low-per-call/broad plumbing; the load-bearing lock-free read path is already arc E (ARMED trigger in investigate-later).
- bif-intrinsics-and-jit-handoff.md — MAYBE — JIT integer/guard intrinsics are the SHIPPED Tier-2 work (fixnum +/-/*, IsLt/IsGe); CallExt caching is a tracked medium item; only novel bit is extending the interp IntFastOp side-table to bitwise/shift/unary (narrow ceiling).
- bif-wrapper-mechanics.md — MAYBE — the borrowed-&Term inner ABI is already the armed "Shim/BIF clone-on-read ABI" re-investigation item (gen_server profile shows Term::clone/drop ~6% post-arc-A); catch_unwind-per-call cost is novel but near-free on the happy path.
- binary-bif-borrowed-inputs.md — PULL — binary:* BIFs copy the whole subject into Vec<u8> before scanning; borrow &[u8] + single-pattern memchr fast path is concrete, safe, and serving-path relevant.
- binary-builder-and-match-context.md — MAYBE — byte-aligned builder finish + small pending-write buffer are clean S wins that complement the in-flight u64 segment work; needs a bit-syntax-construction workload trigger.
- binary-integer-segment-fast-paths.md — DONE — this IS in-flight item #3 (u64 fast paths for <=64-bit binary integer segment extract/construct, replacing per-bit BigInt).
- binary-representation-profiles.md — MAYBE — the immutable byte-slice view is arc-B residual B-2 (offset-sharing sub-binaries; binary:part/split_binary still copy); rope binaries are speculative/L.
- boxed-term-ownership.md — DONE — refcount elision SHIPPED (arc-A); tuple-inline SmallVec was ATTEMPTED+REVERTED (measured zero pingpong win); boxed-payload arena is the tracked arc-A "largest arc" bullet.
- branch-metadata-and-executable-finalization.md — MAYBE — select_val linear scan is already a tracked medium item; pseudo-op (Label/Line) stripping is novel but codegen-sensitivity-risky and modest ceiling; ADR 0018 casts doubt on interpreter-dispatch levers.
- code-loading-and-cold-path.md — SKIP — cold path; the which()/resolve-and-read fix already landed (status.md); boot is dispatch-bound, not loader-bound. Lowered-module cache is DX-only, high invalidation risk.
- code-reload-wire-format.md — SKIP — self-described as not a steady-state hot path; cluster reload is rare.
- compact-executable-ir.md — SKIP — the enum shrink (96->72B) + MakeFun3 boxing already shipped; the lowering-vs-executable-IR split is a large dispatch-adjacent rewrite (0018-exhausted territory), high risk.
- compiled-match-spec-program.md — DONE — the per-scheduler compiled-spec memo SHIPPED (ETS keyed-select); the match_spec_run/compile opaque-ref path is explicitly left uncached as low-traffic in investigate-later.
- compressed-term-to-binary-zlib.md — SKIP — niche compressed term_to_binary path, low ceiling; the broader native-ETF-codec is a separately-tracked L item.
- compute-scheduling-policy.md — MAYBE — the throughput-policy (bigger slot budget, keeps preemption) touches the run_one prologue ~11% residual but is double-edged (worse serving p99); the no-preempt/zero-cost profiles sacrifice fairness (BEAM-compat risk) and compute is JIT territory.
- counters-and-atomics-hot-path.md — MAYBE — cached-result-atom (counters:add builds a fresh atom table per call) is a clean papercut for the in-flight bundle; write_concurrency sharded backend is real for contended telemetry but needs a bench we don't gate on.
- crashdump-text-streaming.md — SKIP — rare diagnostic path, self-described low priority.
- crypto-asn1-pipeline.md — SKIP — crypto/TLS not in the current gate; dirty-CPU routing is the cross-cutting piece (see dirty-work-and-long-bifs).
- debugger-breakpoint-reroute.md — SKIP — tooling path, only active during interpreted debugging, zero production-dispatch cost.
- decode-packet-borrowed-parse.md — PULL — decode_packet/3 copies the whole binary before parse; on the Phoenix/Bandit HTTP receive path; borrow &[u8] + memchr line scan is safe and directly hits the serving-path gap.
- dependency-backed-microstructure.md — MAYBE — grab-bag; identity-hasher pid maps + Arc<[u8]> binaries already SHIPPED; SmallVec-for-BIF-args overlaps a tracked medium item.
- deployment-subset-profiles.md — SKIP — sacrifices drop-in OTP fidelity (DREAM's core value prop) for deployment size; boot already ~0.7s; out of scope.
- dirty-work-and-long-bifs.md — MAYBE — real OTP-faithful fairness lever (OTP has dirty schedulers; DREAM lacks a dirty-CPU pool); size-proportional BIF costs is the S first step; unattributed against current gate, and also a latent parity item.
- dist-atom-cache-pipeline.md — MAYBE — status.md says dist RTT is round-trip-bound NOT encode-allocation-bound; the linear attab.iter().position() per atom is a genuine O(n^2) but only bites atom-heavy fanout we don't gate on.
- dist-rpc-pipeline.md — MAYBE — same round-trip-bound caveat; RPC direct fast path + typed control decode are speculative Erly-side wins, not the current lever.
- epmd-host-startup-storms.md — SKIP — startup/test-cluster only, explicitly not steady-state.
- erly-dependency-seams.md — MAYBE — umbrella of small Erly-side seams; ETF small-map dup-validation (skip HashSet) is the cleanest S win; pg member-down fast path overlaps the pg doc; none a clear PULL vs current profile.
- erly-dets-mnesia-materialization.md — SKIP — self-described future-facing; DETS/Mnesia not in the current workload.
- erly-file-host-request-path.md — SKIP — file-host boundary, not in the current profile; native file front door (KA-3) already shipped.
- erly-pg-membership-indexes.md — MAYBE — real algorithmic smells (data_diff sorts via format!("{:?}"), member-down scans every group) on the cross-node-Presence path (a gated app class, 3.70x), but unattributed; wants a pg-churn bench first.

## TOP PICKS (PULL)

### binary read-path borrow: binary-bif-borrowed-inputs.md + decode-packet-borrowed-parse.md

Core idea: several `binary:*` BIFs (match/matches/split/replace/hex) and
`erlang:decode_packet/3` copy the whole binary operand into an owned `Vec<u8>`
before they even start scanning. Refactor the helpers to scan borrowed `&[u8]`
slices from the incoming term view; allocate only the returned terms. Add a
single-pattern `memchr`/`memmem` fast path before building an AhoCorasick
automaton, and a no-alloc first-match helper for `binary:match/2`.

Why it matters vs our current profile: these sit squarely on the Phoenix/Bandit
serving path (HTTP request-line + header parsing runs through decode_packet and
binary scans), which is an OPEN app-level gap (fanout ~2.3x, saturation ~26x,
serving-path +S scaling). arc-B already made `Boxed::Binary` an `Arc<[u8]>`, so
borrowing the subject slice for the call lifetime is now the natural shape --
this is the cleanup arc-B was setting up. Removes a whole-subject copy per call,
which for large payloads dominates the actual scan.

Effort: S-M (the borrow refactor is per-helper and mechanical; memchr fast path
is small). Risk: low-to-medium on BEAM-compat -- the sharp edges are option
parsing, badarg ordering, nil-as-empty, and `{more, Need}` partial-packet
semantics, all of which must stay byte-identical to OTP (differential oracle).

Corrections/improvements: (1) A past decode_packet REWRITE broke Phoenix/Bandit
(feedback memory) -- this is explicitly NOT a parse-logic rewrite, only an
input-borrow, which is far lower risk; keep the parse logic identical and gate
on full-workspace + acceptance, not per-crate. (2) The docs' "return shared
views for split/part" tail is arc-B residual B-2 (offset-sharing sub-binaries)
-- sequence it AFTER the borrowed-input pass as the docs say; input borrow lands
and measures on its own. (3) Do the construction-side complement in the same
sweep while the code is hot: binary-builder-and-match-context.md's byte-aligned
builder finish + small pending-write buffer (MAYBE above) are the natural pair.

### global-allocator A/B (allocator-and-arenas.md, scoped)

Core idea: add a cargo-feature-gated global allocator (mimalloc or jemalloc) and
A/B it on the existing term-alloc, app-latency, spawn, and dist benches. This is
ONLY the allocator-swap sub-idea; the safe-arena / boxed-payload-arena /
scratch-arena ideas in the same doc are already arc-A and the tracked
"boxed-payload arena is the largest arc" bullet -- do not re-scope those here.

Why it matters vs our current profile: arc-A killed the atomic refcount for
process-local boxes, but per-term malloc is an explicitly-named remaining
residual -- tuples/maps/binaries/floats/bignums each still get a separate
global-allocator allocation and are freed one-by-one (only cons cells are
arena'd). mimalloc/jemalloc are purpose-built for exactly this
many-small-allocations pattern. The gen_server/app-latency profiles are
allocation-spread with no single hot caller, which is the shape a better
allocator moves broadly rather than a single bench.

Effort: S (feature flag + wire the benches; the rigs already exist). Risk: low
-- feature-gated, safe default stays glibc malloc; the only real gotchas are
packaging/platform behavior and being explicit that it's off by default.

Corrections/improvements: (1) The doc lists this as "low to medium, cheap to
test" -- that framing is right; treat it as a half-day experiment, not a program.
(2) Measure with `perf` now that it works in-sandbox (frame-pointer attribution)
to confirm allocator CPU actually drops at the targeted sites, not just
wall-clock noise. (3) If it wins, it's a stopgap that buys time before the
boxed-payload arena (the real structural fix); if it doesn't move the
per-term-malloc-heavy benches, that's itself useful evidence the arena arc is
the only real closer.

===================================================================
== REVIEWER CHUNK 01
===================================================================

# Zeek perf-idea triage -- chunk 01 (34 docs)

Judged against `docs/perf/status.md` + `docs/perf/investigate-later.md` as of
2026-07-02, plus the in-flight-branch facts in the dispatch brief (arc-A/B
shipped, ETS keyed-select family shipped, local-pid keying shipped, JIT
skip-bitmap landed, papercut bundle + u64 binary + recursion-deopt +
const-generic-run split in flight).

## Per-doc verdicts

- erly-zero-copy-api-boundaries.md — MAYBE — borrowed ETF decode / retained frame bytes / sink delivery; large speculative Erly API surface, dist RTT already ~1.15-1.46x (near-bar, erly-owned), needs a binary-heavy-dist bench we don't gate on.
- ets-iterator-and-element-paths.md — MAYBE — direct `lookup_element` (skip whole-object copy) is a real low-ceiling papercut; the hash `next/prev` O(n)->O(n^2) cursor part already sits in investigate-later; not a gated workload.
- ets-snapshot-streaming.md — SKIP — `tab2file`/`file2tab` peak memory; cold operator path, doc itself says "not a Phoenix request-path lever."
- ets-storage-and-select.md — MAYBE — set/ordered_set singleton-row storage (drop the singleton `Vec<Stored>`) + concurrency-sharded backend are real, but the whole select family is already SHIPPED (keyed-select/range/match-spec memo) and no ETS-contention bench is gated.
- exception-stacktrace-materialization.md — SKIP — author-admitted not steady-state; negligible ceiling on any gated workload.
- external-call-lookup-pre-resolution.md — DONE — duplicates the investigate-later "Medium" cluster already: `call_ext` two-`String` MFA key, the ~26-deep `try_intercept_*` chain gating, and the per-call `Vec<Term>` arg alloc. Not new.
- external-port-pipe-pipeline.md — MAYBE — child-port pipe copies/wakeups; real but no port-heavy gate, low priority.
- fail-stop-kernel-regions.md — SKIP — opts hot regions out of catch/stacktrace/receive-timeout semantics; BEAM-compat divergence, profile contract, no measurement trigger, and interp dispatch is JIT territory (ADR 0018).
- file-io-buffering.md — MAYBE — `read_line` byte-at-a-time -> buffered is a genuine syscall papercut, but boot/consult is ~0.7s already and off the gated path.
- frozen-code-and-closed-world-dispatch.md — MAYBE — the freeze contract is a big speculative narrowing; the one real thread worth a profiler look is the per-slot `ProcessBifCtx` module-table snapshot clone (`run_loop/mod.rs:839`) inside the run_one ~11% prologue.
- frozen-persistent-term-slots.md — SKIP — no evidence persistent_term read is hot; speculative production-only profile contract.
- gc-policy-and-heap-growth.md — SKIP — mostly "add GC cause counters" + policy A/B; GC is PROVEN not the bottleneck on the app-latency run (DREAM reclaimed 2.4M words vs C BEAM 857M).
- global-host-registry-indexes.md — MAYBE — `global` is rarely hot; the "core `send` returns the routed pid to kill the adapter's redundant second `whereis_name`" is a clean tiny Erly win, low ceiling.
- higher-order-fun-entry.md — MAYBE — fun-invocation cost for `lists:map/foldl`, `maps:map/fold`, Elixir `Enum`; dynamic-apply saves an X-reg prefix to a fresh `Vec`. Broad but diffuse, needs attribution; no HOF bench gated.
- higher-order-list-drivers.md — MAYBE — `lists:sort/2` clones the whole input to make the merge buffer; filtermap/zipwith upfront-vectorize. Real clones, but sort/2-with-fun is not gated.
- host-binary-static-profile.md — SKIP — binary-only/passive-only socket + static-TLS + private-dist profile contracts; semantic narrowing, no trigger.
- host-metadata-and-tls-caches.md — MAYBE — TLS `ClientConfig` rebuilt per `ssl:connect` (real, noted in tls.rs) is a plausible win for outbound-HTTPS-heavy code; /proc TTL cache is niche (LiveDashboard polling).
- host-substrate-query-round-trips.md — SKIP — author says the query path is cold today; the one hot user (`is_process_alive`) is covered by live-pid-liveness-fast-path.
- host-substrate-term-bridge.md — MAYBE — Dream->ETF->Dream conversion churn in global/pg/file/io adapters; direct Dream reply builders + batched HostOp drain are plausible for pg/global-heavy, not a gated path.
- http-packet-parser.md — SKIP — the `inet {packet, http|http_bin}` parser is bypassed by modern Bandit/Cowboy (they frame HTTP in userspace), so ~zero ceiling on the Phoenix gate.
- identity-term-fast-paths.md — MAYBE — pid/port/ref equality routed through full `cmp()==Equal` (deep) + atom `Arc<str>` ptr-eq short-circuit are real micro-levers; the hot local-pid maps already SHIPPED and the rest is erly-symbols (ADR 0004) territory.
- inbox-selective-receive.md — MAYBE — split signal/message index + tombstone-vs-`VecDeque::remove` shift; the `signal_count` cache is already in the in-flight papercut bundle; back-match/large-mailbox selective receive is not gated.
- io-formatting-pipeline.md — MAYBE — `io_lib:format` converts each Dream term to an Erly ETF term before formatting (real double-conversion) for logging/CT/shell; off the gated request path.
- iodata-streaming.md — MAYBE (strong) — dedup the per-crate iolist flatteners into one non-recursive walker + streaming hash/MAC/CRC/zlib + buffered `read_line`; contained safe win, real for crypto/file over large iodata, but no gated workload proves it. Good "when you touch crypto/file" work.
- jiffy-native-json-path.md — MAYBE (strong) — kill the `serde_json::Value` intermediate tree, decode/encode straight to/from Dream terms; JSON IS a weighted class in the ADR-0019 app basket, so PULL-worthy IF the basket's JSON actually routes through jiffy (vs Jason/`:json`) -- confirm the path first.
- list-sort-and-term-ordering.md — PULL — the sort comparator does a deep-equality walk THEN a deep-ordering walk per non-equal compound term; single-pass loose-order + keysort decoration + streaming key-mutation BIFs. See TOP PICKS.
- lists-hot-bifs.md — PULL — `keyfind/keysearch/keymember` materialize the whole list to a `Vec<Term>` before an early-exit scan; `member/2` is a NAMED share of the qlc profile. Borrowed cons iteration. See TOP PICKS.
- literal-index-and-loader-boundaries.md — MAYBE — literal-id operands + borrowed literal reads (`eval_operand` clones literals; arc-A made local clones cheap); helps module memory + cold load, not a gated hot path, and shared-literal-area is high-risk GC/purge work.
- live-pid-liveness-fast-path.md — MAYBE — `is_process_alive` is a node-global `RwLock<HashSet<ErlPid>>` and `logger_h_common:log/2` calls it PER log event (a named hot user); packed-local-key / generation-indexed table worth it if logger traffic is real.
- logger-backend-hot-path.md — MAYBE — ArcSwap snapshot for the `allow` gate + metadata-render avoidance; logger is a broad hidden dependency but not gated; pairs with live-pid-liveness + io-formatting.
- map-bulk-builders-and-combinators.md — MAYBE — HAMT-aware `with/without/merge/intersect` + streaming `from_list/from_keys` avoid full sorted-vector `as_map` materialization; real for large-map Elixir, not gated.
- map-opcode-staging.md — DONE — `get_map_elements` staging is covered: single-key fast path SHIPPED, multi-key alloc is in the in-flight papercut bundle. The `put_map_exact` delayed-clone residual is a low-ceiling leftover.
- map-ordering-cache.md — MAYBE — `maps:keys/1`/`values/1` are documented any-order but call `as_map` (sorts the HAMT) -- a real avoidable O(n log n); HAMT hash cache too. Not gated.
- message-only-worker-profile.md — SKIP — opts workers out of links/monitors/DOWN/selective-receive; speculative semantic profile, huge risk, additive-only-extension concern.

## TOP PICKS (the two PULLs)

### lists-hot-bifs.md  (effort S-M, risk LOW)

Core idea: `lists:keyfind/3`, `keysearch/3`, `keymember/3` call `term_to_vec(&list)`
-- allocating a full `Vec<Term>` copy of the whole list -- before a linear scan
that is allowed to stop at the first match; `member/2` takes an owned copy of each
head to compare. Replace both with a borrowed cons iterator that yields `&Term`
heads + a tail ref and early-returns on match, so the scan allocates nothing until
a result is constructed.

Why it matters against the current profile: this is one of the few docs anchored
to an EXISTING named attribution -- `docs/crates/dreamvm-interp.md` already flags
`lists:member/2` as a large share of the qlc parse-transform profile. Library code
is the small-function/many-call/linear-scan shape where per-element overhead
compounds, and post-arc-A the per-head copy is a non-atomic Rc touch that is still
pure waste on a scan that just compares.

Risk / BEAM-compat: low. The only compat surface is improper-list error TIMING
(when the `[H|T]` with a non-list tail raises) -- pin it with differential tests;
the doc's own `keymember_miss_improper_tail_error` bench name is the right guard.

Improve / correct: (1) recalibrate the `member/2` cost model (currently ~`len/16`)
against measured post-fix work so scheduler preemption on long scans stays correct
-- the doc mentions this, don't skip it. (2) The doc's "exact-match fast paths"
(atom-vs-atom, smallint-vs-smallint) can drift from `Term::eq`; only special-case
immediates that are provably identical to the general equality path, keep the
generic helper conservative. (3) Acceptance signal is the qlc microbench re-run,
not just the isolated `member` bench.

### list-sort-and-term-ordering.md  (effort M, risk MEDIUM)

Core idea: the non-higher-order sort family's comparator (`cmp_equiv`) calls
`Term::cmp_equiv_eq` (a deep `==` walk) FIRST, and on any non-equal compound term
then calls `Term::cmp` (a second deep ordering walk) -- two full traversals per
non-equal comparison of tuples/lists/maps/binaries. Add a single-pass loose-order
comparator that produces the ordering while preserving BEAM `==` numeric-tie
semantics. Plus: `keysort/2` decoration (extract the Nth key ONCE per element,
Schwartzian, instead of reopening both tuples on every comparator call), and
streaming `keydelete/keyreplace/keystore/keytake` (stop at first match instead of
vectorizing the whole list then rebuilding).

Why it matters: `cmp_equiv` / the ordering path is a shared primitive under
`lists:sort/usort/keysort/merge/umerge`, qlc sort, and Elixir `Enum.sort`.
Compound-term sort (records, tuples, maps) is common in real code, and the
double-walk is a clean up-to-2x on the comparator for exactly those terms.

Risk / BEAM-compat: MEDIUM -- this is the compat-sensitive one. Numeric ties
(integer vs float `==`), float zero, NaN ordering, map-key ordering, and fun
ordering are all OBSERVABLE through sorted output. Gate on exhaustive differential
tests vs OTP across every term shape before landing, and keep `Ord` unchanged for
map keys / internal Rust containers (only the BEAM sort surface gets the loose
comparator).

Improve / correct: the doc's aggressive keysort variant ("store indices, not
cloned keys") risks driving the design into unsafe under borrow-checker pressure --
start with cloned-key decoration (still wins if tuple-reopen dominates), measure,
and only then consider indices under ADR 0009. Fold the single-pass comparator
into `dreamvm-term` so lists/maps/qlc share ONE audited implementation rather than
a lists-local fork.

## Strong MAYBEs worth queuing (not PULLs, but above the noise)

- iodata-streaming.md — the shared non-recursive iolist walker is a real
  readability + allocation win across crypto/checksum/file/asn1, and buffered
  `read_line` kills byte-at-a-time syscalls. Contained + safe; queue behind a
  crypto/file iodata bench.
- jiffy-native-json-path.md — direct term decode/encode; genuinely PULL-worthy IF
  the app basket's JSON hits the jiffy compat crate. First action is to confirm
  whether the gated basket routes JSON through jiffy vs Jason / OTP `:json`.
- live-pid-liveness-fast-path.md — `logger_h_common` calling `is_process_alive`
  per log event through a global `RwLock<HashSet>` is a concrete named hot user;
  cheap to attribute, and the packed-local-key fix reuses the shipped keying pattern.

===================================================================
== REVIEWER CHUNK 02
===================================================================

# Zeek perf-idea triage -- chunk 02 verdicts

Batch of 34 docs triaged against the 2026-07-02 measured state (status.md +
investigate-later.md). Verdict key: DONE (shipped/in-flight), SKIP (stale/wrong/
out-of-scope/exhausted), MAYBE (plausible, needs a trigger we don't have), PULL
(actionable against the current profile; stingy on purpose).

## One line per doc

- minimal-call-frame-abi.md — SKIP — speculative closed-world frame contract that sheds stacktrace/tracing/catch; frames aren't in the current hot profile and the correctness blast radius is huge.
- module-info-materialization.md — SKIP — cold reflection path (module_info rebuild); not a gated workload, low ceiling.
- module-registry-snapshots.md — SKIP — full dispatch-map clone is a boot/reload cold path; cold start is already ~0.7s embedded, not a steady-state cost.
- monomorphic-worker-processes.md — SKIP — speculative worker-profile arc that sheds OTP semantics; a "costume" contradicting additive-extension + single-tenant stewardship.
- no-deopt-jit-profile.md — SKIP — typed-kernel no-fallback JIT profile; the JIT lever we actually need is the deopt side-table already in flight (jit-recursion-deopt).
- node-metadata-read-path.md — SKIP — nodes/* clone-heavy reads; distribution metadata polling, not gated, low ceiling.
- node-peer-pump-and-broadcast.md — MAYBE — sequential-await broadcast stalls fan-out behind one slow peer; real for large-cluster cross-node PubSub, but a workload class we don't gate on yet.
- numeric-conversion-micro-paths.md — MAYBE — as_bigint allocates a fresh BigInt per small-int in mixed-float/bitwise/compare paths + a bignum→float decimal string round-trip; low-risk cleanup, but bitwise-heavy code isn't gated and Tier-2 already covers fixnum arith.
- observability-active-hooks.md — MAYBE — per-slot Instant::now + active system_monitor snapshot reads; concrete only when those features are on (the per-slot timestamp is the one always-on papercut).
- observability-free-profile.md — SKIP — compile-out-tracing profile; the trace-off path is already cheap and the real trace-gate RMW was already fixed (#31 borrow-not-clone).
- offline-specialization-and-build-profiles.md — SKIP — blue-sky manifest/capability-contract catalog; a research direction, not v0.7-actionable (PGO/LTO/target-cpu build profile is the one salvageable sub-item).
- os-mon-cpu-util-shape.md — SKIP — cpu_sup:util quadratic diff; the doc itself flags it low-priority, tiny ceiling.
- password-hashing-dirty-and-marshalling.md — PULL — bcrypt/argon2/scrypt run synchronously on the scheduler thread (cost 100-300 ≈ 100-300ms), freezing co-scheduled processes; a fairness gap matching DREAM's own no-block_on discipline, plus a likely argon2 double-compute.
- pending-dist-queue-rootset.md — DONE — the pending_dist_link_exits leak + the per-slot GC-rootset fold this targets was root-caused and FIXED 2026-07-02; the "pending-root zero fast path" it proposes IS what the leak fix delivered (queues empty on the non-distributed path).
- perf-attribution-counters.md — SKIP — premise ("dev box has no perf, so add bespoke internal counters") is STALE; perf + frame-pointer attribution now works in-sandbox and is the primary tool.
- persistent-term-read-path.md — MAYBE — RwLock-read + copy-out per get; an arc-swap snapshot is a clean lock-free-read win for get-heavy config loops but isn't currently measured/gated.
- persistent-term-write-and-info.md — SKIP — info/0 / get/0 / put_new touch diagnostic paths; low ceiling, not gated.
- phash-borrowed-traversal.md — MAYBE — phash2 clones the whole term + every node onto an owned work stack for a read-only walk; a clean low-risk borrowed rewrite that preserves hash values, but phash2 isn't named in the current hot profile.
- port-table-ready-queues.md — MAYBE — drain_port_messages scans all ports every scheduler tick even when empty (the exact scan-when-nothing anti-pattern already killed elsewhere); worth a frame-pointer check in a socket-heavy serving profile.
- prim-file-ipread-and-positioned-io.md — SKIP — DETS ipread batching; niche (DETS/Mnesia-on-DETS), not gated.
- prim-tty-control-plane.md — SKIP — terminal control plane (dreamvm erl / IEx), not a server hot path.
- process-bif-context-setup.md — PULL — every scheduler slot clones several Arcs, reads the module-registry lock for a dispatch snapshot, and allocates 5 fresh output Vecs; a per-slot prologue cost, now measurable, adjacent to the known ~11% run_one slot prologue.
- process-control-bif-parsing.md — SKIP — process_flag/process_info atom-name compare chains; supervisor/diagnostic paths, low ceiling.
- process-death-cleanup.md — MAYBE — owner-indexes so exit touches only owned resources vs scanning global tables; real for resource-owning short-proc churn, not gated.
- process-dictionary-storage.md — SKIP — pdict linear scan is fine for the tiny dicts that dominate; a hashmap fallback is tricky (needs Erlang-equiv key hashing) and not gated.
- process-introspection-substrate.md — MAYBE — a pending-target queue to replace the all-pid scan in parked check_process_code drains is clean, but observer/purge aren't gated hot paths.
- process-metadata-small-shape.md — SKIP — duplicates the existing investigate-later "Process struct bloat → Box<ProcessRareState>" item; adds no new analysis.
- process-register-frame-layout.md — MAYBE — inline X-bank / compact frames / more peek_operand borrowed reads; the borrowed-read sub-item overlaps the queued clone-on-read ABI item and per-proc RSS is already ~4kB (footprint lever spent).
- process-suspend-bookkeeping.md — SKIP — debugger-only suspend state rare-state box; tiny footprint win, duplicates the rare-state idea.
- profile-fact-ir-pass.md — SKIP — interpreter type-specialized IR = superinstruction territory (ADR 0018 exhausted); the JIT already type-specializes via guards.
- profiled-ets-storage.md — SKIP — ETS backend-profile contract family; the measured ETS wins (keyed-select, match-spec memo, O(1) size) already shipped.
- qlc-composite-workload.md — MAYBE — turning the QLC differential battery into a perf harness is useful integration-bench infra, but it's measurement scaffolding, not a lever, and QLC isn't gated.
- ram-file-payload-sharing.md — MAYBE — share RAM-file read bytes via Arc<[u8]> (easier now post arc-B) instead of copying; niche (erl_tar / archive extraction), low priority.
- rand-seed-virtual-pdict.md — PULL — every implicit rand draw eagerly materializes the state tuple + queues a deferred pdict write though it's only observable via get(rand_seed); a virtual slot backed by the compact Process::rand_state removes per-draw allocation on a genuinely common op.

## TOP PICKS

### rand-seed-virtual-pdict (PULL)
Core idea: rand:uniform/0, uniform/1, bytes/1, uniform_real/0 all update the
compact `Process::rand_state` AND then build a full Erlang state tuple
(`randstate_to_tuple`) + queue a `(rand_seed, State)` deferred pdict write +
interpreter drain — every draw. The tuple is only observable via
`get(rand_seed)` / `get()` / `get_keys`. Make `rand_seed` a virtual pdict slot
backed by `rand_state`; materialize the tuple lazily only when observed.
Why it matters now: rand draws are common in real code (ID generation, backoff,
Phoenix, test-data) and this is pure per-draw allocation waste — a whole tuple +
pdict pair + drain on the hot path for a value almost nobody reads.
Effort: M. Risk: LOW-MED (BEAM-compat) — the pdict-visibility contract is the
delicate part: user `put(rand_seed, V)` / `erase(rand_seed)` must interact
exactly with the implicit state, and state-passing rand fns must NOT touch pdict.
Improve/correct: the doc's four-state override model (absent / rand-owned /
user-owned / erased) is right; drive the differential gate off exactly those
transitions plus `get()`/`get_keys(Value)` echo. Add the rand-loop bench FIRST
(uniform/0 tight loop with and without a periodic `get(rand_seed)`) so the win
is proven before the contract work.

### process-bif-context-setup (PULL)
Core idea: every scheduler slot builds a fresh `ProcessBifCtx` — clones the ETS
registry / code server / code path / persistent-term / other Arc handles, reads
the module-registry RwLock to clone the dispatch-table snapshot, loads scheduler
count, and allocates 5 fresh Vecs (spawn_requests, wakeups, signal_wakeups,
loaded_modules, deleted_modules) that are ~always empty in steady state.
Why it matters now: this is per-slot, on the hot path, and adjacent to the
already-measured ~11% `run_one` slot prologue. It's the same family as the
scheduler drains that frame-pointer perf already caught (build-a-Vec-when-nothing
-to-drain, drain_spawn_intents 11%→1.3%) — a clean, now-measurable lever.
Effort: M. Risk: MED — capacity-reused scratch Vecs must not leak stale
pids/module names/spawn requests across slots; a generation-stamped module
snapshot must preserve code-load/purge/`init:get_argument` slot semantics.
Improve/correct: two concrete moves, do them independently. (1) Per-scheduler
scratch for the 5 output Vecs (clear-don't-realloc, hand to the dispatcher, drain
and reclaim capacity) — mirrors the shipped drain fixes. (2) Generation-stamped
dispatch snapshot cached on the scheduler so a slot skips the module-registry
lock read + Arc clone when no code loaded since last slot (the environment.rs
comment already flags "ArcSwap avoided until a benchmark proves the lock matters"
— perf now works, so that trigger is armed). Attribute with frame pointers first
to size it against the run_one prologue.

### password-hashing-dirty-and-marshalling (PULL)
Core idea: bcrypt/argon2/scrypt run synchronously inside the BIF on the scheduler
thread (fixed reduction costs 100/300 that don't reflect the real 100-300ms of
CPU). While one process hashes, every other process on that scheduler is frozen.
Route these through a dirty-CPU pool and deliver the result async; separately,
verify+fix the likely argon2 double-compute (`hash_password_into` for raw THEN
`hash_password` for the PHC string — recomputes the KDF).
Why it matters now: this is the exact anti-pattern DREAM already forbids for
sync syscalls ("no Handle::block_on in a BIF body — it freezes every other BEAM
process"; resilience.md + ADR 0012). phx.gen.auth login/registration is a real
Phoenix path, and 100-300ms of scheduler starvation per hash is a latency-fairness
bug by DREAM's own standard, not a throughput micro-opt.
Effort: the argon2 double-compute fix is S (verify with a bench, then build the
PHC string from the already-computed raw output — must stay byte-identical to
:argon2_elixir). The dirty-routing is M-L and DEPENDS on a dirty-CPU substrate
existing (the doc references [[dirty-work-and-long-bifs]], itself unbuilt) — that
dependency is the real cost and should be scoped as its own arc.
Risk: MED — result delivery on caller death, dirty-pool sizing; PHC/bcrypt/scrypt
output bytes must not drift (existing compat tests guard this). Correction to the
doc: don't lead with borrowed-input marshalling — the CPU work dominates by 3-4
orders of magnitude, so marshalling is noise; the win is entirely WHEN the work
runs (off-scheduler) plus the double-compute, not HOW inputs are copied.

===================================================================
== REVIEWER CHUNK 03
===================================================================

# Zeek perf-idea triage -- chunk 03 (34 docs)

Grounded against `docs/perf/status.md` + `docs/perf/investigate-later.md` (working
tree) and the current-state facts in the dispatch brief (arc-A/arc-B shipped,
local-pid keying shipped, ETS keyed-select shipped, JIT recursion-deopt +
run<const JIT> split + u64 binary fast paths + papercut bundle in flight, perf
works in-sandbox with frame-pointer attribution).

## One line per doc

- regex-run-pipeline.md — MAYBE — safe `re:*` allocation cleanups (raw-pattern compile-per-call cache, borrowed UTF-8 subjects, capture-list build); real for Elixir `Regex` w/o compile but `re` is not a gated workload, needs attribution.
- registry-send-fast-path.md — MAYBE — registry read-side (whereis/alias) RwLock+full-pid-clone snapshots; pairs with the shipped local-pid keying arc but has no measurement trigger and name-heavy send is not gated.
- release-archive-and-upgrade-artifacts.md — SKIP — cold-path release tar/`.rel`/`.appup`/`.relup` walking; the doc itself says it must not outrank runtime work, no cold-start attribution points here.
- release-config-parse-cold-path.md — SKIP — cold-path `sys.config`/`vm.args`; the one real ugliness (render-term-to-text-then-reparse round-trip) is a cleanup, not a v0.7 perf lever.
- research-vm-directions.md — SKIP — giant menu of beyond-BEAM contract/AOT/dataflow/actor-fusion directions; v0.9 "beyond BEAM" material, no concrete design, trades BEAM-compat; not v0.7-actionable.
- resource-access-model.md — MAYBE — `Resource<T>` `Mutex<Option<T>>` lock on every socket/TLS/host op; relevant to the open serving path but attribution-first, no trigger, current serving gap is attributed to dispatch+scaling not resource locks.
- runtime-diagnostic-snapshots.md — SKIP — `memory/0`/`processes/0`/`system_info(procs)` O(n) walks; diagnostic BIFs, not on any gated hot path.
- runtime-microstructure.md — MAYBE — grab-bag (front-enqueue, alias reverse index, registry shard, atom cache, io_reply guard, timer scratch); the io_reply-guard + timer-scratch legs overlap the in-flight papercut bundle, the rest need attribution.
- runtime-profile-contracts.md — SKIP — opt-in non-OTP profiles (throughput/compute/message-only/frozen); large additive-contract program, v0.8/v0.9; the compute-scaling gap is being closed by R6 steal + JIT while keeping full OTP semantics.
- rust-host-drive-loop.md — MAYBE — `drive_rust_hosts` iterates every installed host per slot (runs in every booted daemon); same "scan-per-slot when idle" class as the shipped drain fixes, but the scan is a small fixed set (~5-10 hosts), so bounded; profile it before the ready-host queue.
- scheduler-task-process-slot-join.md — PULL — the `run_one` slot prologue does ~5 full-pid lookups across `Pool.tasks`+`ProcessTable` per slot; directly targets the profiled run_one ~11%. (see TOP PICKS)
- self-mailbox-sweep-and-forward.md — MAYBE — `controlling_process/2` + pg-demonitor mailbox sweep; empty/no-message fast path is a cheap safe add but these are rare control-plane paths, low ceiling.
- shape-specialized-terms.md — SKIP — profile-based record/schema-map/atom-select shape contracts; contract-program family, v0.9; JIT already does guarded type-spec within BEAM-compat.
- slot-current-context.md — MAYBE — per-slot TLS install/clear of ~5 current-context handles + a `RwLock<Option<Pid>>` write/clear every slot; companion to the slot-join PULL, the combined `SlotCurrent` object is a safe cleanup, needs attribution to size.
- small-result-tuple-builders.md — SKIP — `Term::tuple2/3/4` helper layer; pure readability prep for an inline-tuple backend that was MEASURED net-zero and reverted (`Boxed::Tuple(SmallVec)`), so the rationale is undercut.
- socket-option-control-plane.md — MAYBE — `inet:setopts/getopts/getstat` atom->`String` matching; setup-path only, atom-id decode is a safe cleanup for accept/setup storms, low ceiling.
- socket-port-receive-pipeline.md — MAYBE — socket recv/framing/active-delivery copies + registry lock; serving-relevant and arc-B (`Arc<[u8]>`) now makes retained receive buffers zero-copy-feasible, but serving is currently attributed to dispatch+socket-pin scaling not copies; profile first. (noted in TOP PICKS as the serving cluster)
- socket-resource-registry.md — MAYBE — TCP/UDP/TLS global `OnceLock<Mutex<HashMap>>` tables, pointer-keyed, clone-per-lookup; plausible contention under many concurrent sockets (serving), needs attribution; sharding/slab is the fix. (serving cluster)
- spawn-intent-ready-queue.md — DONE — the headline lever (all-process `drain_spawn_intents` scan) already SHIPPED 2026-07-02 (scans process values, 11%->1.3%); residual export-lookup-map + spawn-target cache are minor and spawn-heavy churn is not gated.
- ssl-capability-and-control-plane.md — MAYBE — `crypto:supports`/`ssl:versions`/`cipher_suites` rebuild fixed terms per call; setup/diagnostic path, static-descriptor caching is safe but ungated, low ceiling.
- string-numeric-conversion-bifs.md — MAYBE — `integer_to_list/binary` via `String`, `list_to_integer` two-pass; broad (io/logging/boot) but low ceiling; `itoa`/stack-buffer small-int formatting is a fine safe cleanup, needs attribution.
- system-info-static-answers.md — SKIP — `system_info/1` rebuilds static charlists/templates per call; diagnostic, not gated.
- term-native-etf-codec.md — MAYBE — direct `Term`<->bytes codec skipping the `erly_etf::Term` intermediate tree; DUPLICATES the existing investigate-later "ETF codec round-trips through a full intermediate tree (L, measure first)" entry, and dist is bound by the async RTT machinery not encode allocs, so low priority.
- time-and-unique-integer-bifs.md — MAYBE — atom-index time-unit dispatch + `unique_integer` `SeqCst` global atomic per-scheduler blocks; logger/telemetry-flavored, low ceiling, `unique_integer` monotonic guarantee is correctness-sensitive.
- timer-cardinality.md — MAYBE — binary-heap+map vs timing-wheel; a real documented OTP data-structure gap but the doc itself says timers do not explain the current app geomean; no measured trigger.
- tls-pem-material-cache.md — MAYBE — reparse PEM cert/key/CA per setup; `ssl:clear_pem_cache/0` is currently a no-op stub while OTP has a real `ssl_pem_cache`, so there is an OTP-parity flavor + a setup-storm win, but not a gated hot path.
- tls-record-data-path.md — MAYBE — `ssl:send/recv` copies, per-call buffer allocs, write-half mutex; serving-relevant (HTTPS), arc-B enables retained plaintext; passive-recv buffer reuse is a cheap safe win, the rest is a large arc needing attribution. (serving cluster)
- trace-active-path.md — MAYBE — `MfaKey` as `String`, active-trace per-call alloc/hash; only costs when tracing/profiling is ON, not steady-state; interned keys help profiling-tool users, low general priority.
- tuple-update-and-conversion-bifs.md — MAYBE — `setelement`/`insert`/`delete_element` clone-whole-`Vec`; direct prefix/suffix copy builder + no-op `setelement` return are safe record-heavy papercuts, low ceiling, the "prepares flat tuple" rationale is weakened by the reverted inline-tuple attempt.
- typed-kernel-contracts.md — SKIP — opt-in `i61_checked`/byte-packet/proper-list module contracts; contract-program, v0.8/v0.9; the small-int arithmetic contract is already delivered by the JIT Tier-2 fixnum fast paths (guard+deopt) within full BEAM-compat, no contract needed.
- unicode-chardata-streaming.md — MAYBE — `characters_to_binary` two-pass (codepoints then UTF-8) + borrowed valid-UTF-8 fast path (skip decode/re-encode); a real common-case win for binary strings through `unicode:*`/`~ts`/`put_chars`, safe, low-medium ceiling, not gated.
- unsafe-arena-exact-roots.md — MAYBE — narrow the conservative full-X/Y-register rooting to exact live roots (~19% on sieve N=5000 historically); high ceiling but very-high-risk memory-safety work, ALREADY tried+reverted (leak poison found live cons outside the narrowed extent); the live-root metadata it needs OVERLAPS the JIT recursion-deopt side-table's liveness@callsites requirement, so co-design rather than a standalone branch. (see TOP PICKS note)
- wakeup-queue-batching.md — PULL — `pending_wakeups` `mem::take` drops capacity every slot + no dedup on storm fanout; capacity-preserving drain is the proven per-slot-churn class, dedup helps monitor/link/purge storms. (see TOP PICKS)
- zlib-one-shot-buffering.md — MAYBE — `zlib` one-shot flatten-then-collect copies; borrow-plain-binary-input + exact output capacity are safe cheap wins for compress-heavy paths (HTTP gzip), low ceiling, not gated.

## TOP PICKS (PULL)

### scheduler-task-process-slot-join.md — effort M, risk medium (BEAM-compat: low)
Core idea: the hot `run_one` slot boundary looks the same pid up ~5 times across
two independent maps (`Pool.tasks` for task state, `ProcessTable.processes` for
status/trace-flags/signal-len/save-calls). Introduce a `RunningSlot` handle built
once after dequeue that snapshots the small hot lifecycle state and collapses the
repeated same-pid reads into one pre-slot read + one post-slot writeback.
Why it matters now: the current message-passing profile names the run_one slot
prologue at ~11% -- the single biggest non-dispatch message-passing residual. The
local-pid keying arc (shipped) already made each lookup cheap, but this attacks
the NUMBER of lookups, which keying did not.
Corrections/sharpening: the cheap leg ("redundant ~5x `table.get` in slot setup
-> one `get_mut`") is ALREADY in the in-flight papercut bundle -- this doc is the
principled follow-on, so scope it as "after the papercut lands, does a RunningSlot
snapshot remove the residual?" The doc's own risk note is right: the hard part is
the borrow shape around the dispatcher + BIF-table access, not the idea. Fold in
slot-current-context.md (the per-slot TLS installs + `RwLock<Option<Pid>>` write)
as the same-boundary companion -- one combined slot-current object plus the
RunningSlot handle is the coherent unit. Measurement plan: frame-pointer profile
`run_one` on pingpong/gs_pingpong +S1 (it works in-sandbox now), confirm the
prologue lookup count before and after; gate on differential status/priority/trace/
save-calls/exit parity.

### wakeup-queue-batching.md — effort S-M, risk low (BEAM-compat: low)
Core idea: `ProcessTable::pending_wakeups` is drained with `std::mem::take` every
slot, dropping the vector's retained capacity so it reallocates on the next
non-empty slot; and storm producers (monitor/link/purge/timer fanout) can push
duplicate pids that each cost a table+pool lookup. Fix: capacity-preserving drain
(append into per-scheduler scratch, clear-retain) + thresholded dedup only for
large lists.
Why it matters now: the capacity-dropping per-slot drain is the exact same
"per-slot allocation churn" class that already paid off this arc (the
`drain_spawn_intents` and dist-link-exit-leak fixes cut ~10%+ combined). It is
low-risk, measurable, and complements the papercut bundle.
Corrections/sharpening: do NOT sell this as the fanout app-gate fix -- PubSub 1->N
fanout wakes N DISTINCT pids, so dedup does nothing there; dedup only helps
monitor/link/purge STORMS (one exit -> many re-wakes). The honest ceiling is the
doc's own "low for ordinary, medium for bursts." Recommend BUNDLING the
capacity-preserving-drain leg into the existing in-flight papercut pass rather
than a standalone branch, and gating the dedup leg on a wake-attribution counter
(unique vs total pids) actually showing storm dups. Keep first-occurrence order
for signal/message ordering.

## NOTE on unsafe-arena-exact-roots.md (high-ceiling MAYBE, not a standalone PULL)
Flagging it above the other MAYBEs: it carries a real measured 19%-on-sieve data
point AND the exact-live-root metadata it requires (per-instruction live-X masks +
Y frame descriptors at every yield/safepoint) is the SAME infrastructure the
in-flight JIT recursion-deopt side-table needs ("liveness@callsites + process-owned
Y spill", per jit-recursion-deopt.md). Building that liveness pipeline once could
serve both. It is NOT a standalone pull because (a) it is memory-safety-critical
(a missed root = UAF; it was already tried and reverted for exactly that), and (b)
the reward workload (sieve) is a report-only diagnostic, not a gate. Recommendation:
when the recursion-deopt liveness metadata is built, add the differential
root-verifier from this doc as a second consumer and re-measure -- do not open an
independent exact-root branch first.
