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
        /// Optional migration-function name carried from the prepare (D3 seam).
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
    },
    /// Drop the staged candidate for `update_id` and release the slot (abort or
    /// bounded-prepare self-abort). No registry mutation -- nothing was
    /// installed.
    Rollback {
        /// The update being rolled back.
        update_id: UpdateId,
    },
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

/// The validated candidate a participant holds between prepare and commit.
#[derive(Debug, Clone)]
struct Staged {
    module: String,
    repr: Arc<ModuleRepr>,
    bytecode: Vec<u8>,
    migration_fn: Option<String>,
    /// The coordinator node that sent the `prepare`. Retained so a participant
    /// can fast-path self-abort when *that* node goes down (the bounded-prepare
    /// timer remains the catch-all for losses it cannot attribute).
    coordinator: Option<String>,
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

    // -----------------------------------------------------------------------
    // Inbound message dispatch (both roles)
    // -----------------------------------------------------------------------

    /// Handle an inbound decoded 2PC message.
    ///
    /// `from_node` is the peer the message arrived from (for `prepare` it is the
    /// coordinator we must reply to). `now` is the current monotonic time, used
    /// to arm the participant's bounded-prepare deadline.
    pub fn on_message(
        &mut self,
        msg: ClusterReloadMsg,
        from_node: &str,
        now: Instant,
    ) -> Vec<ClusterReloadAction> {
        match msg {
            ClusterReloadMsg::Prepare {
                update_id,
                module,
                bytecode,
                migration_fn,
            } => self.on_prepare(update_id, module, bytecode, migration_fn, from_node, now),
            ClusterReloadMsg::Prepared {
                update_id,
                from_node: replier,
                result,
            } => self.on_prepared(update_id, &replier, result),
            ClusterReloadMsg::Commit { update_id } => self.on_commit(update_id),
            ClusterReloadMsg::Abort { update_id } => self.on_abort(update_id),
        }
    }

    /// Participant: validate + stage the candidate, reply `prepared`.
    ///
    /// Validation decodes the bytecode via [`dreamvm_loader::parse_beam`]; a
    /// decode failure replies `{error, Reason}` and stages nothing (which drives
    /// the coordinator's abort). A name mismatch (the bytecode's own module name
    /// does not match the announced `module`) is also rejected -- a participant
    /// must not stage a module under the wrong name.
    fn on_prepare(
        &mut self,
        update_id: UpdateId,
        module: String,
        bytecode: Vec<u8>,
        migration_fn: Option<String>,
        coordinator_node: &str,
        now: Instant,
    ) -> Vec<ClusterReloadAction> {
        // Serialise: if already busy with another update, reject this prepare so
        // the coordinator aborts rather than half-preparing across the cluster.
        if let Some(in_flight) = self.in_flight_id()
            && in_flight != update_id
        {
            return vec![self.reply_error(update_id, coordinator_node, "busy_with_another_update")];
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
                    repr: Arc::new(repr),
                    bytecode,
                    migration_fn,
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
            expected,
            prepared_ok,
            ..
        } = &mut self.phase
        else {
            // Not coordinating (or already committed/aborted) -- a late/duplicate
            // reply. Ignore.
            return Vec::new();
        };
        if *coord_id != update_id {
            return Vec::new(); // stale reply for a previous update
        }

        match result {
            PrepareResult::Error(_) => {
                // Any participant failed -> abort the whole update.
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
                // All expected nodes prepared? -> commit.
                let all_prepared = expected.iter().all(|n| prepared_ok.contains(n));
                if all_prepared {
                    self.phase = Phase::Idle;
                    vec![ClusterReloadAction::Broadcast {
                        msg: ClusterReloadMsg::Commit { update_id },
                    }]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Participant: install the staged candidate and drive `code_change`.
    fn on_commit(&mut self, update_id: UpdateId) -> Vec<ClusterReloadAction> {
        let Phase::Prepared {
            update_id: prepared_id,
            ..
        } = &self.phase
        else {
            // No staging for this update (already committed/aborted, or never
            // prepared) -- a duplicate/late commit. Ignore.
            return Vec::new();
        };
        if *prepared_id != update_id {
            return Vec::new();
        }

        let staged = match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Prepared { staged, .. } => staged,
            _ => unreachable!("matched Prepared above"),
        };

        vec![
            ClusterReloadAction::Commit {
                module: staged.module.clone(),
                repr: staged.repr,
                bytecode: staged.bytecode,
                migration_fn: staged.migration_fn.clone(),
            },
            ClusterReloadAction::DriveCodeChange {
                module: staged.module,
                migration_fn: staged.migration_fn,
            },
        ]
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
                // abort is the safe call at D2. D3 can refine to "commit the
                // survivors" with canary routing.)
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
}
