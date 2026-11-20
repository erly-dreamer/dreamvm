# Runtime delivery: Rust interop and performance

This plan tracks the remaining shared runtime delivery outcomes. Native Rust
interop and performance have equal shipping priority under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md).
The [performance plan](otp-performance-gap-closure.md) owns attributed costs
and historical recovery; implementation is active.

## Current contract

Async, Thread and Fiber homes apply an MFA or owned local/external fun under
the original pid through the resident mailbox and interpreter. Typed and raw
services serialize owned BEAM actions with their callback state and reply
capabilities. Process-aware native callbacks select an owned child and resume
one Rust continuation. Linked application functions and the intended Rustler
profile use exact-generation module activation and resource owners.
`Node::with_process` lends a real exclusive caller to an external borrowed body.

These implemented capabilities are specified in the
[process contract](../design/process/rust-beam-process-convergence.md),
[ProcessHome design](../design/process/process-home-mailbox.md),
[native-function guide](../guides/native-functions.md) and
[process-home reference](../reference/rust-sdk/process-homes.md).
They are not a queue to implement again. The old owning-value runtime and
superseded service value-forwarding route are removed.

Thread retains its OS thread and pool permit. Fiber retains its actual
coroutine and boot task under complete roots on the original scheduler thread;
its boot-bank storage cost remains open. Owned callbacks and external process
scopes retain their documented cancellation and terminal contracts. Proposed
API refinements and captured Rust funs belong to the
[first-class interop design](first-class-rust-beam-interop.md), not to the
available SDK surface.

## Active shared work

Continue removing attributed slot/call work, repeated ordinary heap
censuses and inactive per-process storage through the existing execution and
value owners. The full S3 gen_server transaction still needs its receiver fold
and native wake path. The typed monitored-request support is integrated. These
costs affect same-pid Rust calls and native fallback as well as ordinary BEAM
execution. The performance plan owns their priority and selection.

Typed decoding retains nested native values and failed sources through the
existing immutable owner. Native monitored requests use the resident
monitor-alias transaction and finite mailbox cleanup across the supported
homes and serialized service callbacks. Their contracts and public learning
path are integrated. Complete mixed-load, resource, scaling and performance
qualification remains part of acceptance; these implemented boundaries do not
need another decoding or request authority.

## Broader native execution

Make the performance plan's remaining S4 product consume the established
same-pid handoff: walkable frames, link cells, a per-VM helper table and useful
term-bearing execution across native calls and helpers. The
[statepoint design](../design/native/native-statepoint-kernel.md) owns roots,
effects, reductions and reconstruction; the
[native execution contract](../design/native/native-execution-contract.md)
owns VM-local text and exact-generation bindings.

Use a real BEAM gen_server transaction covering send, receive, wait,
allocation, forced moving collection, exception, yield, suspension, trace
takeover and an application Rust helper. Extend the same operation through
non-tail/tail calls and same-process reentry. Publish only state required at
real collecting, suspending, effect and takeover boundaries. Preserve one
parent, register bank and reentry protocol. AOT and JIT share the compiler and
statepoint contracts; the interpreter remains independent.

The bounded integer default and the default-off native gen_server callback
consumer already provide narrower execution evidence. The latter joins a
process-aware Rust helper and an owned BEAM child that receives and collects,
then restores one Rust continuation. These do not qualify broad generated
execution, default activation of that product or shipping acceptance.

## Mixed-language operation costs

Measure first and warm calls, payload conversion, receive synchronization,
Fragment/heap copying, cancellation, close and idle wake across the supported
homes. Include select-style cancellation and unresponsive external work.
Retain the existing process-terminal apply policy and the distinct monitored
service-request policy; do not invent a universal operation state machine to
hide their differences.

Use complete application operations to choose physical changes. Remove
repeated work within the current safe heap, Fragment and resident owners
first. An alternative layout, backing, queue or poll policy needs measured
benefit and complete semantic/resource consumers, not an inactive precursor.
Keep inert values, explicit storage, complete typed roots, one mailbox,
exclusive execution, exact generation lifetime and bounded observations.
No process retains a maximum BEAM frame merely because it is native.

## Resource and scheduler qualification

At integrated acceptance, retain representative 10K and 100K Rust-only and
mixed populations and measure density slopes and post-peak shrink. Cover idle,
receiving, queued, linked, monitored and supervised states where ownership
differs, without requiring a full Cartesian matrix. Exercise Thread homes at
their admitted pool bound rather than creating 100K OS threads.

Separate resident, directory/arrival, queue, heap, Fragment, attachment,
parent, spill, binding, allocator and OS costs; attribute shared text
proportionally. Qualify retained owners, escaped subterms, peak/simultaneous
space, cancellation and final-owner reclamation. Existing bounded density
experiments do not establish this integrated qualification.

Explicit spawn placement, current-process scheduler binding and normal online
set changes already use the resident movement and completion owners. Their
contracts live in the [actor scope](../crates/dreamvm-core-actor.md) and
[authority design](../design/runtime-authority-protocols.md#movement-and-supported-scheduler-changes).
Qualify throughput, scaling, fairness, latency tails and these supported
operations together. Optional balancing and NUMA policy follow measured need;
they do not replace owner-local cost removal.

## Integrated release acceptance

Run the complete historical basket and mixed-language release operation on
one candidate. Account separately for startup, CPU, latency tails, throughput,
compiler work, text/metadata size and retained memory. Preserve every original
input and metric under the performance plan; local gains cannot substitute for
an unmeasured or unrecovered row.

The candidate must preserve supported same-pid MFA/fun calls, nested Rust/BEAM
execution, resource and generation lifetime, mailbox order, cancellation,
close, exceptions, signals and tracing across collection. Qualify linked
application callbacks and the Rustler profile beside interpreted apply.
Current public documentation, integrated semantic/resource checks and required
release validation must pass. Functional endpoint completion alone does not
establish this evidence.

## Working boundary

Choose one missing consumer or attributed cost, reuse existing fixtures and
tools, and save coherent checkpoints. Use focused checks while iterating,
integrated gate and workspace tests at production cutovers, and serialized
preflight at final acceptance as specified by the [working loop](../process/loop.md).
Delete replaced owners and losing experiments. Conditional physical engines,
heap/mailbox policies and deployment work remain in the
[continuation portfolio](runtime-architecture-continuation.md) until a concrete
consumer or measured cost selects one.
