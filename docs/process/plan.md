# Current work

## Direction

DREAM is finishing the v0.8 Rust and BEAM interoperability program while
continuing BEAM parity and measured performance work. The immediate product bar
is a coherent external Rust SDK, correct mixed-language runtime behavior,
representative buildable workflows, and public documentation that lets
Rust-first and BEAM-first users succeed without reading maintainer history.

The [roadmap](../design/roadmap.md) owns milestone outcomes, the
[backlog](backlog.md) owns the wider durable queue, and crate scopes and ADRs
own implementation contracts. This page names the current portfolio rather
than repeating those authorities.

## Focused arcs

Detailed sequencing and completion gates live in [`docs/plans/`](../plans/).

### Rust and BEAM process convergence - selected, implementation open

ADR 0045 selects ordinary MFA and fun invocation from a live native process as
an execution-mode transition of that same process. Rust and BEAM therefore
share one pid, mailbox, resident, lifecycle, process-local state authority, and
execution owner. A real call to another process and explicit isolated eval
remain different operations.

Production still routes native apply through fresh transient processes, and
async and thread homes still use `TaskBridge` as a second message owner. The
high-priority convergence program consumes C1 through C5 of the runtime
architecture plan rather than creating temporary term, mailbox, root, or code
lifetime authority. The semantic fixture spine and complete local and
cross-owner selected counters BIF vertical are now in place. Counters use a
canonical MagicRef identity with weak same-VM recovery in both heap
compositions, including the selected inbound codec recipe. The selected BEAM
ETF BIF routes now run through one continuation-bearing C1 boundary with
bounded encode and decode work, scheduler-owned identity effects, complete
rooting, and pinned-OTP real-BEAM evidence. Selected `dreamvm_native:get_state`
now closes one real mailbox-await producer and consumer with a process-owned
move-only recipe, and the selected BEAM send boundary covers opcode and
`erlang:send/2,3` destinations without a second owning-term authority. The
default callback and send paths remain deletion work. The remaining work joins
the broader resident mailbox, exact-pid apply, parent publication, fun
generation, and every native home. Public guides continue to describe current
helper behavior until the activation and bridge-deletion gates pass. See the
[process-convergence plan](../plans/rust-beam-process-convergence.md) and its
[normative design](../design/process/rust-beam-process-convergence.md).

### Rustler compatibility - certified high-level profile

The high-level Rustler 0.37.4 source shim lets unchanged native code be tested
on stock Rustler and DREAM. The safe high-level surface, resource
lifecycle, realistic ports, explicit identity provenance, default-unbounded
codec work, weak same-VM resource recovery, `LOCAL_EXT`, aggregate identity
ordering, retained-resource reload, and terminal teardown evidence are
implemented and certified. The integrated workspace gate and fresh
unchanged-source ported-NIF comparison pass. The general C NIF ABI, handleless
environments, arbitrary-thread send, and retrofitted cancellation into
unmodified dirty bodies remain permanently declined. See the
[Rustler plan](../plans/rustler-compatibility.md) and authoritative
[compatibility ledger](../plans/rustler-shim-ledger.md).

### NIF ergonomics and cost - paused at the overlay boundary

The small Rustler-shaped `#[bif]` authoring form, cold cost metadata, immutable
construction-time overlay, and advisory physical-work calibrator are landed.
The production overlay remains intentionally empty. Type/sample descriptors,
instruction-to-reduction policy, generated rows, and executable-specific cost
artifacts are deferred until a reviewed scheduler-semantics policy and concrete
first row justify reopening. See the
[NIF ergonomics and cost plan](../plans/nif-ergonomics-and-cost.md).

### Boot performance - paused before dormant-artifact cleanup

The exact-source OTP BootImage workflow, typed raw fallback, runtime-profile
carriage, and same-executable counterfactual are complete. Quiet-host evidence
rejects current image activation: it makes the central process row 3.50% to
3.58% slower and increases instructions and RSS. The bounded 202-entry Stored
archive candidate improves the primary embedded CLI row by 3.25% and integrated
boot by 8.00% and is now the production default; an explicit `deflated` build
selector retains the compact all-Deflated alternative. Production runtime
bundles no longer attach the losing BootImage path. Its deterministic producer
and generated-project carriage remain dormant pending an explicitly restarted
cleanup or redesign. The historical `<100 ms` synthetic row is a future idea,
not an active completion bar. See the
[boot performance plan](../plans/boot-performance.md) and
[quiet-host closeout](../perf/runs/boot-image-cold-start-2026-07-22.md).

### Build-time AOT - complete at the private product boundary

