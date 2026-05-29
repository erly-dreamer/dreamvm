//! The 2PC cluster-reload state machine.
//!
//! [`ClusterReload`] is a *pure* (sans-io, non-async) state machine that
//! coordinates one cross-node hot reload at a time. It plays both roles:
//!
//! - **Coordinator** (one node per update): submits the update, broadcasts the
//!   `prepare`, tallies `prepared` replies from the expected PEER participants,
//!   broadcasts `commit` once every expected participant prepared, and
//!   broadcasts `abort` on any error or peer loss.
//! - **Participant** (every node): on `prepare` it validates + stages the
//!   candidate and replies; on `commit` it installs the staged version and
//!   drives `code_change`; on `abort` (or the bounded-prepare timeout) it rolls
//!   back.
//!
//! # Driver contract: one machine per role, including the coordinator's node
//!
//! A single `ClusterReload` instance plays exactly ONE role for a given update.
//! There is no in-instance loopback: `submit` only emits a `Broadcast`, and the
//! transport (`DreamNode::broadcast`) fans out to peers only -- it never delivers
//! the coordinator's own `prepare` back to itself. So the coordinating instance
//! never self-stages, and `expected` is the set of PEER participant nodes only.
//!
//! If the coordinator NODE also runs the new code (the usual case), its own copy
//! is staged + committed by a SEPARATE participant `ClusterReload` instance that
//! the G1 driver runs locally on that node, fed the same `prepare`/`commit`/
//! `abort` the driver would have sent over the wire. The integration test models
//! exactly this: `coord` (the coordinating instance) plus `part_a` (the
//! coordinator node's own participant instance) and `part_b` (the second node).
//! Wiring that local hand-off is the driver's (G1's) job.
//!
//! Feeding it events returns [`ClusterReloadAction`]s the driver executes.
//! Nothing here touches a socket, the `dreamvm_node::DreamNode` pool, or the
//! [`dreamvm_code_server::CodeServer`] registry directly -- the driver maps
//! actions onto those. The one concession to "doing work" is prepare-side
//! *validation*: the state machine decodes the candidate bytecode via
//! [`dreamvm_loader::parse_beam`] so a malformed module is rejected before it is
//! ever staged. Decoding is pure (bytes in, `ModuleRepr` out), so the state
//! machine stays sans-io.
//!
//! # Staging without a parallel registry slot
//!
//! "Stage" here means: hold the validated candidate (`module` name + parsed
//! `ModuleRepr` + raw bytes) inside this state machine until commit. It does NOT
//! add a third slot to [`dreamvm_code_server::CodeServer`] (which would risk
//! desyncing with `curr`/`old`). On commit the driver lowers the staged
//! `ModuleRepr` to IR and calls the existing two-version
//! [`dreamvm_code_server::CodeServer::load_module`] swap -- the atomic per-node
//! install. On abort the staged candidate is simply dropped. This mirrors OTP's
//! staged code index (`code_ix.c`): a candidate lives in the staging index and
//! is promoted by `erts_commit_staging_code_ix`, never half-installed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_loader::ModuleRepr;
use thiserror::Error;

use crate::codec::{ClusterReloadMsg, PrepareResult};

/// Per-update correlation id allocated by the coordinator.
///
/// # Driver contract: ids must be unique (a monotonic counter is the simplest)
///
/// The coordinator/driver MUST allocate a fresh `UpdateId` per update and never
/// reuse one. The state machine is correct *given* unique ids: it correlates
/// `prepared`/`commit`/`abort` by id and ignores replies whose id does not match
/// the in-flight update. If an id were reused, a stale `prepared` reply from an
/// earlier update could count toward a new update's tally. A monotonic counter
/// satisfies this and stays well under `i64::MAX` (the wire encoding goes through
/// `Repr::Int`, an i64 -- see `codec::update_id_term`).
pub type UpdateId = u64;

/// Which role this node plays for the current update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// This node initiated the update and is tallying replies.
    Coordinator,
    /// This node is following a coordinator on another (or the same) node.
    Participant,
}

/// Tunable knobs for the 2PC state machine.
#[derive(Debug, Clone)]
pub struct ClusterReloadConfig {
    /// How long a participant that reported `prepared` waits for a commit/abort
    /// before self-aborting (the bounded-prepare safety net). Default 60 s.
    ///
    /// OTP analogue: there is no single OTP timer here -- this is the DREAM
    /// hot-reload-protocol's partition-safety net so a `prepared` node never
    /// holds the staging slot hostage forever.
    pub prepare_timeout: Duration,
}

impl Default for ClusterReloadConfig {
    fn default() -> Self {
        Self {
            prepare_timeout: Duration::from_secs(60),
        }
    }
}

