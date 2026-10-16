# 0029: The v0.8 Rust<->BEAM interop architecture

Status: Accepted (ordinary import endpoint amended by ADR 0045)
Date: 2026-07-11

Amended by: ADR 0045 (Rust and BEAM execution share one process).

Relates to: ADR 0025 (Rust-native NIF boundary: the parent decision),
ADR 0004 (identity types), ADR 0012 (Rust-AC sunset / erly cores), ADR
0028 (term-build ownership). Design home: `docs/rust-interop/` (17
docs, self-contained). Substrate authority:
`docs/design/native/native-boundary-substrate.md`.

## Context

v0.7 shipped the native-call boundary (ADR 0025): one outcome
protocol, the trap seam, panic isolation, resources. v0.8 builds the
ergonomic interop layer over it, scoped as a keystone capability. The
full design was produced by a re-derivation program (2026-07-11):
code-grounded verification, five adversarial review lanes, an
empirical corosensei spike, two uncontaminated fresh-eyes reviews, an
OTP-29-source module sweep, and a prototype-archive mining pass. This
ADR ratifies the load-bearing architectural decisions so they are
citable independently of the design prose.

## Decision

1. **The design law.** BEAM protocols on the wire, Rust types on the
   Rust side, abstraction at compile time. An Elixir `GenServer.call`
   cannot tell the target is Rust. Extensions are additive; pure-BEAM
   code observes BEAM semantics unchanged.
2. **Four process homes + one specialist, one substrate.** Native
   processes run erly-hosted (the DEFAULT service home: the erly
   behaviour cores on `DreamSubstrateTx`; no second gen_server
   implementation), as fibers (VM-owned stacks, blocking-looking
   Rust), as async tasks, or as OS threads (bounded pool, hard
   ceiling); the in-scheduler `NativeProcess` stays the
   latency-coupled specialist. Every one is a real pid. BIFs remain
   call-entry shapes, not processes. THE TWO-HOME RULE: service-shaped
   Rust defaults to the erly-hosted home; the specialist exists only
   for VM-internal shapes.
3. **Execution contexts (amended 2026-07-13).** Author-facing `Env` is the
   non-suspending BIF context. It does not expose a future-shaped suspension
   pole. Blocking-looking suspend-and-resume code runs as a `Fiber`, whose
   handle provides receive, call, sleep, and related effects across explicit
   park points. `AwaitMailbox` remains internal to the in-scheduler specialist.
   It may finish one call through a single-use continuation, but it is not a
   resumable Rust stack or an author-facing suspension context. The internal
   outcome protocol (`NativeOutcome`) is interpreter-internal.
4. **The borrow law.** Borrow lifetime equals backing lifetime.
   `TermRef<'a>` is the borrowed public view; `OwnedTerm` is detached and
   `Send`. A BIF cannot carry a slot borrow beyond its return, and dirty work
   accepts owned arguments. Fiber parks carry detached values: received
   messages are owned by `Delivery`, so a fiber may retain them across later
   parks without retaining a collectable process-heap reference. The fiber
   tier sets OTP's `message_queue_data = off_heap` at spawn as part of that
   contract.
5. **Messaging.** The mailbox stays untyped; typing happens exactly
   once at receive (`Delivery<T>`, OTP envelopes unwrapped once, the
   open-world `Foreign` arm mandatory). Native selective receive is
   ref-shaped (`recv_refs`; the structural-matcher names stay
   reserved). The reply capability (`From`) is data. Kernel events
   (signals, node topology, pg membership) are opt-in members of the
   same receive loop. seq_trace tokens propagate through native sends
   ambiently.
6. **Imports (amended by ADR 0045).** Production currently uses `eval`
   through a crash-isolated ephemeral helper as the plain typed-import and
   off-VM `Node` path. `#[import(inline)]` remains the current opt-in
   non-suspending BIF rung shipping with its catchable fault (R6), and served
   processes cover real stateful process calls. ADR 0045 replaces the endpoint
   for ordinary MFA and fun invocation from a live native process: execution
   stays on that process's pid, mailbox, lifecycle, resident, and exclusive
   execution authority. Explicit isolated eval retains the helper operation;
   pooled or persistent companion helpers cannot implement same-process
   semantics. Validation remains boot plus reload-time re-check, and runtime
   failure retains BEAM-parity `undef`.
7. **Lifecycle.** The proc_lib init handshake is mandatory across
   tiers; the panic contract isolates to `{rust_panic, Msg}` with the
   P2 exit-to-peers close in-scope; opt-in mobility moves STATE, never
   stacks (hibernate/handoff, epoch-fenced durable writes); native
   processes are node-local: only state moves.
8. **Naming.** Erlang-visible names + the binary are `dreamvm`
   (`dreamvm:*`, `dreamvm_native:*`, `DreamVM.*`, `dreamvm build`);
   runtime internals are DREAM; config files keep the `dream.toml`
   family. The shipped `dream:*` module renames (increment A0).
9. **Trust.** Compiled-in only; full-trust, review-what-you-compile;
   no sandbox claims (the WASM guest tier is the named sandboxed
   horizon); no ambient authority outside `Env` (the invariant that
   keeps capability-narrowing buildable later).

The execution-context amendment replaces the original accepted direction of a
public `Env<'_, CanSuspend>` typestate. No usable suspension context was ever
constructible through the SDK, while ADR 0033 subsequently established
`Fiber` as the real resumable author API. The unused `CanSuspend`,
`IsSuspendable`, and `Pole` facade exports were removed before 1.0 rather than
preserving an unusable second route to the same capability.

## Consequences

- In the shipped v0.8 isolated-helper posture, the one genuinely new VM seam
  was the native mailbox-await implementation. The rest of that increment was
  library, macro, and tooling over its already shipped mechanics (the
  substrate doc's R1-R6 delta map).
- The fiber tier ships at EXPERIMENTAL stability, sequenced after
  async/thread (capability parity first; the headline quarantined from
  the milestone's schedule risk).
- The one-sentence Tokenboard test
  (`docs/reference/rust-sdk/acceptance.md`) remains acceptance for that shipped
  isolated-helper surface. It does not certify ordinary same-process
  invocation. ADR 0045 activation requires its C1 through C5 runtime
  authorities and full cross-home acceptance gates in the
  [process contract](../design/process/rust-beam-process-convergence.md).
- Misuse the types cannot catch is caught by the lint ladder
  (`docs/reference/native-lints.md`).
- Current public import documentation remains accurate until ADR 0045's
  activation gate changes behavior and documentation together.
- A `Node` remains VM and routing authority, not process identity. Live native
  process imports eventually require an exclusive exact-process context, while
  off-VM evaluation remains explicitly isolated.

## Alternatives rejected

Recorded with their arguments in the design docs: a gen_statem-style
engine (enum+loop wins; `12` TENSION 2); typed/closed mailboxes
(open-world truth; `04`); transparent preemption (no safepoints in
arbitrary Rust; `01`); GAT-unified decode traits (per-tier output
types move the problem; `02`); a second author-facing outcome enum
(the fold stays; substrate Part 2); wait-for-`become` tail calls
(loop/trampoline now, adopt later; `12` TENSION 1).
