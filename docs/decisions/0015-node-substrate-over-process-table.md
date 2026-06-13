# 0015: NodeSubstrate over ProcessTable -- the in-process erly-host seam

Status: Accepted (seam-hardening amendment 2026-06-12, below)
Date: 2026-06-12

## Context

DREAM's north star (ADR 0011, `docs/stewardship/erly-boundary.md`) is a
single binary where erly's OTP-service hosts run on DREAM's VM substrate.
erly built the mechanism: `erly_node_substrate::NodeSubstrate`, a sans-io
trait the host crates (supervisor, gen_server, pg, global, code, io,
net_kernel, erpc, file) target instead of a concrete erly node (erly ADR
0034). erly's own module doc names "a bring-your-own cooperative scheduler
(DREAM)" as a target implementor. DREAM's half -- a `NodeSubstrate` impl
over its `ProcessTable` -- was never built.

A 2026-06-12 build investigation
(`docs/process/file-server-2-host-investigation.md`) hit this gap head-on
trying to register `file_server_2` (erly's `FileHost`). The findings:

- No DREAM `NodeSubstrate` impl exists; pg only *looks* like a precedent.
  pg intercepts `pg:*` at the BIF layer and calls its host over a command
  channel + `oneshot`; it never delivers a `{Tag, Reply}` into a DREAM
  caller's mailbox. `file_server_2` is the opposite: `file.erl` does
  `gen_server:call(file_server_2, Req)` and blocks on `receive {Tag,
  Reply}`.
- erly's `reply_gen_call` routes over a dist-peer transport a DREAM-local
  caller has no path to; the call would hang.
- `RustProcess::handle_message` has no reply target; the scheduler does
  not drive `RustProcessHost` at all.

So a `SupervisedFileHost` clone of `SupervisedPgHost` cannot work. The
correct seam is the keystone DREAM has deferred: the `NodeSubstrate` impl
over `ProcessTable`. It is generic -- it unblocks every in-process erly
host, not just file -- which is the justification for building it rather
than a one-off file adapter. Full design:
`docs/design/node-substrate-over-process-table.md`.

The decisive runtime constraint is ADR 0014: `ProcessTable` is owned by
the `Scheduler` by value, one per scheduler thread, lock-free, never
shared. The erly host loop runs as a tokio task (the proven
`SupervisedPgHost` topology). A tokio task therefore cannot hold
`&mut ProcessTable`; the reply must cross back to the owning scheduler as
a queued effect.

## Decision

**DREAM implements `erly_node_substrate::NodeSubstrate` over its
`ProcessTable` in a new `dreamvm-node-substrate` crate, split into a
tokio-side push-only `NodeSubstrate` impl (`DreamSubstrateTx`) and a
scheduler-side per-slot drain that applies the queued effects under the
scheduler's `&mut ProcessTable`.** Specifically:

1. **`reply_gen_call` enqueues into the caller's mailbox.** It builds the
   wire reply (`{Mref, Reply}` for the local tag, the alias-routed form
   for `[alias|Mref]`) and delivers it via `ProcessTable::send` into
   `envelope.from_pid`'s mailbox, plus a `pending_wakeups` entry. This is
   the local-delivery analogue of erly's peer-transport reply -- no dist
   transport, no `BifReturn::Trap`. The parked BEAM caller's
   `receive {Tag, Reply}` matches and resumes (the K1 caller-side
   decision holds).

2. **`spawn_local_named` registers the host in DREAM's `ProcessTable`.**
   Via `register_name`, so DREAM's `whereis` resolves `file_server_2` --
   closing the disjoint-name-table gap. Every `NodeSubstrate` op maps
   onto an existing `ProcessTable` / dist-queue primitive (the full
   table is in the design doc).

3. **Two-half drive model (ADR-0014-safe).** `DreamSubstrateTx` runs in
   the tokio host task and pushes typed `HostOp`s (Reply / Send /
   Register / Monitor / ...) onto a `std::sync::mpsc`; the scheduler
   holds the receiver and drains it at the slot boundary (alongside the
   existing `deliver_async_io_messages` / `drain_dist_inbox` drains),
   applying each under its `&mut ProcessTable`. This is the proven
   async-task-feeds-`std::mpsc` bridge (`PgHostEvents`, A7 socket
   delivery). At N>1 an `HostOp::Reply` routes to the caller's home
   scheduler via the ADR-0014 cross-scheduler inbox; at N=1 it is a
   direct `table.send`.

4. **The erly host is not a `RustProcess`; its supervisor is.** The
   `RustProcess` (in `dreamvm-host-runtime`, reusing the `SupervisedPgHost`
   shape) owns the tokio task running the erly `FileHost`'s
   `recv().await` + `handle_mailbox_event` loop. `RustProcess` keeps its
   minimal lifecycle surface; the reply path is the `HostOp` channel, not
   a `handle_message` return value. The schedulable-rust-process-entity
   model (`rust-first-class`) is sequenced-later, not v0.6.

5. **Generic by construction.** `DreamSubstrateTx` implements the whole
   trait and handles the whole `SubstrateEvent` surface, so the same seam
   serves code / global / io / supervisor / erpc. The marginal cost of
   each next host is its erly host crate + a drive task.

6. **erly boundary held.** erly owns the trait, the host loops, the OTP
   semantics; DREAM owns the `ProcessTable`, the supervision, the drain.
   Identity stays canonical in `erly-symbols` (ADR 0004); the substrate
   converts `erly_etf::Term` <-> `dreamvm_term::Term` via the existing
   `dreamvm-etf` conv. A genuine trait-surface gap routes through the
   erly agent-pool, never a fork.

7. **Chunk sequence.** C1 crate + `DreamSubstrateTx` (+ `reply_gen_call`
   term construction); C2 scheduler `HostOp` drain; C3 file-host drive
   task + supervisor registering `file_server_2`; C4 real-`.beam`
   round-trip smoke (the ADR-0008 differential anchor, un-ignoring the
   `file_io_server_probe` test); C5 (follow-on) the
   `erly-node-substrate-conformance` hook. Each preflight-green.

## Consequences

### Positive

- Unblocks Chain A (`file_server_2` -> rebar3, dialyzer, ct_run, dets,
  mnesia, `file:path_consult/2`, the `file_io_server` device path).
- Builds the generic in-process-host seam once: code / global / io /
  supervisor / erpc reuse it. It is DREAM's north-star convergence seam
  (ADR 0011), so the keystone is laid for the Rust-native OTP services.
- Reuses proven mechanisms (the `SupervisedPgHost` supervision shape, the
  slot-boundary drain, the `dreamvm-etf` conv), concentrating new surface
  in the substrate impl + one drain step.
- ADR-0014-safe from day one: the reply is a queued effect applied under
  the owning scheduler's `&mut`, generalising cleanly to N>1.

### Negative / risks accepted

- **One-slot reply latency.** A `gen_server:call` reply lands one
  scheduler slot after the host task replies. BEAM-faithful (the reply is
  an async message) and identical to the existing drains, but it must not
  be "optimised" into a `Handle::block_on` on the scheduler thread (the
  stewardship ban). Documented to prevent regression.
- **Push-only snapshot reads.** `whereis` / `is_process_alive` on the
  tokio side answer from a snapshot of the host's own names. Sufficient
  for `file_server_2`; a host needing an authoritative cross-process read
  mid-turn must add the request/`oneshot` channel (the `PgHostHandle`
  shape). The escape hatch stays visible so the next host adds it cleanly
  rather than reaching for a lock.
- **Term-conversion fidelity.** Every reply crosses the etf boundary; the
  file reply set (binaries, `{error, Posix}`, `#file_info{}`) must
  round-trip exactly. The C4 differential fixture is the guard.

### Neutral

- The scope doc (`docs/crates/dreamvm-node-substrate.md`) pre-decided the
  what/why per ADR 0005; this ADR + the design doc decide the how. The
  doc's "projected layer 7+" finalizes to a concrete number against
  `layer_map` at implementation time.

## Amendment (2026-06-12): seam-hardening decisions

C1-C4 landed `file_server_2`. Exercising the seam with real code
surfaced three questions the original chunk sequence flagged but
deferred. Each is decided here; the full reasoning, source citations, and
the C5+ roadmap live in the design doc's "Seam-hardening decisions"
section. This amendment is the binding record.

1. **The host shares the table's `PidGenerator` (fixed now, chunk C6).**
   `DreamSubstrateTx` minted self-pids from a *separate*
   `Arc<PidGenerator>` than the table owns by value; the two have
   independent atomic counters and would mint colliding `ErlPid`s. Inert
   for `file_server_2` (it never uses its self-pid -- the name binds to
   the real supervisor pid), but a latent identity-corruption class the
   moment a host uses its minted pid (erpc, supervisor). **Decision:**
   make `ProcessTable` hold `Arc<PidGenerator>`, expose
   `ProcessTable::arc_pid_gen()` / `Scheduler::arc_pid_gen()` (mirroring
   `arc_atom_table()`), and feed `SubstrateWiring` from it. `next(&self)`
   is already atomic, so the `Arc` shares the counter with no locking and
   no API change; ADR 0014's by-value-table rule is unaffected (the
   generator is a pure counter, not runtime state -- the same status as
   the shared `Arc<AtomTable>`). Fixed now (not trigger-gated) because the
   trigger is the next host and the bug is silent corruption.

