# dreamvm-interp

## Purpose

`dreamvm-interp` executes lowered `DreamModule` instructions for one BEAM
process at a time. It owns bytecode control flow, registers, continuation and
catch frames, exception unwinding, reduction charging, and typed scheduler
handoffs. The scheduler owns process selection and resident mutation.

Execution uses inert execution words qualified through the exact process term
scope and activated module owner. Registers and retained operations belong to
the complete root inventory. Term and RegionSet storage use safe initialized
buffers and typed cold records. There is one production interpreter path;
there is no owning-term fallback or migration selector.

The public entry points are documented in crate rustdoc. Application embedding
uses `Vm` and `Node`; standalone interpreter execution does not install the
full scheduler, code-path, trap, or distribution runtime.

## Runtime boundary

`Dispatcher` drives a `ProcessImpl` under scheduler-supplied
`ProcessBifCtx`, resident operations and a call-scoped process term lender.
The scheduler joins the interpreter PID to the original current resident once
at binding. Actor-known signal, receive, trace and GC observations use that
resident directly, while explicit target identities retain their live lookup
checks.
Selected `self/0` borrows the interpreter's canonical caller PID through the
original direct process invocation. Its rootless result recipe resolves that
same PID under the destination heap's VM proof, without cloning identity or
building a semantic plan. The call keeps its ordinary entry accounting,
destination validation and tail continuation. ETS system-info setup captures
only its original registry/VM membership decision before the process borrow.

The stateless native backend captures the current invocation allowance after
descriptor accounting. A bounded encoder uses that scalar for its original
walker and prepares an ordinary result plan after the argument read closes.
Its completed receipt is charged once by the existing callback settlement.

A fitting selected ETF decode stages only retained bytes and scalar options
while its argument cohort is read. After that loan closes, settlement invokes
the same measured cursor builder as the yielding destination and publishes
through the existing admitted result target. Its original base, completion and
128-unit traversal receipt is charged once. Unsupported work and capacity
retain the original rooted yielding route; no decoder state machine is copied.

Read-mostly service handles borrow their existing VM owners for one dispatcher
entry. Only an escaping trap, code request or retained operation clones its
required handle. The module snapshot updates in place across plain same-owner
and cross-module calls within an entry, then is reacquired after scheduler
settlement, including re-entry within one logical turn. Process-owned module
and epoch caches retain their existing owners and clone only when their
pointers change. Code deletion publishes through the code service before the
caller resumes; it does not rewrite the entry snapshot.

Compact activated register and bound public-literal moves, inactive markers,
resident projections, class and comparison guards, resolved branches, frame
management, selected BIFs, bounded `persistent_term` and `ets` point reads,
immediate-keyed flat-map lookups, untraced local sends and receive steps, and
plain calls execute in a pinned interior loop. Resident reads use direct segment-backed
projections and publish only completed successful results. Failed reads keep
canonical error distinctions, including empty tuple projection. Scalar
arithmetic and selected unary, binary, and comparison BIFs share exact provider
identity and canonical overflow or fault fallback.
One typed loan of the existing process scope and its young-allocation slot
spans each interior burst, keeping stack-word and capacity accounting in frame
locals and deferring unrestorable Y-tail scrubbing until an observational or
burst exit boundary. Register, VM-qualified immediate, and bound public-literal
list, tuple, record-update, and local-closure builders write directly into the
young tail when capacity permits; destinations exist before building, only
committed results publish, and misses return to canonical construction after
the loan closes. Heap-capable operations recheck pressure.
Fitting map update opcodes borrow their variable operand payload from the
original IR and invoke the same scoped writer as canonical and native
consumers; immediate-keyed flat-map lookups scan sorted resident entries
directly before falling back to canonical map settlement.
The loop retains canonical IR positions, exact immediate and structural
comparisons, and the original step limit. Bursts check pressure on entry and
after stack-capable operations, and settle resident requests after their first
operation. Pure interior handlers invoke no resident request setters or user
callbacks. Canonical relationship frontiers retain their existing effect
publisher, caught-dispatch guard and instruction postlude. Fitting frame checks use the shared immutable capacity predicate.
Misses leave original live-root capture and GC requests to canonical dispatch.
Ordinary same-module calls, epoch-qualified cross-module export calls,
current-generation local closure calls, and returns execute inside budget only
while live trace/debugger controls, saved-call work, code-publication
suspension, and native obligations permit.
Untraced send opcodes qualify ordinary alias references under the same heap
loan as PID destinations, then call the existing fitting send transaction.
The receiver still resolves live alias policy in original signal order;
magic references, traced sends and refused effects retain ordinary dispatch.
The original send generation, result, copy debit and virtual reduction charge
commit once at that source.
Quiet non-tail external sends to a PID or ordinary alias can invoke their
original intercept under that same heap loan. Option decoding, bad-option
errors, destination classification, fitting publication, retained refusal and
result completion remain shared with ordinary dispatch. Ports, registered
names, magic references and retained sends keep their existing intercept
entry. The original call cost, option work and copy receipt settle once before
the canonical instruction postlude ends the burst.
Exact canonical monitor, demonitor, start_timer, cancel_timer and read_timer
non-tail imports may invoke their
existing call owner, BIF body and fitting result through that same physical
heap loan. Their resolved import hint retains the original provider or Port
intercept and exact process-table index. Operand and live observer checks still
qualify the actual call; Port families, inactive references, custom callbacks
and cost overlays keep ordinary dispatch. Timer callbacks retain their original
zero body declaration while relationship callbacks retain their one-reduction
declaration. The original virtual caller frame
materializes before invocation, and canonical instruction settlement ends the
burst with its unchanged call, GC, retry and exception accounting.
The selected native probe owns terminal nomination proof; custom probes
keep canonical qualification unless they explicitly supply that proof. Built-in
cold probes observe the activated generation's per-function, per-product
`AtomicU8` warmup and terminal-refusal cache before the native service store
mutex. Admission retains the eight-call warmup threshold and retries transient
failures. Coverage remains a live check at every marker.
Immediate class reuse follows an actual domain-qualified class read and
never a context constructor or storage projection alone. Selectors and
Boolean guards preserve their original lexical admission even for a first
Small or nil source. Tuple-tag guards use the same qualified term projection,
while register swaps read both preadmitted slots before either write.
Canonical resident list projections borrow the existing dispatch owner;
only escaping requests and exception preparation acquire shared custody. An existing selector cohort always completes through
its original target and retirement owner. Tuple arity selection, authored Y
clears and trimming
retain the same source positions and physical root retirement rules. Any
gate, boundary, unsupported instruction or register admission returns before
that source executes to the canonical loop. Retained call-trace evaluation,
including a return mark moved off its frame without a gate bit, completes at
its canonical source before another interior burst. No paid-call or yield
settlement state machine is duplicated. Forced full dispatch bypasses compact execution
and retains identical instruction counts and outcomes.

