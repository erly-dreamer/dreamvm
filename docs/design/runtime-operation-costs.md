# Runtime operation costs and ownership boundaries

Status: Current ownership boundaries, aligned with the
[performance plan](../plans/otp-performance-gap-closure.md).
Physical replacements remain unselected until measured through real consumers.

## Target

DREAM should perform work proportional to the operation and the values it
actually touches. Ordinary reads, calls, fitting construction, and local
messages should not repeatedly prepare a general moving or suspending
transaction. The same ownership contracts must support pure BEAM execution
and one process alternating between Rust and BEAM.

The [C1/C3 lessons](../perf/c1-c3-recovery-lessons.md) supply the evidence behind
this direction. This document selects operation boundaries, not a new heap,
collector, public API, or machine ABI.

## Three operation boundaries

| Boundary | Required authority | Expected common work |
| --- | --- | --- |
| Bounded read or synchronous leaf | A valid lexical owner and original execution context | Open needed storage once, touch selected values, return directly |
| Fitting construction or bounded effect | The original mutable owner, exact destinations, and effect phase | Reserve first, commit once, continue without a general ownership transfer |
| Growth, collection, suspension, reentry, or takeover | Complete typed roots, continuation, generations, and terminal | End borrows, publish exact state, perform the transition, resume under fresh authority |

These are semantic capabilities, not synonyms for stateless BIF, native code,
or a particular term family. A stateless operation may traverse an unbounded
graph or allocate. A synchronous effect may be bounded but still needs one
commit and no replay.

## Scope qualification and dynamic observations

Reuse immutable source and code-layout qualification while the scope which
establishes it remains valid. Selected child words still need exact bounds,
shape, descriptor generation, and source provenance before projection.
VM liveness, interrupts, tracing, and external callable-generation changes
are dynamic observations; a borrowed reader does not freeze them. A physical
heap loan also does not freeze mutable VM wire identity. Retain the original
purpose-specific snapshot when sharing a physical source.

No scope extends across mutation which invalidates its views, moving
collection, execution handoff, suspension, or resident transfer. Reacquire
from canonical roots afterward. A bounded traversal retains semantic progress
across collection; rooting its source does not prove forward progress if each
turn restarts the same prefix. Avoid reconstructing stable operation state
per field, per list cell, or per loop iteration.

The selected current-process cut places the original exclusive Process borrow
in the operation facade. Named Store effects receive explicit reborrows while
their callbacks retain only Store and lease metadata. This avoids adding a
runtime Process loan layer to preserve implicit callback access. The typed heap
lender remains for genuinely shared term readers and effects.

Binding checks PID, VM/key and the original physical body association once.
A private address captured at the actual split supplies only a safe equality
assertion, never a dereference, registry or new routing identity. The real
owner remains live and callbacks preserve Process.pid; VM wire publication,
tracing, arrivals and code observations keep their existing dynamic rules.

## Construction and collection

Measure direct words, cold slots, typed record bytes, and supported shapes
separately. A capacity miss must name which resource is exhausted. Do not grow
one component repeatedly while copying unrelated components unnecessarily.

Investigate these choices in order, changing only what the finding requires:

1. remove redundant planning, validation, copying, and wrapper construction;
2. use the existing fitting writer and amortize its actual capacity misses;
3. preserve old storage when a minor collection can do so safely;
4. compare independently growable storage only if the preceding work leaves
   a material measured coupling cost; and
5. evaluate immutable mailbox backing or integration when message copying
   dominates a real consumer.

This order limits churn; it is not an exhaustive disproof gate. A small
alternative which directly removes a measured coupling can be compared before
polishing every existing path. Do not turn preference for reuse into another
long sequence of special-case fixes.

All variants keep exact starts, complete roots, typed external leases,
source-preserving refusal, once-only retirement, and truthful peak accounting.
An in-place commit needs all fallible work and rollback decisions completed
before mutation. A split owner needs its own provenance and movement proof.
None may make process graphs globally discoverable through a pointer registry.

## Calls and generated execution

The runtime should maintain one canonical register and continuation authority.
Native code should keep useful admitted work native, with exact state at actual
runtime boundaries. Avoid repeated ABI reconstruction and unconditional
refusal snapshots when a descriptor and effect proof can establish a smaller
obligation. Do not remove reconstruction data merely because a benchmark
returns normally.

Borrow existing binding and resource authority within one activation. Retain
owned leases when a continuation actually escapes. Exact current versus old call semantics, code reload, tracing, reductions, and
required polls remain governed by [ADR 0042](../decisions/0042-native-execution-products-and-generation-bindings.md)
and the [native execution contract](native/native-execution-contract.md) for both
AOT and JIT.

### Adaptive synchronous BIF reduction accounting and slice overruns

Synchronous `CoreBifRegistry` leaves calibrate `(base_cost, per_kb_cost)`
online on `RealDriver` rather than carrying hand-authored static `cost = ...`
macro expressions:

