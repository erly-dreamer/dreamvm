# erly-node-substrate-conformance

Status: ready
Layer: not in the layer map (test-only, like `xtask` and
`erly-otp-harness`; excluded via the `cmd_check_layers`
exclusion set)

## What this crate is

Permanent test-only `NodeSubstrate` conformance and test-double
infrastructure. It graduated from the ADR-0034 de-risking spike: the spike
proved that one
gen_server-style host could run unchanged over a real
`erly-node-blocking` `Node` and a foreign-scheduler stub, and the
machinery it grew along the way turned out to be load-bearing
test infrastructure, so it was reclassified as test-only and kept
rather than thrown away.

It carries two roles plus a worked example:

1. **`StubSubstrate` -- the reference `NodeSubstrate` test
   double.** A hand-rolled, foreign-scheduler `NodeSubstrate`
   impl with an in-memory process table (a pid-allocator counter,
   a live-pid set, a name -> pid map) and a recorded outbound op
   log. It does no real I/O; it is the DREAM shape in miniature.
   It is consumed across the host crates' `cross_substrate` test
   suites (roughly ten of them) as the stand-in substrate that
   proves "the same host code runs over `Node` and the stub"
   without booting a peer.

2. **The cross-substrate conformance battery -- the executable
   spec of `NodeSubstrate`.** A fixed set of scenarios driven
   through any substrate, asserting the OTP-faithful observable
   outcome of each. Running one spec against every implementor is
   the guard against the independently-hand-rolled OTP process
   semantics drifting (see the by-design entry "Why isn't the OTP
   process semantics shared between `erly-node-blocking` and
   `erly-node-tokio`").

3. **`EchoHost` -- a minimal worked example** of a
   substrate-generic gen_server-style host (init, one
   `handle_call`, reply): on a `$gen_call` carrying `{echo, X}`
   it replies `X`. It is the smallest thing that exercises the
   seam end to end, and the example the `cross_substrate` suites
   drive.

The crate is consumed exclusively as a `[dev-dependencies]`
entry. It ships no production types, no oracle, and no ADR 0008
differential surface of its own -- it *is* the behavioural
differential for the two node crates, but the real-OTP oracle
lives in each node's own realotp suite.

## Scope

### The conformance battery

`Observed` is the identity-free normalized mailbox-outcome
vocabulary the battery compares against. It has four variants --
`Message`, `Exit`, `Killed`, `Down` -- each carrying only the
OTP-observable `reason` term (or message payload) and dropping
the substrate-specific identity: the sender pid on an exit, the
monitor ref and down object on a `DOWN`. Those identities are
minted differently by each substrate, so asserting on them would
test allocation, not the contract. The starkest normalization is
a non-trapping kill: it surfaces as a slot-death
`Err(MailboxError::Killed { .. })` on `erly-node-blocking` but as
an in-band `MailboxEvent::Killed` event on `erly-node-tokio`.
Both normalize to `Observed::Killed`.

`ConformanceSubject` is the seam each substrate implements to
plug into the battery. It pairs a borrow of the substrate
(`substrate()`) with the substrate-specific knowledge of how to
drain and normalize one of its mailboxes. The draining entry
point, `observe(mailbox)`, is an associated function rather than
a method -- deliberately, so it takes no `self` and never aliases
the live substrate borrow. That lets the battery hold the
substrate borrowed for a whole scenario while still draining the
mailboxes it owns. Because the orphan rule forbids a foreign test
crate from implementing the trait for a foreign node type, each
node crate wraps its node in a local newtype and implements the
trait there (see each node crate's `tests/conformance.rs`).

The battery is split into two tiers:

- `run_identity` -- identity / liveness / registry ops
  (`is_local_pid`, `is_process_alive`, `register` / `whereis` /
  `unregister`, atomic named spawn), observed through *return
  values*. Every substrate runs it, including `StubSubstrate`,
  whose registry / identity table is faithful even though its
  signal ops are not.
- `run_signals` -- exit / link / monitor / terminate, observed
  through *mailbox delivery*. Real substrates only; the stub's
  signal ops are recorded no-ops that deliver nothing.

`run_all` runs both. It is the entry point a real substrate's
`tests/conformance.rs` calls.

Each scenario *pins* the OTP-correct value (cited to OTP source)
rather than merely asserting that two substrates agree. That is
load-bearing: a sibling differential catches drift, but a bug
both nodes share the same way would pass a pairwise comparison.
Pinning the OTP-correct value fails a shared regression too, not
only a divergence -- with the ADR 0008 OTP oracle in each node's
realotp suite as the backstop for the shared-bug class.

Consumers: `erly-node-blocking` and `erly-node-tokio` each run
`run_all` in their `tests/conformance.rs`; post-v0.5, DREAM runs
the same battery against its own `NodeSubstrate` impl.

### What the signal tier asserts

The eight signal scenarios, each pinned to the OTP-faithful
outcome:

- a monitor `DOWN` fires `DOWN(normal)` when the target completes
  normally via `terminate_local`;
- a monitor `DOWN` on a non-`kill` exit carries the exit reason;
- a trapping process receives a non-`kill` exit as an
  `{'EXIT', From, Reason}` message and survives;
- the forcing-function rule: a non-trapping process linked to one
  that exits `normal` *survives* (`normal` does not propagate
  through a link to a non-trapping process -- the exact drift
  that shipped and was caught only by review);
- a non-trapping linked process is killed by a non-`normal` exit,
  carrying that reason (asserted through the mailbox, not via
  liveness, since the substrates legitimately differ on when a
  killed slot is reaped);
- a trapping linked process receives the cascading exit as a
  message and survives;
- `unlink` stops exit propagation;
- `demonitor` stops the `DOWN`.

### `StubSubstrate` and `EchoHost`

`StubSubstrate` exposes a typed `StubError`, records ops in a
shared `StubOpLog`, and tags each recorded op with a
`StubSubstrateOp` discriminant. Its identity / registry table is
faithful to the `Node` contract -- including the
remote-pid-reads-as-alive and stale-incarnation semantics -- so
`run_identity` pins it to the same spec the nodes run. Its
exit / link / monitor / `exit` ops are recorded no-ops:
delivering real signals is the real nodes' job.

`EchoHost` is generic over `S: NodeSubstrate`. The
`cross_substrate` test drives one `drive_echo` function -- itself
generic, never naming a concrete substrate -- through both the
real `Node` and `StubSubstrate`, which is the seam's whole claim
made executable.

## Out of scope

### Out of domain (permanent)

- **Faithful signal delivery in `StubSubstrate`.** The stub does
  no real I/O; its exit / link / monitor / `exit` ops are
  recorded no-ops. Faithful delivery is the real nodes' job,
  exercised by their own realotp suites. Consequently the stub
  runs only the identity tier of the battery, never the signal
  tier -- this is a deliberate property of a test double, not a
  gap.
- **A shared "process-rules core."** The conformance battery is
  the alternative to extracting the OTP exit / link / monitor
  rules into one sans-io core. That extraction was researched
  against the real DREAM code and explicitly declined; see the
  by-design entry. This crate's job is to *guard* the
  independently-hand-rolled rules, not to host them.
- **Production use.** Everything here is `[dev-dependencies]`
  scaffolding. Nothing is intended to run in a shipped binary.

### Deferred (with engineering reason)

- **The untrappable `kill` rule and the `exit(Pid, normal)`
  no-op.** Two exit-signal scenarios are *not* pinned yet: the
  untrappable `kill` (and its `kill` -> `killed` reason rewrite),
  and `exit(Pid, normal)` to a non-trapping process being a
  no-op. *Engineering reason:* both erly nodes currently share an
  OTP-source-verified *wrong* answer on these paths, so a sibling
  differential cannot catch them (the ADR 0008 OTP oracle is the
  guard for shared bugs). Pinning them now would ship a red
  battery. They land with the exit-signal-rules fix chunk (see
  `docs/process/backlog.md` "Known bugs"), which adds them here
  failing-first, gated on a normal-completion substrate
  primitive that does not exist yet.
- **Message-tier and monitor-by-name scenarios.** `send` /
  `reply_gen_call` / `reply_spawn_request` round-trip scenarios
  and monitor-by-name (`MonitorTarget::Name`) are not yet
  exercised. *Engineering reason:* engineering-bounded follow-up,
  not a missing primitive -- run the tool-builder test when
  extending. Two implementation notes for whoever adds them: the
  blocking `try_recv` checks the killed slot *before* draining
  queued events, so a message-then-kill scenario needs care to
  not lose the queued message; and a message-tier scenario must
  narrow the blocking `observe` catch-all that currently ignores
  the GenCall / SysCall / NodeUp / NodeDown mailbox events.

## Definition of done

- The ready bar is met: the crate is complete and fit for its
  declared purpose -- the executable `NodeSubstrate` spec
  (`run_identity` / `run_signals` / `run_all` over
  `ConformanceSubject`) plus the reference `StubSubstrate` test
  double and the `EchoHost` worked example.
- `Observed`, `ConformanceSubject`, `StubSubstrate`, `StubError`,
  `StubOpLog`, `StubSubstrateOp`, and `EchoHost` are the public
  surface, re-exported from the crate root.
- Both node crates run `run_all` against their real `Node` in
  `tests/conformance.rs`; the stub runs `run_identity` in this
  crate's own `tests/stub_conformance.rs`; `EchoHost` runs over
  `Node` and the stub in `tests/cross_substrate.rs`.
- Deferred items are engineering-bounded and documented above
  (and in `docs/process/backlog.md`).
- All gates green (`just gate`, plus `cargo xtask
  check-scope-docs` and `cargo xtask check-roadmap-status`).
- Workspace registration: `crates/erly-node-substrate-conformance`
  in root `Cargo.toml::workspace.members` and in the `excluded`
  set in `crates/xtask/src/main.rs::cmd_check_layers` (test-only,
  not in the layer map).

## Trust model

Test infrastructure. It inherits nothing -- it spawns no
processes, opens no sockets, and reads no untrusted bytes. The
stub is an in-memory data structure; the same-access caveat
(the user attacking themselves is out of scope) applies
trivially.

## Performance budget

N/A. Nothing here is on any hot path. The battery is a handful of
synchronous ops per scenario against an in-memory substrate; it
runs in microseconds and is dominated by node setup / teardown in
the consumers, not by the battery itself.

## Test strategy

- This crate's own `tests/stub_conformance.rs` runs
  `run_identity` against `StubSubstrate`, pinning the stub to the
  same identity / registry spec the real nodes run rather than to
  whatever the nodes happen to do.
- `tests/cross_substrate.rs` runs `EchoHost` over both a real
  `Node` and the stub through one generic host function,
  asserting the reply was produced (the stub via its recorded op
  log, the `Node` via the trait call returning `Ok`).
- The real-substrate *signal* conformance lives in the two node
  crates' `tests/conformance.rs`, which run `run_all` -- the
  signal tier needs real mailbox delivery the stub does not
  provide.
- No oracle of its own. This crate is the behavioural
  differential; the real-OTP oracle (ADR 0008) lives in each
  node's realotp suite and is the backstop for the shared-bug
  class the differential cannot catch.

## Runtime stance

I/O-free, test-only. Std plus `erly-symbols`, `erly-etf`, and
`erly-node-substrate` for the trait and identity types; the two
node crates pull it in as a dev-dep to run the battery. No tokio,
no async-std, no salsa, no logging. The `StubOpLog` is
`Send + Sync` (it wraps an `Arc<Mutex<...>>`); the stub itself is
a plain in-memory table.

## Open questions

1. **Where do the deferred exit-signal scenarios land?** They are
   scheduled with the exit-signal-rules fix chunk in
   `docs/process/backlog.md` "Known bugs", added failing-first
   once the normal-completion substrate primitive exists. The
   open question is purely sequencing -- the design is settled
   (pin the OTP-correct value, same as every other scenario).
2. **Does a message-tier need a richer `observe`?** Adding `send`
   / `reply_gen_call` round-trip scenarios requires narrowing the
   per-node `observe` catch-all that currently ignores the
   GenCall / SysCall / NodeUp / NodeDown events. Whether that is
   a battery-side helper or stays per-node `observe` boilerplate
   resolves when the first message-tier scenario is written.

## Notes on design choices

- **Test-only crate over a `test-utils` feature on a node
  crate.** A feature on `erly-node-blocking` would contaminate
  its feature graph with the stub and battery; and the stub is
  consumed by *both* nodes plus the host crates, so it cannot
  live in either node. A separate, never-published crate keeps
  the layer map clean and the production graph free of test
  scaffolding -- the same rationale as `erly-otp-harness`.
- **`observe` is an associated function, not a method.** Taking
  no `self` is what lets the battery keep the substrate borrowed
  across a whole scenario while draining the mailboxes it owns;
  a `&self` method would alias the live borrow.
- **Pin the OTP-correct value, not pairwise agreement.** A
  pairwise differential is cheaper to write but blind to the
  shared-bug class. Pinning the OTP value (cited to source) costs
  one lookup per scenario and turns the battery into a real
  spec -- the same discipline a third-party tool builder writing
  against `NodeSubstrate` would expect.
