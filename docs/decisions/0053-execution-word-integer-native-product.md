# 0053: Select the execution-word integer native product

Status: Accepted (bounded integer ABI 2.1 capability; broader recovery open)
Date: 2026-10-10

Amends: ADRs 0009, 0042 and 0050.
Relates to: ADRs 0009, 0041, 0044 and 0049.

## Context

C1 and C3 have replaced owning-term execution and resident authority. The
retired JIT cannot execute against these owners. Performance recovery needs
actual generated execution, while the measured interpreter regressions also
require work outside JIT coverage. Restoring the old lifetime system would
restore authorities that the production cut deletes.

The existing integer emitter now has a real three-context entry, a closed
local body, independently verified before-instruction reconstruction and
parked-parent records, and an owned canonical packet sealed before object
emission mutates its compiler instruction identities. Its object and
reconstruction laws pass. Those facts permit selecting the concrete product;
they do not prove safe runtime invocation or acceptable workload performance.

## Decision

### Exact product and encoding

Select `ExecutionWordIntegerMachineChildAbi21`, persistent product
discriminant `10`, ABI `2.1`, as the sole integer product. Equality is exact.
Retired integer discriminant `2` is rejected during artifact decoding; its
emission, layout and invocation alternatives are removed. Historical
discriminant `1` remains passive rejection-only metadata. Unknown
discriminants refuse.

The initial target is little-endian x86-64 Linux with System V calling
convention. The public entry accepts runtime, code and frame context pointers
and returns a `u32` exit. Its entry reaches a local integer body with the existing ten scalar arguments
and three context pointers. One qualified source may call one closed integer
child through the same original binding owners. There are no external imports
or helper relocations.
Other targets and unsupported source regions retain interpreter execution.

Select these context prefixes, all beginning with the existing `AbiHeader`:

| Context | Bytes | Alignment | Fields after the header |
| --- | ---: | ---: | --- |
| Runtime | 32 | 8 | Pointer to the original atomic interrupt word |
| Code | 32 | 8 | Optional immutable child target |
| Frame | 112 | 8 | X, Y, parent bank, parent capacity, metadata, reductions, observed interrupt, resume selector, active parent count, child frame, entered receipt |

The frame fields start at byte 24 and occupy successive eight-byte slots.
Metadata contains reductions, observed interrupt, semantic source coordinate
and active parent count. A parent record contains writable caller Y0 followed
by a non-term return coordinate. There are no owning `Term` fields.
Concrete providers must satisfy header magic, kind, exact major and minor
version, minimum size and alignment, and power-of-two alignment checks after
product equality.

### Bounded machine-child capability

The existing `execution-word-jit` default selects this capability directly.
The temporary `integer-machine-child-jit` selector and displaced ABI 2.0
producer are removed. Interpreter-only builds retain their existing
`--no-default-features` composition. This does not accept ADR 0062.
Discriminant `9` remains reserved by the proposed broader ABI 4.0. Exact
product, provider fingerprint and layout matching refuse retired views before
entry, including already-ready and reloaded artifacts. There is no
mixed-product execution fallback.

The public entry remains three System V context pointers returning `u32`.
The private body receives its existing ten scalar arguments followed by
runtime, code and frame contexts. Runtime remains 32 bytes. Code is 32
bytes and adds one optional immutable target pointer. Frame is 112 bytes
and adds a separate child frame and entered-receipt pointer. A closed
child has no target. One caller source may bind one closed child; no
second outstanding cross-binding call or helper callback is permitted.

Preparation owns the exact callable request and native binding while the
service is Open and admits both disjoint banks and all eventual escape
storage before the parent loan. It uses only an already-loaded target.
The sealed future source need not have an ordinary dispatch cache entry.
Preparation independently excludes both canonical BIF tables and module
intercepts before resolving the exact loaded export.
Any active interpreted-module breakpoint also excludes native admission.
The final entry commit checks this policy after its original epoch snapshot.
Breakpoint install and clear publish the per-VM registry and advance that
same callable epoch under the existing write lock. A later change therefore
invalidates already prepared machine calls through their original guards.
A cold target may submit the existing pure compilation request; it cannot
autoload, run on_load, trace or execute a skipped branch. Ordinary
nomination keeps its existing short-leaf policy. Unused prepared child
owners end after the machine loan and before quiet refill, observation,
purge checks or resident release.

