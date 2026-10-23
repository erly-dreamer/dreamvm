# Performance recovery

This is the authoritative performance plan. It owns the measured gap, the
structural program that closes it, the order of work, and acceptance. Rust
interop and performance remain equal shipping requirements
([ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md));
the [runtime delivery plan](runtime-architecture-ceiling-removal.md) owns the
interop sequence, and the
[interop compatibility analysis](../design/structural-change-interop-compatibility.md)
records what each structural change must preserve. The
[performance status](../perf/status.md) owns current numerical claims and
[dated runs](../perf/runs/) own provenance.

## Outcome

Every row of the historical basket runs at or below the cost of the
historical default product recorded by the
[v0.8 full baseline](../perf/runs/v0.8-full-baseline-2026-08-02.md), on its
retained workload, input, features and recorded metric, with exact pinned-OTP
semantics. Exact includes reductions: the historical default over-counted
reductions (Fib 37 at 4.75 times OTP) and yielded at the wrong points, so it is
a cost comparator, not a behavior oracle. Pinned OTP stays the behavior oracle
and the standing performance comparator. A faster incompatible result is
rejected.

The same release keeps every Rust interop capability the runtime has today:
same-pid Rust processes and native hosts, the borrow law, fibers and their
thread pin, typed mailboxes, the embedding API and SDK surface, capability-gated
test doubles and virtual time, `dreamvm:spawn_native`, Rustler NIF
compatibility, and distribution.

## Continuation boundary

The iterator and receive-control cut is integrated. The
[iterator measurement](../perf/runs/map-next-union-2026-10-22.md) accepts its
incremental gains and explicit control costs. Focused map-source, alias and
regex checks qualify the discovered local correctness fixes. Implementation is
paused after the integrated fixes and final validation in both repositories. A
later session resumes the unfinished S1 to S5 program from
[performance status](../perf/status.md) and the retained source, rather than
reopening rejected experiments. The October 22 historical comparison is a
frozen product measurement; subsequent local wins and correctness checks do
not update its rows or establish original-basket recovery.

Broader native helper and linked-call coverage, walkable native frames,
preserving minor collection, literal areas, remaining bounded data operations,
boot costs, and density and scaling qualification remain unfinished. The
[term preparation plan](term-preparation-and-ownership.md) retains leaf costs.
Choose the next boundary from current attribution on the original workloads.
The projections below describe the earlier design hypothesis, not measured
completion percentages or current product costs.

## Where the gap is

The [2026-10-18 structural attribution](../perf/runs/structural-attribution-2026-10-18.md)
assigns every instruction of the tip-minus-historical gap to a mechanism.
Work-only instruction ratios on the frozen pre-S1 tip:

| Row | Ratio | Where the gap goes |
| --- | ---: | --- |
| External calls 5M | 6.41 | native host loop per external call 38%, per-call entry-cost and canonical-BIF search 34% |
| Identity append 5M | 29.6 | canonical-BIF string search and its `memcmp` 66%, native-exit reader 24% |
| Fib 37 | 1.63 | native parent publication per yield 34%, slot round trip per yield 23%, boot 20% of whole-command |
| Parser 20 x 1 MiB | 3.67 | native exit per `bs_match` 39%, per-word storage qualification 22%, yielding `binary:split` 20% |
| Counters 4 x 3M | 3.62 | per-call canonical-BIF search and saved-call probe 86% |
| Ring 1000 x 750K | 4.18 | custody re-proof 26%, per-instruction gates 19%, read loans 16%, origin index 8%, msacc 8% |
| Gen_server 300K | 4.68 | settlement outside the dispatcher 40%, custody 27%, read loans 19%, gates 19% |
| ETF 500 | 15.3 | rooted yielding `=:=` 72%, yielding encode 17%, replacement GC 9% |
| Selective receive | 4.0 | read-loan tuple test 38%, pid-keyed receive operations 29%, gates 34% |
| Boot | 7.28 | bundle SHA-256 23%, kernel I/O bootstrap 24%, nine `persistent_term:put` 14% |

Two conclusions frame the plan.

1. **Parity needs deletion, not tuning.** On eight of ten rows the tip has
   almost no compensating wins, so 97 to 100 percent of each added layer must
   leave the common path. A four times cheaper proof, loan or index still leaves
   a row 1.5 to 2 times behind.
2. **Five structural changes cover the gap,** plus a tunables track and a
   boot track. Each structural change removes a mechanism from the common
   path; none makes it cheaper.

Boot is about 80 ms of CPU per command against 15 ms historically. Short
whole-command rows (append, external calls, Fib) cannot recover while boot is
several times the historical cost, so boot is a first-class track, not a
subtraction.

