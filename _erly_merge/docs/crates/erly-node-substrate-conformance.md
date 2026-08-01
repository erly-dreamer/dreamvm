# erly-node-substrate-conformance

Status: ready
Layer: not in the layer map (test-only, like `xtask` and
`erly-otp-harness`; excluded via the `cmd_check_layers`
exclusion set)
Publish: yes (consumable test-support library -- publishable, inherits
the workspace default). Any `NodeSubstrate` implementor can dev-depend
on it to prove conformance (e.g. dreamvm against its own substrate).
Layer exclusion is orthogonal to publishability: this crate is
layer-excluded *and* published, the same way `proptest` is a dev-dep
that never appears in the runtime layer map.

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
   log. It does no real I/O; it is a BYO-substrate runtime shape in miniature.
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
   it replies `X`. It also handles every other `SubstrateEvent`
   shape -- `Message`, `Cast`, `Exit`, `MonitorDown`, `SysCall`
   (answered via `reply_gen_call`, since the sys reply shares the
   gen_call reply wire shape), `SpawnRequest` (accepted with a
   freshly-spawned child via `reply_spawn_request`), and `NodeUp`
   / `NodeDown` -- recording an observation for each, so the
   `cross_substrate` suite can assert the same event shape lands
   on both substrates. It is the smallest thing that exercises the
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

The battery is split into three tiers:

- `run_identity` -- identity / liveness / registry ops
  (`is_local_pid`, `is_process_alive`, `register` / `whereis` /
  `unregister`, atomic named spawn), observed through *return
  values*. Every substrate runs it, including `StubSubstrate`,
  whose registry / identity table is faithful even though its
  signal ops are not.
- `run_signals` -- exit / link / monitor / terminate, observed
  through *mailbox delivery*. Real substrates only; the stub's
  signal ops are recorded no-ops that deliver nothing.
- `run_timers` -- the timer contract, observed through *return
  values* (like `run_identity`, and for the same reason: the one
  erly substrate that hosts a wheel is the timer-capable
  `StubSubstrate`, op-log delivery; the real nodes host no wheel
  and report `TimerError::Unsupported`). It asserts a substrate is
  timer-capable on both ops or neither, and tolerates unsupported
  substrates. The delivery / cancel-timing / cancel-after-fire
  semantics -- which need to advance a clock and read a mailbox --
  are exercised against the stub reference directly in
  `tests/timer_delivery.rs`.

`run_all` runs all three. It is the entry point a real substrate's
`tests/conformance.rs` calls.

Each scenario *pins* the OTP-correct value (cited to OTP source)
rather than merely asserting that two substrates agree. That is
load-bearing: a sibling differential catches drift, but a bug
both nodes share the same way would pass a pairwise comparison.
Pinning the OTP-correct value fails a shared regression too, not
only a divergence -- with the ADR 0008 OTP oracle in each node's
realotp suite as the backstop for the shared-bug class.

Callers: `erly-node-blocking` and `erly-node-tokio` each run
`run_all` in their `tests/conformance.rs`; post-v0.5, a BYO-substrate runtime runs
the same battery against its own `NodeSubstrate` impl.

### Coverage summary

Each scenario function in `battery.rs` pins one OTP rule, cited to
OTP source in its docstring. The two tables below list every
currently-pinned rule by tier; "Source" cites the OTP file the rule
is faithful to. **Deferred** below the tables names the rules the
battery does not yet cover and the reason.

#### Identity tier (`run_identity`) -- observed through return values