Deterministic complete-module objects and manifests, static archive retention,
exact descriptor discovery, generated-project registration, and ordinary
retained execution are complete on the baseline target. Recursive SCC and
fused-wrapper entries now bind their complete generation-local context group
before publication. Reload, old-code, tracing, deoptimization, retained
resume, and typed fallback have generated and focused certification. One
ordinary generated workload proves retained AOT, cold typed bytecode, and hot
dynamic JIT produce the pinned OTP result with exact tier evidence. The
quiet-host build, size, readiness, fault, RSS, and instruction inventory is
complete. The admitted semantic matrix and product decision are complete. AOT
is also the deterministic inspection surface for the shared AOT/JIT lowering
pipeline, with per-definition BEAM source attribution, matched static and live
capture, and a completed profile-attributed optimization loop. That first loop
rejects a local compiler specialization and routes the residual to match
context and term ownership. It does not seek machine-code identity with C BEAM
or between the AOT and JIT backends. The capability stays internal and absent
from user-facing claims; public support reopens only for concrete demand,
broader measured benefit, and a platform and lifecycle contract. See the [AOT
plan](../plans/aot.md) and ADR 0038.

### OTP performance gap closure - active

The complete v0.8 baseline exposes order-of-magnitude gaps in Phoenix scheduler
saturation, socket-list construction, process and message protocols,
application compilation, binary parsing, and sieve. Performance work now begins
with counter-first attribution rather than selecting another speculative
optimization. The first tooling wave built an exact live native-code lifetime
index, native profile attribution, scheduler decline counters, and term and GC
ownership counters. The C3 authority cut then deleted the raw fast-resume probe
with its split task and quiet-state assumptions. The first investigation wave
tests the Phoenix idle-socket and scheduler counterfactuals while decomposing
socket-list and process/message work in parallel.

The active plan continuously adds and re-ranks evidenced owners. It clears the
10x class before treating 4x rows as the primary frontier, banks improvements
before quiet-host baselines, and keeps AOT private as a deterministic
inspection surface shared with JIT. See the
[OTP performance gap closure plan](../plans/otp-performance-gap-closure.md).

### Runtime architecture ceiling removal - active

Counter attribution and production review reject the current owning execution
terms, graph-shaped detachment, split process residency, opaque native exits,
and per-scheduler text ownership as endpoints. The active checkpoint is now
core structural convergence, not another open-ended prototype phase.

The selected core uses one private `Copy`, no-drop execution word in all
running and stopped VM storage; process heaps, fragments, and exact manifests
as owners; natural public Rust owned and borrowed handles; one stable PID
ingress and scheduler-local boxed resident under an exclusive run lease; exact
native statepoints and process-owned re-entry; and VM-local scheduler-shared
text separated from exact VM-generation bindings. ADR 0043 now closes the
process-side contract for joined admission, pending spawn, exhaustive resident
kinds, typed host child admission, exhaustive substrate-query handling, narrow
process services, queue-consuming run leases, per-sender-target ordering, wake
and park, close, consuming quiescence, owner-granted movable transfer, and
pinned final-thread terminalization. Production now uses the generation-stamped
PID lifecycle, call-scoped `ResidentOps`, exact typed host child admission, and
the joined resident cut. `ProcessKernel` owns resident-independent
`ProcessState` beside one scheduler-local `ResidentStore`. The Store owns every
boxed body, BEAM task, and lane membership, and exact `RunLease` is the sole
mutable resident authority. The complete unclaimed scheduler may move to its
final owner before the first run; Store home claim then fixes boot, drive,
terminal close, shutdown, and drop to that thread. Resident movement remains a
separate inactive precursor with no production consumer.
ADR 0045 selects the same-pid Rust-to-BEAM consumer across those authorities;
its production packages remain open.
`RootInventory` is already scheduler authority. Under
`term-heap-kernel-migration`, its selected schema counts and visits opaque
`ExecutionWord` holders from the exact Process and interpreter owners, then
retains that complete inventory through destination installation. The
move-only transport, `DemandCell`, and owner-grant authority are
production-safe lower components. The obsolete owning-Term family bridge is
deleted; B5 retains only its closed term-family admission and descriptor-code
metadata. Full holder conversion, the default collector switch, runtime
consumption of every compiler and statepoint schema, and scheduler-shared text
and code-lifetime integration remain unfinished.