## The program

### Tunables (no design, land now)

Each is a local change with an exact law or a differential. Several attributed
tunables have already landed (per-site native entry facts, BIF entry baselines,
idle accounting without the VM-wide lock, the empty trace-retirement check, the
settled native-service refusal, guard BIF reductions); the stage gate
re-measures rather than trusting the projection below.

- **Build-time bundle digest.** Compute the embedded OTP and Elixir archive
  digest in `build.rs`, and in `dreamvm build` for generated executables, and
  store it beside the archive. The native-text plan identity (ADR 0050) is
  unchanged. An embedder that supplies its own archive keeps a runtime digest,
  computed when the first native text plan needs it, not at boot. Raw-beam
  autoload digests and the BIF ABI fingerprint move to build time the same way.
- **`length/1` inline prefix.** Count inline within the remaining reductions
  and trap only past it, as OTP's `erts_trapping_length_1` does. Same rule for
  any always-yielding BIF on a short input.
- **Accounting and global locks.** Per-home microstate cells; the VM-wide lock
  only while msacc is enabled or a reader gathers; `VmClock::observe` once per
  slot for accounting only (timer deadlines and time BIFs keep their own reads,
  see the virtual-time rule in the compatibility analysis); a pending word read
  before any VM-global queue lock.
- **Reduction parity.** Charge OTP's factors: no generic term-build precharge
  on yielding BIF returns, `term_to_binary`'s loop factor and `binary_to_term`'s
  bytes-per-reduction budget, OTP-rate map BIF charges, two reductions for
  `list_to_tuple` and `unique_integer` plain paths. Each fix lands with a
  pinned-OTP reduction differential. `=:=` charging nothing is completed by S5.
- **Cranelift IR logging.** Per-function IR moves from INFO to DEBUG. Today it
  writes 17 to 28 KB to stderr on every run, which is observable as well as
  costly.

### Boot

The OTP kernel I/O processes stay: `erlang:registered()` observes them. They
become cheap, not absent.

- The tunables above remove the bundle digest and move the autoload digests
  and ABI fingerprint to build time.
- `persistent_term:put` detaches a fitting term in one bounded step instead of
  recounting the whole root inventory per advance step.
- The bootstrap Erlang runs at ordinary cost once S1 to S3 remove the
  per-operation tax; it currently runs at about 14.5k instructions per
  reduction.
- Module literal activation moves to the S5 literal range.

A pre-initialised boot image would be the only way to execute zero boot
reductions. The [boot design](../design/boot-startup.md) records that path as
rejected; this plan does not reopen it. If boot remains the residue on a
whole-command row after S5, that row's evidence decides whether to.

### S1: the run lease is the custody proof

[Design](../design/s1-run-lease-custody-proof.md),
[ADR 0059](../decisions/0059-run-lease-custody-proof.md). A move-only
generation claim in the resident body makes directory lifecycle transitions
reachable only through the body. Custody is proved once at lease acquisition;
projections, peers, settlement and restore do not re-read the directory.
`ResidentOps` is bound to the current resident.

Removes M1. Laws: zero directory reads per yield round trip, ring hop and
gen_server call; `Pid::local_parts` per gen_server call at most the historical
count. Precondition for S2's per-slot flags, S3's in-place peer effects and
S4's in-slot continuation.

The design mints and consumes the claim in one cutover, keeps the mirror
audit and property model as permanent evidence with no shadow proof, and
includes the native-host drive path in the cutover (compatibility analysis,
S1).

### S2: slot-scoped storage access

[Design](../design/s2-slot-scoped-storage-access.md),
[ADR 0060](../decisions/0060-slot-scoped-storage-access.md). One
`RegionSetSegment` per exclusive term scope; holder words qualified at mint,
children range-checked; `test_heap`-style direct cons and tuple construction;
one obligations word per instruction; the three-layer action hook becomes a
cell load.