/// An instruction the driver must carry out.
///
/// The state machine emits these; the L9 driver (which owns the
/// `dreamvm_node::DreamNode` and [`dreamvm_code_server::CodeServer`]) executes
/// them. Keeping the staged `ModuleRepr` inside [`ClusterReloadAction::Commit`]
/// lets the driver lower it to IR (with its atom table + BIF resolver) and call
/// the two-version swap, without this crate naming the IR-lowering surface.
#[derive(Debug)]
pub enum ClusterReloadAction {
    /// Gossip `term` to the cluster-server name on every peer
    /// (`DreamNode::broadcast`). The coordinator's prepare/commit/abort legs.
    Broadcast {
        /// The encoded 2PC message.
        msg: ClusterReloadMsg,
    },
    /// Send `term` back to the coordinator node only (`DreamNode::send` to the
    /// coordinator's cluster-server name). The participant's `prepared` reply.
    ReplyToCoordinator {
        /// The coordinator node name to reply to.
        coordinator_node: String,
        /// The encoded reply.
        msg: ClusterReloadMsg,
    },
    /// Atomically install the staged candidate into the two-version registry
    /// (`CodeServer::load_module` after the driver lowers `repr` to IR). This is
    /// the per-node commit -- the atomic swap.
    Commit {
        /// The module name being installed.
        module: String,
        /// The validated loader representation to lower + install.
        repr: Arc<ModuleRepr>,
        /// The raw `.beam` bytes (retained for `module_info` / re-staging).
        bytecode: Vec<u8>,
        /// Optional migration-function name carried from the prepare, used to
        /// drive `code_change` (and the reverse migration on a rollback).
        migration_fn: Option<String>,
    },
    /// After a successful [`ClusterReloadAction::Commit`], drive the sys-protocol
    /// `code_change/3` chain on the affected processes for `module`.
    ///
    /// The driver sends `{system, From, {change_code, Module, OldVsn, Extra}}`
    /// to each gen_server / supervisor / gen_statem running `module` (the G3
    /// chain). D2 emits the intent; which processes are "affected" and the
    /// per-process suspend/resume bracketing is the driver's (G1's) wiring.
    DriveCodeChange {
        /// The reloaded module whose processes must run `code_change/3`.
        module: String,
        /// The `Extra` term passed to `code_change/3` (the migration tag); the
        /// `MigrationFn` from the prepare, or `undefined`.
        migration_fn: Option<String>,
        /// Whether this is a forward upgrade or a reverse (downgrade) migration.
        ///
        /// For [`CodeChangeDirection::Down`] the driver passes `OldVsn =
        /// {down, Vsn}` to `code_change/3`, matching OTP's downgrade convention
        /// (`gen_server.erl::system_code_change/4` -> `Module:code_change/3` with
        /// `OldVsn :: term() | {down, term()}`). A callback that returns anything
        /// other than `{ok, NewState}` REJECTS the migration; the driver MUST
        /// surface that loudly (see [`ClusterReloadAction::ReverseMigrationFailed`]).
        direction: CodeChangeDirection,
    },
    /// D3 rollback commit: re-promote the prior generation of `module` in the
    /// two-version registry (`CodeServer::rollback_to_old`), reversing a prior
    /// hot-reload upgrade. Emitted on a `rollback_commit`, paired with a
    /// [`ClusterReloadAction::DriveCodeChange`] in the `Down` direction.
    ///
    /// The driver MUST check the [`dreamvm_code_server::RollbackResult`]: a
    /// `NoPriorGeneration` means there was nothing to roll back to and the
    /// rollback FAILED -- the driver surfaces it loudly rather than leaving the
    /// node on the broken current version. (The prepare phase already votes
    /// against this case, so by commit it should not occur; the driver-side check
    /// is the belt-and-braces invariant.)
    RollbackCommit {
        /// The module whose prior generation is re-promoted.
        module: String,
        /// The down-migration function name, or `None` == `undefined`.
        migration_fn: Option<String>,
    },
    /// Drop the staged candidate for `update_id` and release the slot (abort or
    /// bounded-prepare self-abort). No registry mutation -- nothing was
    /// installed.
    Rollback {
        /// The update being rolled back.
        update_id: UpdateId,
    },
    /// A rollback could not be reverse-migrated and was REJECTED loud (D3).
    ///
    /// Emitted by a participant when a `rollback_prepare` cannot be honoured: the
    /// node has no `old` generation to revert to (so a reverse migration is
    /// structurally impossible). Per the resilience doc, a non-reverse-migratable
    /// downgrade must fail loudly rather than silently leaving the cluster in a
    /// half-rolled-back state. The driver logs/raises on this; the participant
    /// also replies `{error, Reason}` so the coordinator aborts the whole
    /// rollback.
    ReverseMigrationFailed {
        /// The update (rollback) that was rejected.
        update_id: UpdateId,
        /// The module that could not be reverse-migrated.
        module: String,
        /// Why the reverse migration is impossible (atom-friendly).
        reason: String,
    },
}

/// Which direction a `code_change/3` drive runs: a forward upgrade or a reverse
/// (downgrade) migration. See [`ClusterReloadAction::DriveCodeChange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeChangeDirection {
    /// Forward upgrade: `OldVsn` is the prior version term.
    Up,
    /// Reverse downgrade: `OldVsn` is `{down, Vsn}` (OTP downgrade convention).
    Down,
}

/// Errors from driving the state machine.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ClusterReloadError {
    /// A new update was submitted while one is already in flight. The 2PC
    /// serialises one update at a time (OTP's purger serialises too); the driver
    /// must wait for the in-flight one to commit/abort.
    #[error("a cluster reload is already in flight (update {0}); one at a time")]
    AlreadyInFlight(UpdateId),
}

/// The per-node code-slot status the driver supplies at prepare time.
///
/// This is what closes D2's commit-time `NotPurged` partial-commit hole: the
/// participant validates not just that the candidate *decodes* but that the
/// per-node install can actually commit. The driver queries its `CodeServer`
/// ([`dreamvm_code_server::CodeServer::can_load`] for a forward reload,
/// the presence of an `old` generation for a rollback) and passes the verdict
/// in. A `prepared` vote then truly implies "this node can commit" -- the 2PC
/// safety property holds.
///
/// `ClusterReload` is sans-io and holds no `CodeServer` reference, so the slot
/// status must be supplied by the driver; this enum is that injection point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotStatus {
    /// The target module slot can accept the operation:
    /// - forward reload: `CodeServer::can_load` is true (the `old` slot is free,
    ///   so the install will not `NotPurged`);
    /// - rollback: an `old` generation is present to revert to.
    Ready,
    /// The target slot cannot accept the operation:
    /// - forward reload: both `curr` and `old` are occupied (commit would
    ///   `NotPurged`); the participant votes `{error, not_purged}`;
    /// - rollback: no `old` generation to revert to; the participant votes
    ///   `{error, no_reverse_migration}` and emits `ReverseMigrationFailed`.
    Blocked,
}