ADR 0048 now governs production replacement across the arc. Each complete
authority cuts over directly; repository history supplies comparison and
rollback. Production shadows, selectors, compatibility backends, and A/B
scaffolding do not survive a switch. Focused checks and `just gate` prove each
coherent commit, workspace nextest follows each production switch, and one
serialized preflight closes the integrated arc. The routine integrity tier now
checks every temporary runtime-shim marker against the strict central ledger,
including ID uniqueness, exact tracked source paths, and the marker-row
bijection.

The C3 resident field cut is now production. Admission, pending activation,
owner-local visitors, BEAM slot dispatch, GC root enumeration, boot seating,
native host and fiber driving, and terminal removal all use the Store. The old
`Pool`, `PriorityQueue`, task map, raw scheduler `ProcessTable` accessors, and
production table-backed `ResidentOps` binds are deleted. The standalone
`ProcessTable` remains the process-layer reference backend and direct-test
fixture; it is not scheduler authority.

Selected arrival now joins that resident boundary. Multi-scheduler delivery
admits one prepared batch to the destination cell's lazy `ArrivalIngress`, then
transports a move-only notice which revalidates into the process's sole
arrival-owner claim and resident `Action`. At N=1, routes remain disabled and
the same claim retains an owner-local batch without an ingress or notice.
Transferable reply routes keep nested system-task, liveness, and introspection
responses valid across owner callbacks. Exact close and scheduler shutdown seal
and drain or purpose-retire every accepted entry. The selected legacy producer,
delivery wake, and `StableIngress` bridge are deleted; the default runtime stays
cfg-isolated. Owner-granted movement and its restamp and transfer fence remain
separate continuation work.

The selected heap composition extends that same resident boundary.
`ProcessAdmission` carries one `Process` and its `ProcessHeap` together through
prepublication, and `ResidentStore` retains them in one fixed-home body.
`RunLease` splits the exact Process, Task, Store roots, and disjoint
`ProcessTermScope` without moving heap authority into ProcessState, the table,
or a scheduler sidecar. This lower composition is current under the migration
feature; making it the default and closing every root-bearing publisher remain
part of the atomic holder cut.

Selected direct asynchronous ProcessBIF calls now keep their exact lexical
continuation through completion. The interpreter arms one thread-bound,
zero-root holder before the scheduler publishes the paired `TrapFuture`; it
retains the ProcessBIF row, call and continuation coordinates, tail shape,
prepared X0 destination, argument extent, and executable-generation borrow.
Ready recipes publish once and consume the correlated latch. Seat refusal and
postpublication containment abort the Awaiting holder before contained
future retirement. Ready return, raise, recipe failure, and trap-exit close
consume their correlated latch after taking the future. Fatal exit retires the
future before teardown drops the holder; other teardown retires both exactly
once. The call body and cost run only at initial dispatch. Real
`process_info/2` `CallExt` and tail `CallExtOnly` fixtures cover ordinary
completion and collection while parked against pinned OTP. Fixed BIF and
GC-BIF forms remain synchronous and cannot enter this lane.

Selected `prim_file:list_dir/1` now closes one warning-bearing native-trap
vertical. A canonical lexical ProcessBIF projects the path before offload, and
the worker returns only host names, policy scalars, and caller identity. One
purpose-specific scheduler terminal samples the current group leader,
registered logger, and warning times, then settles the ordered warning batch
with the directory return. Prepublication refusal retains the same request and
future without replay, excludes only that pid for the rest of the slot, and
lets unrelated ready traps progress. Cancellation and absent or dying logger
terminals are covered against the pinned OTP behavior. The default Env-BIF's
raw staged warning send and the other generic native holders remain open.

Native residents remain parked and are exact-leased only while their host or
fiber attachment is driven. They never enter BEAM run lanes. Exit, halt,
construction rollback, and scheduler shutdown share composite terminal
selection and close. Shutdown first recovers an unwind-abandoned body, then
attempts every resident on its owner thread while retaining the first panic
until lifecycle state, attachments, body destruction, directory death, and
`+P` release have been settled.

The former inline same-process continuation and raw fast-resume and fiber-gate
probes are deleted. Production conservatively returns to ordinary Store
selection after every slot. Reopening fused continuation requires an exact
expected-resident Store selector and fairness evidence, not a second queue,
task map, or quiet-state authority. Owner-granted live movement, transfer
fences, and recovery remain later runtime-continuation work.

The current C1 term checkpoint has moved the selected lower heap beyond a
proof-only precursor. A feature-gated `ProcessHeap` embeds one B5
`RegionSetOwner`; its publication marker, direct spaces, cold directory,
guarded transactions, projections, scans, and `ExecutionWord` roots share one
move-only lifetime. The scheduler reaches it only through the exact
`ProcessTermScope` and complete selected `RootInventory`. The default collector
and the full holder switch remain open.