Removes M2 (except ETF's engine-multiplied share), M12, and the construction
half of S8. Laws: source openings at most one plus movements per segment, zero
`Weak` upgrades from reads, zero root admissions per `put_list`, zero slow
prologues on a plain loop. Mostly a conformance fix to ADR 0041's existing
`region-set-v1` contract.

The scheduler-local accounting items of its section 7 are the accounting
tunable above, with the clock observation used for accounting only. The
`with_term_scope` lease argument reaches the prepublication admission scopes
and the host drive (compatibility analysis, S2).

### S3: bounded effects commit in place

[Design](../design/s3-effects-commit-in-place.md),
[ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md). Same-owner
sends, self-sends, alias sends, monitor and demonitor commit inside the
dispatcher under one quiet-receiver law; same-owner delivery copies once; a
per-scheduler effect workspace replaces per-effect scratch; hot stop and holder
types shrink; allocation origin comes from placement.

Removes M3, M4 and M5. Laws: two slots and two context switches per
gen_server call, zero `Requested` settlements per call, mallocs per call at
most 52, zero origin locks per allocation pair.

The design keeps an exact slim index for generic allocator backends so
embedders keep `erlang:memory`, recycles drained origin arenas, gives explicit
tcaches only to scheduler and dirty threads, requires direct application to
commit the receiver's existing wake, and lends the effect interface to the
native-host send path (compatibility analysis, S3).

### S4: native frames are real frames, and native code links natively

The [current bounded production boundary](../design/s4-native-frames-and-links.md#current-abi-production-boundary)
is selected separately from the remaining S4 outcomes below. Broader linked
calls, frame walking, helper coverage and original-basket recovery remain open
under the proposed ADR 0062. Numerical qualification belongs in the dated
performance evidence, not this remaining-work plan.

[Outline design](../design/s4-native-frames-and-links.md). Four parts:
in-slot continuation at budget expiry while the scheduler has nothing else
runnable (M6); native frame records walkable inside a slot and published only
when the slot really ends (M7); per-site native link cells validated by the
code epoch, plus one per-VM helper table for BIF, binary-match and allocation
helpers (M8); per-site facts baked at native text preparation (the rest of
M8a). Needs a new native product ADR.

Laws: zero native parent publications per quiet yield; zero host-loop exits
per linked external call; slots per native-loop remote call 1 (today 2.15);
context switches equal to OTP's on every row.

### S5: bounded data operations, the OTP way

[Outline design](../design/s5-bounded-data-operations.md). Non-yielding `=:=`
and term order under one segment with an explicit raw-word stack; codec
continuations with movement fenced for the owning process (off-heap encode,
size-first decode); short `binary:split` and `binary:matches` inline within the
budget; a preserving minor collection that promotes into old storage and never
rescans it; an immutable literal range that collection skips and heap
accounting excludes, copied only on purge. Needs a new ADR amending ADRs 0041
and 0049.

Laws: zero reductions charged by `=:=`; zero root admissions per compared
child; zero collections inside a fenced codec continuation; minor collection
cost proportional to young survivors; `process_info` heap sizes equal to OTP's
for a process holding a large literal.

### Residual closure

After S5, rerun the attribution with the same method. Known candidates that
no stage fully owns: interpreter dispatch self time and by-value moves (14
percent of the gen_server gap), call and export resolution per slot, identity
decode through `arc_swap`, the per-switch slot floor on blocking receive, and
the compiler, socket, compression, timer, distribution and scaling rows, which
the attribution did not cover. The
[term preparation candidates](term-preparation-and-ownership.md) are leaf work
available to any track that owns their files.

## Order and parallel tracks

```text
 tunables + boot track (any time; boot gains also arrive with S1-S3, S5)
        |
 S1 custody ----------+------------------------+
        |             |                        |
        v             v                        |
 S2 storage    S3 effects (C4 allocator        |
   + gates        can land any time)           |
        |             |                        v
        +------+------+--------------> S4a in-slot continuation
        |      |                               |
        |      v                               v
        |   S4c link cells + helper table <-- S4b walkable native frames
        v
 S5a non-yielding relations, fenced codecs
        |
        v
 S5b preserving minor GC (walks S4b frame records) --> S5c literal range
```

S1 and S2 are independent in soundness and additive in gain; S2 commits that
edit S1's files follow S1's corresponding commits. S3's peer effects rely on
S1's claim-backed borrow but are correct without it. S4 needs S1 (the held
lease is the yield authority), S2 (helpers run under the segment, and the
obligations word carries the trace and interrupt bits that the in-slot check
and native prologues test). S5a needs S2's segment. S5b needs S4b so native
frame records are roots, and S2's mutation guard.

Five tracks can run at once. File fences:

| Track | Owns | Must not edit |
| --- | --- | --- |
| Custody and effects (S1, then S3) | `dreamvm-sched` `resident_store.rs`, `process_kernel/**` (except `kernel/yielding.rs`), `run_loop/mod.rs` effect callback and settlement arms; `dreamvm-process` `pid_directory.rs`, `live_set.rs`, `table.rs` close and halt, `resident_ops*`; `dreamvm-host-runtime` `process_tier/mailbox.rs`; `dreamvm-rust-process` `trait_def.rs`, `host.rs`; `dreamvm-term` `identity.rs`, `storage/direct_copy.rs`; `dreamvm-alloc/**`; the CLI allocator lines | `run_slot`, gates, segment code, native entry |
| Storage and dispatch (S2) | `dreamvm-term` `region_set/storage.rs` segment and append sections, `storage/term_ref.rs`, `owner_read.rs`, `semantic_source.rs`, `owner_term_build.rs`; `dreamvm-gc` `heap.rs`, `heap/scope_*.rs`, `heap/sizing.rs`, `heap/owner_transfer.rs`; `dreamvm-interp` `lib.rs` `run_slot` and gate setters, `dispatch/data.rs`, `resident/stateless_prepare.rs`; every `with_term_scope` call site for the signature change | S1's six interpreter call sites, `process_kernel/active_scope/*`, `direct_copy.rs`, collection |
| Native (S4) | `dreamvm-interp` `selected_native_entry.rs` and `selected_native_*`; `dreamvm-jit-cranelift/**`; `dreamvm-native-statepoint/**`; `dreamvm-native-code/**`; `dreamvm-bif-erlang` `canonical_bifs.rs` and saved-call dispatch; `run_loop/mod.rs` yield and handoff arm | effect arms, accounting lines, segment internals |
| Data operations (S5) | `dreamvm-bif-erlang` `cmp.rs`, `term_to_binary.rs`, `binary_to_term`, binary BIFs; `dreamvm-term` `inline_exact.rs`, `owner_map_semantic.rs`, `lexical_semantic.rs`, `persistent_map_store/**`, `region_set/storage/collection.rs` and the collection section of `storage.rs`; `dreamvm-gc` `heap/collection.rs`; `dreamvm-process` `yielding_roots.rs`; `dreamvm-sched` `process_kernel/kernel/yielding.rs` | segment and append sections, gates |
| Tunables and boot | `dreamvm-code-server` `runtime_bundle.rs`, build scripts, `dreamvm` boot assembly, the boot executor, `dreamvm-bif-erlang` `msacc.rs` and BIF reduction factors, `dreamvm-timer` clock observation, JIT logging configuration, `dreamvm-persistent-term` | structural files above |

Shared hazards: `storage.rs` (S2 segment, S5 collection), `run_loop/mod.rs`
(S1 one call site, S3 effect arms, S4 yield arm, accounting lines),
`dreamvm-interp/src/lib.rs` (S1 call sites, S2 `run_slot`, S3 send and
process-BIF arms, S4 native admission), and `resident_ops/backend.rs` (S1, then
S2's slot-request cell, then S3's effect interface, in that order). Each
hazard is edited by range; the later track rebases on the earlier.

## Cutover rule

Nothing ships until the whole program is done, so every structural change is a
direct cutover to its end state: no temporary scaffolding, compatibility
shims, inactive precursors, shadow hooks, or selectors. Intermediate commits
of a series may be red; the series tip carries the laws, the differential and
the deletion of everything it replaced. Permanent test configurations that
serve as differentials (an all-slow dispatch switch, an all-settle effect
switch, a fresh-open oracle) are evidence, not scaffolding, and stay in test
builds only.

## Projected ratios

Work-only instructions:u against the historical default, applied cumulatively.
Removal fractions are the designs' estimates on the attributed deltas (S1 85,
S2 80, S3 80, S4 90, S5 85 percent for relations and codecs, 70 for GC), not
measurements.

