# Runtime delivery: Rust interop and performance

Rust interoperability and performance are equal requirements before shipping.
This is the implementation sequence for their shared runtime boundaries.
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md)
replaces the former requirement to finish every structural package before
revisiting physical policy. The target is described by the
[process contract](../design/process/rust-beam-process-convergence.md) and
[operation-cost design](../design/runtime-operation-costs.md).

## Outcome

A native Rust process invokes BEAM and resumes as the same pid, with one
mailbox, lifecycle, dictionary, and execution owner. BEAM can call Rust back,
allocate, collect, yield, receive, raise, and reload code without losing roots
or replaying effects. Supported process homes share those semantics while
retaining their own execution and destruction rules.

Every original pre-C1/C3 performance row recovers on its recorded workload and
metric. The release also has measured mixed-language costs, useful scheduler
scaling, and lightweight native-process density. Pinned OTP remains the
behavior oracle and standing performance comparator.

Neither requirement can be substituted for the other. Passing ownership
fixtures does not establish speed. A fast scalar loop does not establish
process-owned apply. A helper pid is not an implementation of same-pid calls.

## Current starting point

Production has inert execution words, B5 heap ownership, canonical Fragments,
complete roots, ArrivalIngress, ResidentStore, and exclusive RunLease authority.
Residency is fixed. The old owning-term runtime is removed. Bounded integer
native execution and recovery prototypes do not establish broad generated
execution or integrated performance acceptance.

Async, Thread and Fiber receive through the resident mailbox and enter an MFA
or owned local/external fun under their original pid through the interpreter.
Initial targets follow ordinary loading and error-handler rules; embedded
runtimes admit code explicitly. Thread preserves its OS-thread permit and
finalization. Fiber retains its actual boot task and coroutine under complete
roots; its boot-bank storage cost remains open.

Typed and raw services use the resident mailbox and serialize owned BEAM
actions with their original callback state and reply capability. Async
factories borrow an exclusive initialization context before returning state.
Async, Thread, service actions and initialization also perform typed caller-
owned service calls and registry lookup through ordinary `gen_server` code.
Return, caught errors, aliases, reply timeouts and cancellation preserve the
original process authority. The superseded service value-forwarding route is
removed.

Linked lexical Rust functions and supported Rustler normal/dirty callbacks
execute through selected provider and exact-generation module-load owners.
Process-aware callbacks select an owned MFA child or an owned local or external
fun child and restore the original caller before their one-shot Rust
continuation. Roots, executing generations and independent cancellation
retirement share the established handoff.
`Node::with_process` reuses the Async admission and terminal owners to lend an
exclusive real caller context to a borrowed external body. MFA, fun, registry
and mailbox operations share its pid, dictionary and resource owner. The body
and unpublished result remain on the caller's executor through return,
cancellation and VM close; known source retirement is independently contained.
Broad generated execution and integrated release qualification remain
unfinished. Existing bounded mailbox detachment, parent roots and terminal
owners implement the [process contract](../design/process/rust-beam-process-convergence.md).
[C1/C3 lessons](../perf/c1-c3-recovery-lessons.md) and
[performance status](../perf/status.md) own attribution and measured standing.

## Preserve semantics, reopen physical choices

Keep inert values, explicit storage ownership, complete typed roots, one process
and mailbox, and exact code-generation lifetime. Rust cannot retain heap
borrows across a child execution handoff. Detached values use canonical
immutable backing. Effects have one commit and all
required runtime observations remain bounded.

Physical choices are evaluated through their complete consumers: allocation
count, coallocation, descriptor backing, generation placement, queue backing,
receive transport, helper ABI, register extent, and poll placement. The current
B5 layout is the control, not a permanent product objective. Removing repeated
work within it is the first candidate; replacing it requires its own safety,
resource, and performance evidence.

No permanent full BEAM frame belongs to every native process. No global owner
lookup, hidden helper pid, second unread queue, per-scheduler text authority,
or stale cached process context is introduced to rescue a local benchmark.

## Sequence

These are dependency directions, not approval stages. Readability, simplicity,
maintainability, performance, and efficiency guide each choice. A consumer can
advance while an independent cost is still being investigated. Keep a design,
tool, or check only when it answers a real question or protects a changed
contract; avoid benchmark-specific patches and speculative frameworks.