ADR 0049 supersedes the evidence-only tournament decision and selects
coallocated B5 as the sole C1 physical owner on the explicit 64-bit target
contract. Under the selected feature, `ProcessHeap` already embeds that B5
owner rather than selecting between physical peers. The final default layout
and collector cutover remain part of 5b. The rejected B4 lifecycle code and all
tournament scaffolding are deleted; repository history retains the decision
evidence. The private selected
`execution_word/region_set/storage.rs` module contains the B5 core for checked
fresh-owner layout and construction, initialized-prefix
rollback, provenance-derived direct and qualified cold-record projection,
stopped relocation, typed family and immutable binary-owner leases, retained
deallocation layout, and exactly-once terminal teardown. Canonical shared
resource identity now has one private `0x87` descriptor whose contained
prepublication and terminal paths preserve the exact `ResourceRef` Arc without
invoking explicit close. MagicRef now has one private cold `0x84` descriptor.
It preserves every constructible Internal or External `Ref` shell and its
complete opaque payload, including the optional save hook, but never invokes
save or recovery. Its private Fragment carrier and heap-copy join preserve one
exact shell per structural locus. `MagicPayload` now centrally contains a
hostile final opaque-program destructor through ordinary terms, module
metadata, Fragment, and B5 retirement. Production holders remain open.
Canonical shared Fragment roots and the closed admitted-universe
`PersistentMapStore` are also implemented. The
private heap-copy transaction consumes a validated Fragment for the
portable-immediate, tuple, cons, finite-float, canonical-bignum, VM-local
`Ref`/`Port`/`Pid`, manifest-joined ordinary External `Ref`/`Port`/`Pid`,
self-describing NativeRecord, structurally sealed flat-map and topology-neutral
raw-HAMT pair carriers, Binary/BitBinary, Resource, and MagicRef cohort.
Structural-map copy validates keys
through the shared iterative schedule, rejects duplicates, and emits
canonical-at-build alternating children for every checked size. It builds a complete replacement B5 allocation
and rewrites its explicitly supplied roots. Inline binary values remain direct,
while each
distinct joined leased locus receives one fresh B5 support slot. Each joined
Resource locus receives one fresh cold `0x87` descriptor and qualified
`INITIAL` slot without invoking explicit close. Each joined MagicRef locus
receives one fresh cold `0x84` descriptor and qualified `INITIAL` slot without
invoking save or recovery. Selected ProcessHeap coordinators now consume this
transaction for Fragment, `OwnedTerm`, one-backing cohorts, and direct term
builds while retaining the complete scheduler `RootInventory` through commit
or rollback. The store has exact VM-bound Fragment
admission, a consuming direct same-VM Store root, one private typed semantic
engine, immutable path-copy nodes, and an O(depth) owning cursor. Its production
adapter admits small integers,
canonical atoms, nil, finite floats, canonical bignums, same-VM local
references, ports, pids, joined local MagicRef identity, joined legacy Resource
identity, tuples, self-describing NativeRecords, cons cells, structurally sealed
Fragment flat-map and topology-neutral raw-HAMT pair carriers at any admitted
depth, and validated Binary/BitBinary windows. The Resource projection is
pointer-only and adds no
owner edge. The binary projection exposes significant bits and length without
owner, storage, lease, recovery, or materialization authority. The MagicRef
projection
copies only its normalized local reference shell, retains its opaque payload
through the existing Fragment manifest, and invokes no save or recovery. Both
Fragment sources remain test-only. Selected counters are a complete local
production MagicRef holder vertical with canonical reference identity and weak
same-VM ETF recovery. Its four selected BEAM ETF BIF routes retain bounded
encode or decode continuations across retry and collection, with
scheduler-owned atom, export, and MagicRef effects. Generic Resource and the
remaining MagicRef holder integrations stay open.
Local identity semantics retain only lifecycle-stable numeric fields. Ordinary
External identities join an exact Fragment-manifest node-incarnation owner;
equality, hash, and order observe only their canonical metadata while the
manifest retains provenance. External MagicRef provenance still rejects during
complete semantic validation before hashing, comparison, or publication, and
foreign-VM roots reject before semantic work.
A NativeRecord whose value reaches a deferred family rejects before
publication, while an admitted binary descendant uses the same iterative
semantic workspace. Direct nested Stores, Fragment flat-map carriers, and
topology-neutral raw-HAMT pair carriers share map rank,
representation-neutral hash, exact equality, and size, all keys, then all
values ordering. The operation discovers each immutable graph iteratively,
prepares each transient key schedule once, accounts and clears transient Store
and Fragment edges, prunes schedules from values and duplicate-loser keys, and
pre-reserves the complete selected two-key union before the bulk workspace
latch. Each immutable Store version separately owns one representation lineage:
Flat sources retain their build-time physical ordinals through exact Flat
mutation transitions, while HAMT sources derive current semantic order and
demote to a fresh current-canonical Flat lineage at the threshold. The routing
hash remains pair-order-independent across both representations. Its
transitive observation and binary-lease census share one physical walker that
deduplicates Store, HAMT allocation, and Fragment identities while preserving
independent manifest leases. Final nested retirement drains one safe consuming
HAMT worklist without recursive Store drop. Its VM-bound scope can also produce
one caller-owned BEAM-key-ordered root-pair sequence without changing the store
or default cursor. The same borrowed-order authority compares two Stores in
DREAM's exact admitted-universe order without cloning roots or retaining an
additional schedule. It orders size, every lineage-selected key, then
corresponding values and
returns only an ordering plus detached transient accounting. The 64-bit root
and direct-root entry layouts are now 40 and 88 bytes. Public comparison,
production observable ordering, the production `HamtMapStorage` adapter,
production retained-map input adapters, production map holders, ETF, public
hashes, and cross-VM rebuilding remain open.
The private physical B5 HAMT join now adds one exact detached store edge and
one owner-local binary-lease generation, qualified projection, stopped
relocation, rollback, and neutral complete-manifest lease scanning. Fresh
admission validates that fallible census before publication-marker clock
advancement and before any raw B5 allocation attempt. Traversal-bound
validation checks it without charge, and reachable tracing folds it once per
descriptor. Full-family and production `HamtMapStorage` adapters remain open.
These lower authorities are reachable only through the selected ProcessHeap
scope and its purpose-specific coordinators. Full 5b holder convergence, the
default collector, public/runtime map adapters, and remaining producer cutover
remain open; no parallel ProcessHeap or generic publication constructor is
admitted. Portable module-literal activation and its CodeServer generation join
are also open and are not part of this lower checkpoint.