The dispatcher returns control for:

- normal return or an uncaught exception;
- budget exhaustion or explicit yield;
- mailbox and timeout waits;
- asynchronous traps and bounded CPU-BIF continuations;
- code loading and callable-generation admission retries;
- hibernation, debugging, introspection and scheduler-owned materialization.

After each completed instruction, `ResidentOps` checks the resident's inline
slot request cell. GC and system-task requests retain their original yield
priority, while required inbox-prefix service remains set until its owner
acknowledges it. The check stays at the same instruction, IP,
reduction and signal-fetch boundary without a per-instruction backend action
callback. Direct lowered call sites continue to use their immutable BIF and
process-BIF indices; dynamic `apply` targets and argument-dependent reduction
costs remain runtime-classified.

No opcode or synchronous BIF body may block the scheduler while waiting for
I/O, another process, or module loading. Filesystem preparation and genuine
async operations cross the owning service or trap boundary. A retained
operation resumes its original instruction and holder; a scheduler retry is
not permission to repeat a committed effect.

The module owner and instruction offset travel together across every park,
including waits returned from slot-entry service before the first opcode.
Cross-module mailbox waits and bounded hard-purge entry service depend on this.

## Process state and roots

`ProcessImpl` owns the X-register bank, initialized Y-stack backing and logical
`y_top`, floating registers, current module and IP, return and catch frames,
exception state, receive cursor, pending operations, and reduction state.
It is execution state beside the lifecycle `Process` in the scheduler's one
resident body, not another lifecycle or mailbox owner.

Root enumeration covers physical initialized storage and every retained
term-bearing holder, including yielded BIF slabs, exceptions, pending builds,
receive candidates, semantic operations, native banks and actual parked
caller tasks. Counts, work admission and mutable visitation must describe the
same locations. A holder's absence or source-free status is established by its
exhaustive owner classification, not inferred from an idle-looking flag.

Imported built values carry source-qualified literal-area admissions until the
interpreter publishes their words into the original root inventory. A holder
whose roots are conditional also publishes its ready or terminal state before
retiring those claims. An unconditional root slot is sufficient without a
second state handshake. A yielded cohort value retains shared custody even if
its iterator has been dropped. These claims do not add roots or permanent
interpreter state.

Ordinary return frames keep only hot continuation coordinates and optional
owner pointers. Debugger saved-X metadata and ETS fold sentinels share the
existing cold return attachment with trace and await obligations. Their actual
term roots remain in the original Y storage and ETS holders. Cold storage is
reserved before a debugger frame or parked callback commits; trace emission
preserves any independent continuation roles on the frame.

