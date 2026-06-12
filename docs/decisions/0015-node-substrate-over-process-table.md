# 0015: NodeSubstrate over ProcessTable -- the in-process erly-host seam

Status: Accepted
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