The selected bytecode and interpreter-backed higher-order Fun routes now hold
an exact CodeServer-issued callable-generation lease. Local admission checks
current logical ErlFunEntry identity first, including identical-byte reload,
then old only when distinct current does not own it. Structural execution
owners retain that lease across return, catch, suspension, and higher-order
resume. Purge closes entry before CPC and has typed pending, killing, and
retiring terminals. Spawn(Fun), `HostOp::ApplyFunNative`, universal MFA
leasing, and native generation binding remain explicit later boundaries.

The private dormant structural Fun family is now closed across Fragment
validation, `PersistentMapStore` semantics, and B5 copy, scan, relocation,
collection, rollback, and retirement. It retains logical ErlFunEntry value
metadata and ordered environments but no callable-generation lease, loaded
code module owner, native binding, artifact, cache, or ambient lookup.
Invocation continues to acquire its separate CodeServer authority only at the
admitted runtime call route.

The next C1 train closes unrestricted valid graphs, production Fun and the
remaining Resource holders and root integration, the production
`HamtMapStorage` adapter, cross-owner binary transfer, and current-main density
before the direct 5b switch. ProcessHeap already owns the five binary-vheap
policy words as one
private value: every selected RegionSet publication and collection replaces
the complete policy, faults preserve all five words, and process-info has no
parallel ProcessFlags floor.
Slice 5b is heap-only and carries no dormant attachment arm. Slice 5c may
separately open a heap-or-attached schema only after tracing,
quiescence, cleanup, retirement, reuse, current-main layout, and density pass.
The historical two-arm mailbox packet is 5c evidence, not a selected schema.

The 5b switch covers every reachable durable holder, not only V1a process
messages and signals. It replaces generic `OffHeapTerm` and owning-`Term`
conversion across spawn, host/public boundaries, distribution, ETF, timers,
scheduler I/O and completion, ETS, persistent terms, ports, sockets, native
inboxes, resources, configuration, tracing, registries, operands, literals,
metadata, debugger, loader, and code-server state. C2 may optimize Fragment
sharing, integration, adoption, chunking, and placement, but cannot retain a
correctness boundary for later conversion.

The same 5b switch removes owning-term native authority and disables every
generated route. The interpreter is the only execution tier until the later C5
execution-word-safe product opens through ADR 0050 after completed C3. The
legacy product tag may remain only to reject stale artifacts during that
interval. This ends ADR 0024's current default-on legacy era. The new product
is initially default-off and needs its own evidence and explicit default
decision.

