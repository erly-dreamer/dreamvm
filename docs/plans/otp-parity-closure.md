# Remaining OTP parity work

Status: complete (all `ADDRESS` and `VERIFY` rows in [`otp-parity-gaps.md`](../reference/otp-parity-gaps.md) are closed; remaining optional or externally constrained items are tracked under `FEATURE-FLAG`, `DEFERRED`, and `OUT-OF-DOMAIN`).

This plan prioritizes observable behavior gaps against the pinned toolchain.
The [parity register](../reference/otp-parity-gaps.md) owns the exact deviations,
classifications, source findings, and controls. The
[compatibility matrix](../reference/beam-compat-matrix.md) owns support coverage;
crate scopes own implementation boundaries. Read the current row and source
before using a stated cause as the basis for a fix.

Pinned-OTP success that DREAM fails is a bug regardless of whether a user has
asked for it. Consumer and measurement triggers may order physical performance
choices; they do not defer observable behavior indefinitely.

## Priority and completion

Fix silent wrong results, unbounded resources, and scheduler/lifecycle failures
before equally sized loudly missing features. Follow a concrete affected
consumer where it resolves several gaps together. Do not require a new
architecture program before taking an isolated parity fix.

A gap closes with a real pinned-OTP differential or an appropriate upstream
case exercising the contract. Setter success alone is insufficient: observe
readback and effects. Complete the selected runtime composition and update
public limitations and the register in the same change.

The release result has no unresolved ADDRESS or VERIFY claim in its supported
surface. Any externally blocked or optional work retains its exact reason,
owner, and honest user-facing boundary. An old green preflight or empty VERIFY
section is not a claim about the current candidate.

## Main groups of unfinished behavior

These groups route work; the register is the live inventory. Do not copy its
rows into another set of status checkboxes.

### Process, mailbox, and resource lifecycle

Reduce receive-timeout behavior across explicit suspension, signal/wake seams,
cross-scheduler group-leader updates, link/unlink ordering, native-entry stack
presentation, and priority-message reporting. Include busy-port status,
suspended send retry/trace semantics, owner death after unlink, and port
link/exit behavior where the register names them.

The [process contract](../design/process/rust-beam-process-convergence.md) consumes the same process
and mailbox semantics. A faster home/receive implementation must preserve
accepted arrival order, timeout and cancellation, trace boundaries, and exact
resource lifetime. Use existing ingress, process storage, and root machinery;
new ownership vocabulary alone does not close these observable gaps.

### Reductions, fairness, and tracing

Bound nonyielding parse/lower, map, iolist, and fused native work. Preserve each
authoritative descriptor/body/continuation debit and prove co-scheduled
progress. A yielding BIF must also report the correct suspended MFA where OTP
exposes it; yielding and trace presentation are separate observations.

Qualify selected native call tracing and profiling, return/return-to behavior,
allocation quantities, send/receive match-spec filtering, reload and refused
on-load breakpoint handling, and process-exit trace edges. Avoid adding a trace
event for work the runtime never actually attempted. Traced tail return
continuations across trapping and yielding BIFs (`resume_via_sentinel_return`
with `direct_tail_return_pending`) and all nine `Mix.Tasks.Profile.Fprof`
modes are differential-qualified in `dream_elixir_mix_fprof_diff`.

Use the [performance plan](otp-performance-gap-closure.md) for throughput and
attribution, while retaining the exact semantic charge. CPU improvement does
not make a wrong process reduction counter or fairness policy acceptable.

### Terms, codecs, compilation, and loading

Close generation-aware wire-fun resolution, sparse match-spec variable and
numeric edges, regex export/import interoperability and run-time options,
random generation/plugin behavior, binary wrapper qualification, and literal
sharing/pooling where still open. Loaded code must validate required chunks
and preserve current/old generation semantics.

The crossed compile/run cells in
[conformance coverage](conformance-corpus-breadth.md#cover-both-compilation-and-execution)
are essential: a DREAM-built regex literal which only DREAM can import fails
the drop-in contract despite passing a same-engine run.

### I/O, sockets, distribution, and boot

Reduce I/O request/error/encoding failures, peer-node process registration,
custom user startup, and distribution-assisted teardown. Distinguish slow
compiler or I/O execution from a liveness failure using a focused running
probe; a timeout or drained-queue message does not establish the cause.

Modern socket options, native-option entry points, concurrent passive receive,
and multihoming need exact accepted/rejected behavior and observable effects.
Live SCTP address layouts and `connectx_init` retain their OS/library blockers.
Do not encode a guessed sockaddr layout that a kernel accepts incorrectly.

Resolve distributed spawn seq-trace serial/event arithmetic, tick intensity
and node-state reporting, and peer/slave cookie propagation. Healed-partition
application behavior needs a harness that can sever a link without the seed
dialer immediately restoring it.

Keep archive/path, common-module startup, and linked-driver gaps explicit in
the register. A deliberately absent C-driver protocol must not be advertised
as implemented merely because its Erlang wrapper loads.

## Debugger and frame introspection

Live X-register snapshots and interleaved stack views remain unfinished.
The former register-storage and call-convention tournaments are no longer
blanket blockers. Start from current interpreter state and extend logical
frame/root reconstruction with each activated native product.

A suspend point retains live X registers and their actual extent. Stack views
include the correct interpreted/native frames, source positions, exception
state, and generation. The
[statepoint contract](../design/native/native-statepoint-kernel.md) supplies
logical reconstruction; an optional physical spill or bank optimization cannot
change the exposed meaning.

Late debugger enablement and per-module load-time instrumentation snapshots
remain a separate gap. `{unsupported, Module}` cannot be fabricated without
the load-time flag contract that decides it.

## Optional and externally blocked surfaces

Keep FEATURE-FLAG and OUT-OF-DOMAIN boundaries visible in public docs. wx
remains an optional design requiring its native exception and `wxe` command/
event protocol; it does not precede ordinary runtime parity. A Rust widget
binding alone does not implement that protocol.

Erly-owned behavior is fixed at its owner without duplicating canonical
identity or wire logic in DREAM. Recheck historical erly findings against
current code and evidence; fixed truncation, information-key, or spawn-reply
work is not another active implementation package.

## Validation

Use the affected fixture, case, or live-peer differential while iterating.
Existing upstream suites provide option/key coverage where they exercise it;
thin suites still need targeted controls. Readback, error shape, ordering,
preemption, and resource release matter beyond exported-name presence.

Broader conformance campaigns establish breadth after local behavior is
understood. Run integrated and full release checks at the boundaries in the
[working loop](../process/loop.md). Worktrees, agent slots, ordinary checkpoint
commits, and repeated broad sweeps are not additional requirements imposed by
this plan.
