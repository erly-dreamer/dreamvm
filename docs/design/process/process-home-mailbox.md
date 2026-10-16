# ProcessHome receive and the shared mailbox

Status: Selected by the
[Rust interop plan](../../plans/rust-beam-process-convergence.md).
The owner-mediated receive endpoint is active for native process homes and
serialized services. Physical alternatives need their own consumer evidence.

This document incorporates the useful one-mailbox design from the external
ProcessHome draft. Current ArrivalIngress, bounded native detachment, and the
same-pid apply consumer replace its obsolete producer and sequencing
assumptions. Implementation history remains in source history.

## Outcome

Async, thread, fiber, and hosted Rust execution observe one logical process
mailbox with BEAM. Every unread message stays visible to standard process-info,
pending limits, close, tracing, and later execution modes. Native receive
consumes one message through an exact transaction and produces an owned result.
Notification does not own mail.

The resident Inbox and ArrivalIngress own unread mail. Native homes and
serialized services use that resident authority across receive and same-pid
apply. Existing TaskBridge and hosted-service completion transport must be
classified by its actual role before removal: an independently owned committed
result is not another unread mailbox. Generic OffHeapTerm is not a prerequisite
for changing that transport.

## Authorities

- The process owns identity, lifecycle, ordered unread mail, receive state,
  sequence state, limits, and accounting.
- One exclusive process context serializes user receive and same-pid apply.
  An inactive or parked body cannot initiate a competing receive.
- An endpoint owns one receive intent, wait notification, and independent
  completion. It does not own mutable resident state, execution words, code
  generation, or another mailbox.
- Prepared heap work belongs to a concrete rooted process holder. Detached
  partial output has its own canonical owner. Every yield names both.
- Notification and cloneable effect transport carry prompts, never unique
  take authority. Duplicate and stale prompts cannot consume a message.

RunLease and exact resident service are the starting mutation authority.
An alternative delivery capability needs equally exact ownership and signal
fencing; it cannot hand raw heap or Store access to an external thread.

## Common operation and cold cases

A small untraced receive should inspect the eligible message, establish an
owned result, commit the take, and return after its source borrows end. Reuse
an endpoint and existing context. Avoid allocating a task, making a generic
host operation, cloning a payload, or exchanging an acknowledgement solely
because one small message is consumed.

Large detachment, sequence tracing, capacity refusal, suspension, cancellation,
and close are real slow cases. Their state is lazy and purpose-specific. Keep
source preparation local to the owner and share only the minimal request and
terminal information required by the client. The shared endpoint need not
mirror every preparation phase as another synchronized typestate.

Current ResidentNativeMailboxDetachSession already retains an exact candidate,
a bounded owned-cohort detach session, and token state; it exposes roots for
collection. Reuse or extend that operation before adding a sibling cursor,
root-inventory category, or parallel source retirement protocol. Terminal
arbitration must occur before its irreversible removal tail.

## Arrival, empty, and wait

An exact empty answer requires reconciling the causally prior accepted signal
and message prefix. Use current ArrivalIngress owner claims, fold, and wake
rules. A channel length, pending counter, or readiness bit cannot establish
empty. Local same-owner delivery need not allocate cross-owner staging.

Fence the final empty check and waiter publication against lost arrivals.
The request identifies the exact process, attachment, and nonwrapping request
generation. Later message, signal, deadline, cancellation, and close wake the
same purpose. An idle home requires no global polling loop.

Service work is bounded under sustained BEAM activity as well as at idle.
A deep-message preparation cannot block the whole scheduler or repeatedly
restart when unrelated mail arrives. Fatal signals and required control work
remain serviceable. Reuse existing publication identity and candidate rules
before adding new serials or a broad ingress barrier.

## Source preparation and commit

Before removal, establish the owned payload, any live sequence label, trace
roles, result capacity, and receiver state needed by the commit. The source
entry stays rooted and unchanged while fallible work proceeds. Capacity changes
end invalidated views; fresh progress revalidates candidate and roots.

Persisted resident words belong to RootInventory. Detached partial roles remain
independently owned and counted. Source refusal retires partial output while
preserving the unread entry, ordering, token, counts, and receive state.

Commit has one linearization point against cancel and close. It removes the
exact source once, updates token and receive state, charges actual work, and
moves the result to an independent owner. No user code or fallible source work
runs after the irreversible mutation. Decode failure does not reconstruct a
committed message.

User Decode and Rust body code run after all source heap and resident borrows
end. A result can remain alive after the resident closes because its backing
is independently owned. It does not grant continued process execution.

## Cancellation and public API

Async receive commits under the resident owner before delivering an owned
completion. Cancel and commit arbitrate under the endpoint lock. Dropping before
commit preserves unread mail and cancels resident detachment on the next owner
turn. Dropping after commit discards the independently owned delivery; this can
happen when another `select!` branch wins while receive still appears pending.
Trace settlement remains mandatory and completes before user delivery.