ADR 0050 selects one `NativeCodeService` per VM as the sole P3 text store and
P4 binding-directory authority. The code server retains generation lifecycle
and each exact module/literal owner, while activations and continuations own
outstanding binding leases. P3 and P4 proof work may proceed while unreachable,
but the production switch follows C1 and an initial C5 packet that selects the
exact execution-word-safe product, verifier, roots, reductions, yield, resume,
and typed exits. The production `RunLease` prerequisite is now satisfied. Its
first surface is
committed-generation scheduled local `Call`, `CallOnly`, collapsed `CallLast`,
and same-binding fused recursion. Entry consumes `RunLease`; yield or
suspension returns it, and resume consumes a fresh one. Every other route is
interpreter-only. The service and bounded P3 store are implemented as an
unreachable VM-local ownership proof with no production request route. The
code server now implements the P4 postcommit generation-record and seal
prerequisite, but exposes no take-by-name or native consumer. The P4 service
directory, `BindingOpen`, C5 product, exact literal/material-owner join, and
production cutover are not implemented. The eventual switch deletes the
rejection-only `LegacyOwningAbi12` tag plus residual global, thread-local,
per-scheduler, raw-target, and graveyard source. Later AOT submits the same
closed object and manifest through this service.

The [core runtime architecture plan](../plans/runtime-architecture-ceiling-removal.md)
owns the dependency waves, evidence and deletion matrix, and exact checkpoint.
Only after that checkpoint passes does work move to the
[runtime architecture continuation plan](../plans/runtime-architecture-continuation.md),
which owns remaining term families, policy and engine tournaments, broader
native optimization, host sharing, compact structures, placement, fleet mode,
erly extraction, and deferred public AOT and boot work. Lightweight-process
density, exact pinned-OTP behavior, one-VM cost, and natural Rust interop remain
gates across both plans.

That checkpoint is the important refactoring cutoff, not the end of runtime
improvement. It removes the authority bridges which would constrain later
layouts: split resident ownership, raw table borrows, unrestricted child
factories, raw query-home routing, mutation of queued residents, thief-selected
movement, partial close, and generic recovery of pinned attachments. The
continuation plan is then a resumable side arc of physical layout, packing,
queue, placement, mobility, and policy choices which can be measured and
replaced without reopening the ownership contract.

### OTP parity closure - active

The program closes remaining pinned-OTP parity gaps in impact order, taking
silent wrong behaviour ahead of loudly-missing capability, and stays clear of the
structural work above. The [parity register](../reference/otp-parity-gaps.md) is
the scoreboard: a gap closes when a differential against pinned OTP proves it.

The register carries sixty-nine ADDRESS rows and its VERIFY section is empty. It
GREW from fifty-five while rows were being closed, which is the arc working as
intended rather than against it: every leaf closed this cycle surfaced a
divergence nobody had suspected, and an unsuspected gap can only enter the
register by being found. `rcvbuf`'s default silently truncating a datagram
differently from OTP, `net_kernel:start/2` bringing distribution up on a
configuration OTP refuses, and `io:format/2` never returning from any process
under an OTP application were all found this way, none of them from a register
row.

Blockers on the rows in this arc's path are now three, not seven. Two debugger
substrates - the suspend-point register snapshot and a frame view over DREAM's
separate call and Y stacks - still wait on the register-storage and
call-convention decisions above. The healed-partition hand-back still waits on a
harness that can sever a link without the seed dialer redialing.

Two blockers turned out to be one, and it is a TOOLCHAIN prerequisite rather
than engineering: the pinned OTP on this host is built without `lksctp-tools`,
so it never registers its SCTP option table and answers the same structured
error DREAM does for every `{sctp, _}` name. Both `gen_sctp`'s address-bearing
options and the modern `{sctp, ...}` level are gated on rebuilding the pinned
Erlang with that dependency. Hosting either today would mean writing behaviour
no differential can check.

The modern socket option levels are CLOSED. The `socket`, `ip`, `ipv6`, `tcp`
and `udp` levels are hosted from one declarative table with OTP's four value
codecs, including the ten structured IPv4 options that needed per-option
decoders, and the advertised sets are now identical to the pinned OTP's in both
directions rather than merely non-conflicting. What remains at that row is the
toolchain-gated SCTP level and the un-intercepted `setopt_native`/`getopt_native`
/`bind/3`/`peeloff/2`/`socknames/2`/`peernames/2` entry points.

