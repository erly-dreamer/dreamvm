# Simplicity

The bar code in rizer has to clear, and the recurring tradeoffs
about structure and abstraction that decide what earns its
place. This doc states the posture directly so questions about
"should we extract this" or "is this clear enough" have an
explicit reference.

This is not a style guide. Naming, formatting, lint rules, and
language idioms live in `rustfmt.toml`, clippy config, and the
toolchain. This doc is about the posture above those: when to
add complexity, when to refuse it, what clarity costs, and what
readability buys.

## Clarity is a constraint

Code in rizer has to read clearly to an engineer who has not
been in this codebase before. "It works" is the floor; "it can
be understood without context" is the bar.

Every reader pays the cost of obscure code. Across crates,
across consumers, across years, that cost compounds. The bar is
not negotiable. Optimizations, abstractions, defensive layers,
and refactors all have to clear it; the readability test wins
ties.

## Abstraction has to earn its place

Extracting a helper, a type, a trait, a module, a crate: each
carries cost. A reader has to follow the indirection, hold the
abstraction's contract in their head, and decide whether what
the call site shows reflects what the abstraction does inside.
The benefit has to clearly outweigh that cost.

Working rules:

- **Three similar lines is better than a premature
  abstraction.** Two pieces of code that look similar today may
  diverge tomorrow; extracting them now locks them together for
  reasons that may not survive contact with future requirements.
- **By the third use, the abstraction earns consideration.** Not
  commitment, consideration. The question is whether the three
  uses are the same concept or three coincidentally similar
  ones.