Every dynamic generated call checks the original shared callable epoch
and its qualified source poll before paying the original target debit.
A mismatch resumes the actual unpaid CallExt with current caller words.
Entered escape instead consumes the actual receipt, original child owners
and stopped child packet exactly once after all machine frames unwind.
It retains the caller at its sealed successor with the external debit
already paid. Invalid entered state is an incident, never ordinary replay.
Synchronous return consumes actual tagged child X0 and remaining budget
and reuses the admitted child bank without allocating another call seat.

ABI 2.1 keeps one canonical-word bank contract for every integer body.
The existing body selection retains payload SSA for pure scalar groups;
bodies requiring opaque term transport retain tagged SSA. A payload body's
fresh or reload input guard deopts before its actual instruction on a
non-Small word, copying the unchanged canonical bank rather than partially
unpacked SSA. Payload parent stores encode Small words; native reentry keeps
that same body's parent prefix. Ordinary bytecode ancestors remain outside
the native bank, and bodies carrying opaque parents use tagged SSA. Cold
input exits preserve the current budget and parent count.
The completed consumer proves parent pop bounds inductively instead of
rechecking capacity on every return. Its actual accepted entry bounds the
count by capacity and capacity by the hard maximum. Every push takes its
strict capacity guard before incrementing; every pop takes the exclusive
positive-count edge before reading the record at exactly count minus one.
The consumer qualifies both reads, their entry domination and absence of a
guard-bypassing cycle. Exact SSA edges and metadata provenance preserve that
same count across canonical reload and synchronous child return. Unreachable
parent reads cannot supply their own entry bound.
Ordinary Refused remains an unchanged input or selector
failure, never an expected numeric mismatch after a caller pays entry.
The completed consumer closes every predecessor of the structural entry
and canonical selector chain, including its final refusal fallthrough.
Body code cannot relay an arithmetic mismatch back into that prefix.
A defensive post-body refusal carries its actual current budget and parent
count with an impossible source marker. It is an incident, never an
unchanged-input refusal or a resumable publication.
Product identity and preparation purpose do not select competing physical
policies. The bounded capability is selected with its measured costs, rather
than claiming neutral overhead on every control.

The independent completed-CLIF consumer must qualify every call, return
and memory write, including detached instructions; prove address origins,
load and guard ordering, fresh loop epoch reads, actual result flow and
all stopped-state stores; and seal the exact finished object. Execution
requires separate review of that proof and its operand, offset, width,
guard, signature and publication mutation regressions. This amendment
records the bounded selected contract. Completed qualification remains
mandatory for every emitted integer artifact. The existing Rust entry transmute remains the
sole audited seam and receives no new general unsafe permission.

### Measured boundary and remaining host consumers

Select the bounded capability with an explicit tradeoff: the frozen prototype
improves its cross-module target while controls retain costs and uncertainty.
This is not a neutral-cost or noninferiority decision. Prototype feature
measurements do not qualify the final ordinary default composition. The dated
run evidence owns exact source/product identities, initial and confirmation
phases, and numerical results; [ordinary-release qualification](../perf/runs/native-machine-child-default-2026-10-22.md) owns
current qualification. Full S4, ABI 4.0 and original-basket recovery remain
open, and broader ADR 0062 remains proposed.

Only already-loaded, eligible user-module CallExt targets with one closed
child enter the linked machine path. Unsupported source, nested external
children, cold or refused admission, binary operations and BIF projections
retain their original host-loop consumers. Arithmetic projection also serves
multiple-source callers and cold or refused child preparation. Post-exit
ready transfer can still enter a ready callee with external calls, or a
callee whose earlier preparation refused. These routes retain the original
packet, binding and runtime owners; they do not select another integer ABI.
No new classifier or cache is introduced to pretend these consumers are dead.