A structural note worth carrying: several rows are UNREACHABLE rather than
unimplemented. `group_leader/2`'s asynchrony on a sibling-owned target is real
and registered, but fixed residency homes every spawned process on scheduler 1,
so no observable exists today. That row and its family un-hide the moment
placement spreads, which is what the resident and transfer authority above
builds.

The highest-leverage next step is not a row. It is generalising the
option-and-key-level sweep the inet work demonstrated: an accepted-but-ignored
option is invisible to an exported-name check, and that class is where the
register's blind spots live. That sweep is now owned by the conformance-corpus
arc below, which supersedes building a bespoke one. See the
[OTP parity closure plan](../plans/otp-parity-closure.md).

### Conformance corpus and test architecture - active

DREAM's parity evidence is entirely hand-authored, so the register can only hold
gaps someone already suspected. Upstream ships the corpus that defines correct
behaviour and DREAM already runs it: one unmodified OTP suite produced four
unregistered findings, and 843 suites exist, including a 15,780-line socket
suite aimed at the largest open register row.

Two structural problems block consuming it. Engine resolution is duplicated
dozens of times, falls back to whatever is on `PATH`, and enforces no version,
while DREAM itself ships same-named compatibility entries - so a differential can
silently compare DREAM against itself. And the release sweep is a flat stage list
where two stages are half its wall time, five independent worked examples run in
series, and the seconds-long integrity checks run last.

The program adopts the upstream corpora fetched by immutable commit and recorded
in the toolchain manifest rather than a parallel lock file, makes engine identity
explicit and mechanically enforced, and gives each tier one question and one
recorded budget. See the
[conformance corpus and test architecture plan](../plans/conformance-corpus-and-test-architecture.md).

## Parallel obligations

- Preserve the pinned-OTP compatibility bar. New standard-OTP-success/DREAM-
  failure findings are correctness bugs, not consumer-triggered ideas. The
  authoritative deviation register is
  [`otp-parity-gaps.md`](../reference/otp-parity-gaps.md), and the
  [parity closure plan](../plans/otp-parity-closure.md) owns its sequencing.
- Select performance work from measured evidence and the
  [performance status](../perf/status.md). Do not fold unrelated throughput
  changes into the four focused arcs or weaken scheduler fairness for a local
  benchmark.
- Keep the external SDK, assembly examples, and acceptance scenario healthy.
  A user-visible behavior or API change is incomplete until its guide,
  reference, example, and rustdoc effects are handled.
- Run ordinary commits through `just gate`; use `just preflight` at integration
  and release checkpoints as described in the [working loop](loop.md). For the
  ADR 0048 direct-cutover arc, run workspace nextest after each production
  switch and one serialized preflight only after the integrated arc and bridge
  deletion are complete.

## Last completed

**The conformance corpus found the defects it was built to find.** The tier
went from two suites to 43 OTP suites, 170 Elixir files and an ecosystem tier,
and the parity work that followed came from what it reported rather than from a
hand-authored list of suspicions.

The one worth remembering is the cheapest to state and was the most expensive
to reach. Twenty Elixir baselines could not be recorded because their suites
wedged partway, at a case count that moved with the ExUnit seed. That variance
was the finding: a specific test hung, and how much of the suite survived
depended on when the shuffle reached it. It was `unused import`, and under it
was a VM defect — `fun M:F/A` with a variable module compiles to `make_fun/3`,
and that dispatch arm signalled autoload for any unresolved target instead of
only an absent module. Autoload's guard is keyed on the module, so a module
that loads fine but lacks the function never trips it: signal, load, re-run,
miss, signal, forever. `elixir_import` asks a module for its macros with
`fun Ref:'__info__'/1`, so **every `import :lists` in Elixir wedged the VM**.

Two methodological notes that paid for themselves:

- **A hang is a no-reply, not a wrong answer.** The first diagnosis blamed the
  boot driver's slot budget, which was a real and separate defect worth fixing
  on its own terms — it capped how much work a user program could do, and
  `elixir`/`escript` hand a whole program to one `apply` directive. Removing it
  changed only *which mechanism terminated the hung run*. The suite still
  wedged. A fix that changes the symptom and not the outcome has not been
  verified against the observable.
- **The reduction has to keep the real shape.** `fun lists:'__info__'/1`
  written literally does not reproduce it — the compiler folds a literal module
  into a different path — and neither does `apply(F, Args)`, which routes
  through an already-correct arm. Three probes passed before one failed, and
  each passing probe was evidence about the shape rather than about the bug.

