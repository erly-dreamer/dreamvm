# Substrate conformance

The OTP process semantics that `NodeSubstrate` codifies are
implemented twice today (`erly-node-blocking`, `erly-node-tokio`)
and will be implemented at least once more (a future BYO-substrate consumer).
Each implementation hand-rolls its own pid allocation, mailbox
machinery, link / monitor / exit propagation, and
`{'EXIT', From, Reason}` / `{'DOWN', Ref, ...}` shapes. Without
a shared executable spec, those three implementations would
drift -- silently, in the corners where OTP fidelity is most
subtle.

The cross-substrate conformance battery in
`erly-node-substrate-conformance::run_all` is that spec. **A
`NodeSubstrate` impl is not considered correct -- not just
"new" but "correct" -- until it passes `run_all`.** This doc
records that discipline.

## Why the battery is the spec, not "an extra test"

A sibling-only differential (does node A behave like node B?)
catches drift but not shared bugs: if both implementations
hand-rolled the same OTP-incorrect behaviour, the differential
passes green. That has already happened in this codebase --
the `exit(Pid, normal)` / `kill` rules were independently
wrong in both nodes and the cross-substrate battery caught it
failing-first, then green, once each scenario *pinned* the
OTP-correct value (cited to OTP source).

Every battery scenario therefore asserts the OTP-faithful
answer directly, not "the other substrate's answer." A shared
regression fails too, not only a divergence. The ADR-0008
real-OTP oracle in each node's `tests/realotp.rs` is the
backstop for the shared-bug class; the battery is the
forward-spec.

The battery also normalizes identity out of the observable:
the `Observed` vocabulary it compares against carries only the
OTP-observable `reason` term and the message payload,
deliberately dropping the substrate-specific pid / monitor-ref
allocations that each implementation mints differently. The
contract under test is *what OTP delivers*, not *which integer
the mailbox got*.

## What "passes the battery" means for an implementor

1. The crate ships a `tests/conformance.rs`.
2. That test file defines a local newtype wrapping its node
   plus a `ConformanceSubject` impl on the newtype (the orphan
   rule forbids implementing a foreign test trait on a foreign
   node type directly; the newtype is the workaround).
3. The test invokes
   `erly_node_substrate_conformance::run_all(&mut subject)`
   inside a `#[test]` function.
4. The test passes on the project's preflight matrix.

The `StubSubstrate` test double in
`erly-node-substrate-conformance` runs `run_identity` (and the
return-value `run_timers` tier, being the timer-capable
reference) as a sanity check for the battery itself; real
substrates run `run_all`. Adding a new battery scenario is part
of the substrate's contract, not a substrate-specific concern:
it lands in the battery crate, and every conforming substrate
inherits the new pin.

## What is in scope of the battery

`run_identity` (always-on, including the stub) -- liveness and
registry semantics observed through return values:
`is_local_pid`, `is_process_alive`, atomic named spawn,
`register` / `whereis` / `unregister`, the four `register/2`
rules (already-registered name, already-registered pid,
liveness gate, `undefined` atom rejection).

`run_signals` (real substrates only; the stub's signal ops are
recorded no-ops) -- exit / link / monitor / terminate observed
through mailbox delivery, with all three exit-signal rules
pinned (`normal` ignored, `kill -> killed`, `kill` bypasses
`trap_exit`), plus link / unlink / monitor / demonitor /
multi-watcher / link-on-exit / monitor-by-name behaviour.

`run_timers` (all substrates, return-value observed) -- the
timer contract: a substrate is timer-capable on both
`start_timer` + `cancel_timer` or neither
(`TimerError::Unsupported`, the default the real nodes inherit),
and a supported substrate cancels a just-armed timer with
`Some(remaining_ms)` / reads `None` for an unknown ref (OTP
`cancel_timer` `false`). A fired timer is an ordinary message
(no new `SubstrateEvent` variant); the delivery / cancel-timing
semantics are pinned against the stub reference wheel in
`tests/timer_delivery.rs`.

Coverage as of the current chunk: 28 pinned scenarios; 25
OTP-cited rules. The detail set is the scope-doc Coverage
summary in `docs/crates/erly-node-substrate-conformance.md`;
this stewardship doc names *that this is how we hold the
contract*, not what every scenario is.

## What is deliberately *not* in the battery

The seam covers *what hosts running on a node see*. Anything
outside that observable -- inter-node wire shape, dist-tier
peer lifecycle, distribution protocol semantics -- is *off* the
seam by design (see `by-design.md` "What does the
`NodeSubstrate` seam abstract -- and what stays off it?").
Off-seam invariants are tested by each node's own real-OTP dist
suite, not the cross-substrate battery.

Coverage deferred for the battery itself (in the scope doc's
Deferred section): `send` / `reply_gen_call` /
`reply_spawn_request` round-trips and monitor-by-name. Each
gets a pin when the chunk that lands it does.

## When a battery failure surfaces

Treat a battery failure as a contract violation, not "another
test failed."

- If the failure is on **all** real substrates and the OTP
  pin is correct: the contract changed under the
  implementations and they need to be brought into line. Fix
  the substrates; the pin stays.
- If the failure is on **one** substrate: that substrate is
  the divergence. Fix the substrate to match the pin; the
  other substrate's already-passing answer is the OTP-correct
  one.
- If the failure is on **all** real substrates and the OTP
  pin turns out to be wrong: rare, but possible -- re-read
  the cited OTP source, fix the pin, then verify the
  substrates against the corrected behaviour.

A failing battery scenario means the contract is contested.
Resolving the contention is the work, not narrowing the test.

## References

- `docs/crates/erly-node-substrate-conformance.md` -- the scope
  doc with the full coverage list and `ConformanceSubject` /
  `Observed` machinery.
- `docs/by-design.md` -- "Why isn't the OTP process semantics
  shared between `erly-node-blocking` and `erly-node-tokio` (a
  `NodeSubstrate` 'rules-core')?" and "What does the
  `NodeSubstrate` seam abstract -- and what stays off it?"
- ADR 0034 -- the `NodeSubstrate` seam itself.
- `test-discipline.md` -- the ADR-0008 OTP oracle that
  backstops the shared-bug class the battery cannot catch
  alone.