| Row | now | +tunables | +S1 | +S2 | +S3 | +S4 | +S5 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| External calls | 6.41 | 4.52 | 4.46 | 4.06 | 4.05 | 1.05 | 1.05 |
| Identity append | 29.6 | 7.53 | 7.50 | 6.98 | 6.98 | 1.53 | 1.53 |
| Fib 37 | 1.63 | 1.58 | 1.54 | 1.51 | 1.51 | 1.09 | 1.09 |
| Parser | 3.67 | 3.65 | 3.63 | 3.15 | 3.10 | 2.00 | 1.70 |
| Counters | 3.62 | 1.11 | 1.10 | 1.04 | 1.01 | 0.47 | 0.47 |
| Ring | 4.18 | 3.93 | 3.10 | 2.28 | 1.79 | 1.78 | 1.69 |
| Gen_server | 4.68 | 4.54 | 3.57 | 2.55 | 2.02 | 2.01 | 1.86 |
| ETF | 15.3 | 15.3 | 15.1 | 12.6 | 11.8 | 11.8 | 2.90 |
| Selective receive | 4.0 | 4.0 | 3.13 | 1.42 | 1.42 | 1.40 | 1.40 |
| Boot | 7.28 | 4.02 | 3.54 | 3.07 | 2.63 | 2.62 | 2.07 |

