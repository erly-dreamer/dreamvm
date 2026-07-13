# Open questions

This page holds Rust interoperability decisions that need evidence before one
answer is clearly better than another. It is not a backlog. Confirmed defects
and planned work belong in the [issue register](known-issues.md) and
[project backlog](../process/backlog.md).

Delete a question when the design is settled. Git keeps the discussion that
led there.

## Messaging and codecs

### Should native receive support structural matching?

The current receive APIs cover ordinary typed delivery, reference matching,
and stashing. A more general matcher could avoid repeated decode-and-stash
loops, but arbitrary Rust predicates in a mailbox scan would make scheduler
fairness and reduction accounting unknowable.

Only add this if common protocols remain awkward after the checked examples
exercise the existing idioms. The acceptable shape is a bounded, compiled term
pattern with no user callback in the inbox scan.

### Should `#[term(untagged)]` reject overlapping variants?

Untagged enum decoding uses first-match order. Rejecting provably overlapping
variants would catch mistakes, but a shallow lint may reject intentional forms
or miss overlap hidden inside nested codecs.

Settle this with a derive-level overlap model and UI tests covering tuples,
maps, lists, and nested user types. If the model cannot explain its decision in
one useful diagnostic, keep declaration order explicit instead.

### Do multi-step protocols need a session-typed layer?

`Request`, `Delivery`, typed replies, and service state machines cover the
current examples. A typestate conversation API would add a second protocol
vocabulary and substantial generic surface.

Revisit only if several real multi-step protocols cannot be made clear with the
existing request and process-state tools. The evidence must identify errors the
new type state prevents, not merely show that the abstraction can be built.

## Imports and code changes

### Should one `#[import]` declaration generate every calling context?

Today fiber imports are the primary generated path. Async, blocking-thread, and
host-side callers may benefit from wrappers generated from the same MFA and
codec declaration. The gain is one source of truth; the risk is a macro that
quietly grows a large, surprising API.

Use the example portfolio to compare repeated hand-written wrappers with a
small explicit generation option. Keep context names visible at call sites.

### Should release builds make strict import validation the default?

Strict validation catches stale wrappers before serving traffic. Warning mode
matches normal BEAM rolling-upgrade behavior and permits temporarily mixed code
versions. Changing the default therefore trades earlier failure for a narrower
upgrade window.

The decision needs rolling-upgrade acceptance that covers both compatible and
incompatible changes. Do not infer it from a single decode failure.

## Fibers

### Can stack overflow become a fiber exit instead of a VM abort?

Guard-page overflow currently aborts the process. Recovering it would require
owned signal handling around a stackful coroutine, careful interaction with
the VM's other signal users, and unsafe code. The default stack reservation and
per-process `stack_size` setting reduce the risk but do not change the failure
domain.

Promoting fibers from experimental should include a decision here. Any recovery
mechanism needs a standalone adversarial test for nested signals, panicking
destructors, and concurrent fibers before it can become a default.

### What should the default fiber stack reservation be?

Reserved address space is cheap; resident memory follows touched depth. The
exact default still affects address-space pressure and recursion headroom.
Choose it from measured service examples on supported architectures, while
keeping `stack_size` available for unusual workloads.

## Observability and resources

### Is per-process native memory worth allocator instrumentation?

Resource counts and crash reports expose what DREAM can attribute today.
Accurate native byte counts require an allocator or explicit accounting at
allocation sites, both of which add runtime and maintenance cost.

Choose an approach only after defining which allocations belong to a process,
which remain shared with the VM, and how ownership moves between processes.
Numbers without those attribution rules would be precise-looking fiction.

### Is a process-exit observer distinct from tracing?

Monitors observe selected processes and tracing can observe a wider runtime
surface. A dedicated exit stream could make fleet-wide native failure metrics
cheap, but it may duplicate tracing and introduce another hot-path fan-out.

Measure the native tracing path after receive events are complete. Add a new
observer only if tracing cannot provide bounded, loss-aware aggregation.

## Larger seams

### What does a deterministic clock have to control?

A scheduler-local clock alone would not make the VM deterministic. Timers,
scheduler parking, Tokio time, network deadlines, and time verbs must share one
model. The simulation work should design that boundary once rather than grow a
test-only clock that leaves half the runtime on wall time.

### Should active sockets deliver through process mailboxes?

Credit-based socket delivery could make protocol servers read data and control
messages through one receive loop. Tokio streams remain a better fit for raw
throughput and existing async libraries.

Add a mailbox form only after a fiber or service example demonstrates a clear
control-flow win and measures the extra process hop. Preserve explicit credit
and backpressure in the API.

### How should development-time native reload work?

Production native code remains statically linked. A future inner-loop loader
must never unload an old generation while values or function pointers from it
remain live. Resource identities need generation tags, and compiler/runtime
fingerprints must fail closed on mismatch.

This belongs with the development-overlay work, not the production bundle
format. A proposal must include stale-resource behavior and an end-to-end edit,
reload, and rollback example.

### When is a WASM guest process useful?

WASM may provide a stronger plugin boundary, bounded memory, and interruption,
but it adds another process home, component-model conversions, and a large
runtime dependency. The security and lifecycle contract matters more than the
ability to execute a module.

Revisit during the post-v0.8 sandbox/plugin work with measured marshal costs,
output and compile budgets, crash-loop policy, and a capability model. Do not
shape today's native registration API around a hypothetical engine beyond
keeping registration metadata data-driven.