Logical Y depth differs from physical storage extent. Return and catch frames
retain the ceiling they can restore. Deallocation and unwind clear only the
initialized tail above all surviving ceilings. Lowered atomic tail
deallocation can clear its exact abandoned range, while standalone
`Deallocate` preserves catch-restorable slots. Committed tail entry retires the
frame; autoload, admission, trace and terminal-error retries retain it until
entry or unwind commits.

An accepted receive wait discards dead X values after validating its timeout.
Y slots and independent operation holders keep their root roles. A successful
self-GC external call similarly publishes X0 and clears dead X values before
the requested collection. `AllocateHeap` and `TestHeap` record their live bound
and hand collection to the scheduler at the unchanged IP; they cannot collect
without the scheduler's mailbox and other resident roots.

Retained `persistent_term` and selected ETS calls publish their exact export
arity before admitted same-IP work can park. The selected ETS holder keeps its
original export arity across owner transfer and BEAM callbacks. A matching
same-IP context switch and callback return restore that prefix before signal
service, including when the enclosing function has another arity. A
literal-area check scans the published argument-register prefix while the
original operand and result holders remain pending. An unavailable prefix
refuses the semantic check; it does not stand for an empty argument span.

Fitting nonmoving operations may use qualified local roots without enumerating
the whole process. A miss preserves its prepared result and original holder
before entering the complete moving transaction. No empty inventory stands in
for complete roots. Collection refreshes retained publication-relative
identities before semantic work continues.

## Calls, BIFs, and effects

External call dispatch consults registered BIF and process-BIF providers before
executing loaded OTP native stubs. Compact per-import routes retain the VM's fixed provider classification and
explicit lowered hint identity. Ordinary ready imports skip the generic MFA
preflight only while stop, tracing, saved-call, debugger and retained-native
controls are idle. Context-dependent intercepts select one indexed family and
delegate argument decisions to the subsystem that owns the behavior. Atom admission uses the VM atom table through
canonical process providers. Local calls to registered public native entries
use ordinary tracing, exact generation, arguments and return frames; private
NIF registrations bind actual `nif_start` instructions.
Eligible stateless replacements can build fitting results in the active young
tail. Replay still owns their tail return, including its debit, trace marks
and GC checks. A provider refusal keeps the original stub successor.

Binding a BIF operand to its activated code literal adds no BEAM reduction
charge, just as a Move from that literal does not. The original instruction,
BIF body and any actual collection keep their independent receipts.

Fixed BIF opcodes qualify their lowered provider index and arity. A stale index
is refused rather than silently resolved as a different provider. Guard errors
branch to the authored failure label; non-guard errors enter the resident
exception transaction.

Selected small arithmetic and argument-forwarding opcodes use immutable facts
from their exact BIF row. `erlang:++/2` still checks the current operands and
calls its dynamic reduction model. Multi-field tuple decoders borrow one
scoped tuple view, keeping child reads under the same immutable term source.
The host forwarding projection is available only through the original
Dispatcher-backed term reader when call recording, saved-call refresh, paid
call settlement, stateless BIF work, selected call tracing and lexical
semantic work are inactive. The reader captures the VM trace generation around
that qualification and rechecks it with the actual debugger attachment flag
before each projection. Process-only loans without this authority keep
ordinary dispatch.

For a constant-cost canonical BIF whose probe returns one of its input words,
the reader may bind a source-qualified forwarding target for the generated
integer body. The target is tied to that reader and carries the exact BIF,
CallExt source and successor, original words and selected ordinal. Generated
execution rechecks the current tagged operands, callable epoch, live trace
generation and debugger attachment, and the original entry-plus-body debit
before continuing. The canonical CallReturn edge publishes its selected word
in X0 and nil in X1 through X3. Dynamic costs, changed words, observer
publication, budget equality and other refusals keep the original host
projection. The binding retires before refill, collection, suspension,
publication or owner transfer.

A call holder qualifies the original module, IP, target, argument extent,
destination, failure label and tail mode. Arguments and pending results remain
rooted across suspension. Dynamic apply captures the expanded callee arguments
before restoring the outer apply inputs. Replay consumes the exact completed
terminal rather than rebuilding arguments or invoking a completed provider.

Before an effect, admission reserves its destination, operation storage and
retirement capacity. Once-only effectful BIFs retain their terminal across
result-allocation refusal. Fixed-result effects may prebuild their result
before invocation; a classifier for a successful fixed atom does not cover a
branch returning an observed value, such as failed `atomics:compare_exchange`.
Extending an inline route to an effectful provider requires the same retained
terminal law. Replay-safe providers can retry only within their declared
pre-effect boundary.

A refused prepublication distributed-spawn abandonment settlement retains its
original Process BIF completion for scheduler retry without invoking its body
again.

Callback-scoped term access ends before publication, collection or handoff.
Source owners, futures, user continuations and resource-bearing outcomes retire
after resident and heap loans end. Cleanup preserves the first incident while
independently containing later destruction failures. Vacant reusable buffers
retain capacity with zero initialized source length, no roots or code owner.