2. **Widen the two reserved `HostOp` seams; the trait changes only for
   spawn reply.** C2 reserved remote `HostOp::Send` and `HostOp::SpawnReply`
   with sentinel `from`/`to` pids the `NodeSubstrate` trait does not carry.
   **Decision (2a):** widen `HostOp::Send` to carry `from: Pid` filled with
   the host's own pid -- a pure DREAM change, *no* erly change, because the
   trait's `send(target, msg)` is correctly senderless (hosts embed the
   reply target in the payload, and the dist `From` is the host process
   itself). **Decision (2b):** the erpc host's `reply_spawn_request` forces
   an erly trait change. OTP's `{DOP_SPAWN_REPLY, Ref, To, Flags, From}`
   needs the requester pid as `To`; it is unrecoverable from the ref, and
   the sentinel would hang the requester's `receive {spawn_reply, ...}` --
   the exact failure this seam exists to kill, on the cluster path.
   Threading it through an internal `Ref -> Pid` stash is rejected as
   hidden coupling. **The erly change** (routed through the erly agent-pool,
   not edited here): add a `requester: &Pid` parameter to
   `NodeSubstrate::reply_spawn_request`, updating the conformance harness
   and both erpc host call sites. It lands paired with the DREAM erpc-host
   chunk (C9) so the seam is never half-widened.