- **An abstraction with one user is a costume, not an
  abstraction.** Single-use indirection is overhead. Test
  fixture machinery is the documented exception (the
  abstraction's user is the future test, not the current one).
- **"We might need this someday" is a reason not to extract.**
  Generic code written for hypothetical future users is the
  recurring source of half-built abstractions that nobody
  fully understands later.
- **Generic where specific would do is harder to read.** A
  concrete type beats a parameterized one when the
  parameterization does not have at least two real uses.
- **These rules govern abstraction and ergonomics, not domain
  completeness.** "One user is a costume" and "we might need
  this someday" are about speculative *indirection* and
  convenience sugar -- not about the OTP / format / protocol
  surface a crate is supposed to cover. Omitting in-domain
  functionality because "no consumer yet" or "the shape is
  unclear until a consumer arrives" is the costume rule turned
  against the toolbox. That call belongs to
  `scope-and-completeness.md`'s tool-builder test, which says
  ship it -- pre-1.0, shape is the cheapest thing to change, so
  uncertainty resolves to the most OTP-faithful obvious shape
  now, not a deferral.

These are working positions, not absolute rules. The burden is
on the proposed abstraction to push against them.

## Layer cuts are load-bearing

The xtask layer rule is not a style suggestion; it is the
project's primary structural invariant. Same-layer DAGs are
allowed (ADR 0009 amends ADR 0001's stricter sibling clause)
but upward dependencies are rejected outright. When the layer
rule fights you, the rule is signalling that a dep needs to
move; do not add xtask exceptions. The fact that the rule is
fighting is information.

The capability-triplet (codec at layer 4 with sync + async
clients at layer 5) is the canonical workspace-wide example
of a same-layer DAG (ADR 0009 + ADR 0029). The capability-
triplet pattern (codec + `-blocking` + `-tokio` per ADR 0029)
is the workspace-wide expression of ADR 0017's earlier
phase-9.5 sans-io / live split.

Small data-shape duplication across layer cuts is acceptable
when the layers are deliberate siblings that should not depend
on each other. Adding a comment pointing at the twin and a
static-size assertion is fine. Collapsing them into one shared
crate against the layer rule is not.

## Identity types live once

`rizer-symbols` is the single home for atoms, module refs, term
identities. ADR 0004. If a concrete crate's identity needs do
not fit, the resolution is to update `rizer-symbols`, not to
fork a parallel type. Forks of identity types are a recurring
pre-existing-condition class in cross-crate codebases; the
project actively rejects the shape.

## When you fix a pattern in one crate, sweep the workspace for siblings

Bugs and design patterns propagate across rizer's sibling crates
via copy-paste templating. When a buildout copies the shape of an
existing crate as a starting point -- which is encouraged for
consistency -- it copies the working patterns AND the bugs. A fix
applied to one crate without a sibling sweep leaves the rest of
the workspace carrying the same defect, often for months until the
next audit re-surfaces it.

Recurring failure shapes observed:

- **Identity type forks** (the canonical case, covered above).
- **Mandatory-flag check duplication** across plaintext / TLS
  adapter pairs -- one crate gets a fix, the sibling sits with the
  same bug.
- **Silent `_ => {}` catch-alls on event enums** -- one
  dispatcher gets explicit per-variant arms; sibling dispatchers
  still drop new variants silently.
- **Template-propagated scope-doc deferrals** -- "deferred for
  v0.1, same posture as <other crate>" propagates a weak-trigger
  deferral across N crates; the cure is N+1 commits or one
  workspace sweep, but never per-crate triage one at a time.
- **Const / bitmask redefinitions** -- the same value appears in
  3 files; an OTP version bump that changes the value drifts
  silently in some sites and not others.

**Discipline:** when fixing a non-trivial pattern bug in one
crate, grep the workspace for the same shape before declaring
the fix complete. The grep is cheap; the cost of finding a
sibling instance later is high. The same logic that fixed the
first instance applies to the rest; bundling the sibling fixes
into the same wave is the right shape, even if it widens the
commit footprint.

**Process tooling:** the audit-then-fix sweep is the discipline
running on a single class of defect. The grep + per-site
assessment + fix-or-document-with-comment cycle is the same
shape as the "convert silent catch-all to explicit per-variant
arms" pattern -- the explicit arms make the next sweep cheap
because the audit ran once and recorded its verdict in the code.

## Local complexity over global complexity

A 200-line function that does one thing clearly is preferable
to the same logic spread across five files in pursuit of
"smaller functions." Locality is a feature: a reader can hold
the whole thing in view. Following control flow across ten
indirections costs more than reading a longer linear sequence.

Module size on its own is not a problem. A large module is not
an invitation to split unless a real change is forced to bend
around its existing shape. Refactoring without a forcing
function is a non-goal (`goals-and-non-goals.md`); this is
where that rule shows up most often.

Files split for the sake of "smaller files" frequently end up
with cross-file dependencies that obscure the same logic the
single file made obvious. Cohesion across a file beats brevity
of any one file.

## Functional flavor

The codebase is functional-first, pragmatic about Rust fit. The
recurring choices that follow:

- Pure functions where possible. Side effects push to edges
  (network I/O in adapters, file I/O at format-crate
  boundaries).
- Immutable data preferred; mutability is local and visible.
  State machines expose state via typed enums.
- Sum types over flag-based state machines. Variants name the
  states.
- Errors as values (`Result<T, E>`); `panic!` is for invariant
  violations only (see `resilience.md`).
- Composition over inheritance-shaped patterns. Traits are
  shallow; consumers compose by holding state machines and
  calling them.

Rust idiom prevails on syntax (builder methods, `&str` versus
`String`, owned versus borrowed). The concept-level patterns
above are the ones that converge with the broader Erlang/Elixir
ecosystem the project ships into.

## State machines emit unsolicited messages via outbound queues

When a sans-io state machine needs to react to an inbound
event by emitting one or more outbound messages -- without
the consumer having asked for them -- the right shape is an
internal queue that callers drain, **not** a wider
`on_event` return signature.

The canonical case is `rizer_rpc::Rpc::on_event`: when a peer
sends `MONITOR_P` targeting our synthesised `self_pid`, the
state machine must answer `MONITOR_P_EXIT` with reason
`noproc` to mirror OTP's local runtime behaviour (otherwise
the peer's `io.erl:1664-1685 execute_request` hangs forever).
The naive shape would be to change `on_event` from
`-> Option<PendingId>` to
`-> (Option<PendingId>, Option<DistMessage>)` (or
`Vec<DistMessage>`). That breaks every existing driver loop
across `rizer-anchor`, `rizer-cluster`, `rizer-otp-harness`,
and 17 `-live` wrappers -- 20+ call sites for one new
auto-emit case.

The pattern that lives in the codebase instead:

```rust
struct Rpc {
    // ... existing state ...
    outbound: VecDeque<DistMessage>,
}

impl Rpc {
    pub fn on_event(&mut self, event: &DistEvent) -> Option<PendingId> {
        // ... existing handling ...
        if needs_auto_reply(event, &self.self_pid) {
            self.outbound.push_back(build_auto_reply(event));
        }
        // ...
    }

    /// Drain the next outbound auto-reply (or `None` when the
    /// queue is empty). Drivers drain after every `on_event`
    /// batch and feed each message to the adapter's `send`.
    pub fn take_outbound(&mut self) -> Option<DistMessage> {
        self.outbound.pop_front()
    }

    pub fn on_disconnect(&mut self) {
        // ... existing handling ...
        self.outbound.clear();  // do not resurrect stale auto-replies
    }
}
```

Driver loops drain with a tight pattern:

```rust
for ev in &events {
    rpc.on_event(ev);
}
while let Some(out) = rpc.take_outbound() {
    adapter.send(out)?;
}
```

Why this shape:

- **Existing `on_event` signature stays.** Adding new
  auto-emit cases later requires no signature changes; the
  queue absorbs them transparently. The cost of the next
  auto-emit is one `push_back` call in `on_event` plus one
  variant in `DistMessage`, not a workspace-wide refactor.
- **`take_outbound` is single-message FIFO.** Each call pops
  one. Callers naturally bail on the first send error
  (`adapter.send(out)?`) without losing the rest of the
  queue -- they remain available on the next drain.
- **`on_disconnect` clears.** A reconnect must not
  resurrect auto-replies that were queued against the
  previous connection's peer pids.
- **No `Send + Sync` plumbing.** Unlike a callback-shaped
  surface, the queue is interior to the `&mut Rpc` -- it
  inherits the existing thread-affinity model.

This pattern generalises to any sans-io state machine that
needs to emit unsolicited wire-side messages in response to
peer signals. `rizer-erldist` does not have this surface
today (its `DistEvent` returns events and lets callers
decide what to send); when a `DistEvent` shape arrives that
demands an auto-emit -- the `mark_pending` -> `ok_simultaneous`
case in the simultaneous-connect tiebreak was a near miss --
the right move is to add the queue rather than widen
`DistEvent` into outbound semantics.

## Pre-1.0 dead-code policy

Pre-1.0, dead variants and unused fields are deleted, not
retained "for future use." If a future reviewer recommends
keeping any for "backwards compat" or "for future flexibility,"
cross-reference this section. We are pre-1.0; ADR 0007 lays out
what 1.0 commits to. Until then there is no compat obligation
and no speculative API surface.

This applies to scope-doc claims too. A scope doc that says
"the public API includes X" must reflect actual code; a scope-
doc claim with no implementation is a worse footgun than no
claim at all. The release-readiness walk in ADR 0005 catches
the mismatch.

## Comments earn their place

Code should explain itself. Comments answer questions the code
cannot:

- A non-obvious constraint or invariant the surrounding code
  holds.
- A surprising or subtle behaviour a reader might trip on.
- A workaround for a specific external issue (an OTP quirk, a
  Cargo limitation) that the reader needs to understand to
  evaluate the code.

Comments are not for explaining what the next line does. If a
comment is needed to explain *what*, the code itself usually
wants to be clearer. Comments that reference the current task,
fix, or consumer ("added for the X analyser flow", "needed by
phase-5 cluster crate") rot as the codebase evolves; that
context belongs in commit messages and ADRs, not in comments.

## Implications for triage

- Abstractions added without justifying use are declined,
  even when technically correct.
- Refactors that fragment a coherent module into smaller files
  without a forcing function are declined.
- Half-built abstractions (extracted but only partially
  applied) are bug-class. Either complete the application or
  fold the abstraction back into the call sites.
- Reviewer comments of the form "I had to re-read this three
  times" are first-class and earn a rewrite, regardless of
  whether the code is correct as written.
- Layer-rule violations are stewardship-level events; surface
  to the maintainer rather than working around them.