The implementation is organized around `dispatch/` opcode families,
`resident/` operation holders and settlement, `intercept/` OTP adapters, and
`resident_owner_transfer/` custody. Call, receive, exception and tracing paths
stay near their shared execution state. A file split needs an ownership seam.

## Code generations and callable admission

Execution owner records retire with their final live handle. They are not
cached in thread-local storage: a scheduler thread can outlive the VM whose
allocation origin paid for those records.

The CodeServer owns current and old generation lifecycle. An activated dispatch
snapshot supplies instruction owners, but neither a portable module nor a
stale snapshot grants callable admission. Static imports qualify permanent per-MFA links against the exact current
module publication. Current-generation funs use the same weak module links;
old-generation fun admission remains with the CodeServer purge transaction.
An admitted exported self-call inherits the active return owner only when
both handles name the exact same execution owner record. A different record,
including another generation with the same module name, keeps its explicit
return owner. Native caller custody and trace marks remain on the real frame;
native handoff validates the effective inherited or explicit caller owner.
Native caller and callee guards retain callable epochs for the modules they
depend on through the activated owners and export links. Unrelated module
publication leaves those guards valid. Writers publish before advancing the
module and VM-wide epochs; consumers requiring VM-wide observation retain the
code-load epoch. A code trace barrier advances every allocated module epoch
and the VM-wide epoch, preserving trace-pattern invalidation.

`prepare_native_machine_child` reuses a classified user import when its own
positive resolution receipt matches the target module epoch and its export
cell admits the exact current `CallableGenerationLease`. This avoids repeated
provider lookups, the code-server lock and an export scan on a warm link.
Cold or stale links retain canonical resolution. Caller/callee epoch,
trace/debugger, packet, argument-bank and escape-storage checks still qualify
the actual child entry.

Local fun calls match the logical fun identity against current first, then
callable old code. Identical-byte reloads therefore select current. External
funs admit the exact current generation. A move-only callable lease remains
with active, return, catch, higher-order and bottom continuation holders until
return, unwind, replacement hibernation or close releases it. Process-code
checks inspect those same exact-generation holders.

Fun metadata is a borrowed observation, not an execution lease. Purge
preparation withdraws old admission before process-code fanout. Matching calls
retain their rooted fun and arguments while waiting; abort reopens old entry,
while completed purge makes it unavailable. Hard purge waits for its admitted
kills to reach terminal lifecycle state, without a timeout. A disappearing
coordinator leaves `PurgeRetiring` closed until admitted leases drain.

External export misses first consult the process's configured
`undefined_function/3` handler. Only the stock handler autoloads an absent
target or consults a loaded target's `'$handle_undefined_function'/2`.
An unavailable custom handler produces the exact target-MFA `undef`.
Concurrent stock-handler callers wait for an initial `on_load` candidate;
the hook runner avoids waiting on itself. Local-fun misses retain the distinct
OTP badfun versus undefined-lambda policy and exact fun/argument error frame.
Custom `undefined_lambda/3` handling remains a limitation below.

FunT projection and wire recovery use the exact digest, index and callable
arity. Lambda labels come from the admitted generation, never a newer module
snapshot. Local fun creator metadata uses the VM's write-once boot init
identity, including closures created before explicit boot, rather than the
creating process or mutable registered name.

Filesystem code loads and path queries normalize a request for the scheduler's
code service. That service owns off-thread preparation, publication, sequential
`on_load`, cancellation and work charges. Invalid inputs retain the canonical
synchronous error classifier. Module-info builds retain their exact activated
metadata and publish the complete answer atomically before same-IP retry.
Code visibility queries use CodeServer current/old state rather than retained
dispatch owners or reporting-only preloaded classifications.

## Scheduling and reductions

`LatencyPolicy::SLOT_BUDGET` is 4,000. Calls and returns pay their source-backed
baseline; moves, guards and construction do not acquire a cost merely by
executing. BIF work, receives, sends and collection carry separate receipts.
The full rules and OTP source pointers live in
[reduction accounting](../design/scheduler/reduction-cost-model.md).

A retained source pays its instruction and body work once. Direct external
calls normalize a canonical light BIF's entry baseline to avoid double billing;
inline arithmetic suppresses that fixed baseline while retaining dynamic and
extra-work charges. Dynamic apply, external funs, saved-call routes, custom
providers and canonical heavy BIFs keep their actual ingress classification.
Loaded apply wrappers execute their real body rather than a synthetic debit.
Scoped term packets retain their authored debit as a static instruction proof,
while the original Dispatcher selects the paid debit for CallExt and Send.
Retries reuse that receipt, including a selected zero, without repricing.