### 1. Resolve the operation interfaces through existing consumers

The [performance recovery plan](otp-performance-gap-closure.md) owns attributed
recovery of calls, construction, message settlement and collection (S1 to S5).
This plan keeps the interop side of those interfaces:

- Measure receive synchronization and Fragment-to-heap-to-Fragment work for
  native homes. Do not prescribe a round trip or a state machine in advance.
- Establish the receive cancellation and close linearization contract using
  real public usage, including select-style cancellation and unresponsive
  external work.

This stage ends with usable operation contracts and narrow candidate results,
not a new universal benchmark framework or a completed alternative runtime.
Clear independent fixes need not wait for every design question.
Proceed to the first interop consumer as soon as owned receive and parent
publication have a coherent implementation path. Unrelated collector, compiler,
or physical layout questions do not block that consumer. Investigating B5 is
not a requirement to exhaust all possible tuning before comparing an alternative.

### 2. Deliver one mailbox and interpreter same-pid apply together

The supported Rust homes use one mailbox and interpreted same-pid apply.
The [process contract](../design/process/rust-beam-process-convergence.md) owns their semantics and
[ProcessHome design](../design/process/process-home-mailbox.md) owns receive.

The decisive operation is a Rust process with queued mail entering a BEAM
function which observes its pid and dictionary, receives, allocates, yields,
calls a Rust helper, and returns or raises to the original Rust continuation.
Inspect the queue before, during, and after the switch and keep another process
making progress. Exercise cancellation and close without a companion pid.

Reuse current ingress, roots, bounded detach, native attachment, and terminal
owners. Parent publication for an interpreted child does not require native
text or the full generated-code product. Movement is not a prerequisite.

An implementation which improves mailbox visibility but has no credible
mode-switch consumer is incomplete design evidence. Avoid building a bespoke
receive engine which the next same-pid package must replace.

Use the available application-authored Rust callback registration alongside
this consumer and replace the built-in helper with a linked application
function. Process-aware owned MFA and fun callbacks use the same handoff and
a one-shot Rust continuation.
The [native-function guide](../guides/native-functions.md)
and [Rustler scope](../crates/dreamvm-rustler-shim.md) own module activation, callback
custody, and source compatibility. This linked Rust path does not depend on
broad generated BEAM execution.

### 3. Extend the same operation to the other homes and services

Adopt the shared process context and handoff in thread, fiber, and hosted
service execution. Preserve thread-affine finalization, callback serialization,
cooperative fiber parking, resource ownership, and one logical mailbox. Handle
fun calls, nested Rust/BEAM calls, caught and uncaught exceptions, tracing,
registry callbacks, and generation lifetime through that same contract.

Delete the superseded helper and value-forwarding route for each activated
home. No process uses both receive authorities. Activate homes incrementally
when their complete consumer is ready; simultaneous conversion is not required
just to learn whether the shared design works.

Publish the corresponding API, guide, reference, example, and rustdoc changes
with each user-visible activation. Explicit off-VM and isolated eval stay
labeled operations.

### 4. Make native execution consume the established handoff

The performance plan's S4 selects the general native product: in-slot
continuation, walkable native frames inside a slot, link cells and a per-VM
helper table. It supersedes the default-off scoped term-control product
described at the end of this section. The interop obligations below are what
S4 must satisfy.

Extend the native product through a real term-bearing transaction.
The [statepoint design](../design/native/native-statepoint-kernel.md) owns exact
roots, effects, exits, reductions, and reconstruction; the
[native execution contract](../design/native/native-execution-contract.md)
owns VM-local text and exact-generation bindings.

Use a real `.beam` gen_server request/reply as the first broad consumer: send,
receive, wait, allocation, forced moving GC, exception, yield, suspension, trace
takeover, and a Rust helper. Extend the same operation through non-tail and tail
calls and same-process reentry. Add resident-transfer coverage when movement is
implemented; it does not block the first fixed-residency consumer.

Keep admitted work native across useful calls and helpers. Publish only the
state required at real collecting, suspending, effect, and takeover boundaries.
The interpreter remains an independent tier and oracle. AOT and JIT consume
one compiler and statepoint contract. A broader product must not create a
second parent, register bank, or reentry protocol.