3. **Downstream host ordering (the C5+ roadmap).** Sequence the remaining
   six in-process hosts by unblocking-value-per-seam-cost: C5 conformance
   hook (gate) -> C6 pidgen fix -> Tier 1 pure-`'$gen_call'` hosts that
   need no new seam (C7 code, C8 io) -> Tier 2 cluster hosts that each
   force exactly one new capability (**C9 erpc -- LANDED -- forced 2b: the
   widened `HostOp::SpawnReply { requester }` + the 3-arg
   `reply_spawn_request` + the real-requester C2 drain arm (sentinel deleted),
   driving erly's `ErpcHost` via `SupervisedErpcHost`; the C-series closer**;
   **C10 global -- LANDED
   -- forced the `SubstrateQuery` request/reply escape hatch for authoritative
   `is_process_alive`/`whereis` and resolved the C5 GAP 2 name-target monitor
   DOWN object + noproc**; **C11 net_kernel -- LANDED -- forced
   nodeup/nodedown forwarding: the scheduler's dist `NodeUp`/`NodeDown`
   drain forwards a substrate-event sentinel into the registered
   `net_kernel` host mailbox, additive to the existing emulator
   `monitor_nodes` fan-out**)
   -> Tier 3 C12 supervisor + gen_server, the convergence payoff. **pg
   stays at the BIF layer and is not on this seam** (it never crosses the
   mailbox-reply boundary). Full table + per-host seam delta in the design
   doc.

## References

- `docs/design/node-substrate-over-process-table.md` -- the full design
  (this ADR is the core commitment).
- `docs/process/file-server-2-host-investigation.md` -- the gap analysis.
- `docs/crates/dreamvm-node-substrate.md` -- the pre-existing scope doc.
- ADR 0011 (north star), ADR 0014 (multi-scheduler runtime: per-scheduler
  lock-free `ProcessTable`), ADR 0004 (identity types), ADR 0008
  (differential testing), ADR 0005 (scope-doc precedence).
- erly: `erly-node-substrate/src/{substrate,event,value_types,lib}.rs`
  (the trait, the `SubstrateEvent` surface, `GenCallEnvelope`);
  erly ADR 0034 (the seam); `erly-file-host-{core,tokio}`.
- DREAM: `crates/dreamvm-process/src/table.rs` (`send`, `register_name`,
  `whereis_name`, `deliver_send`, `exit_process`),
  `crates/dreamvm-sched/src/lib.rs:338` (`Scheduler` owns `ProcessTable`),
  `crates/dreamvm-sched/src/run_loop/mod.rs:185-207` (slot-boundary
  drains), `crates/dreamvm-rust-process/src/{trait_def,host,spawn}.rs`,
  `crates/dreamvm-host-runtime/src/{lib,task}.rs` (`SupervisedPgHost`),
  `crates/dreamvm-etf/src/conv.rs` (term conversion).
- OTP: `lib/stdlib/src/gen.erl:240-282` (`'$gen_call'` envelope +
  `{Tag, Reply}`), `lib/kernel/src/file_server.erl`,
  `lib/kernel/src/file.erl`.