The direct `scoped-transaction-jit` candidate lends the original Dispatcher
and canonical registers to one source-qualified native transaction. Its fixed
Small-value exchange owns no terms. Typed operation frontiers use the same
instruction postlude, costs, roots, mailbox and exception owners as bytecode.
A pending operation or collection ends the loan; completion and fresh entry
must qualify the original source and unpaid state. This experiment remains
default off while the complete consumer and its controls are qualified.

Pressure, instruction-cap and heap-reservation stops return instruction Service
without authoring a call checkpoint. After GC spends an allowance, ordinary
bytecode still performs zero-cost preparation and reaches its real call or
return admission. That admission publishes the original frame and argument
bank before yielding; an already admitted BIF body waits for a fresh allowance.
Inline `Bif` and `GcBif` sites remain instruction preparation even when they
use a resident process-BIF provider. Their activated compound literal operands
reuse a surviving process-owned copy in the retained argument holder; a missing
or collected copy follows the existing installation path. A completed return
retains its result without invoking its body again while detachment waits for
physical work allowance.

An effect-free synchronous process-BIF result can use the same prevalidated
rootless atom or build terminal as a fitting relationship. A tail-build miss
retains its prepared source for owning settlement without invoking the BIF
again; the original call destination and post-BIF GC boundary remain in force.
Bounded-cons builds retain their specialized growth path.

Atomic map lookup, update and lexical preparation use their existing bounded
physical work slices independently of the remaining allowance. Their virtual
debits still account for scheduling work without adding public reductions.
Private Service preserves progress until the original call or return checkpoint;
a spent allowance cannot reduce every retry to one semantic event. Map
settlement batches retain their fixed advance bound after virtual exhaustion.
Reaching that bound returns physical Service; successful same-slot root and
promotion reentries share the existing bounded admission counter. These are
composed physical bounds, not a new logical reduction checkpoint. Resident
cohort detachment uses the remaining physical allowance and the same virtual
debit, with its source retained across yields.

An external stateless BIF retains its inspected target and original arguments
through successful-return settlement. A ready return held across Service or GC
still owns that call view; only the committed return transfers inspection back
to the caller. Exception and inline-opcode views retain their own contracts.
The ready invocation carries the already published request without private
argument admission. A prepublication request retains its full admission and
retry ownership until that admission succeeds.

Local and canonical opcode producers share the existing
`Result<DispatchStep, InterpError>` through ordinary and native consumers.
Ordinary Continue uses the successful-instruction postlude; other steps and
owned errors retain their original source-specific settlement. Canonical IP,
reduction reconciliation and source retirement keep their existing order.

Fitting PID and alias sends attempt local publication before allocating a
retained send holder. Completion uses the same prevalidated result, copy debit,
saved-call event and instruction terminal as owning settlement. A miss keeps
the original lexical arguments in a retained request, and accepted publication
is never replayed. Short send-option lists use the bounded scanner on stack;
only a scan that needs another slice retains boxed option custody.

A local message copy settles its selected copy receipt once before the
successful send's virtual scheduling debit. A copied extent greater than 64
words adds one public reduction per 64 words, capped at one scheduling
allowance. The receipt follows the actual admitted placement and excludes
independent trace work. A tokenless ordinary on-heap self send shares the
original message and settles a zero copy receipt, including when ordinary
send tracing is enabled.

Successful sends consume OTP's virtual scheduling allowance separately from
public reductions. Errors and `noconnect` refusals do not pay the success-only
charge. Port operations retain their own operation cost. Receive outer-queue
fetches pay the helper debit once per actual fetch, including empty fetches;
inner messages, compiler markers, hibernate admission and self-inspection have
their distinct source-backed rules. Retry receipts prevent double charging.

`BudgetExhausted` charges completed logical work before surrendering remaining
physical allowance without inventing a public debit. Private yielded slices
retain an anti-spin floor. Budget exhaustion is also a signal safe point:
interpreted and admitted native busy loops must remain killable and service
system tasks at their original execution checkpoints.

Saved-call history is one bounded process-owned ring. Actual call targets,
accepted sends, committed receives and executed timeouts append once. Scanning
an unmatched message, cancelled timeout or refused send creates no such event.
Self enable/disable changes become effective at real execution checkpoints;
implementation-only service turns must not fabricate a checkpoint or call.

## Exceptions and stack traces

`ResidentException` owns the live reason and trace roots. Caught transfer
records scalar handler metadata, then builds class, reason, stacktrace and
catch result in one complete-root transaction. Handler X0 through X3 publish
only after that build commits. Fresh opcode failures retain exact register or
activated-literal source coordinates. Preparation failure enters an ordinary
resident `error:system_limit`, not a partially written handler bank or panic.

Return and catch frames preserve module, Y and code-generation context across
tail calls and module changes. Locations come from loaded line metadata.
Re-raise preserves supplied traces where OTP does. `raise/3` validates the
proper trace, returns the atom `badarg` for invalid syntax, and applies OTP's
trace cap and legacy normalization for valid input. BIF frames and EEP-54
formatter selection reflect the actual observable call, not a Rust helper.
Boot-driver trace projection hides implementation frames in favor of the real
init chain; explicitly supplied traces retain their frames.

