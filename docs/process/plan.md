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

### Rust and BEAM process convergence - awaiting ProcessHome and native execution

ADR 0045 selects ordinary MFA and fun invocation from a live native process as
an execution-mode transition of that same process. Rust and BEAM therefore
share one pid, mailbox, resident, lifecycle, process-local state authority, and
execution owner. A real call to another process and explicit isolated eval
remain different operations.

Production still routes native apply through fresh transient processes, and
async and thread homes still use `TaskBridge` as a second message owner. That
later convergence consumes accepted C1 and the production C3 base, while its
own file 03 `ProcessHome` and C5 activation gates remain open. It is outside
the accepted file 02 boundary and must not reopen C1 or fold parent publication,
native homes or generated execution into the completed heap and root cut.
Public guides
continue to describe current helper behavior until its own activation and
bridge-deletion gates pass. See the
[process-convergence plan](../plans/rust-beam-process-convergence.md) and its
[normative design](../design/process/rust-beam-process-convergence.md).

### Rustler compatibility - certified high-level profile

The high-level Rustler 0.37.4 source shim lets unchanged native code be tested
on stock Rustler and DREAM. The safe high-level surface, resource
lifecycle, realistic ports, explicit identity provenance, default-unbounded
codec work, weak same-VM resource recovery, `LOCAL_EXT`, aggregate identity
ordering, retained-resource reload, and terminal teardown evidence are
implemented and certified. The integrated workspace gate and retained
stock BEAM Rustler NIF oracle cover this boundary. The general C NIF ABI,
handleless environments, arbitrary-thread send, and retrofitted cancellation
into unmodified dirty bodies remain permanently declined. See the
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
complete. The admitted semantic matrix and product decision are complete. The
selected C1 runtime does not activate generated AOT artifacts; this earlier
work remains a private inspection and historical evidence surface until C5.
The bounded integer JIT default candidate is separately governed by ADR 0053.
AOT is also the
deterministic inspection surface for the shared AOT/JIT lowering
pipeline, with per-definition BEAM source attribution, matched static and live
capture, and a completed profile-attributed optimization loop. That first loop
rejects a local compiler specialization and routes the residual to match
context and term ownership. It does not seek machine-code identity with C BEAM
or between the AOT and JIT backends. The capability stays internal and absent
from user-facing claims; public support reopens only for concrete demand,
broader measured benefit, and a platform and lifecycle contract. See the [AOT
plan](../plans/aot.md) and ADR 0038.

### OTP performance gap closure - active

The current C1/C3 release measurement exposes large message, term and compiler
CPU/time gaps. The authority cut is accepted, but its performance objective is
unfinished until measured improvements over the pre-arc product demonstrate
removal of the structural ceilings. Prioritize the current profiles and the
same-host historical comparison before smaller metadata or memory differences.
Restore generated execution against the new C1/C3 contracts through the existing
native-code plan. See the [current runtime evidence](../perf/runs/c1-c3-current-runtime-2026-10-09.md).
ADR 0054 selects the next coverage boundary, coupling generated tuple/type
control to canonical map operations under the original lender. The
[scoped term-control proposal](../design/native/scoped-term-control-proposal.md)
specifies the operation and suspension boundary; actual invocation and
performance qualification remain required for promotion. The combined real
fixture now qualifies actual invocation and original Pending completion, but
the same-source release counterfactual substantially regresses compiler work
and gen_server. Keep the owning feature default off. Resume with attribution
of actual coverage, admission, helper work and native-to-Task escape before
extending the product; passing structural checks does not establish a win.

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

### Runtime architecture ceiling removal - file 02 accepted

File 02 closes C1 on the production C3 resident base. Scheduler-local
`ResidentStore`, exact `RunLease`, membership, terminal removal and selected
`ArrivalIngress` own their boundaries. The sole B5 `ProcessHeap`, opaque
`ExecutionWord`, complete scheduler `RootInventory`, destination-owned build
and collection transactions and canonical Fragment transfer are ordinary
runtime and facade defaults.

Complete producer-holder-consumer cuts preserve unrestricted graphs, exact
roots and manifests, source-preserving refusal, once-only retirement and
pinned-OTP effects. The incompatible owning-term collector and carriers,
migration selectors, replaced callback and fallback authorities and legacy
generated product admission are deleted. The bounded integer JIT default
candidate uses the selected C1/C3 owners under ADR 0053; its integrated
acceptance and the broader performance recovery goal remain open.
A rejection-only legacy product tag does not retain an execution backend.

The selected allocation provider meets its hard CPU activation bound. Ordinary
CLI run and daemon construction certify their original accounts after actual
global-provider observation. Captured contexts preserve the allocating owner
through asynchronous work, sharing and final release. `erlang:memory` exposes
live requested blocks and exact category totals, without imported-backing
recharge or fabricated free-pool estimates. Unobserved embedding remains
unsupported. The [observability guide](../guides/observability.md) describes
the public contract; ADR 0052 and the owning scopes retain the accounting proof.

Affected real-BEAM fixtures and pinned-OTP differentials, foundation ownership,
refusal and concurrency laws, the integrated gate, workspace nextest and the
serialized preflight validate the authority composition. Subsequent affected
interpreter, CLI and lint checks and the fresh guarded density campaign qualify
the complete cold match-spec owner correction, with unaffected preflight
evidence retained. Repository history supplies rollback;
no shadow runtime authority survives acceptance.

Stop file 02. File 03 `ProcessHome`, broader Rust-to-BEAM process convergence,
later C3 movement, C2 attachment and policy optimization and C5 native execution
remain separately governed. The
[core runtime architecture plan](../plans/runtime-architecture-ceiling-removal.md)
retains those broader contracts and gates. File 02 acceptance does not accept
its later structural-convergence checkpoint.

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

Ordinary BEAM births now spread across currently online scheduler homes.
Cross-home `group_leader/2` and related parity claims must therefore be checked
against the selected arrival and resident routes. Existing residents retain
their admission home; online-scheduler reductions still need the complete
execution and accounting boundary described in the scheduler scope.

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

One structural problem blocks consuming it reliably. Engine resolution is
duplicated dozens of times, falls back to whatever is on `PATH`, and enforces
no version, while DREAM itself ships same-named compatibility entries - so a
differential can silently compare DREAM against itself. The release sweep now
reports tiers and runs integrity checks first; its budgets need remeasurement
after the C1 default switch and retired example gates.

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
- Use targeted affected tests for branch checkpoints. Batch `just gate` and
  workspace nextest at file 02 integrated authority candidates as described in
  the [working loop](loop.md), and run one serialized preflight only before the
  file 02 acceptance or another explicit release boundary.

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