The current default-off owning feature runs a real native gen_server callback
through a process-aware Rust helper and an owned same-pid BEAM child. The child
receives and collects while retaining dictionary and unread-mail state, then
resumes one Rust continuation before the original native callback returns. The
prebuilt and ordinary-factory controls qualify that handoff. The cold ordinary
factory permits natural Pending bytecode fallback and then requires original
source-bound native callback completion. This does not establish default
activation, broader generated execution, or shipping acceptance.

This work can overlap earlier recovery when it improves an existing consumer.
Broader generation coverage follows measured need, not an opcode checklist.

### 5. Close performance, resource, and shipping evidence

Run the complete historical basket and the mixed-language release operation at
one integrated candidate. Account for startup, command CPU, latency tails,
throughput, scaling, compiler work, code size, and retained memory separately.

At integrated acceptance, retain representative 10K and 100K Rust-only and
mixed populations for density slopes and post-peak shrink. Cover idle,
receiving, queued, linked, monitored and supervised states where ownership
differs, without requiring a full Cartesian benchmark matrix. Exercise Thread
homes at their admitted pool bound rather than spawning 100K OS threads.
Separate resident, directory/arrival, queue, heap, Fragment, attachment,
parent, spill, binding, allocator and OS costs; attribute shared text
proportionally.
These resource and scaling qualifications remain open shipping obligations;
functional interop completion does not establish them.

Explicit `{scheduler, N}` spawn placement, current-process binding through
`process_flag(scheduler, N)`, and normal online-set changes use the final
resident owner and its control-driven movement and completion protocols.
The scheduler scope describes [binding and transfer custody](../crates/dreamvm-sched.md#explicit-current-process-scheduler-binding)
and [online completion custody](../crates/dreamvm-sched.md#normal-scheduler-online-completion-custody).
The [authority contract](../design/runtime-authority-protocols.md#movement-and-supported-scheduler-changes)
retains the required bound/unbound semantics; remaining reproduced failures
belong in the scheduler [backlog](../process/backlog.md#correctness-and-parity-work).
These implemented contracts do not establish final resource or scaling
qualification. Optional load balancing follows measured need and is not a
substitute for fixing owner-local cost.

The [performance plan](otp-performance-gap-closure.md) defines comparisons.
The [continuation portfolio](runtime-architecture-continuation.md) contains
conditional extensions, not prerequisites which block useful interop work.

## How work stays lean

One active change answers one attributed cost or one missing consumer boundary.
For a perf spike, measure the smallest real consumer early and check its output.
Once the approach is worth keeping, clean it up and add the missing regression
coverage. Use affected tests for uncertain semantics or lifetime, not a broad
suite as a proxy for performance. Save recoverable checkpoints. Run integrated
gate and affected semantic/resource validation at
complete cutovers; run full release validation at final acceptance. Do not run
a full suite or redesign every evidence ledger for each reversible prototype.

Reuse existing fixtures, counters, scripts, and canonical owners. Add evidence
only when it resolves an uncertainty. A failed mechanism law is not a passing
performance qualification even if output probes succeed.

No stage needs an ADR for every helper or inline attribute. Record a changed
observable contract or cross-crate ownership rule in its owning design; use an
ADR when the architectural or unsafe decision needs a durable rationale.
Existing unsafe gates still apply. Existing decisions are revisable; records
must distinguish the current implementation from the new choice.

## Completion

- Linked application Rust functions and the intended Rustler profile have
  working module activation, callbacks, resources, and public workflows.
- Every supported native home performs same-pid MFA and fun apply, with one
  ordered mailbox and exclusive active continuation.
- Roots, cancellation, close, exceptions, signals, code lifetime, and tracing
  survive nested mixed-language execution and moving collection.
- Superseded helpers, forwarding queues, duplicate caches, and temporary
  authority shims are removed at their replaced boundaries.
- Every original performance obligation is measured and recovered without
  replacing inputs, weakening fairness, or averaging away a failed row.
- Mixed-language throughput and latency are measured; native-only processes
  keep lazy BEAM state and resource, density, and peak-memory bounds.
- Public documentation describes available behavior, and integrated semantic,
  safety, resource, and release checks pass.

An unmeasured row, a known mechanism failure, or an unactivated home stays
explicitly unfinished. The runtime is not shipped on a promise that another
structural arc will eventually make it fast or coherent.