Call-entry trace preflight precedes intercepts and native/user dispatch.
Return and exception marks remain with their original frames. Required
exception events settle before a caught handler executes or uncaught reporting
and close begin. Tail return consumes its original continuation without
redispatching a completed body. Supported native panics are contained at their
boundary; internal invariant failures remain bugs.

## Mailboxes, signals, and traps

Selective receive scans the one resident mailbox without removing skipped
messages. `loop_rec` lends the candidate into a register but retains an exact
scalar lane, seat and generation barrier; the inbox remains its root owner.
`loop_rec_end` advances that candidate. `remove_message` commits removal and
sequence state once, after required trace preparation. A refusal preserves the
original candidate, timer, registers and IP. Tokenless fitting removal uses the
packed loop's existing heap loan. An armed receive deadline can join that
transaction when its original local wheel entry still matches the receiver;
traced or unavailable cases retain owning settlement.

Receive markers bind a mailbox watermark to a reference so a later matching
receive can skip older mail. A receive timeout accepts `infinity` or integer
milliseconds through `dreamvm_ir::MAX_RECEIVE_TIMEOUT_MS`; all other values
raise `timeout_value`. The accepted finite deadline survives unmatched wakes
and must not be rearmed. Timeout validation precedes discarding dead X values.

Required signal service captures a fixed accepted arrival prefix, completes
its controls and trace/build holders, then resumes the interrupted opcode.
Later arrivals cannot extend that prefix indefinitely or alter an already
selected message. Priority messages from one completed cohort enter their
priority lane together. Self introspection completes OTP's required signal
flush without removing or reselecting its original receive candidate.

A successful instruction that stops for signal service or a GC/system-task
yield records the active MFA's argument prefix alongside its IP and reduction
counter. A missing external call publishes the target's argument prefix before
the scheduler parks it. A missing local fun also publishes its X fun operand
when it lies outside that prefix. Dynamic apply retries publish the restored
public apply arguments after replacing the expanded target registers. Parked
literal-release inspection uses this semantic span within the complete
physical root inventory. An exact persistent-term holder awaited by a release
may finish its original continuation; the retained span stays armed and the
postlude stops before the following instruction. Bounded `persistent_term:get/1,2`
reads whose key hashes and compares within the inline budget and whose entry is
inline, already bound in the current process segment, or absent under `get/2`
complete directly in the active scheduler slot without installing a holder.
Bounded hash and ordered-set `ets:member/2`, `ets:lookup/2`, and
`ets:lookup_element/3,4` reads likewise complete in-slot when the table is
live and readable and result construction fits vacant young capacity with exact
reduction accounting; oversized, error, or yield-boundary cases fall back
unchanged to `ResidentPersistentTermHolder` or `ResidentEtsHolder`.

Foreign no-force process-info first queries the target's fixed owner without
publishing a target signal. Its original call stays rooted through the Task's
materialization purpose; a detached result survives caller allocation refusal
without another target snapshot. Forced items and a busy target use the real
loaded `erts_internal:await_result/1` helper. That helper's return authorizes the
current save cursor rather than restoring an obsolete outer candidate. A direct
result does not touch that cursor. Other native introspection and liveness
purposes complete through original caller ingress. System-task request identifiers
remain rooted opaque values until the scheduler builds their replies.
`demonitor(..., [flush])` resolves the actual OTP flush helper before publishing
the monitor effect. The canonical BIF suppresses the flush effect for an
active single-process monitor, matching OTP's direct return. Effects that
still require selective removal retain that helper and its original candidate
and result continuation.

A trap wait is distinct from a mailbox wait; unrelated mail cannot resume an
async BIF. A parked native mailbox await retains watched references, deadline,
module and resume offset together. Signal interruption and fatal-exit handling
belong to the scheduler's parked-service contract.

## Process dictionary

The process dictionary moves unchanged between the interpreted task and its
native Process home. It owns actual heap tuple and collision-cons roots under
that process's original heap. Point BIFs hash the key and read one bucket;
`get/0`, `get_keys/0`, value filtering and `erase/0` traverse the full owner.
`get/0` copies key/value tuples because future `put/2` may update private
ones. `erase/0` transfers the original tuples into its result only after the
dictionary owner clears. New bucket heads and the BIF result are built as one
fallible cohort, with source pins retained across complete-root collection.
The owner and holder publish only after the build and route checks succeed.

## Hibernate lifecycle

`hibernate/0` preserves the caller stack and higher-order continuation, makes
`ok` live in X0 and records the caller resume point. `hibernate/3` validates its
replacement MFA and complete arguments before discarding the old continuation,
including paired higher-order and module stacks. Validation errors retain the
original call frame and argument list.