### Canonical reconstruction and artifact join

The reconstruction schema is the owned integer before-instruction packet's
existing canonical v1 encoding, domain
`DREAM.integer-recursion.before-instruction.v1` followed by a zero byte.
Its SHA-256 binds the complete ordered semantic IR, exact source sites,
initialized current-frame slots, reduction phases, parent directory and bound.
The independent current-frame and parent verifiers remain authoritative.
A digest alone cannot replace the owned packet or qualify runtime words.

Artifact-key v2 assigns a distinct encoding branch to this product. It requires
the real reconstruction digest and a separate canonical digest of the selected
entry/provider layouts, calling conventions and exit meanings, in addition to
its existing exact source and compiler inputs. No empty digest or legacy
helper digest fills these fields. The producer recomputes both from actual
inputs before accepting a key.

Manifest v1 binds that exact key, actual finished object hash and size, both
actual definition extents, the sole closed local relocation and the concrete
prefix requirements. The safe P1/P2 loader remains the physical map owner.
The service's selected artifact owner retains the original owned packet beside
its text owner. Packet IR and descriptor storage enter bounded P3 accounting
before admission. Initial reload regenerates and verifies the packet from
exact loaded IR; a new persistent packet decoder is unnecessary.

### Execution and lifetime

Exit codes are Return `0`, Yield `1`, Interrupt `2`, Deopt `3` and Refused `4`.
Guard failure and overflow deopt before their bytecode operation. No completed
result or exception is fabricated. The interpreter then applies the original
operation's exception semantics. Return and interruption publish their actual
banks, reductions, source coordinate and active parent count before returning.
The runtime rejects invalid exit codes and validates every publication before
reconstructing a scheduled continuation.

The complete frame and active parent words enter the canonical process root
inventory under the original heap. Runtime qualification uses that heap's
normal owner-bound root loan, never compiler addresses or a fingerprint.
Unused slots are NonValue, and inactive parent records are not roots.
Reduction subtraction and interrupt observation use the verified actual phase;
resume cannot replay a completed debit or operation.

The service publishes one binding only after joining a complete admitted text
and packet owner to the original code-server generation admission. Preparation
must precede its one-shot generation claim. Idle bindings retain no callable
activation count. Each active or suspended region separately owns its ordinary
callable-generation lease and exact service binding lease. Purge closes entry
before binding retirement. The service retains no replacement generation
lifecycle or module/literal authority.

Selected routes include committed scheduled local Call, CallOnly, collapsed
CallLast and same-binding fused recursion. A call-free scalar leaf with one or
two arguments may use the same closed body and packet when its qualified
reachable instructions satisfy the existing initialization, frame, handler,
arithmetic and bounded-control restrictions. A reachable local or external
call excludes this leaf admission; no imported helper or cross-module fusion
is introduced.

Successful ordinary user-module CallExt and CallExtOnly transitions may
nominate the committed callee entry after the original callable owner, IP and
normal caller frame or tail repair are installed. CallExtLast uses its existing
deallocation followed by CallExtOnly. Interpreter ancestors and their roots
remain on the canonical interpreter stack; the native parent bank describes
only the callee's admitted body. Return, overflow and noninteger fallback keep
the original debit, poll, exception and return boundary. This coverage
extension requires real scheduled fixture qualification and has no accepted
performance gain.

Admission consumes the actual production RunLease. Return, yield, interrupt and deopt return that lease once
before queue or park publication. Resume consumes a fresh lease. Misses and
refusals preserve the interpreter's lease without entering generated code.

### Opening and performance acceptance

#### Generated external caller continuation

Select the next coverage boundary as a complete generated scalar caller across
ordinary external dispatch and return. The first consumer is the committed
`jit_callext_native_a:hot/1` fixture. Its normal calls and final tail call must
retain their original interpreter semantics. This decision authorizes the
bounded implementation; it does not qualify a new running product or gain.