| Scenario | Rule | Source |
| -------- | ---- | ------ |
| `fresh_spawn_classifies_local_and_alive` | freshly spawned pid is local + alive | substrate contract |
| `remote_pid_classifies_not_local_but_alive` | remote pid is not-local + reads alive (owning node authoritative) | substrate contract; matches `global:where/1` |
| `stale_incarnation_classifies_not_local` | same-node-atom + different creation is not local | `external.c:3107` `dec_is_this_node` |
| `register_whereis_unregister_round_trip` | register / whereis / unregister round-trip on a live pid | `register.c::erts_register_name` |
| `terminate_local_marks_pid_dead` | `terminate_local` frees the slot; `is_process_alive` -> false | substrate contract |
| `spawn_local_named_atomically_registers` | atomic named spawn registers and `whereis` resolves | substrate contract |
| `register_undefined_name_fails` | `register(undefined, _)` -> error (OTP's "no name" sentinel) | `register.c::erts_register_name` |
| `register_dead_pid_fails` | `register(_, dead_pid)` -> error | `register.c::erts_register_name` |
| `register_pid_with_existing_name_fails` | a pid may hold at most one name | `register.c::erts_register_name` |
| `register_non_local_pid_fails` | `register(_, foreign_pid)` -> error | `register.c::erts_register_name` |

#### Signal tier (`run_signals`) -- observed through mailbox delivery

| Scenario | Rule | Source |
| -------- | ---- | ------ |
| `monitor_down_on_terminate` | `terminate_local` fires `DOWN(normal)` to monitors | `erl_proc_sig_queue.c` monitor down on exit |
| `monitor_down_on_exit` | a non-`kill` exit fires `DOWN(Reason)` carrying the reason | `erl_proc_sig_queue.c` |
| `trap_exit_delivers_signal` | trapping process receives non-`kill` exit as `{'EXIT', From, Reason}` and survives | `erl_proc_sig_queue.c:4738-4769` |
| `exit_normal_to_non_trapping_is_ignored` | `exit(Pid, normal)` to non-trapping is a no-op | `erlang.erl exit_signal/2`; `erl_proc_sig_queue.c:4758-4762` |
| `exit_kill_rewrites_reason_to_killed` | `exit(Pid, kill)` rewrites DOWN reason to `killed` | `erl_proc_sig_queue.c:4767-4768` |
| `kill_is_untrappable` | `kill` bypasses `trap_exit`; target gets `Killed { killed }` | `erl_proc_sig_queue.c:4740` |
| `link_normal_does_not_propagate` | non-trapping linked process survives a `normal` exit through link | `erl_proc_sig_queue.c` (no `NORMAL_KILLS` flag) |
| `link_nonnormal_kills` | non-trapping linked process is killed by a non-`normal` exit, carrying the reason | `erl_proc_sig_queue.c` |
| `link_to_trapping_delivers_exit` | trapping linked process receives cascading exit as a message and survives | `erl_proc_sig_queue.c` |
| `link_to_missing_pid_returns_error` | link to a same-node pid the substrate never issued returns an error and leaves the caller alive | `bif.c` `link/1` `res_no_proc` |
| `unlink_stops_propagation` | `unlink` stops exit propagation | `erl_proc_sig_queue.c` |
| `demonitor_stops_down` | `demonitor` stops the `DOWN` | `erl_proc_sig_queue.c` |
| `monitor_by_unregistered_name_fires_noproc` | `monitor(self, Name(unregistered))` fires immediate `DOWN(noproc)` | `bif.c:795-799` -> `local_process:` |
| `monitor_untraced_local_pid_fires_noproc` | `monitor(self, Pid(never_spawned))` fires immediate `DOWN(noproc)` | `bif.c:774-789` `local_process:` |
| `monitor_terminated_local_pid_fires_noproc` | `monitor(self, Pid(terminated))` fires immediate `DOWN(noproc)` | `bif.c:774-789` `local_process:` |
| `monitor_stale_incarnation_pid_fires_noproc` | `monitor(self, Pid(this_node, stale_creation))` fires immediate `DOWN(noproc)` with no wire traffic | `bif.c:806-818` `erts_this_dist_entry` branch |
| `monitor_by_registered_name_fires_down_on_target_exit` | `monitor(self, Name(registered))` fires `DOWN` with the reason on the resolved pid's exit | `bif.c` `monitor/2` BIF |
| `demonitor_by_name_stops_down` | `demonitor` stops a name-resolved monitor | `bif.c` `demonitor/2` BIF |
| `send_to_local_pid_delivers_message` | `send(LocalPid, Msg)` delivers `Msg` to the target's mailbox | `bif.c` `send_2` |
| `send_to_registered_name_delivers_to_pid` | `send(LocalName, Msg)` resolves the name and delivers `Msg` to the resolved pid | `bif.c` `send_2` via `erts_whereis_name` |
| `send_to_unregistered_name_fails` | `send(LocalName, Msg)` to an unregistered name returns an error (substrate-level analogue of OTP's `badarg`) | `bif.c` `send_2` resolution |
| `send_to_remote_pid_records_attempt` | `send(RemotePid, Msg)` accepts the fire-and-forget send and returns `Ok` | `bif.c` `send_2`; `dist.c` `erts_dsig_send` |
| `send_to_remote_name_records_attempt` | `send({Name, RemoteNode}, Msg)` accepts the fire-and-forget send and returns `Ok` | `bif.c` `send_2`; `dist.c` `erts_dsig_send` |
| `send_to_alias_ref_records_attempt` | `send(AliasRef, Msg)` accepts the fire-and-forget alias send and returns `Ok` | `dist.h` `DOP_ALIAS_SEND` |
| `spawn_local_named_name_collision_returns_error` | duplicate named spawn returns an error and leaves the original registration intact | substrate contract; `bif.c` `register_2` |
| `reply_gen_call_returns_ok` | `reply_gen_call` is infallible: the Mref and Alias paths both return `Ok` even when the caller node is not connected (fire-and-forget per `gen.erl:549-554`) | `gen.erl:549-554` `gen:reply/2` |
| `reply_spawn_request_returns_ok` | `reply_spawn_request` is infallible: the Accepted and Refused paths both return `Ok` even for an unknown ref (no stash entry is a no-op, not an error) | substrate contract; `erl_process.c:13099-13103` SPAWN_REQUEST opts |

#### Timer tier (`run_timers`) -- observed through return values

| Scenario | Rule | Source |
| -------- | ---- | ------ |
| `timer_ops_report_support_consistently` | a substrate is timer-capable on both `start_timer` + `cancel_timer` or neither (`TimerError::Unsupported` on both); a supported substrate cancels a just-armed timer with `Some(remaining_ms)` and reads `None` for an unknown ref | `erl_hl_timer.c` `return_info` (`am_false` iff `time_left < 0`) |

Delivery semantics (`tests/timer_delivery.rs`, stub reference only,
via the deterministic `advance_clock`): a wrapped timer fires as an
ordinary `{timeout, Ref, Msg}` send after the deadline (not before);
an unwrapped timer fires the bare message; cancel before the deadline
returns the remaining ms and prevents delivery; cancel after fire
reads `None` and does not re-deliver; a substrate that overrides
neither timer op inherits `TimerError::Unsupported`.

#### Deferred

None. The reply-tier deferral (`reply_gen_call` /
`reply_spawn_request`) is now closed -- both scenarios are in the
signal-tier table above.

### `StubSubstrate` and `EchoHost`

`StubSubstrate` exposes a typed `StubError`, records ops in a
shared `StubOpLog`, and tags each recorded op with a
`StubSubstrateOp` discriminant. Its identity / registry table is
faithful to the `Node` contract -- including the
remote-pid-reads-as-alive and stale-incarnation semantics -- so
`run_identity` pins it to the same spec the nodes run. Its
exit / link / `exit` ops are recorded no-ops:
delivering real signals is the real nodes' job.

Its **monitor table** is not a no-op, because host crates assert
against it. `monitor` records the target *and* the `from` it was
taken with; `demonitor` releases the row by ref. A monitor on a
target that is already gone -- a local pid the stub has no trace
of, a terminated pid, a stale-incarnation self pid, an
unregistered name -- records nothing, mirroring the rule the
signal tier pins for the real substrates (`bif.c`'s `monitor`
BIF, `local_process:` label). The stub delivers no `DOWN`, so it
models that rule's bookkeeping half only; the delivery half is
the signal tier's job. A monitor is released by `demonitor` and
by nothing else -- `terminate_local` does not silently drop the
rows targeting the dead pid, because dropping them would let a
host that never reacted to the (synthesised) `DOWN` read as if it
had.

The accessors: `monitor_ref` (most recent held monitor on a pid),
`monitor_refs` (all of them, arm order), `monitor_watcher` and
`monitor_target` (what a held ref was taken from / against),
`is_monitored`, `monitor_count` (the stub-tier analogue of a
node's monitor-registry length), and `noproc_monitor_ref` -- the
ref a `noproc`-answering monitor rode, so a test can synthesise
the `DOWN` a real substrate would have sent on it.

`EchoHost` is generic over `S: NodeSubstrate`. The
`cross_substrate` test drives one generic host function -- itself
generic, never naming a concrete substrate -- through both the
real `Node` and `StubSubstrate`, which is the seam's whole claim
made executable. Every `SubstrateEvent` variant is exercised: the
reply-bearing shapes (`GenCall`, `SysCall`, `SpawnRequest`) drive
the real reply seam (`reply_gen_call` / `reply_spawn_request`) and
both substrates observe the recorded reply op; the record-only
shapes (`Message`, `Cast`, `Exit`, `MonitorDown`, `NodeUp`,
`NodeDown`) assert the same observation lands on both.

### Re-exports

Every workspace type this crate's public surface hands back or
demands is nameable from the crate root, so a caller writing a
`ConformanceSubject` impl or asserting on the stub's op log needs
no direct dependency on the defining crate:

- `NodeSubstrate`, `SubstrateEvent`, `MonitorDownTarget` (from
  `erly-node-substrate`) -- the contract `EchoHost` is bounded on,
  the event `handle_event` takes, and the target carried by
  `EchoObservation::MonitorDown`.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.
- `Term` (from `erly-etf`) -- the payload of `Observed::Message`
  and the reasons the battery asserts on.
- `Atom`, `MonitorTarget`, `NodeName`, `Pid`, `Ref` (from
  `erly-symbols`) -- the identity vocabulary of `EchoHost::start` /
  `EchoHost::pid`, `EchoObservation::NodeUp`, `StubSubstrateOp`,
  and the stub's monitor accessors.

## Out of scope

### Out of domain (permanent)

- **Faithful signal delivery in `StubSubstrate`.** The stub does
  no real I/O; its exit / link / `exit` ops are
  recorded no-ops, and `monitor` records bookkeeping without ever
  firing a `DOWN`. Faithful delivery is the real nodes' job,
  exercised by their own realotp suites. Consequently the stub
  runs the identity and timer tiers of the battery, never the
  signal tier -- this is a deliberate property of a test double,
  not a gap. (The stub *does* carry a deterministic toy timer
  wheel -- `advance_clock` firing armed timers as recorded sends --
  because it is the erly-side timer-capable reference the real
  nodes lack; a fired timer is an ordinary send, which the stub
  already records faithfully, so this is not "faithful signal
  delivery" but the same op-log observation the stub is built on.)
- **A shared "process-rules core."** The conformance battery is
  the alternative to extracting the OTP exit / link / monitor
  rules into one sans-io core. That extraction was researched
  against a BYO-substrate runtime code and explicitly declined; see the
  by-design entry. This crate's job is to *guard* the
  independently-hand-rolled rules, not to host them.
- **Production use.** Everything here is `[dev-dependencies]`
  scaffolding. Nothing is intended to run in a shipped binary.

### Deferred (with engineering reason)

None. The reply-tier deferral (`reply_gen_call` /
`reply_spawn_request`) is closed; the two scenarios are now in the
signal-tier table above.

## Definition of done

- The ready bar is met: the crate is complete and fit for its
  declared purpose -- the executable `NodeSubstrate` spec
  (`run_identity` / `run_signals` / `run_all` over
  `ConformanceSubject`) plus the reference `StubSubstrate` test
  double and the `EchoHost` worked example.
- `Observed`, `DownTarget`, `ConformanceSubject`, `StubSubstrate`,
  `StubError`, `StubOpLog`, `StubSubstrateOp`, and `EchoHost` are the
  public surface, re-exported from the crate root, along with the
  foreign types those signatures speak in: `NodeSubstrate`,
  `SubstrateEvent`, `MonitorDownTarget` (from `erly-node-substrate`);
  `Term` (from `erly-etf`); `Atom`, `MonitorTarget`, `NodeName`, `Pid`,
  `Ref` (from `erly-symbols`) -- so no caller adds a direct dependency
  purely to name what it was handed. `DownTarget` is the
  enum carried by `Observed::Down { target: DownTarget }` to distinguish
  a monitored `Pid` from a monitored `Name`; callers matching
  `Observed::Down` need it to pattern-match on the target.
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
the callers, not by the battery itself.

## Test strategy

- This crate's own `tests/stub_conformance.rs` runs
  `run_identity` against `StubSubstrate`, pinning the stub to the
  same identity / registry spec the real nodes run rather than to
  whatever the nodes happen to do. It also pins the stub's
  monitor table directly -- `demonitor` releases the row, an
  unknown ref releases nothing, several monitors can be
  outstanding on one pid, `monitor` records its `from`, a
  dead-target monitor records nothing while its ref stays
  reachable, and a remote-pid monitor is recorded -- because the
  host crates' `cross_substrate` suites assert against that table
  and a silently wrong test double weakens every one of them.
- `tests/cross_substrate.rs` runs `EchoHost` over both a real
  `Node` and the stub through one generic host function, covering
  every `SubstrateEvent` shape (`GenCall`, `Message`, `Cast`,
  `Exit`, `MonitorDown`, `SysCall`, `SpawnRequest`, `NodeUp`,
  `NodeDown`) and asserting the same observation / reply was
  produced (the stub via its recorded op log, the `Node` via the
  trait call returning `Ok`).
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

1. **Does the signal-tier `observe` need to grow a message
   channel?** The cross-substrate *event-shape* coverage is now
   complete: `EchoHost` handles every `SubstrateEvent` variant and
   records an observation, and `tests/cross_substrate.rs` asserts
   each shape lands identically on both substrates through the
   host's own observation log. What stays open is whether the
   `run_signals` battery (which reads the per-node `observe`
   mailbox snapshot) should also assert on `send` /
   `reply_gen_call` round-trips at the signal tier, or whether the
   EchoHost-driven cross-substrate coverage is the right home for
   that. Resolves when a signal-tier message scenario is first
   needed; the EchoHost path is the current answer.

## Notes on design choices

- **Test-only crate over a `test-utils` feature on a node
  crate.** A feature on `erly-node-blocking` would contaminate
  its feature graph with the stub and battery; and the stub is
  consumed by *both* nodes plus the host crates, so it cannot
  live in either node. A separate test-support crate keeps
  the layer map clean and the production graph free of test
  scaffolding -- the same rationale as `erly-otp-harness`.
  (Separate does not mean unpublished: the crate is published
  so any `NodeSubstrate` implementor can dev-depend on it;
  layer exclusion is a distinct concern.)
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