Each typed continuation determines its own root extent. Caller-preserving
hibernation includes X0, retained Y, dictionary, caught trace and pending apply
state. Replacement hibernation includes its arity-sized X prefix, dictionary
and caught trace, with old-stack and pending-work assertions. One-shot builds,
semantic holders, trace compilation, exceptions and native work must settle or
abort before the appropriate hibernate scope is admitted. Control-only service
keeps the process parked. Introspection reports the replacement MFA form's
hibernate frame and empty old stack; the caller form retains its real stack.

## Binary, map, and native-record execution

Bound native scalar match sites prepare source-free command metadata with
fixed bit widths once, under the exact immutable module. Binding rechecks
those commands as well as destinations and successors. The callback borrows
that metadata and the original cursor without rereading the instruction or
creating an extracted-value vector. Its existing panic containment remains.
Interpreted scalar command pairs use the same evaluator and stack scratch
under one current term read loan. Destinations are reserved before evaluation;
only complete success commits the cursor and then infallible ordered writes.
A missing context, unsupported command or valid non-Small result exits that
scalar path. Broader command lists can publish Small
values and extracted binary windows together through the young writer when
the original context has ordinary immutable Direct backing. Capacity refusal
preserves the cursor and destination words for ordinary build settlement.

Fitting register-backed match start and tail extraction use that scope's young
writer before preparing an escaping match holder. Capacity misses and unsupported
backing preserve canonical settlement. A combined BsMatch with a fitting scalar
prefix and final GetTail uses the same scalar evaluator and tail writer; only
the prefix advances the original cursor after every result is ready.
Match-position updates on existing contexts use the original checked setter, so aliases observe one cursor without
a prepared result cohort. Operand reads precede destination publication.

Binary matching restores its entry cursor and commits no partial destination
writes on failure. Match-size rejection follows the fail label, while
construction preserves OTP's `badarg` versus `system_limit` distinction.
Impossible combined-match sizes fail before suffix commands, including checked
size/unit overflow for defensive hand-built IR.
The selected native scalar callback separates a true mismatch from a valid
result outside the canonical Small range. Leading-zero fields up to its
admitted width can continue as Small values. A larger result returns before
the instruction without committing its cursor or any staged register writes;
the original interpreter then performs the complete match.

Fitting selected binary-split batches prepend parts through the common young
writer and publish one retained accumulator result. The interpreter qualifies
original source and accumulator roots without exposing their words to the
scheduler. Capacity refusal or unsupported backing leaves the accumulator
unchanged for its existing complete-root plan fallback. The single-part
request uses that same batch consumer; order and reduction receipts remain
with the original continuation.

Fitting fresh binary construction completes sizing and value validation under
one immutable term loan before writing through the shared bit builder. Small
outputs borrow stack bytes; larger bounded whole-byte outputs retain one
prepared vector through the ordinary young lease/window writer. Source views
end before heap publication. Per-segment copy debits keep OTP's truncation and
successful-prefix rules. Unsupported input, capacity misses and no-fail error
formatting retain canonical settlement. Invalid UTF-16 keeps its original raw
word sizing and error-order authority. Append retains its writer-epoch owner.

Binary construction first validates sizing and reserves the complete append
tail, then performs ordered writes. Successful earlier append effects survive
a later put failure, but the destination and IP do not publish success.
Exception-allocation retry never repeats phase one or a completed put.
Failure-label settlement restores the rewritten entry destination. A zero
append still validates zero-sized fields; fresh construction finalizes an
ordinary exact-extent binary. Writable initialization is a separate rootless
transaction with typed capacity rejection.

Fitting FlatMap updates admit binary and immediate-field tuple keys through
the same cursor cohort as immediate keys. Exact equality, bounded ordering and
small-map promotion preserve the existing fallback for unsupported work.
Bounded map updates preserve source/destination alias order and keep partial
work in the original holder. Only a complete update publishes the destination
and successor IP. Semantic child requests retain exact rooted roles through
collection; lower workspaces carry coordinates and progress, not escaped heap
words. `select_val` preserves bytecode order and the first duplicate even when
using a dense small-integer index.

The complete query and update holders use separate fallibly admitted storage
only while their operations are active. Their existing roots and transfer
custody remain intact through retries and collection; completion or abort
releases the holder. The query-to-update transition for `maps:take` admits
the update before withdrawing the query.

GetMapElements, HasMapFields and key-test BIFs share the resident query holder.
For Direct and literal-area HAMTs they consume the term owner's routed
presence result; only value queries project the matched value. Key-only
terminals clear the selection without importing a value. Flat and activated
maps keep their existing membership paths. An activated map can return its
original compound value directly through the destination term read loan when
the process already retains the source Area. An unbound or unsupported value
continues through the importing holder; no read creates an Area admission.
Mutation consumers that require physical pair ordinals retain their separate
membership contract.