/// What a staged (prepared) participant is committed to do.
#[derive(Debug, Clone)]
enum StagedKind {
    /// A forward reload: the validated candidate to install on commit.
    Forward {
        repr: Arc<ModuleRepr>,
        bytecode: Vec<u8>,
    },
    /// A reverse migration (rollback): re-promote the prior generation on commit.
    /// No candidate bytecode -- the `old` generation is already in the registry.
    Rollback,
}

/// The payload-free discriminant of [`StagedKind`], used to match a `commit` to
/// a forward staging and a `rollback_commit` to a rollback staging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedKindTag {
    Forward,
    Rollback,
}

/// The validated candidate a participant holds between prepare and commit.
#[derive(Debug, Clone)]
struct Staged {
    module: String,
    migration_fn: Option<String>,
    kind: StagedKind,
    /// The coordinator node that sent the `prepare`. Retained so a participant
    /// can fast-path self-abort when *that* node goes down (the bounded-prepare
    /// timer remains the catch-all for losses it cannot attribute).
    coordinator: Option<String>,
}

impl Staged {
    fn kind_tag(&self) -> StagedKindTag {
        match self.kind {
            StagedKind::Forward { .. } => StagedKindTag::Forward,
            StagedKind::Rollback => StagedKindTag::Rollback,
        }
    }
}

/// Whether a coordinating instance is driving a forward reload or a rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoordKind {
    Forward,
    Rollback,
}

/// The per-update phase, distinct per role.
#[derive(Debug)]
enum Phase {
    /// No update in flight.
    Idle,
    /// Coordinator: prepare broadcast, awaiting `prepared` from each expected
    /// node. `prepared_ok` accumulates node names that replied `ok`.
    ///
    /// The candidate payload (module name, bytecode, migration fn) is NOT
    /// retained here: it was broadcast in full by the prepare and lives in each
    /// participant's staging. The coordinator only tracks the tally.
    Coordinating {
        update_id: UpdateId,
        /// Whether this coordination drives a forward reload or a reverse
        /// rollback -- determines whether all-prepared broadcasts a `commit` or a
        /// `rollback_commit`.
        kind: CoordKind,
        /// PEER node names we expect a `prepared` from -- the connected
        /// participants the `prepare` was broadcast to. This does NOT include
        /// the coordinator's own node: a coordinating instance never self-stages
        /// (there is no loopback), so it has no `prepared` of its own to tally.
        /// The coordinator node's own copy is driven by a separate participant
        /// instance (see the module-level "Driver contract").
        expected: Vec<String>,
        /// Node names that replied `prepared, ok`.
        prepared_ok: Vec<String>,
    },
    /// Participant: candidate staged, awaiting commit/abort. Carries the
    /// self-abort deadline (the bounded-prepare safety net).
    Prepared {
        update_id: UpdateId,
        staged: Staged,
        deadline: Instant,
    },
}

/// One cross-node hot reload's 2PC state machine.
///
/// Construct with [`ClusterReload::new`], feed it events, execute the returned
/// actions. See the [`crate`] and [`machine`](self) docs for the protocol.
pub struct ClusterReload {
    /// This node's name, used as `FromNode` in this instance's `prepared`
    /// replies when it plays the participant role.
    local_node: String,
    config: ClusterReloadConfig,
    phase: Phase,
}

impl ClusterReload {
    /// Create an idle state machine for `local_node`.
    pub fn new(local_node: impl Into<String>, config: ClusterReloadConfig) -> Self {
        Self {
            local_node: local_node.into(),
            config,
            phase: Phase::Idle,
        }
    }

    /// Whether an update is currently in flight (coordinating or prepared).
    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    /// The role this node currently plays, or `None` when idle.
    pub fn role(&self) -> Option<Role> {
        match self.phase {
            Phase::Idle => None,
            Phase::Coordinating { .. } => Some(Role::Coordinator),
            Phase::Prepared { .. } => Some(Role::Participant),
        }
    }

    // -----------------------------------------------------------------------
    // Coordinator entry point
    // -----------------------------------------------------------------------

    /// Submit a new update as the coordinator: broadcast the prepare.
    ///
    /// `expected` is the set of PEER participant node names the coordinator
    /// broadcasts the `prepare` to and tallies `prepared` replies from -- the
    /// connected peers at submit time. It does NOT include the coordinator's own
    /// node: this instance only coordinates (it never self-stages, as there is no
    /// loopback through `submit`). If the coordinator node also runs the new code,
    /// its own copy is staged + committed by a separate participant
    /// `ClusterReload` instance the driver runs locally (see the module-level
    /// "Driver contract"). Coordinator-side prepare timeout is a D3 refinement --
    /// the bounded-prepare net is on the participant side, which is where a stuck
    /// `prepared` is dangerous.
    ///
    /// Returns the prepare broadcast action, or [`ClusterReloadError::AlreadyInFlight`]
    /// if an update is already running (the 2PC serialises one at a time).
    pub fn submit(
        &mut self,
        update_id: UpdateId,
        module: impl Into<String>,
        bytecode: Vec<u8>,
        migration_fn: Option<String>,
        expected: Vec<String>,
    ) -> Result<Vec<ClusterReloadAction>, ClusterReloadError> {
        if let Some(in_flight) = self.in_flight_id() {
            return Err(ClusterReloadError::AlreadyInFlight(in_flight));
        }
        let module = module.into();
        self.phase = Phase::Coordinating {
            update_id,
            kind: CoordKind::Forward,
            expected,
            prepared_ok: Vec::new(),
        };
        Ok(vec![ClusterReloadAction::Broadcast {
            msg: ClusterReloadMsg::Prepare {
                update_id,
                module,
                bytecode,
                migration_fn,
            },
        }])
    }

