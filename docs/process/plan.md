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

The remaining C1/C3 work is a closeout, not another prototype program. C3's
file-02 resident authority is in production: scheduler-local `ResidentStore`,
exact `RunLease`, membership, terminal removal, and selected
`ArrivalIngress` own their live boundaries. Owner-granted movement,
restamping, consuming transfer, and balancing policy are later work and do not
belong to this closeout.

C1's selected composition has the chosen B5 `ProcessHeap`, opaque
`ExecutionWord` roots, complete scheduler `RootInventory`,
destination-owned build and collection transactions, and canonical Fragment
transfer. Concrete selected verticals prove those mechanisms, but the
`term-heap-kernel-migration` composition is still not the ordinary product.
The default collector and reachable owning-`Term` and `OffHeapTerm`
authorities therefore remain the active boundary.

Finish C1 through direct, complete producer-holder-consumer cuts. The remaining
switch must cover every reachable durable process value and root, including
unrestricted graphs and the production map adapter, remaining Resource and Fun
holders, binary and literal transfer, native and trap completion, messages,
signals, distribution, timers, ETS, persistent terms, I/O, ports, sockets,
configuration, tracing, registries, loader and code-server state, and public
egress. Each cut removes the default callback, carrier, adapter, or fallback it
replaces. Existing selected-only verticals are evidence for that switch, not
separate completion arcs.

The final switch makes the safe C1 heap and root authority the runtime and
facade default, deletes the incompatible old collector and owning-term
carriers, disables the legacy generated product, and removes migration
selectors and scaffolding that no longer protect a unique risk. A stale product
tag may remain only to reject old artifacts. Repository history supplies
rollback; no shadow authority or compatibility backend survives the switch.

Use focused semantic tests, real BEAM fixtures, and pinned-OTP differentials
for each authority cut, workspace nextest after production switches, and one
serialized `just preflight` for the integrated deletion series. Prefer those
proofs and the compiler over new source inventories or status machinery.

File 03 `ProcessHome`, broader Rust-to-BEAM interop, later C3 movement, C2
attachment and policy optimization, and C5 native execution are explicitly
outside this closeout. Stop file 02 after the default authority, deletion, and
validation gates are complete. The
[core runtime architecture plan](../plans/runtime-architecture-ceiling-removal.md)
owns the durable representation and ownership contracts.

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
