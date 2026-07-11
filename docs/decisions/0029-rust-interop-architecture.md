# 0029: The v0.8 Rust<->BEAM interop architecture

Status: Accepted (design ratified 2026-07-11; increments execute per
`docs/rust-interop/10-increments.md`; the four companion ADRs -- native
selective receive, exit-interrupt narrowing, native assembly + trust,
the fiber tier -- cut WITH their increments).
Date: 2026-07-11

Relates to: ADR 0025 (Rust-native NIF boundary -- the parent decision),
ADR 0004 (identity types), ADR 0012 (Rust-AC sunset / erly cores), ADR
0028 (term-build ownership). Design home: `docs/rust-interop/` (17
docs, self-contained). Substrate authority:
`docs/design/native-boundary-substrate.md`.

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
   processes run erly-hosted (the DEFAULT service home -- the erly
   behaviour cores on `DreamSubstrateTx`; no second gen_server
   implementation), as fibers (VM-owned stacks, blocking-looking
   Rust), as async tasks, or as OS threads (bounded pool, hard
   ceiling); the in-scheduler `NativeProcess` stays the
   latency-coupled specialist. Every one is a real pid. BIFs remain
   call-entry shapes, not processes. THE TWO-HOME RULE: service-shaped
   Rust defaults to the erly-hosted home; the specialist exists only
   for VM-internal shapes.
3. **The typestate `Env`.** `Env<'_, S>` with sealed
   `CanSuspend`/`NoSuspend` markers; suspend verbs (`call`, `call_nb`,
   `eval`, `offload`, `sleep`, `checkpoint`) exist only on the
   `CanSuspend` pole; a `#[bif]` body cannot name them (compile
   error). The `NoSuspend` pole is the shipped `Env` unchanged; the
   `CanSuspend` pole carries the suspension seam (new machinery). The
   internal outcome protocol (`NativeOutcome`) is
   interpreter-internal, not author-facing.
4. **The borrow law.** Borrow lifetime == backing lifetime; suspend ==
   unique `Env` borrow. `TermRef<'a>` is the only borrowed public
   view; `OwnedTerm` (detached, `Send`) is the only term shape that
   crosses threads or suspends. Slot borrows cannot cross suspends
   (compile error; `.to_owned()` is the visible escape); received
   messages are owned by `Delivery` and their borrows survive
   suspends -- made sound by the fiber tier setting OTP's
   `message_queue_data = off_heap` at spawn (tier contract). A
   suspended fiber's stack never holds a collectable heap reference
   (checklist invariant).
5. **Messaging.** The mailbox stays untyped; typing happens exactly
   once at receive (`Delivery<T>`, OTP envelopes unwrapped once, the
   open-world `Foreign` arm mandatory). Native selective receive is
   ref-shaped (`recv_refs`; the structural-matcher names stay
   reserved). The reply capability (`From`) is data. Kernel events
   (signals, node topology, pg membership) are opt-in members of the
   same receive loop. seq_trace tokens propagate through native sends
   ambiently.
6. **Imports.** `eval` (crash-isolated ephemeral helper) is the
   default; `#[import(inline)]` is the opt-in hot-path rung shipping
   WITH its catchable fault (R6); served processes cover hot stateful
   callees; pooled helpers stay reserved. Validation is boot +
   reload-time re-check; the runtime failure is BEAM-parity `undef`.
7. **Lifecycle.** The proc_lib init handshake is mandatory across
   tiers; the panic contract isolates to `{rust_panic, Msg}` with the
   P2 exit-to-peers close in-scope; opt-in mobility moves STATE, never
   stacks (hibernate/handoff, epoch-fenced durable writes); native
   processes are node-local -- only state moves.
8. **Naming.** Erlang-visible names + the binary are `dreamvm`
   (`dreamvm:*`, `dreamvm_native:*`, `DreamVM.*`, `dreamvm build`);
   runtime internals are DREAM; config files keep the `dream.toml`
   family. The shipped `dream:*` module renames (increment A0).
9. **Trust.** Compiled-in only; full-trust, review-what-you-compile;
   no sandbox claims (the WASM guest tier is the named sandboxed
   horizon); no ambient authority outside `Env` (the invariant that
   keeps capability-narrowing buildable later).

## Consequences

- The one genuinely new VM seam is the native mailbox-await
  implementation; everything else is library/macro/tooling over
  shipped mechanics (the substrate doc's R1-R6 delta map).
- The fiber tier ships at EXPERIMENTAL stability, sequenced after
  async/thread (capability parity first; the headline quarantined from
  the milestone's schedule risk).
- Acceptance is the one-sentence Tokenboard test
  (`docs/rust-interop/09-acceptance.md`).
- Misuse the types cannot catch is caught by the lint ladder
  (`docs/rust-interop/13-lints.md`).

## Alternatives rejected

Recorded with their arguments in the design docs: a gen_statem-style
engine (enum+loop wins; `12` TENSION 2); typed/closed mailboxes
(open-world truth; `04`); transparent preemption (no safepoints in
arbitrary Rust; `01`); GAT-unified decode traits (per-tier output
types move the problem; `02`); a second author-facing outcome enum
(the fold stays; substrate Part 2); wait-for-`become` tail calls
(loop/trampoline now, adopt later; `12` TENSION 1).