    /// Submit a cluster-wide ROLLBACK as the coordinator: broadcast a
    /// `rollback_prepare` (D3 reverse 2PC).
    ///
    /// Use this to undo a hot reload that was committed cluster-wide but must be
    /// reverted (a post-commit failure signal, or an operator/automated
    /// rollback). The prior generation is still present in every node's
    /// two-version registry (until purged), so the rollback re-promotes `old` ->
    /// `curr` rather than re-distributing bytecode. `migration_fn` names the
    /// down-migration (`code_change({down, Vsn}, State, Extra)`).
    ///
    /// `expected` is the set of PEER participant nodes, same contract as
    /// [`submit`](Self::submit). `update_id` MUST be fresh (a rollback is a new
    /// 2PC update, not a re-use of the forward update's id).
    ///
    /// Returns the rollback-prepare broadcast, or
    /// [`ClusterReloadError::AlreadyInFlight`] if an update is already running.
    pub fn submit_rollback(
        &mut self,
        update_id: UpdateId,
        module: impl Into<String>,
        migration_fn: Option<String>,
        expected: Vec<String>,
    ) -> Result<Vec<ClusterReloadAction>, ClusterReloadError> {
        if let Some(in_flight) = self.in_flight_id() {
            return Err(ClusterReloadError::AlreadyInFlight(in_flight));
        }
        let module = module.into();
        self.phase = Phase::Coordinating {
            update_id,
            kind: CoordKind::Rollback,
            expected,
            prepared_ok: Vec::new(),
        };
        Ok(vec![ClusterReloadAction::Broadcast {
            msg: ClusterReloadMsg::RollbackPrepare {
                update_id,
                module,
                migration_fn,
            },
        }])
    }

    // -----------------------------------------------------------------------
    // Inbound message dispatch (both roles)
    // -----------------------------------------------------------------------

    /// Handle an inbound decoded 2PC message.
    ///
    /// `from_node` is the peer the message arrived from (for `prepare` it is the
    /// coordinator we must reply to). `now` is the current monotonic time, used
    /// to arm the participant's bounded-prepare deadline. `slot` is the driver's
    /// per-node code-slot status for the target module (see [`SlotStatus`]); it
    /// gates the prepare votes (forward + rollback) so that a `prepared` reply
    /// truly implies the per-node commit can succeed. For non-prepare messages
    /// (`prepared`, `commit`, `abort`, `rollback_commit`) `slot` is ignored.
    pub fn on_message(
        &mut self,
        msg: ClusterReloadMsg,
        from_node: &str,
        now: Instant,
        slot: SlotStatus,
    ) -> Vec<ClusterReloadAction> {
        match msg {
            ClusterReloadMsg::Prepare {
                update_id,
                module,
                bytecode,
                migration_fn,
            } => self.on_prepare(
                update_id,
                module,
                bytecode,
                migration_fn,
                from_node,
                now,
                slot,
            ),
            ClusterReloadMsg::Prepared {
                update_id,
                from_node: replier,
                result,
            } => self.on_prepared(update_id, &replier, result),
            ClusterReloadMsg::Commit { update_id } => self.on_commit(update_id),
            ClusterReloadMsg::Abort { update_id } => self.on_abort(update_id),
            ClusterReloadMsg::RollbackPrepare {
                update_id,
                module,
                migration_fn,
            } => self.on_rollback_prepare(update_id, module, migration_fn, from_node, now, slot),
            ClusterReloadMsg::RollbackCommit { update_id } => self.on_rollback_commit(update_id),
        }
    }

    /// Participant: validate + stage the candidate, reply `prepared`.
    ///
    /// Validation has two gates:
    /// 1. The bytecode decodes via [`dreamvm_loader::parse_beam`] and its own
    ///    module name matches the announced `module` (a decode failure or
    ///    name mismatch replies `{error, _}` and stages nothing).
    /// 2. The per-node code slot can actually commit ([`SlotStatus::Ready`]).
    ///    A [`SlotStatus::Blocked`] slot (both `curr` and `old` occupied) would
    ///    `NotPurged` at commit, so the participant votes `{error, not_purged}`
    ///    *before* staging -- closing the D2 commit-time partial-commit hole so a
    ///    `prepared` vote genuinely implies "this node can commit".
    #[allow(clippy::too_many_arguments)]
    fn on_prepare(
        &mut self,
        update_id: UpdateId,
        module: String,
        bytecode: Vec<u8>,
        migration_fn: Option<String>,
        coordinator_node: &str,
        now: Instant,
        slot: SlotStatus,
    ) -> Vec<ClusterReloadAction> {
        // Serialise: if already busy with another update, reject this prepare so
        // the coordinator aborts rather than half-preparing across the cluster.
        if let Some(in_flight) = self.in_flight_id()
            && in_flight != update_id
        {
            return vec![self.reply_error(update_id, coordinator_node, "busy_with_another_update")];
        }

        // Gate 2 (purge-state): a blocked slot cannot commit; reject before
        // staging. This is what makes `prepared` imply can-commit (closes the
        // D2 NotPurged partial-commit hazard).
        if slot == SlotStatus::Blocked {
            return vec![self.reply_error(update_id, coordinator_node, "not_purged")];
        }

        match dreamvm_loader::parse_beam(&bytecode) {
            Ok(repr) => {
                // The decoded module name must match the announced name.
                if repr.name.as_str() != module {
                    return vec![self.reply_error(
                        update_id,
                        coordinator_node,
                        "module_name_mismatch",
                    )];
                }
                let staged = Staged {
                    module: module.clone(),
                    migration_fn,
                    kind: StagedKind::Forward {
                        repr: Arc::new(repr),
                        bytecode,
                    },
                    coordinator: Some(coordinator_node.to_string()),
                };
                self.phase = Phase::Prepared {
                    update_id,
                    staged,
                    deadline: now + self.config.prepare_timeout,
                };
                vec![ClusterReloadAction::ReplyToCoordinator {
                    coordinator_node: coordinator_node.to_string(),
                    msg: ClusterReloadMsg::Prepared {
                        update_id,
                        from_node: self.local_node.clone(),
                        result: PrepareResult::Prepared,
                    },
                }]
            }
            Err(_) => vec![self.reply_error(update_id, coordinator_node, "decode_failed")],
        }
    }