At estimated fractions, ring, gen_server, selective receive, parser, append,
ETF and boot stall between 1.4 and 2.9 times. That residue is the same
mechanisms reduced but still present. The gates are therefore the designs'
exact counter laws, which describe deletion to the historical count, not these
fractions. Where a law is met and the row still misses, the residue goes to
residual closure with a fresh attribution. Counters below 1.0 reflect real tip
wins (no owning-term refcount, a faster opcode loop, a cheaper mailbox cursor);
those wins are what carry ring and gen_server past the baseline once the layers
are gone.

## Stop and acceptance

Per stage:

- Every exact counter law in its design holds on real `.beam` fixtures.
- The pinned-OTP differential corpus passes, including reductions and
  `context_switches`, plus the stage's added probes.
- The interop checks named for the stage in the compatibility analysis pass.
- The affected rows are re-measured with interleaved `instructions:u` and
  whole-command CPU, and the run record names any row that missed its
  projection with the counter that kept the cost.
- Everything the stage replaced is deleted at its tip.

Stop a stage and return it to design when it would change a BEAM-observable
result, needs `unsafe` beyond the ADR 0013 and 0049 boundaries, breaks an
interop guarantee without the alternative the analysis gives, or meets its
laws while the row does not move (the attribution was wrong; re-measure before
continuing).

Program acceptance, at one integrated candidate:

- every original row completes on its retained input and recovers its
  recorded historical metric, whole-command and work-only reported
  separately, with no averaging, boot subtraction across commands, or smaller
  diagnostic input;
- outputs, error shapes, ordering, reductions, yields and code lifetime match
  pinned OTP; any remaining OTP gap is named separately from historical
  recovery;
- supported native homes pass with measured same-pid costs: first and warm
  calls, payload conversion, queued receive, cancellation, idle wake, nested
  calls and mixed-load latency;
- scaling, online-scheduler semantics, fairness and tail latency hold;
  native-only density, peak space, backlog, shrink and final-owner reclamation
  are qualified;
- integrated correctness, safety and release checks pass.

An unmeasured row stays open.

## ADR changes

| Stage | ADR change |
| --- | --- |
| Tunables, boot | None. The build-time digest keeps ADR 0050's identity; the boot design records where the digest is computed. |
| S1 | ADR 0059 remains proposed; qualify the current claim cut against its full acceptance laws. |
| S2 | ADR 0060 accepted; ADR 0041's `execution-word-v1` projection sentence amended; ADR 0049 notes the segment in its audited module. |
| S3 | ADR 0061 is accepted in part; inline commit, single-copy delivery and workspace qualification remain open. ADR 0052 amended (placement-derived origin through recycled arenas for jemalloc, an exact slim index for generic backends); ADR 0043 and 0051 clarified. |
| S4 | New native product ADR: amends ADR 0053 (helper table and link cells, a new ABI version), amends ADR 0050 (link cells as binding consumers), clarifies ADR 0048 (in-slot native frame records are the authority for their extent) and ADR 0051 (the deleted fast resume re-expressed through the lease). Supersedes ADR 0054 and ADR 0057 and deletes their default-off features; ADR 0055 and 0056 stay as rejected records. Updates the native statepoint design. |
| S5 | New ADR: amends ADR 0041 (a continuation may retain raw words while its owner's movement is fenced; relations do not yield), amends ADR 0049 (literal-origin vector becomes an immutable skip range; preserving minor collection within B5, or a split old space if B5 cannot hold it). |
| All | ADR 0058 records that this plan selects the structural program. |

## Measurement discipline

1. Name one complete operation, its attributed cost, and the expected effect.
   Read the actual producer and consumer first.
2. Freeze candidate and command identity. Use existing rigs and fixtures;
   release timing separate from diagnostic builds.
3. Check original output and a focused semantic control; measure the affected
   row and the few controls whose shared boundary changed.
4. Instructions are primary for executed work; cycles and CPU corroborate,
   and contention can improve at flat instruction counts. Negative verdicts
   need hardware counters, not wall time.
5. Refresh the whole basket at each stage tip and at integrated acceptance.

Use serialized, pinned, interleaved quiet-host runs. Record scheduler settings,
startup share, toolchain, executable, features, source and input identity.
Temporary instrumentation answers one question and leaves the runtime. The
[counter rules](../design/process/convergence-counter-rules.md) separate semantic
effects, physical work, gauges and conservation claims.