Use the existing before-instruction Deopt publication at an independently
qualified external-call packet action. Deopt still means reconstruct and
execute the original bytecode instruction. No new numeric exit, imported
machine call or fused cross-module authority is selected. The packet binds
the actual import MFA and arity, source, initialized slots, paid debit and
normal-call successor. Its complete canonical encoding and fingerprint must
include that action; an existing digest cannot stand in for the extension.

The interpreter resolves the actual callee and commits its ordinary owner,
return frame or tail repair. A normal call may attach inert caller control to
that exact committed return frame. All current and parent terms reconstruct
into the canonical interpreter inventory before executable banks retire. The
attachment retains only control, exact binding and successor qualification,
never hidden pre-call X values or another root inventory. An active native
callee and its parked caller have distinct move-only control custody under
the same process and generation authorities.

After the ordinary Return debit, poll, owner and Y restoration, consuming the
actual frame attachment may nominate a fresh native resume at the certified
successor. Resume reads actual X0 and restored live Y. It must not resurrect
X registers clobbered by the callee. Unproved successor initialization refuses.
Successful tail dispatch retires caller control without a return attachment.
Exception unwind retires control with its original frame. Interruption,
incompatible values and admission refusal continue at the committed bytecode
position without undoing the return or charging a completed debit again.

Acceptance requires real normal and tail calls, return and exception unwind,
overflow and noninteger fallback, interruption, storage refusal, purge and
generation retirement, complete root and whole-owner custody, and measured
external-call recovery. The existing leaf nomination proof does not satisfy
this caller boundary.

The replacement invocation feature is `execution-word-jit` in its owning
backend crate. It inherits no activation evidence from `unsafe-jit` or the
retired product. New invocation unsafe stays confined to its private audited
bridge; the existing safe-loader mapping exception does not authorize that
bridge. Required fault, ownership, root, purge, real-BEAM differential and
benchmark evidence remain mandatory.

#### Bounded default candidate

Select the feature as the owning crate's default candidate for its existing
nonmoving production runtime. This changes no root, loader, generation,
reduction, refusal or invocation authority. Unsupported regions retain the
canonical interpreter, and `--no-default-features` retains the original
lifecycle-only service API and interpreter composition.

The owning source default enables the bounded candidate. Acceptance
remains pending. It requires same-current-source selected versus
interpreter measurements and green integrated gate and workspace nextest.
Measure the existing maintained scheduled CLI Fibonacci workload on the same
host with the feature enabled and disabled. Preserve exact results and the
existing workload protocol. This realistic end-to-end benchmark qualifies the
ADR 0009 measurement requirement instead of introducing a separate Criterion
process; the comparison must show a gain that pays for the native product. Historical
interpreter timings and integrated speedups alone do not qualify the paired
comparison. The qualified comparison records 0.245 seconds selected versus 15.059
seconds for the same-source interpreter, a 98.37 percent reduction with exact
Fibonacci results. The full samples and executable identities are in the
[current runtime evidence](../perf/runs/c1-c3-current-runtime-2026-10-09.md).
This closes only the bounded algorithm measurement requirement; integrated
acceptance and overall recovery remain pending.

After these gates close, this bounded selection explicitly permits the audited
integer invocation bridge as the default exception to ADR 0009's safe-default
posture. Both selected and opt-out compositions must remain checked. Machine
execution is outside Miri's supported execution model; the concrete ABI,
independent publication verification, compiler receipt mutation rejection,
loader fault tests and actual scheduled execution laws qualify this boundary.
This grants no exception to other unsafe algorithms or later live movement.

The C1/C3 recovery goal additionally requires every maintained metric to meet
its qualified pre-arc or pinned-OTP threshold. Integer lowering laws, artifact
proofs, a microbenchmark or a faster Fibonacci result cannot accept that goal.
Use existing same-host workload harnesses and keep raw evidence outside Git.