    /// Participant: validate the reverse migration and stage a rollback.
    ///
    /// A rollback reverts `module` to its `old` generation (still present in the
    /// two-version registry). The validation gate is [`SlotStatus`]: `Ready`
    /// means an `old` generation is present to revert to; `Blocked` means there
    /// is none, so the reverse migration is structurally impossible. Per the
    /// resilience doc a non-reverse-migratable downgrade must FAIL LOUD -- the
    /// participant emits [`ClusterReloadAction::ReverseMigrationFailed`] AND
    /// replies `{error, no_reverse_migration}` so the coordinator aborts the
    /// whole rollback rather than half-reverting the cluster.
    fn on_rollback_prepare(
        &mut self,
        update_id: UpdateId,
        module: String,
        migration_fn: Option<String>,
        coordinator_node: &str,
        now: Instant,
        slot: SlotStatus,
    ) -> Vec<ClusterReloadAction> {
        if let Some(in_flight) = self.in_flight_id()
            && in_flight != update_id
        {
            return vec![self.reply_error(update_id, coordinator_node, "busy_with_another_update")];
        }

        if slot == SlotStatus::Blocked {
            // No prior generation to revert to: the downgrade cannot happen.
            // Fail loud (an explicit action) and vote error to abort the rollback.
            return vec![
                ClusterReloadAction::ReverseMigrationFailed {
                    update_id,
                    module,
                    reason: "no_reverse_migration".to_string(),
                },
                self.reply_error(update_id, coordinator_node, "no_reverse_migration"),
            ];
        }

        let staged = Staged {
            module,
            migration_fn,
            kind: StagedKind::Rollback,
            coordinator: Some(coordinator_node.to_string()),
        };
        self.phase = Phase::Prepared {
            update_id,
            staged,
            deadline: now + self.config.prepare_timeout,
        };
        vec![ClusterReloadAction::ReplyToCoordinator {
            coordinator_node: coordinator_node.to_string(),
            msg: ClusterReloadMsg::Prepared {
                update_id,
                from_node: self.local_node.clone(),
                result: PrepareResult::Prepared,
            },
        }]
    }