- **Cache-line-clean two-tier sampling.** Each registered slot stores packed
  `(base_cost: u16, per_kb_cost: u16)` and `warmup_stage: u8` (`0..=8`) on an
  isolated `64 B` cache line. Exponential fast-start (`1..=256`) calibrates
  cold BIFs in at most eight writes; thereafter scheduler-private `bif_sample_tick`
  samples `1-in-4096` calls using `ThreadCPUTime` on Unix (monotonic `Instant`
  off Unix) and updates `packed_cost` only when EWMA shifts by `> 12.5%`.
- **Shallow `O(1)` byte-weight and explicit work charges.** Argument headers
  supply an `O(1)` byte-weight `W` without deep heap traversal, partitioned at
  `512 B` with unclamped `raw_reds = elapsed_ns / 150` slope fitting and
  2-sample `> 4x` jump confirmation. Output-amplifying or internal-loop leaves
  accumulate deterministic `extra_reds` directly on stack/register `BifCtx`
  (`charge_bytes`, `charge_items`, `charge_work`) with no TLS round-trip.
- **Deterministic simulation and `SliceOverrun` bounds.** `SimDriver` never
  reads host clocks or calibrated atomics, charging `1 + extra_reds` per call.
  On `RealDriver`, turns exceeding `2 ms` force an immediate yield
  (`reds = 0`), reset `warmup_stage` when unbilled budget remained, record
  `FlightKind::SliceOverrun`, deliver armed `long_schedule` system-monitor
  events, and clamp `SandboxedIsolate` fuel to
  `max(spent_reds, turn_elapsed_ns / 150)`.

## Mailbox and Rust execution

There is one arrival order and one unread-message accounting authority across
execution modes. A transport notification is not a second mailbox. A committed
owned delivery is a result, not an unread message to hide from introspection.

The current heap-only mailbox is a valid implementation control. Retaining
canonical immutable Fragment backing until a consumer needs a heap value is
an open alternative. Compare copying, retention, scalar-message cost, trace
work, mode-transition cost, and density. Do not prefetch unread messages into
an external Rust queue to improve a receive benchmark.

Async and thread homes require cross-home synchronization. Prefer reuse of
one endpoint and amortized service work over per-message task construction,
allocation, acknowledgement, or generic host dispatch. A direct receive
capability is admissible only if it still fences causally prior signals,
close, trace, and source ownership. It cannot borrow mutable resident state.

### Selected send copy accounting

Selected sends settle a semantic copy debit separately from physical detach
progress, the instruction/base charge and virtual SEND cost. Bounded physical
copying does not itself define OTP reductions.

For ordinary local pid/name delivery, pinned OTP 29.0.5
`erl_message.c::erts_send_message` uses occurrence-expanded
`size_object_litopt(payload)` words and charges
`msize > 64 ? min(msize / 64, 4000) : 0`. Qualified literals contribute no
copied payload words. Untraced on-heap self-send needs no payload copy.
The separate sequence token does not enter this ordinary payload fee.

Alias/priority alternate handling in
`erl_proc_sig_queue.c::erts_proc_sig_send_altact_msg` uses the actual accepted envelope,
alias, token and fragment extent. Its copy extent includes three envelope
words, payload literal-optimized size, any alias/token cells and their copied
sizes, plus the two extra words for an actual fragment when on-heap delivery
was requested. Preserve each committing branch, including dead-target lookup
before copy versus an inactive alias discarded after copying.

The current send path (`send_local_message` and `altact_copy_reductions` in
`dreamvm-core-exec`'s `cluster.rs`) counts the payload with
`dreamvm_core_heap::term_size::otp_term_words` in its `Copied` mode, capped where
the charge stops growing, and skips the count for a frozen payload of at most
four words. An untraced on-heap self-send keeps the original term on the
sender's heap (`MailboxQueue::hold_self_send`) until the send is handled, so
`erts_debug:same/2` holds across it; one still pending when the turn ends is
copied then. The fragment slots are known only for the sender's own queue; a
send to another process's on-heap queue is priced as landing on its heap.
`process_info(self(), _)` first handles pending self signals and pays
`pi_maybe_flush_signals`' `cnt / 4 + 1`, counting 2 for each alias message or
exit signal; priority-insertion extras are not modeled.

The original selected send retains the semantic receipt through acceptance and
settles it once before virtual SEND. Bounded preparation reacquires literal
claims at publication and rebuilds and reprices when eligibility changes.
Refusal preserves the original phase, and accepted copies retain their
obligation after target close. Deduplicated physical storage and guessed
placement do not define the fee; receiver incorporation and GC remain separate.

## Design decisions must reach consumers

Every material interface or layout change names an existing consumer and the
mixed-language operation it will support. Measure complete CPU or latency,
instruction work where relevant, scaling, and the memory it retains. A density
win cannot stand in for a call-speed result; fewer instructions cannot stand
in for a contention result.

Keep the implementation with comparable behavior and performance that is
easier to read. Small improvements are valid. A neutral ownership prerequisite
can be useful with a concrete next consumer. Neither justifies indefinite
accumulation of inactive products or a universal hot-path tax.
