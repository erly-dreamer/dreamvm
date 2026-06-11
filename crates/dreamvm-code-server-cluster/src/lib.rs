//! `dreamvm-code-server-cluster`: cross-node hot code reload via a two-phase
//! commit (2PC) protocol -- the v0.5 D2 + D3 chunks.
//!
//! D2 ships the forward-reload 2PC base (prepare/commit/abort + bounded-prepare
//! self-abort). D3 adds, on top of the same machine:
//!
//! - **Canary routing / per-process version pin.** A process running old code at
//!   reload time stays on the OLD generation until it naturally transitions
//!   (fully-qualified call / `code_change`), exactly per BEAM. The pin is
//!   expressed through the existing two-version generation model -- the registry
//!   retains `old` across a commit -- plus an additive `Process::pinned_code_gen`
//!   field the driver sets; the machine never force-migrates an in-flight
//!   process.
//! - **Rollback (reverse 2PC).** [`ClusterReload::submit_rollback`] runs a second
//!   2PC that re-promotes the prior generation (`old` -> `curr`) via
//!   [`dreamvm_code_server::CodeServer::rollback_to_old`]. The old generation is
//!   still present until purged, so rollback is a swap, not a re-distribution.
//! - **Reverse-migration enforcement.** A rollback whose target node has no prior
//!   generation to revert to (so a down-migration is structurally impossible)
//!   FAILS LOUD: the participant emits [`ClusterReloadAction::ReverseMigrationFailed`]
//!   and votes error, aborting the whole rollback rather than half-reverting.
//! - **Purge-state gate at prepare (closes D2's `NotPurged` hole).** Both forward
//!   and rollback prepares take a [`SlotStatus`] from the driver so a `prepared`
//!   vote genuinely implies the per-node commit can install.
//!
//! # What this crate is
//!
//! DREAM v0.4 ships *single-node* hot reload: load a new module version into
//! the two-version registry ([`dreamvm_code_server::CodeServer`]) and drive the
//! sys-protocol `code_change/3` chain on affected gen_servers (the G3 path).
//! The v0.5 headline -- a 3-node cluster running Phoenix LiveView -- needs that
//! upgrade rolled out *cluster-wide* without dropping sessions. This crate is
//! the coordination layer that makes a per-node atomic swap into a cluster-wide
//! eventual one.
//!
//! The shape is classic 2PC, mirroring how `code:load_file`-style reload would
//! be serialised across nodes (this is *not* relup / `release_handler`; that is
//! off the v0.5 critical path):
//!
//! ```text
//!   Submit -> Validate -> Distribute -> Stage -> 2PC Commit
//!          -> per-process code_change -> Purge
//! ```
//!
//! 1. **Prepare (distribute + stage).** A *coordinator* (any node, exactly one
//!    per update, which serialises concurrent updates to the same module)
//!    gossips a `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}`
//!    to every node via the C3 broadcast fan-out. Each *participant* validates
//!    the bytecode locally (decode to IR via D1's loader), stages it (holds the
//!    parsed candidate -- it does NOT touch the live registry yet), and replies
//!    `{hot_reload_prepared, UpdateId, FromNode, ok | {error, Reason}}`.
//! 2. **Commit.** When the coordinator has collected `ok` from every expected
//!    participant, it gossips `{hot_reload_commit, UpdateId}`. Each participant
//!    atomically swaps the staged candidate into the live registry (the
//!    two-version [`dreamvm_code_server::CodeServer::load_module`] swap) and then
//!    sends the sys-protocol `{system, From, {change_code, Mod, OldVsn, Extra}}`
//!    to affected gen_server / supervisor / gen_statem processes -- the G3
//!    `code_change/3` chain, now driven cluster-wide.
//! 3. **Abort.** Any participant `{error, _}` on prepare, or a coordinator /
//!    peer loss (the C4 nodedown signal), gossips `{hot_reload_abort, UpdateId}`
//!    and every node rolls back its staging.
//! 4. **Bounded-prepare safety net.** A participant that reported `prepared`
//!    arms a deadline ([`ClusterReloadConfig::prepare_timeout`], default 60 s).
//!    If neither a commit nor an abort arrives before it elapses, the
//!    participant *self-aborts*: it rolls back its own staging and releases the
//!    slot. This is what prevents a partition from leaving a node stuck in
//!    `prepared` forever, holding the module slot hostage.
//!
//! # Sans-io: a pure state machine + an action list
//!
//! This crate is deliberately transport-agnostic. [`ClusterReload`] is a *pure*
//! state machine: feeding it events ([`submit`](ClusterReload::submit),
//! [`on_message`](ClusterReload::on_message), [`on_nodedown`](ClusterReload::on_nodedown),
//! [`tick`](ClusterReload::tick)) returns a `Vec` of [`ClusterReloadAction`]s
//! describing *what the node should do* -- broadcast a term, send a reply,
//! commit a staged module, drive `code_change`, roll back. It performs no I/O
//! and is not async.
//!
//! The *driver* -- the scheduler that owns the `dreamvm_node::DreamNode` (L9)
//! and the [`dreamvm_code_server::CodeServer`] (L7) -- executes those actions:
//! `Broadcast` translates to `DreamNode::broadcast` and the participant's
//! `ReplyToCoordinator` to `DreamNode::send_reg` (a directed REG_SEND to the
//! coordinator's registered cluster-server name -- the coordinator does not know
//! a remote pid, so the reply rides the registered name, not `DreamNode::send`);
//! `Commit` calls `CodeServer::load_module`; `DriveCodeChange` enqueues the sys
//! message. Wiring the driver onto a *live* multi-process cluster is G1's job;
//! D2 ships the state machine, the term codec, the per-node commit semantics,
//! and tests that drive the protocol with a constructed second participant.
//!
//! Splitting the state machine out as its own crate (rather than folding it into
//! `dreamvm-node`) keeps the coordination logic pure and unit-testable without
//! standing up real sockets, gives it its own scope doc (ADR 0005), and keeps
//! the already-large node coordinator focused on the pool + routing.
//!
//! It sits at layer 9 by *placement*, not by a dependency edge: this crate has
//! ZERO dependency on `dreamvm-node` -- it is a pure sans-io machine that names
//! neither the transport nor the nodedown signal as a type. Its own Cargo deps
//! top out at `dreamvm-code-server` (L7) and `dreamvm-loader` (L4) downward. The
//! L9 pin is so it lives alongside the G1 driver that *will* own `dreamvm-node`
//! (the gossip transport + the nodedown abort signal); there is no same-layer
//! DAG edge to `dreamvm-node` today.
//!
//! # OTP citations
//!
//! - 2PC reload shape (Submit/Validate/Distribute/Stage/Commit/code_change/Purge)
//!   and the bounded-prepare self-abort: the DREAM hot-reload-protocol design
//!   (`~/projects/dreamvm-docs/`), itself grounded in OTP's staged code index.
//! - Staged-then-committed code index: `erts/emulator/beam/beam_load.c`
//!   `finalize_code` / `code_ix.c` (`erts_start_staging_code_ix` ->
//!   `erts_commit_staging_code_ix`). DREAM's "stage the candidate, commit on
//!   all-prepared" mirrors start-staging / commit-staging.
//! - `code:load_file/1` load semantics: `lib/kernel/src/code.erl` and
//!   `code_server.erl::load_code/4` (the two-version swap
//!   [`CodeServer`](dreamvm_code_server::CodeServer) already
//!   implements).
//! - `sys:change_code/4` -> `gen_server:system_code_change/4` ->
//!   `Module:code_change/3`: `lib/stdlib/src/sys.erl` (`do_change_code/5`) and
//!   `lib/stdlib/src/gen_server.erl:2667`. The G3 chain D2 fans out cluster-wide.
//! - Broadcast-to-all-connected propagation: `lib/kernel/src/net_kernel.erl` /
//!   `global` walk the connection set; `DreamNode::broadcast` is that leg.

pub mod codec;
pub mod machine;

pub use codec::{
    CODE_SERVER_CLUSTER_NAME, ClusterReloadMsg, MsgDecodeError, PrepareResult, decode_message,
    encode_message,
};
pub use machine::{
    ClusterReload, ClusterReloadAction, ClusterReloadConfig, ClusterReloadError,
    CodeChangeDirection, Role, SlotStatus, UpdateId,
};