Native records retain the exact defining activated generation, including
foreign definitions and defaults. Validation preserves OTP's ordering between
`badrecord`, unknown fields and delayed `novalue`. Updates use the source
instance's actual definition and declaration-to-physical-slot mapping. No
partial record publishes on rejection.

## Native execution and same-pid callbacks

The selected bounded ABI 2.2 integer provider executes admitted regions under
the existing dispatcher lender and exact generation binding. Unsupported or
refused admission keeps bytecode in charge. Offline object inspection grants
neither invocation nor generation authority. Product, artifact and binding
rules live in the
[native execution contract](../design/native/native-execution-contract.md).

Active, pending and frame-attached native banks expose their sealed live roots
and actual parent prefix. Dead cells normalize before freezing. Observers and
ordinary bytecode boundaries materialize the same canonical frame state.
External native callers attach to their actual ReturnFrame, restore the
original caller owner and Y state before reentry, and receive the actual callee
X0. Unwind retires that attachment outside the heap lender. A copied bank or
second frame authority cannot substitute for this custody.

Process-aware Rust callbacks use the same-pid caller/child task chain and
one-shot continuation defined by the
[same-pid apply contract](../design/process/rust-beam-process-convergence.md#process-owned-apply-transition).
The scheduler preserves roots, dictionary, original Rust home and exact code
leases across that chain. The real embedded `dreamvm_native_apply` bridge
supplies fun and unresolved-MFA entry, ordinary loading and real error frames,
including minimal runtimes without a separately loaded OTP erlang module.

The [native-function guide](../guides/native-functions.md#call-beam-from-a-process-aware-function)
shows the supported owned callback boundary.

## Dependency boundaries

The interpreter adapts lower authorities to live execution:

- `dreamvm-ir` and `dreamvm-loader` own lowering and validation.
- `dreamvm-term` and `dreamvm-gc` own representation and collection.
- `dreamvm-process` and `dreamvm-sched` own lifecycle and scheduling.
- `dreamvm-code-server` owns callable generations and code paths.
- BIF crates, ETS, persistent terms, ports, tracing, resources and configuration
  own their semantics and storage.
- Native-code and compiler crates own artifacts and compilation.

Same-layer dependencies remain acyclic. The interpreter may install the
resource loaded-call scope because it knows the exact dispatch generation;
it must not infer ownership from a global or last-created VM or depend on the
Rustler shim. `unsafe_code` is forbidden in this crate.

`test-observability` adds diagnostic counters and exact native-boundary
attribution. Ordinary builds omit them. Direct consumer and scoped experiment
features in Cargo.toml grant only their named workload or prepared capability;
they do not imply broad executable admission or a new public runtime mode.

## Current limitations

- Local-fun undefined-lambda failure does not invoke a custom
  `undefined_lambda/3` implementation.
- A hard-purge coordinator lost after `PurgeKilling` leaves irreversible
  `PurgeRetiring` until leases drain. A distinct recovery coordinator is
  deferred.
- Selected runtime families still require full valid-input closure.
  Persistent-term literal lineage, late publication and retired-value release
  retain parity obligations. There is no generic owning fallback.
- Broader generated execution, native lifecycle qualification and whole-runtime
  performance recovery remain open in the
  [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md).

## Verification and design evidence

Use committed real BEAM fixtures and the pinned C BEAM oracle for semantic
changes. Run affected integration tests with `cargo nextest run -p dreamvm-interp`, adding `--features test-observability` where attribution or
feature-gated evidence is required. Strict rustdoc and integrated acceptance
follow the [working loop](../process/loop.md).

Useful focused suites include `oracle`, `string_differential_oracle`,
`fun_roundtrip_apply`, `apply_intercept_dispatch`,
`call_cross_module_closure`, `bs_match_fail_restore`, `bs_u64_fastpath`,
`native_records`, `native_records_cross_module`, `nested_receive_saveptr`,
`ref_reply_match`, `kill_uncatchable_in_receive`, `raise_reraise`, and
`try_after_reraise_class`. Reduction changes require the owning cost-model
differentials, not only output equality. Moving-state changes require root,
collection, cancellation and whole-owner transfer coverage.

The private-append allocation oracle covers a complete warmed Harness
lifetime, explicit collection and a detached output retained after VM drop.
After dropping that output, allocation owners and requested bytes return to
baseline. Gross requested-byte bounds are not exact simultaneous peak or RSS.

Related authorities:

- [Runtime ownership](../design/runtime-authority-protocols.md)
- [Process and same-pid contract](../design/process/rust-beam-process-convergence.md)
- [Shared mailbox](../design/process/process-home-mailbox.md)
- [Reduction accounting](../design/scheduler/reduction-cost-model.md)
- [Native execution](../design/native/native-execution-contract.md)
- [Term holder inventory](../design/term/execution-word-holder-inventory.md)