    /// Coordinator: tally a `prepared` reply. On the first error, abort; once
    /// every expected node has replied `ok`, commit.
    fn on_prepared(
        &mut self,
        update_id: UpdateId,
        replier: &str,
        result: PrepareResult,
    ) -> Vec<ClusterReloadAction> {
        let Phase::Coordinating {
            update_id: coord_id,
            kind,
            expected,
            prepared_ok,
        } = &mut self.phase
        else {
            // Not coordinating (or already committed/aborted) -- a late/duplicate
            // reply. Ignore.
            return Vec::new();
        };
        if *coord_id != update_id {
            return Vec::new(); // stale reply for a previous update
        }
        let kind = *kind;

        match result {
            PrepareResult::Error(_) => {
                // Any participant failed -> abort the whole update. For a rollback
                // this means the reverse migration could not be honoured on some
                // node (it voted `no_reverse_migration`): abort loud, do not leave
                // a half-rolled-back cluster.
                self.phase = Phase::Idle;
                vec![
                    ClusterReloadAction::Broadcast {
                        msg: ClusterReloadMsg::Abort { update_id },
                    },
                    ClusterReloadAction::Rollback { update_id },
                ]
            }
            PrepareResult::Prepared => {
                if !prepared_ok.iter().any(|n| n == replier) {
                    prepared_ok.push(replier.to_string());
                }
                // All expected nodes prepared? -> commit (forward or rollback).
                let all_prepared = expected.iter().all(|n| prepared_ok.contains(n));
                if all_prepared {
                    self.phase = Phase::Idle;
                    let msg = match kind {
                        CoordKind::Forward => ClusterReloadMsg::Commit { update_id },
                        CoordKind::Rollback => ClusterReloadMsg::RollbackCommit { update_id },
                    };
                    vec![ClusterReloadAction::Broadcast { msg }]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Participant: install the staged candidate and drive `code_change` (forward).
    ///
    /// Only honours a forward-staged candidate. A `commit` that finds a
    /// rollback-staged participant (a protocol mix-up) is ignored -- the matching
    /// `rollback_commit` is the right trigger.
    fn on_commit(&mut self, update_id: UpdateId) -> Vec<ClusterReloadAction> {
        let staged = match self.take_prepared_for(update_id, StagedKindTag::Forward) {
            Some(s) => s,
            None => return Vec::new(),
        };
        let (repr, bytecode) = match staged.kind {
            StagedKind::Forward { repr, bytecode } => (repr, bytecode),
            StagedKind::Rollback => unreachable!("take_prepared_for(Forward) guarantees Forward"),
        };
        vec![
            ClusterReloadAction::Commit {
                module: staged.module.clone(),
                repr,
                bytecode,
                migration_fn: staged.migration_fn.clone(),
            },
            ClusterReloadAction::DriveCodeChange {
                module: staged.module,
                migration_fn: staged.migration_fn,
                direction: CodeChangeDirection::Up,
            },
        ]
    }

    /// Participant: re-promote the prior generation and drive the reverse
    /// `code_change` (D3 rollback commit). Only honours a rollback-staged
    /// participant.
    fn on_rollback_commit(&mut self, update_id: UpdateId) -> Vec<ClusterReloadAction> {
        let staged = match self.take_prepared_for(update_id, StagedKindTag::Rollback) {
            Some(s) => s,
            None => return Vec::new(),
        };
        vec![
            ClusterReloadAction::RollbackCommit {
                module: staged.module.clone(),
                migration_fn: staged.migration_fn.clone(),
            },
            ClusterReloadAction::DriveCodeChange {
                module: staged.module,
                migration_fn: staged.migration_fn,
                direction: CodeChangeDirection::Down,
            },
        ]
    }

    /// Take the staged candidate iff this instance is `Prepared` for `update_id`
    /// with a matching [`StagedKindTag`]; otherwise leave the phase untouched and
    /// return `None` (a late/duplicate commit, or a forward/rollback mismatch).
    fn take_prepared_for(&mut self, update_id: UpdateId, want: StagedKindTag) -> Option<Staged> {
        let matches = matches!(
            &self.phase,
            Phase::Prepared { update_id: id, staged, .. }
                if *id == update_id && staged.kind_tag() == want
        );
        if !matches {
            return None;
        }
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Prepared { staged, .. } => Some(staged),
            _ => unreachable!("guarded by the matches! above"),
        }
    }

    /// Participant: roll back the staged candidate.
    fn on_abort(&mut self, update_id: UpdateId) -> Vec<ClusterReloadAction> {
        match &self.phase {
            Phase::Prepared { update_id: id, .. } if *id == update_id => {
                self.phase = Phase::Idle;
                vec![ClusterReloadAction::Rollback { update_id }]
            }
            // A coordinating instance that receives its own broadcast abort (the
            // transport may loop a broadcast back, or a driver may feed it) clears
            // its tally state. It staged nothing of its own (no loopback), so the
            // Rollback is a no-op for it, but emitting it keeps the action stream
            // uniform and idempotent.
            Phase::Coordinating { update_id: id, .. } if *id == update_id => {
                self.phase = Phase::Idle;
                vec![ClusterReloadAction::Rollback { update_id }]
            }
            _ => Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Nodedown + timeout (abort triggers)
    // -----------------------------------------------------------------------

    /// React to a peer becoming unreachable (the C4 nodedown signal).
    ///
    /// - **Coordinator:** if the down node is one we are awaiting a `prepared`
    ///   from, the update can never reach all-prepared, so abort (broadcast
    ///   abort to the survivors + roll back our own staging).
    /// - **Participant:** if the down node is our coordinator, we will never
    ///   receive a commit/abort from it, so self-abort immediately rather than
    ///   waiting out the bounded-prepare timer (the timer is the backstop for the
    ///   case where we cannot attribute the loss to the coordinator).
    ///
    /// `down_node` is the peer that went down. The bounded-prepare deadline still
    /// applies as the catch-all; this is the fast path.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c::erts_do_net_exits` is the connection-loss
    /// hook; DREAM surfaces it as the C4 nodedown fan-out. A 2PC participant
    /// treating coordinator-loss as abort is the standard presumed-abort 2PC
    /// recovery rule.
    pub fn on_nodedown(&mut self, down_node: &str) -> Vec<ClusterReloadAction> {
        match &self.phase {
            Phase::Coordinating {
                update_id,
                expected,
                prepared_ok,
                ..
            } => {
                let update_id = *update_id;
                // If the down node was expected and had not yet prepared, we can
                // never complete. (If it had already prepared, OTP-style we still
                // abort: a committed-but-now-gone node may diverge; presumed
                // abort is the deliberate, conservative choice. "Commit the
                // survivors" is a separately-deferred feature, not implied by
                // D3's canary routing.)
                let was_expected = expected.iter().any(|n| n == down_node);
                if was_expected {
                    let _ = prepared_ok; // tally no longer matters; we abort
                    self.phase = Phase::Idle;
                    vec![
                        ClusterReloadAction::Broadcast {
                            msg: ClusterReloadMsg::Abort { update_id },
                        },
                        ClusterReloadAction::Rollback { update_id },
                    ]
                } else {
                    Vec::new()
                }
            }
            Phase::Prepared {
                update_id, staged, ..
            } => {
                // We are a participant. We do not generally know which node is the
                // coordinator by name here (the prepare carried it; we could
                // retain it). At D2 we conservatively self-abort on ANY peer loss
                // while prepared if the lost peer could be our coordinator. To
                // avoid over-aborting, retain the coordinator node and compare.
                if staged
                    .coordinator
                    .as_deref()
                    .is_some_and(|c| c == down_node)
                {
                    let update_id = *update_id;
                    self.phase = Phase::Idle;
                    vec![ClusterReloadAction::Rollback { update_id }]
                } else {
                    Vec::new()
                }
            }
            Phase::Idle => Vec::new(),
        }
    }

    /// Advance time: fire the bounded-prepare self-abort if the deadline passed.
    ///
    /// The driver calls this periodically (e.g. once per scheduler tick) with
    /// the current monotonic `now`. A participant stuck in `prepared` past its
    /// deadline rolls back and frees the slot -- the partition-safety net that
    /// prevents a permanent stuck-prepare.
    pub fn tick(&mut self, now: Instant) -> Vec<ClusterReloadAction> {
        if let Phase::Prepared {
            update_id,
            deadline,
            ..
        } = &self.phase
            && now >= *deadline
        {
            let update_id = *update_id;
            self.phase = Phase::Idle;
            return vec![ClusterReloadAction::Rollback { update_id }];
        }
        Vec::new()
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn in_flight_id(&self) -> Option<UpdateId> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Coordinating { update_id, .. } => Some(*update_id),
            Phase::Prepared { update_id, .. } => Some(*update_id),
        }
    }

    fn reply_error(
        &self,
        update_id: UpdateId,
        coordinator_node: &str,
        reason: &str,
    ) -> ClusterReloadAction {
        ClusterReloadAction::ReplyToCoordinator {
            coordinator_node: coordinator_node.to_string(),
            msg: ClusterReloadMsg::Prepared {
                update_id,
                from_node: self.local_node.clone(),
                result: PrepareResult::Error(reason.to_string()),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // A tiny but valid set of bytes is NOT a valid .beam; tests that need a
    // real candidate pull the fixture (see tests/two_pc.rs). The unit tests
    // here drive the coordinator state machine, which does not parse bytecode.

    fn coordinator(node: &str) -> ClusterReload {
        ClusterReload::new(node, ClusterReloadConfig::default())
    }

    #[test]
    fn fresh_machine_is_idle() {
        let m = coordinator("a@h");
        assert!(m.is_idle());
        assert_eq!(m.role(), None);
    }

    #[test]
    fn submit_broadcasts_prepare_and_enters_coordinating() {
        let mut m = coordinator("a@h");
        // `expected` is the PEER participants (not a@h, the coordinator's own
        // node) -- see the submit/Coordinating contract docs.
        let actions = m
            .submit(
                1,
                "mod",
                vec![1, 2, 3],
                None,
                vec!["b@h".to_string(), "c@h".to_string()],
            )
            .expect("submit");
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::Prepare { update_id: 1, .. }
            }
        ));
        assert_eq!(m.role(), Some(Role::Coordinator));
        assert!(!m.is_idle());
    }

    #[test]
    fn second_submit_while_in_flight_is_rejected() {
        let mut m = coordinator("a@h");
        m.submit(1, "mod", vec![1], None, vec!["b@h".to_string()])
            .unwrap();
        let err = m.submit(2, "mod", vec![1], None, vec!["b@h".to_string()]);
        assert!(matches!(err, Err(ClusterReloadError::AlreadyInFlight(1))));
    }

    #[test]
    fn coordinator_commits_once_all_expected_prepared() {
        let mut m = coordinator("a@h");
        // Two PEER participants; a@h coordinates and is not in `expected`.
        m.submit(
            1,
            "mod",
            vec![1],
            None,
            vec!["b@h".to_string(), "c@h".to_string()],
        )
        .unwrap();

        // First prepared (b@h) -> not all yet, no commit.
        let actions = m.on_prepared(1, "b@h", PrepareResult::Prepared);
        assert!(
            actions.is_empty(),
            "one of two prepared: must not commit yet"
        );
        assert!(!m.is_idle());

        // Second prepared (c@h) -> all prepared, commit.
        let actions = m.on_prepared(1, "c@h", PrepareResult::Prepared);
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::Commit { update_id: 1 }
            }
        ));
        assert!(m.is_idle(), "coordinator returns idle after commit");
    }

    #[test]
    fn coordinator_aborts_on_prepare_error() {
        let mut m = coordinator("a@h");
        m.submit(
            1,
            "mod",
            vec![1],
            None,
            vec!["b@h".to_string(), "c@h".to_string()],
        )
        .unwrap();

        let actions = m.on_prepared(1, "b@h", PrepareResult::Error("decode_failed".to_string()));
        // Abort broadcast + local rollback.
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::Abort { update_id: 1 }
            }
        ));
        assert!(matches!(
            &actions[1],
            ClusterReloadAction::Rollback { update_id: 1 }
        ));
        assert!(m.is_idle());
    }

    #[test]
    fn duplicate_prepared_does_not_double_count() {
        let mut m = coordinator("a@h");
        m.submit(
            1,
            "mod",
            vec![1],
            None,
            vec!["b@h".to_string(), "c@h".to_string()],
        )
        .unwrap();

        // b@h prepares twice; must still need c@h.
        assert!(m.on_prepared(1, "b@h", PrepareResult::Prepared).is_empty());
        assert!(m.on_prepared(1, "b@h", PrepareResult::Prepared).is_empty());
        assert!(!m.is_idle(), "duplicate must not satisfy all-prepared");

        let actions = m.on_prepared(1, "c@h", PrepareResult::Prepared);
        assert_eq!(actions.len(), 1, "now all expected nodes prepared");
    }

    #[test]
    fn stale_prepared_for_other_update_is_ignored() {
        let mut m = coordinator("a@h");
        m.submit(5, "mod", vec![1], None, vec!["b@h".to_string()])
            .unwrap();
        let actions = m.on_prepared(99, "b@h", PrepareResult::Prepared);
        assert!(
            actions.is_empty(),
            "reply for a different update is ignored"
        );
        assert!(!m.is_idle());
    }

    #[test]
    fn coordinator_aborts_when_expected_node_goes_down() {
        let mut m = coordinator("a@h");
        m.submit(
            1,
            "mod",
            vec![1],
            None,
            vec!["b@h".to_string(), "c@h".to_string()],
        )
        .unwrap();

        let actions = m.on_nodedown("b@h");
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::Abort { update_id: 1 }
            }
        ));
        assert!(matches!(
            &actions[1],
            ClusterReloadAction::Rollback { update_id: 1 }
        ));
        assert!(m.is_idle());
    }

    #[test]
    fn coordinator_ignores_nodedown_of_unrelated_node() {
        let mut m = coordinator("a@h");
        m.submit(
            1,
            "mod",
            vec![1],
            None,
            vec!["b@h".to_string(), "c@h".to_string()],
        )
        .unwrap();
        let actions = m.on_nodedown("d@h"); // not in expected set
        assert!(actions.is_empty());
        assert!(!m.is_idle());
    }

    // -----------------------------------------------------------------------
    // D3: purge-state gate at prepare (closes the D2 NotPurged hole)
    // -----------------------------------------------------------------------

    #[test]
    fn prepare_on_blocked_slot_votes_not_purged_without_staging() {
        let now = Instant::now();
        let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
        // A blocked slot (both curr+old occupied on the driver's CodeServer) must
        // reject at prepare -- before any bytecode decode -- so `prepared` truly
        // implies can-commit. Bytecode here is irrelevant (we never reach decode).
        let actions = part.on_message(
            ClusterReloadMsg::Prepare {
                update_id: 1,
                module: "mod".to_string(),
                bytecode: vec![0xff, 0x00],
                migration_fn: None,
            },
            "a@h",
            now,
            SlotStatus::Blocked,
        );
        assert!(matches!(
            actions.as_slice(),
            [ClusterReloadAction::ReplyToCoordinator {
                msg: ClusterReloadMsg::Prepared {
                    result: PrepareResult::Error(reason), ..
                },
                ..
            }] if reason == "not_purged"
        ));
        assert!(part.is_idle(), "a blocked prepare stages nothing");
    }

    // -----------------------------------------------------------------------
    // D3: rollback (reverse 2PC) coordinator + participant
    // -----------------------------------------------------------------------

    #[test]
    fn submit_rollback_broadcasts_rollback_prepare() {
        let mut m = coordinator("a@h");
        let actions = m
            .submit_rollback(
                7,
                "mod",
                Some("migrate".to_string()),
                vec!["b@h".to_string()],
            )
            .expect("submit_rollback");
        assert!(matches!(
            actions.as_slice(),
            [ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::RollbackPrepare { update_id: 7, .. }
            }]
        ));
        assert_eq!(m.role(), Some(Role::Coordinator));
    }

    #[test]
    fn rollback_all_prepared_broadcasts_rollback_commit() {
        let mut m = coordinator("a@h");
        m.submit_rollback(7, "mod", None, vec!["b@h".to_string()])
            .unwrap();
        let actions = m.on_prepared(7, "b@h", PrepareResult::Prepared);
        assert!(
            matches!(
                actions.as_slice(),
                [ClusterReloadAction::Broadcast {
                    msg: ClusterReloadMsg::RollbackCommit { update_id: 7 }
                }]
            ),
            "all prepared on a rollback must broadcast rollback_commit, not commit; got {actions:?}"
        );
        assert!(m.is_idle());
    }

    #[test]
    fn participant_rollback_prepare_ready_stages_and_replies_ok() {
        let now = Instant::now();
        let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
        let actions = part.on_message(
            ClusterReloadMsg::RollbackPrepare {
                update_id: 7,
                module: "mod".to_string(),
                migration_fn: Some("migrate".to_string()),
            },
            "a@h",
            now,
            SlotStatus::Ready,
        );
        assert!(matches!(
            actions.as_slice(),
            [ClusterReloadAction::ReplyToCoordinator {
                msg: ClusterReloadMsg::Prepared {
                    result: PrepareResult::Prepared,
                    ..
                },
                ..
            }]
        ));
        assert_eq!(part.role(), Some(Role::Participant));
    }

    #[test]
    fn participant_rollback_commit_emits_rollback_commit_and_down_migration() {
        let now = Instant::now();
        let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
        part.on_message(
            ClusterReloadMsg::RollbackPrepare {
                update_id: 7,
                module: "mod".to_string(),
                migration_fn: Some("migrate".to_string()),
            },
            "a@h",
            now,
            SlotStatus::Ready,
        );
        let actions = part.on_message(
            ClusterReloadMsg::RollbackCommit { update_id: 7 },
            "a@h",
            now,
            SlotStatus::Ready,
        );
        assert!(
            matches!(
                actions.as_slice(),
                [
                    ClusterReloadAction::RollbackCommit { module, .. },
                    ClusterReloadAction::DriveCodeChange {
                        direction: CodeChangeDirection::Down, ..
                    },
                ] if module == "mod"
            ),
            "rollback commit must re-promote + drive a DOWN code_change; got {actions:?}"
        );
        assert!(part.is_idle());
    }

    #[test]
    fn rollback_prepare_blocked_fails_loud_and_votes_error() {
        let now = Instant::now();
        let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
        // No `old` generation to revert to -> reverse migration is impossible.
        let actions = part.on_message(
            ClusterReloadMsg::RollbackPrepare {
                update_id: 7,
                module: "mod".to_string(),
                migration_fn: None,
            },
            "a@h",
            now,
            SlotStatus::Blocked,
        );
        assert!(
            matches!(
                actions.as_slice(),
                [
                    ClusterReloadAction::ReverseMigrationFailed { reason, module, .. },
                    ClusterReloadAction::ReplyToCoordinator {
                        msg: ClusterReloadMsg::Prepared { result: PrepareResult::Error(e), .. },
                        ..
                    },
                ] if reason == "no_reverse_migration" && e == "no_reverse_migration" && module == "mod"
            ),
            "a non-reverse-migratable rollback must fail loud + vote error; got {actions:?}"
        );
        assert!(part.is_idle(), "a rejected rollback stages nothing");
    }

    #[test]
    fn coordinator_aborts_rollback_on_reverse_migration_error_vote() {
        let mut m = coordinator("a@h");
        m.submit_rollback(7, "mod", None, vec!["b@h".to_string()])
            .unwrap();
        let actions = m.on_prepared(
            7,
            "b@h",
            PrepareResult::Error("no_reverse_migration".to_string()),
        );
        assert!(matches!(
            actions.as_slice(),
            [
                ClusterReloadAction::Broadcast {
                    msg: ClusterReloadMsg::Abort { update_id: 7 }
                },
                ClusterReloadAction::Rollback { update_id: 7 },
            ]
        ));
        assert!(m.is_idle());
    }

    #[test]
    fn forward_commit_does_not_fire_a_rollback_staged_participant() {
        let now = Instant::now();
        let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
        part.on_message(
            ClusterReloadMsg::RollbackPrepare {
                update_id: 7,
                module: "mod".to_string(),
                migration_fn: None,
            },
            "a@h",
            now,
            SlotStatus::Ready,
        );
        // A forward `commit` must not drive a rollback-staged participant.
        let actions = part.on_message(
            ClusterReloadMsg::Commit { update_id: 7 },
            "a@h",
            now,
            SlotStatus::Ready,
        );
        assert!(
            actions.is_empty(),
            "forward commit on rollback staging is a no-op"
        );
        assert!(!part.is_idle(), "the rollback staging is left intact");
    }
}