Also closed here: the same arm raised `badfun` where OTP raises `undef` and
skipped `'$handle_undefined_function'/2`, which OTP reaches from fun calls; and
removing the slot ceiling unblocked `binary_module_SUITE` and `ref_SUITE`,
both of which had been recorded as unbaselineable for a cause that did not
exist.

**Then the corpus caught the harness lying about the oracle.** `ref_SUITE`'s
one remaining divergence ran the wrong way — C BEAM failed where DREAM passed
— and that shape deserves more suspicion than an ordinary divergence, because
a case the oracle itself fails is not evidence about DREAM in either
direction. It was `-setcookie` arriving twice at every `?CT_PEER()` peer, once
from the inherited `ERL_FLAGS` and once from `peer`'s own argv. OTP's
`auth:init_setcookie/3` discards *any* duplicate — identical values included —
and falls back to `$HOME/.erlang.cookie` without logging, so C BEAM's peers
authenticated with the wrong cookie and were rejected at the handshake, across
the whole distribution-capable tier rather than this one case. DREAM took the
first occurrence instead, agreed with its peer, and "passed".

Both halves were wrong and both are fixed: the driver clears `ERL_FLAGS` once
the emulator has consumed it, and DREAM resolves its cookie under OTP's
multiplicity rule rather than first-wins. DREAM completing a handshake C BEAM
refuses is the wrong direction for a divergence to run.

Landed alongside: **the classification discipline is enforced rather than
merely documented.** `check-corpus-classification` fails on a divergence still
carrying the placeholder a re-record writes and on any classification outside
the register's taxonomy, and a whole suite that is off-target for one
structural reason can be classified once — with a mandatory note, because that
escape removes the entire suite from per-case review.

**Before that: the audrey audit corpus, worked out.** 448 findings across 48
files, in eleven chunks. What the pass was actually worth is not the count:
roughly half of every file declined, and the declines were where the evidence
lived. Three separate premise classes accounted for most of them, each
killed once rather than thirteen times, and several findings were
*backwards*, proposing rewrites that measured 2.3x and 4.1x slower than
what they replaced: a "deep clone" that is a refcount bump, an
"allocation" in a `Vec::new()` that does not allocate.

The correctness results worth remembering, none of them the finding as
filed:

- `crypto:hash_xof/3` refused fixed-length digest atoms that OTP
  accepts, so a working OTP program crashed here. Proving that turned up
  an upstream information leak: past the digest length OTP returns
  uninitialised heap memory, recorded in
  [`upstream-issues.md`](upstream-issues.md) as `noted`.
- `pg` group names went through a private converter that emitted
  `INTEGER_EXT` where OTP emits `SMALL_INTEGER_EXT`, and the group table
  hashes by variant, so the same join from DREAM and from a C BEAM peer
  landed in two different groups.
- A `.beam` naming a BIF this VM lacks aborted the node instead of
  raising `undef`; `APPLY_FUN_MAX_DEPTH` counted levels rather than the
  stack it was protecting, so in a debug build the guard never fired
  before the segfault it exists to prevent.
- `inet:parse_ipv4_address/1` returned `{10,0,0,1}` for `"010.0.0.1"`
  where OTP's `inet_aton(3)` grammar gives `{8,0,0,1}`.
- `safe_fixtable/2` was bookkeeping. It reported who held a fix and
  changed nothing about how a traversal ran, which was defensible only
  while the hash backend's erase happened to perturb nothing. Making
  `next/2` O(1) (18.4 ms to 275 us over 5000 keys) required implementing
  the guarantee for real.
- The task-less signal drain, which is the whole signal path for a Rust
  host or fiber, had drifted from the interpreter's: no EEP-76 priority,
  no `unlinking` check, no seq-trace token.

Method notes that paid for themselves: verify the citation before the
claim (line numbers drift, and several cited functions did not exist);
check a shared premise once; measure the proposal against the status quo
rather than against the finding's description of it; and treat a comment
that argues for the code as the tell rather than the reassurance.

## Later-wave research

Checkpoint/restore, CRIU, Firecracker, and VM-native snapshots are not part of
the first wave. Their quiescence, resource, lineage, recovery, and measurement
contract is retained in
[checkpoint and restore research](../design/future/checkpoint-restore.md). Reopen it
only for a concrete checkpoint-aware application with hook ownership, stable
artifact provenance, and an agreed host environment.

Elixir/application BootImages, BootImage/AOT combined packaging, broader AOT
targets, dynamic artifact loading, and a general artifact framework remain
deferred behind evidence from the narrow plans that precede them. Other
later-wave programs remain routed through the [backlog](backlog.md) and their
own focused designs rather than being copied into this portfolio summary.