This deliberately replaces the former Tokio channel cancellation contract.
Preserving poll-time acceptance would require retaining a prepared candidate
across threads, then coupling acceptance with deferred source retirement and
introspection. Owner commit keeps one resident mailbox authority and a small
intent/result endpoint. Applications that require every selected message to be
handled should use mailbox control messages rather than race receive against
unrelated work. Async exact inspection is `probe().await`, since a synchronous
`try_recv` cannot reconcile arrival and signal state off the resident owner.

Exact empty, timeout, close, and preparation refusal are distinct. Do not map
allocation or stale-authority failure to Empty or Timeout. Current endpoints
preserve these distinctions:

- recv waits for an eligible message or a defined terminal;
- recv_timeout uses one runtime-owned deadline and arbitration;
- a truly immediate try_recv cannot wait for a scheduler answer; and
- if exact inspection needs an owner turn, expose an awaited probe rather
  than calling a blocking operation nonblocking.

The client may issue only one active receive. Request reuse waits for required
owner cleanup, but must not require a separate allocation or round trip when
that cleanup is already complete. No new request may overwrite retained source
state from a canceled prior generation.

## Deadline and selection

The runtime owns the deadline, not a separate local timer racing a mailbox
owner. A zero deadline is an exact probe. At the defined owner cutoff, eligible
accepted mail is considered before selecting timeout. Record whether claiming
an existing candidate settles the deadline while bounded preparation continues.
That choice must be tested and documented, including late delivery of a large
payload; it is not a hard real-time promise.

Late timeout, cancel, notification, and result messages are inert against a
new request or reused pid. Notification is a hint; the completion owner decides
whether a result exists and may be taken once.

## Close and body lifetime

Close cancels uncommitted preparation, settles required trace work, publishes
a closed or process-terminal outcome, and wakes blocked clients. The process
lifecycle and resident cleanup cannot wait indefinitely for arbitrary Rust
code to poll a close acknowledgement. Give the shared terminal an independent
lifetime and revoke process authority at close.

Thread-affine attachments and permits retire according to actual thread
lifetime. A blocked FFI body may outlive BEAM-visible process death; it cannot
resume a child or regain process effects. Do not free thread-owned state early,
and do not retain the whole resident solely to keep a notification alive.

All partial owners, outcomes, trace packages, and endpoint halves have one
terminal and contained destruction. VM shutdown uses the same ownership rules.

## Receive tracing and priority

Priority messages precede ordinary messages; FIFO holds within each lane.
Causally prior relationship signals fold before selection. Trapped exits and
DOWN preserve their correct arrival and priority. Fatal exit follows the
existing direct-kill ordering law.

Preserve, reset, and live sequence-token installation remain distinct. Required
receive tracing settles before delivery lets user code run. Capture the event's
tracer generation and timestamp at its defined semantic point once; retries
cannot resample or retarget a replacement tracer. An absent or dead captured
tracer is an explicit settlement, not a reason to spin.

Ordinary untraced receive needs none of this cold event machinery. A traced
output and its event may share canonical immutable backing with separately
owned roles; do not duplicate the graph merely to create a wrapper.

## Mode switches and selective receive

Rust accept-all receive and BEAM selective receive share arrival order and
unread entries. A mode transition must preserve unconsumed prefixes and
correctly finish or retain the previous continuation's receive state. Rust
cannot silently start from a BEAM save position and skip earlier mail.

The external draft's rejection of every non-head BEAM cursor is not the final
mode-switch design. Use existing independent native scan/candidate operations
where they preserve bytecode state. An actually active competing receive is a
mode conflict; a legal completed child cannot leave its Rust parent permanently
unable to receive.

## Physical questions to answer before expanding the implementation

Answer these through the first complete consumer as needed. They are design
questions, not a requirement to build and certify every alternative.

Compare the current owner-mediated path with the smallest plausible alternative:

- reusable request/reply versus an exact bounded delivery capability;
- heap-only ingress and detach versus retained canonical Fragment backing;
- ordinary scalar, compound, and traced payloads;
- backlog receive, idle wake, zero timeout, cancellation, and close;
- first receive and warm receives, including endpoint and cold-state bytes; and
- the same-pid child receiving from the queue and returning to Rust.

Measure copies, synchronization, wakes, useful throughput, latency tails,
retention, and native-only density. Keep pure-BEAM message controls. Neither
scheduler ownership nor a shared mailbox mutex is prescribed as a universal
fast path before this comparison. Any alternative must close the same logical
contracts without a second unread queue.

## Integration and deletion

Supported native homes and serialized services use the shared mailbox
contract. Remove forwarding or pending-message accounting only when its actual
consumer has been replaced. TaskBridge and PendingMessageTracker still have
runtime consumers; their names alone do not establish duplicate unread state.

Use current ingress, candidates, bounded detach, roots, trace and lifecycle
fixtures. Focus new validation on lost wake, commit/cancel/close order, tracing,
mode transitions, and unresponsive body cleanup. Broader qualification belongs
at integrated acceptance. The public process-home reference describes the
active receive, timeout, probe and cancellation APIs. A proposed physical
replacement must preserve those contracts and qualify its own costs.
