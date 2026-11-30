//! Two-phase-commit cluster hot-code-reload state machine, `etf_wire`
//! control codec, canary/epoch tracker, and [`dreamvm_core_code::CodeServer`]
//! driver.
//!
//! Operates directly over `dreamvm-core-word`, `dreamvm-core-heap::etf_wire`,
//! and `dreamvm-core-code` (`beam_loader` + 2-generation `CodeServer`).
//!
//! # Wire shapes
//!
//! Each control message is one ETF v131 tagged tuple sent to the registered
//! name [`CORE_CLUSTER_RELOAD_NAME`] on each peer:
//!
//! | Message          | Term shape                                                    |
//! |------------------|---------------------------------------------------------------|
//! | `Prepare`        | `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}` |
//! | `VoteYes`        | `{hot_reload_prepared, UpdateId, FromNode, ok}`               |
//! | `VoteNo`         | `{hot_reload_prepared, UpdateId, FromNode, {error, Reason}}`  |
//! | `Commit`         | `{hot_reload_commit, UpdateId}`                               |
//! | `Abort`          | `{hot_reload_abort, UpdateId}`                                |
//! | `RollbackPrepare`| `{hot_reload_rollback_prepare, UpdateId, Module, MigrationFn}` |
//! | `RollbackCommit` | `{hot_reload_rollback_commit, UpdateId}`                      |
//!
//! `UpdateId` is a non-negative integer, `Module`, `FromNode`, and `Reason`
//! are atoms, `Bytecode` is a binary, and `MigrationFn` is an atom or
//! `undefined`.
//!
//! # Commit outcome
//!
//! `Commit` and `RollbackCommit` are the coordinator's final decision, and
//! participants do not acknowledge them. Each participant applies the decision
//! through its local driver ([`CoreClusterNode::apply_action_with_on_load`]),
//! which alone sees a failed apply. The coordinator therefore cannot report a
//! partially applied reload; a driver that needs cluster-wide confirmation must
//! collect the per-node apply results itself.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::mem::DropGuard;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeLoadError, CodeModule, CodeServer};
use dreamvm_core_heap::etf_wire::{
    DetachedEtfSlab, EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr, EtfEncodeOpts, RawWordSource,
    VmIdentity, decode_etf_v131_to_detached, encode_etf_v131,
};
use dreamvm_core_heap::region::pack_bytes_le_into_proc_vec;
use dreamvm_core_word::erly_bridge::{BridgeError, intern_atom_checked};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_OK, ATOM_UNDEFINED, AtomTable, HDR_BIG_INT, HDR_HEAP_BIN, HDR_REFC_BIN,
    HDR_SUBTAG_MASK, NodeIdentityTable, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_TUPLE,
};

/// Well-known registered process name for cluster code-reload gossip.
pub const CORE_CLUSTER_RELOAD_NAME: &str = "dreamvm_code_server_cluster";

/// Maximum candidate `.beam` payload size (`64 MiB`).
pub const MAX_CORE_RELOAD_BEAM_BYTES: usize = 64 * 1024 * 1024;
/// Maximum encoded ETF v131 wire message size (`64 MiB + 4 KiB` header/tags).
pub const MAX_CORE_RELOAD_WIRE_BYTES: usize = MAX_CORE_RELOAD_BEAM_BYTES + 4096;
/// Maximum expected participant count in a single 2PC transaction.
pub const MAX_CORE_RELOAD_EXPECTED_NODES: usize = 4096;
/// Maximum bounded history of locally self-aborted updates retained for divergence detection.
pub const MAX_CORE_RELOAD_ABORTED_HISTORY: usize = 64;
/// Maximum concurrent canary pins tracked per node.
pub const MAX_CORE_RELOAD_CANARY_PINS: usize = 4096;
/// Maximum atom characters per OTP specification.
pub const MAX_CORE_RELOAD_ATOM_CHARS: usize = 255;

const TAG_PREPARE: &str = "hot_reload_prepare";
const TAG_PREPARED: &str = "hot_reload_prepared";
const TAG_COMMIT: &str = "hot_reload_commit";
const TAG_ABORT: &str = "hot_reload_abort";
const TAG_ROLLBACK_PREPARE: &str = "hot_reload_rollback_prepare";
const TAG_ROLLBACK_COMMIT: &str = "hot_reload_rollback_commit";

/// Per-update correlation id allocated by the coordinator.
pub type CoreUpdateId = u64;

/// Active role played by a [`CoreClusterReload`] instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreReloadRole {
    /// Initiated the update and is tallying participant votes.
    Coordinator,
    /// Validated/staged a candidate and is awaiting commit or abort.
    Participant,
}

/// Direction of `code_change/3` migration emitted on commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreCodeChangeDirection {
    /// Forward upgrade.
    Up,
    /// Reverse downgrade (`{down, Vsn}`).
    Down,
}

/// Per-node code-slot readiness supplied at prepare time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreSlotStatus {
    /// Target module slot can accept the operation (`old` free for forward; `old` present and unpinned for rollback).
    Ready,
    /// Target module slot is blocked (`curr`+`old` occupied for forward; missing `old` or pinned canary for rollback).
    Blocked,
}

/// Tunable configuration for [`CoreClusterReload`].
#[derive(Debug, Clone)]
pub struct CoreClusterReloadConfig {
    /// Time allowed to collect votes or wait for the coordinator's decision.
    /// A deadline the monotonic clock cannot represent expires immediately.
    pub prepare_timeout: Duration,
}

impl Default for CoreClusterReloadConfig {
    fn default() -> Self {
        Self {
            prepare_timeout: Duration::from_secs(60),
        }
    }
}

/// 2PC control messages exchanged between nodes over zero-AST `etf_wire`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreClusterReloadMsg {
    /// Coordinator -> participants: validate and stage `.beam` bytes.
    Prepare {
        /// Correlation id.
        update_id: CoreUpdateId,
        /// Target module name.
        module: String,
        /// Candidate `.beam` bytes.
        bytecode: Vec<u8>,
        /// Optional `code_change` migration tag.
        migration_fn: Option<String>,
    },
    /// Participant -> coordinator: positive prepare vote (`ok`).
    VoteYes {
        /// Correlation id.
        update_id: CoreUpdateId,
        /// Participant node name.
        from_node: String,
    },
    /// Participant -> coordinator: negative prepare vote (`{error, Reason}`).
    VoteNo {
        /// Correlation id.
        update_id: CoreUpdateId,
        /// Participant node name.
        from_node: String,
        /// Atom-friendly failure reason. Decoding reports a peer's non-atom
        /// reason as `remote_error` so the negative vote still aborts.
        reason: String,
    },
    /// Coordinator -> participants: all participants voted yes; commit.
    Commit {
        /// Correlation id.
        update_id: CoreUpdateId,
    },
    /// Coordinator -> participants: abort and roll back staged candidate.
    Abort {
        /// Correlation id.
        update_id: CoreUpdateId,
    },
    /// Coordinator -> participants: prepare reverse rollback to `old` generation.
    RollbackPrepare {
        /// Correlation id.
        update_id: CoreUpdateId,
        /// Module to revert.
        module: String,
        /// Optional down-migration tag.
        migration_fn: Option<String>,
    },
    /// Coordinator -> participants: commit reverse rollback.
    RollbackCommit {
        /// Correlation id.
        update_id: CoreUpdateId,
    },
}

/// Driver instructions emitted by [`CoreClusterReload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreClusterReloadAction {
    /// Broadcast a control message to all cluster peers.
    Broadcast {
        /// Control message to encode and send.
        msg: CoreClusterReloadMsg,
    },
    /// Reply directly to the coordinator's registered cluster-reload process.
    ReplyToCoordinator {
        /// Coordinator node name.
        coordinator_node: String,
        /// `VoteYes` or `VoteNo`.
        msg: CoreClusterReloadMsg,
    },
    /// Atomically commit the validated `.beam` module into `dreamvm_core_code::CodeServer`.
    /// The coordinator is not told whether this local apply succeeds.
    Commit {
        /// Target module name.
        module: String,
        /// `.beam` bytes validated during prepare.
        bytecode: Vec<u8>,
        /// Optional migration tag.
        migration_fn: Option<String>,
    },
    /// Drive `code_change/3` on affected processes after commit/rollback.
    DriveCodeChange {
        /// Target module name.
        module: String,
        /// Optional migration tag.
        migration_fn: Option<String>,
        /// Upgrade or downgrade direction.
        direction: CoreCodeChangeDirection,
    },
    /// Reload the prior generation's bytecode on rollback commit.
    RollbackCommit {
        /// Module to revert.
        module: String,
        /// Optional down-migration tag.
        migration_fn: Option<String>,
    },
    /// Drop any staged candidate and release the slot.
    Rollback {
        /// Aborted update id.
        update_id: CoreUpdateId,
        /// Rejecting participant and its reason, when a negative vote caused the rollback.
        rejection: Option<(String, String)>,
    },
    /// Loud failure when a rollback prepare finds no `old` generation or is pinned.
    ReverseMigrationFailed {
        /// Update id.
        update_id: CoreUpdateId,
        /// Module name.
        module: String,
        /// Failure reason.
        reason: String,
    },
    /// Loud divergence notice when a late commit arrives after a local self-abort.
    Divergence {
        /// Update id.
        update_id: CoreUpdateId,
    },
}

/// Errors returned by [`CoreClusterReload`] submission.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreClusterReloadError {
    /// Another 2PC transaction is already active.
    #[error("a core cluster reload is already in flight (update {0})")]
    AlreadyInFlight(CoreUpdateId),
    /// Expected participant list exceeds [`MAX_CORE_RELOAD_EXPECTED_NODES`].
    #[error("expected node count {actual} exceeds limit {limit}")]
    TooManyExpectedNodes {
        /// Supplied count.
        actual: usize,
        /// Configured cap.
        limit: usize,
    },
    /// Bytecode exceeds [`MAX_CORE_RELOAD_BEAM_BYTES`].
    #[error("candidate bytecode length {actual} exceeds limit {limit}")]
    PayloadTooLarge {
        /// Supplied byte length.
        actual: usize,
        /// Configured cap.
        limit: usize,
    },
}

/// Errors encoding or decoding [`CoreClusterReloadMsg`] over `etf_wire`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreReloadCodecError {
    /// Atom string exceeds the 255-character OTP limit.
    #[error("atom name {name:?} exceeds {MAX_CORE_RELOAD_ATOM_CHARS} characters")]
    AtomTooLong {
        /// Offending atom string.
        name: String,
    },
    /// The atom table refused a new atom under its configured limit.
    #[error("atom table refused new atom {name:?}")]
    AtomTableFull {
        /// Refused atom string.
        name: String,
    },
    /// Wire payload exceeds [`MAX_CORE_RELOAD_WIRE_BYTES`].
    #[error("wire payload {actual} bytes exceeds limit {limit}")]
    WireLimit {
        /// Actual byte count.
        actual: usize,
        /// Limit.
        limit: usize,
    },
    /// Zero-AST `etf_wire` encoding failed.
    #[error("etf_wire encode failed: {0:?}")]
    EtfEncode(EtfEncodeErr),
    /// Zero-AST `etf_wire` decoding failed.
    #[error("etf_wire decode failed: {0:?}")]
    EtfDecode(EtfDecodeErr),
    /// Term is not a recognized 2PC control tuple.
    #[error("not a core cluster reload message")]
    NotAClusterReloadMessage,
    /// Recognized tag with invalid arity or element types.
    #[error("malformed {tag} message: {detail}")]
    Malformed {
        /// Message tag.
        tag: &'static str,
        /// Diagnostic detail.
        detail: &'static str,
    },
}

// ============================================================================
// Zero-AST `etf_wire` Control Message Codec
// ============================================================================

/// Encodes a [`CoreClusterReloadMsg`] into ETF v131 bytes using
/// [`DetachedEtfSlab`] and [`dreamvm_core_heap::etf_wire::encode_etf_v131`]
/// with zero `erly_etf::Term` AST allocation.
///
/// # Errors
///
/// Returns [`CoreReloadCodecError`] if an atom name exceeds 255 characters,
/// the atom table refuses a new name, bytecode exceeds
/// [`MAX_CORE_RELOAD_BEAM_BYTES`], or `etf_wire` encoding fails.
pub fn encode_core_reload_msg(
    msg: &CoreClusterReloadMsg,
    atoms: &AtomTable,
) -> Result<Vec<u8>, CoreReloadCodecError> {
    let mut slab = DetachedEtfSlab::new();
    let intern_checked = |name: &str| -> Result<RawWord, CoreReloadCodecError> {
        intern_atom_checked(atoms, name).map_err(|err| match err {
            BridgeError::AtomTooLong => CoreReloadCodecError::AtomTooLong {
                name: name.to_owned(),
            },
            _ => CoreReloadCodecError::AtomTableFull {
                name: name.to_owned(),
            },
        })
    };

    let root = match msg {
        CoreClusterReloadMsg::Prepare {
            update_id,
            module,
            bytecode,
            migration_fn,
        } => {
            if bytecode.len() > MAX_CORE_RELOAD_BEAM_BYTES {
                return Err(CoreReloadCodecError::WireLimit {
                    actual: bytecode.len(),
                    limit: MAX_CORE_RELOAD_BEAM_BYTES,
                });
            }
            let tag = intern_checked(TAG_PREPARE)?;
            let mod_w = intern_checked(module)?;
            let mig_w = match migration_fn.as_deref() {
                Some(name) => intern_checked(name)?,
                None => RawWord::atom(ATOM_UNDEFINED),
            };
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            let bin_w = alloc_slab_binary(&mut slab, bytecode);
            alloc_slab_tuple(&mut slab, &[tag, id_w, mod_w, bin_w, mig_w])
        }
        CoreClusterReloadMsg::VoteYes {
            update_id,
            from_node,
        } => {
            let tag = intern_checked(TAG_PREPARED)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            let node_w = intern_checked(from_node)?;
            let ok_w = RawWord::atom(ATOM_OK);
            alloc_slab_tuple(&mut slab, &[tag, id_w, node_w, ok_w])
        }
        CoreClusterReloadMsg::VoteNo {
            update_id,
            from_node,
            reason,
        } => {
            let tag = intern_checked(TAG_PREPARED)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            let node_w = intern_checked(from_node)?;
            let reason_w = intern_checked(reason)?;
            let err_tuple = alloc_slab_tuple(&mut slab, &[RawWord::atom(ATOM_ERROR), reason_w]);
            alloc_slab_tuple(&mut slab, &[tag, id_w, node_w, err_tuple])
        }
        CoreClusterReloadMsg::Commit { update_id } => {
            let tag = intern_checked(TAG_COMMIT)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            alloc_slab_tuple(&mut slab, &[tag, id_w])
        }
        CoreClusterReloadMsg::Abort { update_id } => {
            let tag = intern_checked(TAG_ABORT)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            alloc_slab_tuple(&mut slab, &[tag, id_w])
        }
        CoreClusterReloadMsg::RollbackPrepare {
            update_id,
            module,
            migration_fn,
        } => {
            let tag = intern_checked(TAG_ROLLBACK_PREPARE)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            let mod_w = intern_checked(module)?;
            let mig_w = match migration_fn.as_deref() {
                Some(name) => intern_checked(name)?,
                None => RawWord::atom(ATOM_UNDEFINED),
            };
            alloc_slab_tuple(&mut slab, &[tag, id_w, mod_w, mig_w])
        }
        CoreClusterReloadMsg::RollbackCommit { update_id } => {
            let tag = intern_checked(TAG_ROLLBACK_COMMIT)?;
            let id_w = alloc_slab_u64(&mut slab, *update_id);
            alloc_slab_tuple(&mut slab, &[tag, id_w])
        }
    };

    let tr = slab.as_turn_read();
    encode_etf_v131(
        &tr,
        root,
        atoms,
        &NodeIdentityTable::new(),
        &no_node_identity(),
        EtfEncodeOpts::default(),
    )
    .map_err(CoreReloadCodecError::EtfEncode)
}

/// Control messages carry no pids, ports, or references, so the codec needs no
/// node identity and interns no node-name atom.
fn no_node_identity() -> VmIdentity {
    VmIdentity {
        node_atom_id: ATOM_UNDEFINED,
        node_name: String::new(),
        creation: 1,
    }
}

/// Pre-interns the fixed 2PC control-protocol tag and standard rejection-reason
/// atoms into `atoms` so [`decode_core_reload_msg_safe`] can enforce `safe: true`
/// atom admission without rejecting protocol framing atoms.
pub fn intern_core_reload_protocol_atoms(atoms: &AtomTable) {
    for protocol_atom in [
        CORE_CLUSTER_RELOAD_NAME,
        TAG_PREPARE,
        TAG_PREPARED,
        TAG_COMMIT,
        TAG_ABORT,
        TAG_ROLLBACK_PREPARE,
        TAG_ROLLBACK_COMMIT,
        "ok",
        "error",
        "undefined",
        "not_purged",
        "decode_failed",
        "no_reverse_migration",
        "no_prior_generation",
        "busy_with_another_update",
        "invalid_bytecode_size",
        "module_name_mismatch",
        "on_load_failed",
    ] {
        let _ = atoms.intern(protocol_atom);
    }
}

/// Decodes ETF v131 wire bytes into a [`CoreClusterReloadMsg`] directly via
/// [`DetachedEtfSlab`] and `TurnRead` with zero `erly_etf::Term` ASTs.
///
/// # Errors
///
/// Returns [`CoreReloadCodecError`] if `bytes` exceeds
/// [`MAX_CORE_RELOAD_WIRE_BYTES`], fails `etf_wire` decoding, or does not match
/// a recognized control tuple shape.
pub fn decode_core_reload_msg(
    bytes: &[u8],
    atoms: &AtomTable,
) -> Result<CoreClusterReloadMsg, CoreReloadCodecError> {
    decode_core_reload_msg_with_opts(bytes, atoms, false)
}

/// Decodes ETF v131 wire bytes into a [`CoreClusterReloadMsg`] with OTP `[safe]`
/// atom-table admission (`EtfDecodeOpts { safe: true, .. }`), rejecting any
/// unseen atom with `CoreReloadCodecError::EtfDecode(EtfDecodeErr::BadArg)`
/// without interning new atoms into `atoms`.
///
/// Call [`intern_core_reload_protocol_atoms`] once when initializing `atoms` so
/// the fixed `hot_reload_*` tuple tags are pre-registered.
///
/// # Errors
///
/// Returns [`CoreReloadCodecError`] on wire-size overflow, unseen atoms,
/// malformed ETF bytes, or unrecognized control tuples.
pub fn decode_core_reload_msg_safe(
    bytes: &[u8],
    atoms: &AtomTable,
) -> Result<CoreClusterReloadMsg, CoreReloadCodecError> {
    decode_core_reload_msg_with_opts(bytes, atoms, true)
}

/// Decodes ETF v131 wire bytes into a [`CoreClusterReloadMsg`], selecting
/// `[safe]` atom-table lookup when `safe` is `true`.
///
/// `bytes` must hold exactly one term, and trailing bytes are rejected as
/// `EtfDecode(BadArg)`. This is the reload protocol's own framing rule: each
/// control message is one whole frame. OTP's `binary_to_term/1` ignores
/// trailing bytes.
///
/// # Errors
///
/// Returns [`CoreReloadCodecError`] on wire-size overflow, unseen atoms (when
/// `safe` is `true`), malformed ETF bytes, trailing bytes, or unrecognized
/// control tuples.
pub fn decode_core_reload_msg_with_opts(
    bytes: &[u8],
    atoms: &AtomTable,
    safe: bool,
) -> Result<CoreClusterReloadMsg, CoreReloadCodecError> {
    if bytes.len() > MAX_CORE_RELOAD_WIRE_BYTES {
        return Err(CoreReloadCodecError::WireLimit {
            actual: bytes.len(),
            limit: MAX_CORE_RELOAD_WIRE_BYTES,
        });
    }
    let opts = EtfDecodeOpts {
        safe,
        used: false,
        max_bytes: MAX_CORE_RELOAD_WIRE_BYTES,
        max_containers: 4096,
        local: false,
    };
    let (slab, consumed) = decode_etf_v131_to_detached(
        bytes,
        atoms,
        &NodeIdentityTable::new(),
        &no_node_identity(),
        None,
        opts,
    )
    .map_err(CoreReloadCodecError::EtfDecode)?;
    if consumed != bytes.len() {
        return Err(CoreReloadCodecError::EtfDecode(EtfDecodeErr::BadArg));
    }
    let tr = slab.as_turn_read();
    let elems =
        read_tuple_elems(&tr, slab.root).ok_or(CoreReloadCodecError::NotAClusterReloadMessage)?;
    let tag = elems
        .first()
        .and_then(|w| w.as_atom())
        .and_then(|id| atoms.resolve(id))
        .ok_or(CoreReloadCodecError::NotAClusterReloadMessage)?;

    match tag.as_str() {
        TAG_PREPARE => {
            let &[_, id_w, mod_w, bin_w, mig_w] = elems else {
                return Err(CoreReloadCodecError::Malformed {
                    tag: TAG_PREPARE,
                    detail: "expected 5-tuple {tag, id, module, bytecode, migration}",
                });
            };
            let update_id = decode_word_u64(&tr, id_w, TAG_PREPARE)?;
            let module = decode_word_atom(atoms, mod_w, TAG_PREPARE, "module")?;
            let migration_fn = decode_migration(atoms, mig_w, TAG_PREPARE)?;
            let bytecode = decode_word_binary(&tr, bin_w, TAG_PREPARE)?;
            Ok(CoreClusterReloadMsg::Prepare {
                update_id,
                module,
                bytecode,
                migration_fn,
            })
        }
        TAG_PREPARED => {
            let &[_, id_w, node_w, result_w] = elems else {
                return Err(CoreReloadCodecError::Malformed {
                    tag: TAG_PREPARED,
                    detail: "expected 4-tuple {tag, id, from_node, result}",
                });
            };
            let update_id = decode_word_u64(&tr, id_w, TAG_PREPARED)?;
            let from_node = decode_word_atom(atoms, node_w, TAG_PREPARED, "from_node")?;
            if let Some(atom_id) = result_w.as_atom() {
                return if atoms.resolve(atom_id).is_some_and(|s| s == "ok") {
                    Ok(CoreClusterReloadMsg::VoteYes {
                        update_id,
                        from_node,
                    })
                } else {
                    Err(CoreReloadCodecError::Malformed {
                        tag: TAG_PREPARED,
                        detail: "result atom must be `ok`",
                    })
                };
            }
            let Some(&[error_w, reason_w]) = read_tuple_elems(&tr, result_w) else {
                return Err(CoreReloadCodecError::Malformed {
                    tag: TAG_PREPARED,
                    detail: "result must be `ok` or `{error, Reason}`",
                });
            };
            let is_error = error_w
                .as_atom()
                .and_then(|id| atoms.resolve(id))
                .is_some_and(|s| s == "error");
            if !is_error {
                return Err(CoreReloadCodecError::Malformed {
                    tag: TAG_PREPARED,
                    detail: "result tuple must be tagged `error`",
                });
            }
            let reason = reason_w
                .as_atom()
                .and_then(|id| atoms.resolve(id))
                .unwrap_or_else(|| "remote_error".to_owned());
            Ok(CoreClusterReloadMsg::VoteNo {
                update_id,
                from_node,
                reason,
            })
        }
        TAG_COMMIT => {
            let update_id = decode_unary_u64(&tr, elems, TAG_COMMIT)?;
            Ok(CoreClusterReloadMsg::Commit { update_id })
        }
        TAG_ABORT => {
            let update_id = decode_unary_u64(&tr, elems, TAG_ABORT)?;
            Ok(CoreClusterReloadMsg::Abort { update_id })
        }
        TAG_ROLLBACK_PREPARE => {
            let &[_, id_w, mod_w, mig_w] = elems else {
                return Err(CoreReloadCodecError::Malformed {
                    tag: TAG_ROLLBACK_PREPARE,
                    detail: "expected 4-tuple {tag, id, module, migration}",
                });
            };
            let update_id = decode_word_u64(&tr, id_w, TAG_ROLLBACK_PREPARE)?;
            let module = decode_word_atom(atoms, mod_w, TAG_ROLLBACK_PREPARE, "module")?;
            let migration_fn = decode_migration(atoms, mig_w, TAG_ROLLBACK_PREPARE)?;
            Ok(CoreClusterReloadMsg::RollbackPrepare {
                update_id,
                module,
                migration_fn,
            })
        }
        TAG_ROLLBACK_COMMIT => {
            let update_id = decode_unary_u64(&tr, elems, TAG_ROLLBACK_COMMIT)?;
            Ok(CoreClusterReloadMsg::RollbackCommit { update_id })
        }
        _ => Err(CoreReloadCodecError::NotAClusterReloadMessage),
    }
}

fn alloc_slab_u64(slab: &mut DetachedEtfSlab, value: u64) -> RawWord {
    if let Ok(signed) = i64::try_from(value)
        && let Some(sm) = RawWord::try_from_i64(signed)
    {
        return sm;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::big_int_header(false, 1));
    slab.words.push(RawWord(value));
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn alloc_slab_binary(slab: &mut DetachedEtfSlab, bytes: &[u8]) -> RawWord {
    if bytes.len() <= 64 {
        let idx = slab.words.len();
        slab.words.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_proc_vec(&mut slab.words, bytes);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    } else {
        let bin_id = slab.bins.alloc_shared_bytes(bytes);
        let idx = slab.words.len();
        slab.words.push(RawWord::refc_bin_header(bytes.len()));
        slab.words.push(RawWord(bin_id as u64));
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }
}

fn alloc_slab_tuple(slab: &mut DetachedEtfSlab, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::tuple_header(elems.len()));
    slab.words.extend_from_slice(elems);
    RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
}

fn read_tuple_elems(src: &impl RawWordSource, word: RawWord) -> Option<&[RawWord]> {
    if word == RawWord::EMPTY_TUPLE {
        return Some(&[]);
    }
    let tail = src.read_tail(word, TAG_TUPLE)?;
    let hdr = tail.first()?.0;
    let arity = RawWord::header_payload(hdr);
    tail.get(1..1 + arity)
}

fn decode_unary_u64(
    src: &impl RawWordSource,
    elems: &[RawWord],
    tag: &'static str,
) -> Result<u64, CoreReloadCodecError> {
    let &[_, id_w] = elems else {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "expected 2-tuple {tag, id}",
        });
    };
    decode_word_u64(src, id_w, tag)
}

fn decode_word_u64(
    src: &impl RawWordSource,
    word: RawWord,
    tag: &'static str,
) -> Result<u64, CoreReloadCodecError> {
    if let Some(v) = word.as_small() {
        return u64::try_from(v).map_err(|_| CoreReloadCodecError::Malformed {
            tag,
            detail: "update id must be non-negative",
        });
    }
    let Some(tail) = src.read_tail(word, TAG_BOXED) else {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "update id must be an integer",
        });
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "truncated bigint",
        });
    };
    let hdr = hdr_w.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "update id must be an integer",
        });
    }
    let is_neg = ((hdr >> 7) & 1) != 0;
    let limb_count = RawWord::header_payload(hdr);
    if is_neg || limb_count != 1 {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "update id out of u64 range",
        });
    }
    let limb = tail.get(1).ok_or(CoreReloadCodecError::Malformed {
        tag,
        detail: "missing bigint limb",
    })?;
    Ok(limb.0)
}

fn decode_word_atom(
    atoms: &AtomTable,
    word: RawWord,
    tag: &'static str,
    field: &'static str,
) -> Result<String, CoreReloadCodecError> {
    word.as_atom()
        .and_then(|id| atoms.resolve(id))
        .ok_or(CoreReloadCodecError::Malformed { tag, detail: field })
}

fn decode_migration(
    atoms: &AtomTable,
    word: RawWord,
    tag: &'static str,
) -> Result<Option<String>, CoreReloadCodecError> {
    let name = decode_word_atom(atoms, word, tag, "migration_fn")?;
    Ok((name != "undefined").then_some(name))
}

fn decode_word_binary(
    src: &impl RawWordSource,
    word: RawWord,
    tag: &'static str,
) -> Result<Vec<u8>, CoreReloadCodecError> {
    let Some(tail) = src.read_tail(word, TAG_BOXED) else {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "bytecode element must be a binary",
        });
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "truncated binary header",
        });
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            if byte_len > MAX_CORE_RELOAD_BEAM_BYTES {
                return Err(CoreReloadCodecError::WireLimit {
                    actual: byte_len,
                    limit: MAX_CORE_RELOAD_BEAM_BYTES,
                });
            }
            let data_words = byte_len.div_ceil(8);
            let words = tail
                .get(1..1 + data_words)
                .ok_or(CoreReloadCodecError::Malformed {
                    tag,
                    detail: "truncated heap binary",
                })?;
            let mut out = Vec::with_capacity(byte_len);
            let mut remaining = byte_len;
            for w in words {
                let take = remaining.min(8);
                let le = w.0.to_le_bytes();
                if let Some(slice) = le.get(..take) {
                    out.extend_from_slice(slice);
                }
                remaining -= take;
            }
            Ok(out)
        }
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            if byte_len > MAX_CORE_RELOAD_BEAM_BYTES {
                return Err(CoreReloadCodecError::WireLimit {
                    actual: byte_len,
                    limit: MAX_CORE_RELOAD_BEAM_BYTES,
                });
            }
            let bin_id = tail
                .get(1)
                .ok_or(CoreReloadCodecError::Malformed {
                    tag,
                    detail: "missing refc bin id",
                })?
                .0 as u32;
            let slice =
                src.read_bin_slice(bin_id, byte_len)
                    .ok_or(CoreReloadCodecError::Malformed {
                        tag,
                        detail: "missing refc bin payload",
                    })?;
            Ok(slice.to_vec())
        }
        _ => Err(CoreReloadCodecError::Malformed {
            tag,
            detail: "bytecode element must be a binary",
        }),
    }
}

// ============================================================================
// Pure Sans-IO 2PC State Machine (`CoreClusterReload`)
// ============================================================================

#[derive(Debug, Clone)]
enum StagedKind {
    Forward { bytecode: Vec<u8> },
    Rollback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedKindTag {
    Forward,
    Rollback,
}

#[derive(Debug, Clone)]
struct Staged {
    module: String,
    migration_fn: Option<String>,
    kind: StagedKind,
    coordinator: String,
}

impl Staged {
    const fn kind_tag(&self) -> StagedKindTag {
        match self.kind {
            StagedKind::Forward { .. } => StagedKindTag::Forward,
            StagedKind::Rollback => StagedKindTag::Rollback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoordKind {
    Forward,
    Rollback,
}

#[derive(Debug)]
enum Phase {
    Idle,
    Coordinating {
        update_id: CoreUpdateId,
        kind: CoordKind,
        expected: HashSet<String>,
        votes_yes: HashSet<String>,
        deadline: Instant,
    },
    Prepared {
        update_id: CoreUpdateId,
        staged: Staged,
        deadline: Instant,
    },
}

/// Pure sans-I/O 2PC cluster reload state machine backed by
/// [`dreamvm_core_code::beam_loader::load_beam_module`] for prepare-time validation.
pub struct CoreClusterReload {
    local_node: String,
    config: CoreClusterReloadConfig,
    phase: Phase,
    aborted_locally: Vec<AbortedLocally>,
}

/// A prepared operation this participant abandoned on its own (coordinator
/// down or decision timeout), kept so a late decision for it reports divergence.
#[derive(Debug)]
struct AbortedLocally {
    update_id: CoreUpdateId,
    kind: StagedKindTag,
    coordinator: String,
}

impl CoreClusterReload {
    /// Creates an idle [`CoreClusterReload`] state machine for `local_node`.
    #[must_use]
    pub fn new(local_node: impl Into<String>, config: CoreClusterReloadConfig) -> Self {
        Self {
            local_node: local_node.into(),
            config,
            phase: Phase::Idle,
            aborted_locally: Vec::new(),
        }
    }

    /// Returns `true` when no 2PC update is currently active.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    /// Returns the active role, or `None` when idle.
    #[must_use]
    pub const fn role(&self) -> Option<CoreReloadRole> {
        match self.phase {
            Phase::Idle => None,
            Phase::Coordinating { .. } => Some(CoreReloadRole::Coordinator),
            Phase::Prepared { .. } => Some(CoreReloadRole::Participant),
        }
    }

    /// Initiates a forward cluster-wide hot reload as coordinator at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreClusterReloadError`] when another update is in flight,
    /// `expected` exceeds [`MAX_CORE_RELOAD_EXPECTED_NODES`], or `bytecode`
    /// exceeds [`MAX_CORE_RELOAD_BEAM_BYTES`].
    pub fn submit(
        &mut self,
        update_id: CoreUpdateId,
        module: impl Into<String>,
        bytecode: Vec<u8>,
        migration_fn: Option<String>,
        expected: Vec<String>,
        now: Instant,
    ) -> Result<Vec<CoreClusterReloadAction>, CoreClusterReloadError> {
        if let Some(in_flight) = self.in_flight_id() {
            return Err(CoreClusterReloadError::AlreadyInFlight(in_flight));
        }
        if expected.len() > MAX_CORE_RELOAD_EXPECTED_NODES {
            return Err(CoreClusterReloadError::TooManyExpectedNodes {
                actual: expected.len(),
                limit: MAX_CORE_RELOAD_EXPECTED_NODES,
            });
        }
        if bytecode.len() > MAX_CORE_RELOAD_BEAM_BYTES {
            return Err(CoreClusterReloadError::PayloadTooLarge {
                actual: bytecode.len(),
                limit: MAX_CORE_RELOAD_BEAM_BYTES,
            });
        }
        let prepare = CoreClusterReloadAction::Broadcast {
            msg: CoreClusterReloadMsg::Prepare {
                update_id,
                module: module.into(),
                bytecode,
                migration_fn,
            },
        };
        Ok(self.begin_coordinating(update_id, CoordKind::Forward, expected, prepare, now))
    }

    /// Initiates a reverse-2PC rollback across the cluster as coordinator at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreClusterReloadError`] when another update is in flight or
    /// `expected` exceeds [`MAX_CORE_RELOAD_EXPECTED_NODES`].
    pub fn submit_rollback(
        &mut self,
        update_id: CoreUpdateId,
        module: impl Into<String>,
        migration_fn: Option<String>,
        expected: Vec<String>,
        now: Instant,
    ) -> Result<Vec<CoreClusterReloadAction>, CoreClusterReloadError> {
        if let Some(in_flight) = self.in_flight_id() {
            return Err(CoreClusterReloadError::AlreadyInFlight(in_flight));
        }
        if expected.len() > MAX_CORE_RELOAD_EXPECTED_NODES {
            return Err(CoreClusterReloadError::TooManyExpectedNodes {
                actual: expected.len(),
                limit: MAX_CORE_RELOAD_EXPECTED_NODES,
            });
        }
        let prepare = CoreClusterReloadAction::Broadcast {
            msg: CoreClusterReloadMsg::RollbackPrepare {
                update_id,
                module: module.into(),
                migration_fn,
            },
        };
        Ok(self.begin_coordinating(update_id, CoordKind::Rollback, expected, prepare, now))
    }

    /// Processes an inbound [`CoreClusterReloadMsg`] authenticated as sent by `from_node`.
    ///
    /// `now` starts the deadline of a new vote or decision wait. A vote that
    /// reaches the coordinator after its deadline aborts the update; a
    /// participant's decision wait expires only in [`Self::tick`].
    pub fn on_message(
        &mut self,
        msg: CoreClusterReloadMsg,
        from_node: &str,
        now: Instant,
        slot: CoreSlotStatus,
    ) -> Vec<CoreClusterReloadAction> {
        match msg {
            CoreClusterReloadMsg::Prepare {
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
            CoreClusterReloadMsg::VoteYes {
                update_id,
                from_node: replier,
            } => {
                if replier != from_node {
                    Vec::new()
                } else {
                    self.on_vote(update_id, from_node, None, now)
                }
            }
            CoreClusterReloadMsg::VoteNo {
                update_id,
                from_node: replier,
                reason,
            } => {
                if replier != from_node {
                    Vec::new()
                } else {
                    self.on_vote(update_id, from_node, Some(reason), now)
                }
            }
            CoreClusterReloadMsg::Commit { update_id } => self.on_commit(update_id, from_node),
            CoreClusterReloadMsg::Abort { update_id } => self.on_abort(update_id, from_node),
            CoreClusterReloadMsg::RollbackPrepare {
                update_id,
                module,
                migration_fn,
            } => self.on_rollback_prepare(update_id, module, migration_fn, from_node, now, slot),
            CoreClusterReloadMsg::RollbackCommit { update_id } => {
                self.on_rollback_commit(update_id, from_node)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_prepare(
        &mut self,
        update_id: CoreUpdateId,
        module: String,
        bytecode: Vec<u8>,
        migration_fn: Option<String>,
        coordinator_node: &str,
        now: Instant,
        slot: CoreSlotStatus,
    ) -> Vec<CoreClusterReloadAction> {
        if let Some(in_flight) = self.in_flight_id() {
            if in_flight != update_id {
                return vec![self.reply_no(
                    update_id,
                    coordinator_node,
                    "busy_with_another_update",
                )];
            }
            return if self.is_exact_forward_replay(
                update_id,
                &module,
                &bytecode,
                migration_fn.as_deref(),
                coordinator_node,
            ) {
                vec![self.reply_yes(update_id, coordinator_node)]
            } else {
                Vec::new()
            };
        }

        if slot == CoreSlotStatus::Blocked {
            return vec![self.reply_no(update_id, coordinator_node, "not_purged")];
        }
        if bytecode.is_empty() || bytecode.len() > MAX_CORE_RELOAD_BEAM_BYTES {
            return vec![self.reply_no(update_id, coordinator_node, "invalid_bytecode_size")];
        }

        let validation_atoms = AtomTable::with_bootstrap();
        match load_beam_module(&bytecode, &validation_atoms) {
            Ok(code_mod) => {
                let Some(decoded_name) = validation_atoms.resolve(code_mod.name_atom) else {
                    return vec![self.reply_no(update_id, coordinator_node, "decode_failed")];
                };
                if decoded_name != module {
                    return vec![self.reply_no(
                        update_id,
                        coordinator_node,
                        "module_name_mismatch",
                    )];
                }
                let staged = Staged {
                    module,
                    migration_fn,
                    kind: StagedKind::Forward { bytecode },
                    coordinator: coordinator_node.to_owned(),
                };
                self.phase = Phase::Prepared {
                    update_id,
                    staged,
                    deadline: self.prepare_deadline(now),
                };
                vec![self.reply_yes(update_id, coordinator_node)]
            }
            Err(_) => vec![self.reply_no(update_id, coordinator_node, "decode_failed")],
        }
    }

    fn on_rollback_prepare(
        &mut self,
        update_id: CoreUpdateId,
        module: String,
        migration_fn: Option<String>,
        coordinator_node: &str,
        now: Instant,
        slot: CoreSlotStatus,
    ) -> Vec<CoreClusterReloadAction> {
        if let Some(in_flight) = self.in_flight_id() {
            if in_flight != update_id {
                return vec![self.reply_no(
                    update_id,
                    coordinator_node,
                    "busy_with_another_update",
                )];
            }
            return if self.is_exact_rollback_replay(
                update_id,
                &module,
                migration_fn.as_deref(),
                coordinator_node,
            ) {
                vec![self.reply_yes(update_id, coordinator_node)]
            } else {
                Vec::new()
            };
        }

        if slot == CoreSlotStatus::Blocked {
            return vec![
                CoreClusterReloadAction::ReverseMigrationFailed {
                    update_id,
                    module,
                    reason: "no_reverse_migration".to_owned(),
                },
                self.reply_no(update_id, coordinator_node, "no_reverse_migration"),
            ];
        }

        let staged = Staged {
            module,
            migration_fn,
            kind: StagedKind::Rollback,
            coordinator: coordinator_node.to_owned(),
        };
        self.phase = Phase::Prepared {
            update_id,
            staged,
            deadline: self.prepare_deadline(now),
        };
        vec![self.reply_yes(update_id, coordinator_node)]
    }

    fn on_vote(
        &mut self,
        update_id: CoreUpdateId,
        replier: &str,
        no_reason: Option<String>,
        now: Instant,
    ) -> Vec<CoreClusterReloadAction> {
        let Phase::Coordinating {
            update_id: coord_id,
            kind,
            expected,
            votes_yes,
            deadline,
        } = &mut self.phase
        else {
            return Vec::new();
        };
        if *coord_id != update_id || !expected.contains(replier) {
            return Vec::new();
        }
        if now >= *deadline {
            return self.abort_coordinating(update_id, None);
        }
        let kind = *kind;
        if let Some(reason) = no_reason {
            return self.abort_coordinating(update_id, Some((replier.to_owned(), reason)));
        }

        votes_yes.insert(replier.to_owned());
        if votes_yes.len() == expected.len() {
            self.phase = Phase::Idle;
            let msg = match kind {
                CoordKind::Forward => CoreClusterReloadMsg::Commit { update_id },
                CoordKind::Rollback => CoreClusterReloadMsg::RollbackCommit { update_id },
            };
            vec![CoreClusterReloadAction::Broadcast { msg }]
        } else {
            Vec::new()
        }
    }

    fn on_commit(
        &mut self,
        update_id: CoreUpdateId,
        coordinator_node: &str,
    ) -> Vec<CoreClusterReloadAction> {
        let Some(staged) =
            self.take_prepared_for(update_id, StagedKindTag::Forward, coordinator_node)
        else {
            return self.late_decision(update_id, StagedKindTag::Forward, coordinator_node);
        };
        let StagedKind::Forward { bytecode } = staged.kind else {
            return Vec::new();
        };
        vec![
            CoreClusterReloadAction::Commit {
                module: staged.module.clone(),
                bytecode,
                migration_fn: staged.migration_fn.clone(),
            },
            CoreClusterReloadAction::DriveCodeChange {
                module: staged.module,
                migration_fn: staged.migration_fn,
                direction: CoreCodeChangeDirection::Up,
            },
        ]
    }

    fn on_rollback_commit(
        &mut self,
        update_id: CoreUpdateId,
        coordinator_node: &str,
    ) -> Vec<CoreClusterReloadAction> {
        let Some(staged) =
            self.take_prepared_for(update_id, StagedKindTag::Rollback, coordinator_node)
        else {
            return self.late_decision(update_id, StagedKindTag::Rollback, coordinator_node);
        };
        vec![
            CoreClusterReloadAction::RollbackCommit {
                module: staged.module.clone(),
                migration_fn: staged.migration_fn.clone(),
            },
            CoreClusterReloadAction::DriveCodeChange {
                module: staged.module,
                migration_fn: staged.migration_fn,
                direction: CoreCodeChangeDirection::Down,
            },
        ]
    }

    fn take_prepared_for(
        &mut self,
        update_id: CoreUpdateId,
        want: StagedKindTag,
        coordinator_node: &str,
    ) -> Option<Staged> {
        let matches = matches!(
            &self.phase,
            Phase::Prepared { update_id: id, staged, .. }
                if *id == update_id
                    && staged.kind_tag() == want
                    && staged.coordinator == coordinator_node
        );
        if !matches {
            return None;
        }
        // A replayed prepare re-staged an operation this node had abandoned;
        // handing off its decision settles that earlier self-abort.
        self.aborted_locally.retain(|aborted| {
            aborted.update_id != update_id
                || aborted.kind != want
                || aborted.coordinator != coordinator_node
        });
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Prepared { staged, .. } => Some(staged),
            _ => None,
        }
    }

    /// A commit decision matching an operation this participant already
    /// abandoned on its own reports divergence; any other stray decision is ignored.
    fn late_decision(
        &mut self,
        update_id: CoreUpdateId,
        kind: StagedKindTag,
        coordinator_node: &str,
    ) -> Vec<CoreClusterReloadAction> {
        let Some(pos) = self.aborted_locally.iter().position(|aborted| {
            aborted.update_id == update_id
                && aborted.kind == kind
                && aborted.coordinator == coordinator_node
        }) else {
            return Vec::new();
        };
        self.aborted_locally.remove(pos);
        vec![CoreClusterReloadAction::Divergence { update_id }]
    }

    fn on_abort(
        &mut self,
        update_id: CoreUpdateId,
        coordinator_node: &str,
    ) -> Vec<CoreClusterReloadAction> {
        self.aborted_locally.retain(|aborted| {
            aborted.update_id != update_id || aborted.coordinator != coordinator_node
        });
        match &self.phase {
            Phase::Prepared {
                update_id: id,
                staged,
                ..
            } if *id == update_id && staged.coordinator == coordinator_node => {
                self.phase = Phase::Idle;
                vec![CoreClusterReloadAction::Rollback {
                    update_id,
                    rejection: None,
                }]
            }
            Phase::Coordinating { update_id: id, .. }
                if *id == update_id && self.local_node == coordinator_node =>
            {
                self.phase = Phase::Idle;
                vec![CoreClusterReloadAction::Rollback {
                    update_id,
                    rejection: None,
                }]
            }
            _ => Vec::new(),
        }
    }

    /// Reacts to a peer node disconnect (`nodedown`), aborting coordinator
    /// tallies or self-aborting participants whose coordinator went down.
    pub fn on_nodedown(&mut self, down_node: &str) -> Vec<CoreClusterReloadAction> {
        match &self.phase {
            Phase::Coordinating {
                update_id,
                expected,
                ..
            } => {
                let update_id = *update_id;
                if expected.contains(down_node) {
                    self.abort_coordinating(update_id, None)
                } else {
                    Vec::new()
                }
            }
            Phase::Prepared { staged, .. } if staged.coordinator == down_node => {
                self.abandon_prepared()
            }
            Phase::Prepared { .. } | Phase::Idle => Vec::new(),
        }
    }

    /// Advances monotonic time and aborts an expired vote or decision wait.
    /// Drivers call this while a transaction is active, even without incoming messages.
    ///
    /// A participant's decision wait expires only here. A coordinator decision
    /// delivered through [`Self::on_message`] before the next `tick` is applied
    /// even when its deadline has passed, because applying the decision keeps
    /// this node in step with the cluster while abandoning it would diverge.
    pub fn tick(&mut self, now: Instant) -> Vec<CoreClusterReloadAction> {
        match &self.phase {
            Phase::Coordinating {
                update_id,
                deadline,
                ..
            } if now >= *deadline => self.abort_coordinating(*update_id, None),
            Phase::Prepared { deadline, .. } if now >= *deadline => self.abandon_prepared(),
            _ => Vec::new(),
        }
    }

    /// Drops the prepared operation without a coordinator decision, recording
    /// it so a late commit for it reports [`CoreClusterReloadAction::Divergence`].
    fn abandon_prepared(&mut self) -> Vec<CoreClusterReloadAction> {
        let Phase::Prepared {
            update_id, staged, ..
        } = &self.phase
        else {
            return Vec::new();
        };
        let update_id = *update_id;
        let aborted = AbortedLocally {
            update_id,
            kind: staged.kind_tag(),
            coordinator: staged.coordinator.clone(),
        };
        self.phase = Phase::Idle;
        if self.aborted_locally.len() >= MAX_CORE_RELOAD_ABORTED_HISTORY {
            self.aborted_locally.remove(0);
        }
        self.aborted_locally.push(aborted);
        vec![CoreClusterReloadAction::Rollback {
            update_id,
            rejection: None,
        }]
    }

    fn prepare_deadline(&self, now: Instant) -> Instant {
        now.checked_add(self.config.prepare_timeout).unwrap_or(now)
    }

    fn abort_coordinating(
        &mut self,
        update_id: CoreUpdateId,
        rejection: Option<(String, String)>,
    ) -> Vec<CoreClusterReloadAction> {
        self.phase = Phase::Idle;
        vec![
            CoreClusterReloadAction::Broadcast {
                msg: CoreClusterReloadMsg::Abort { update_id },
            },
            CoreClusterReloadAction::Rollback {
                update_id,
                rejection,
            },
        ]
    }

    fn begin_coordinating(
        &mut self,
        update_id: CoreUpdateId,
        kind: CoordKind,
        expected: Vec<String>,
        prepare: CoreClusterReloadAction,
        now: Instant,
    ) -> Vec<CoreClusterReloadAction> {
        let expected: HashSet<String> = expected.into_iter().collect();
        if expected.is_empty() {
            self.phase = Phase::Idle;
            let commit = match kind {
                CoordKind::Forward => CoreClusterReloadMsg::Commit { update_id },
                CoordKind::Rollback => CoreClusterReloadMsg::RollbackCommit { update_id },
            };
            return vec![prepare, CoreClusterReloadAction::Broadcast { msg: commit }];
        }
        self.phase = Phase::Coordinating {
            update_id,
            kind,
            expected,
            votes_yes: HashSet::new(),
            deadline: self.prepare_deadline(now),
        };
        vec![prepare]
    }

    const fn in_flight_id(&self) -> Option<CoreUpdateId> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Coordinating { update_id, .. } | Phase::Prepared { update_id, .. } => {
                Some(*update_id)
            }
        }
    }

    fn is_exact_forward_replay(
        &self,
        update_id: CoreUpdateId,
        module: &str,
        bytecode: &[u8],
        migration_fn: Option<&str>,
        coordinator_node: &str,
    ) -> bool {
        matches!(
            &self.phase,
            Phase::Prepared {
                update_id: id,
                staged: Staged {
                    module: staged_module,
                    migration_fn: staged_migration,
                    kind: StagedKind::Forward { bytecode: staged_bytecode, .. },
                    coordinator,
                },
                ..
            } if *id == update_id
                && staged_module == module
                && staged_migration.as_deref() == migration_fn
                && staged_bytecode == bytecode
                && coordinator == coordinator_node
        )
    }

    fn is_exact_rollback_replay(
        &self,
        update_id: CoreUpdateId,
        module: &str,
        migration_fn: Option<&str>,
        coordinator_node: &str,
    ) -> bool {
        matches!(
            &self.phase,
            Phase::Prepared {
                update_id: id,
                staged: Staged {
                    module: staged_module,
                    migration_fn: staged_migration,
                    kind: StagedKind::Rollback,
                    coordinator,
                },
                ..
            } if *id == update_id
                && staged_module == module
                && staged_migration.as_deref() == migration_fn
                && coordinator == coordinator_node
        )
    }

    fn reply_yes(
        &self,
        update_id: CoreUpdateId,
        coordinator_node: &str,
    ) -> CoreClusterReloadAction {
        CoreClusterReloadAction::ReplyToCoordinator {
            coordinator_node: coordinator_node.to_owned(),
            msg: CoreClusterReloadMsg::VoteYes {
                update_id,
                from_node: self.local_node.clone(),
            },
        }
    }

    fn reply_no(
        &self,
        update_id: CoreUpdateId,
        coordinator_node: &str,
        reason: &str,
    ) -> CoreClusterReloadAction {
        CoreClusterReloadAction::ReplyToCoordinator {
            coordinator_node: coordinator_node.to_owned(),
            msg: CoreClusterReloadMsg::VoteNo {
                update_id,
                from_node: self.local_node.clone(),
                reason: reason.to_owned(),
            },
        }
    }
}

// ============================================================================
// `dreamvm_core_code::CodeServer` Driver, Purge Gate, & Canary/Epoch Tracking
// ============================================================================

/// Failures applying a 2PC reload action to [`dreamvm_core_code::CodeServer`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreCodeLoadError {
    /// Bytecode failed `dreamvm-core-code` parsing or exceeds caps.
    #[error("beam load failed: {0}")]
    BeamLoad(String),
    /// Decoded module atom could not be resolved.
    #[error("missing decoded module atom")]
    MissingModuleAtom,
    /// Two-generation slot has both `curr` and `old` occupied; purge required first.
    #[error("module {0} has unpurged old generation")]
    NotPurged(String),
    /// Staged `-on_load` callback rejected the candidate; `pending` was aborted
    /// and `curr`/`old` remain untouched.
    #[error("module {module} on_load rejected: {reason}")]
    OnLoadRejected {
        /// Module name.
        module: String,
        /// Rejection reason from the `on_load` runner.
        reason: String,
    },
    /// Rollback requested with no `old` generation or retained bytecode.
    #[error("module {0} has no prior generation to roll back to")]
    NoPriorGeneration(String),
    /// Active canary pin blocks purging or discarding a live generation.
    #[error("module {0} generation is pinned by active canary")]
    PurgeBlockedByCanary(String),
    /// The module declares an `-on_load` function and the caller supplied no
    /// runner for it; the module was not loaded.
    #[error("module {0} declares on_load; load it with an on_load runner")]
    OnLoadRunnerRequired(String),
}

/// Checks 2-generation purge readiness on a [`CodeServer`] for forward load or
/// rollback without interning unseen module atoms.
#[must_use]
pub fn probe_core_slot_status(
    server: &CodeServer,
    atoms: &AtomTable,
    module_name: &str,
    is_rollback: bool,
    has_blocking_canary_pin: bool,
) -> CoreSlotStatus {
    let Some(mod_atom) = atoms.lookup(module_name) else {
        return if is_rollback {
            CoreSlotStatus::Blocked
        } else {
            CoreSlotStatus::Ready
        };
    };
    if server.has_pending_on_load(mod_atom) {
        return CoreSlotStatus::Blocked;
    }
    if is_rollback {
        if server.get_old(mod_atom).is_some() && !has_blocking_canary_pin {
            CoreSlotStatus::Ready
        } else {
            CoreSlotStatus::Blocked
        }
    } else if server.get_active(mod_atom).is_some() && server.get_old(mod_atom).is_some() {
        CoreSlotStatus::Blocked
    } else {
        CoreSlotStatus::Ready
    }
}

/// Loads raw `.beam` bytes directly into [`dreamvm_core_code::CodeServer`],
/// enforcing the 2-generation `(curr, old)` purge gate (`NotPurged` if both
/// `curr` and `old` are occupied) and atomically promoting `curr -> old` and
/// `new -> curr`.
///
/// A module that declares an `-on_load` function is refused with
/// [`CoreCodeLoadError::OnLoadRunnerRequired`]: as in OTP's `code_server`, such
/// a module becomes current only after its `on_load` function returns `ok`, so
/// load it with [`load_beam_bytes_with_on_load`].
///
/// # Errors
///
/// Returns [`CoreCodeLoadError`] on invalid `.beam` bytes, oversized payload,
/// an unpurged `old` generation, or a declared `-on_load` function.
pub fn load_beam_bytes(
    server: &mut CodeServer,
    atoms: &AtomTable,
    bytecode: &[u8],
) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
    load_beam(server, atoms, bytecode, NO_ON_LOAD_RUNNER)
}

/// Stages raw `.beam` bytes into [`CodeServer::stage_on_load`], invokes
/// `on_load_runner` while the candidate is isolated in `pending`, and commits
/// `pending -> curr` (`curr -> old`) only when `on_load_runner` returns
/// `Ok(())`.
///
/// If `on_load_runner` returns `Err(reason)` or unwinds, `DropGuard` calls
/// [`CodeServer::abort_on_load`] so `curr` and `old` remain completely untouched.
///
/// # Errors
///
/// Returns [`CoreCodeLoadError`] on invalid `.beam` bytes, an unpurged `old`
/// slot, an already-pending `on_load`, or `on_load` rejection.
pub fn load_beam_bytes_with_on_load(
    server: &mut CodeServer,
    atoms: &AtomTable,
    bytecode: &[u8],
    on_load_runner: impl FnOnce(&CodeModule) -> Result<(), String>,
) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
    load_beam(server, atoms, bytecode, Some(on_load_runner))
}

type OnLoadRunnerFn = fn(&CodeModule) -> Result<(), String>;

/// The runner argument for loads that have no `on_load` runner.
const NO_ON_LOAD_RUNNER: Option<OnLoadRunnerFn> = None;

/// Loads `bytecode`, running `on_load_runner` on the staged module when one is
/// supplied and refusing a module that declares `-on_load` when none is.
fn load_beam(
    server: &mut CodeServer,
    atoms: &AtomTable,
    bytecode: &[u8],
    on_load_runner: Option<impl FnOnce(&CodeModule) -> Result<(), String>>,
) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
    if bytecode.is_empty() || bytecode.len() > MAX_CORE_RELOAD_BEAM_BYTES {
        return Err(CoreCodeLoadError::BeamLoad(format!(
            "invalid bytecode length {}",
            bytecode.len()
        )));
    }
    let module = load_beam_module(bytecode, atoms)
        .map_err(|err| CoreCodeLoadError::BeamLoad(format!("{err:?}")))?;
    let name_atom = module.name_atom;
    let mod_name = atoms
        .resolve(name_atom)
        .ok_or(CoreCodeLoadError::MissingModuleAtom)?;
    if on_load_runner.is_none() && module.on_load_entry_pc.is_some() {
        return Err(CoreCodeLoadError::OnLoadRunnerRequired(mod_name));
    }
    if server.get_active(name_atom).is_some() && server.get_old(name_atom).is_some() {
        return Err(CoreCodeLoadError::NotPurged(mod_name));
    }
    let (_, staged_arc) =
        server
            .stage_on_load(module, RawWord::nil())
            .map_err(|err| match err {
                CodeLoadError::NotPurged => CoreCodeLoadError::NotPurged(mod_name.clone()),
                other => CoreCodeLoadError::BeamLoad(format!("{other:?}")),
            })?;

    let guard = DropGuard::new(server, move |srv| {
        let _ = srv.abort_on_load(name_atom);
    });

    if let Some(runner) = on_load_runner
        && let Err(reason) = runner(&staged_arc)
    {
        drop(guard);
        return Err(CoreCodeLoadError::OnLoadRejected {
            module: mod_name,
            reason,
        });
    }

    let srv = DropGuard::dismiss(guard);
    srv.commit_on_load(name_atom)
        .map_err(|err| CoreCodeLoadError::BeamLoad(format!("{err:?}")))
}

/// Per-module canary and epoch tracking snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreCanaryEpochSnapshot {
    /// Current live `ModuleEpoch` (`0` if unloaded).
    pub curr_epoch: u64,
    /// Current `mod_id` in `CodeServer`.
    pub curr_mod_id: Option<u32>,
    /// Prior `mod_id` in `CodeServer` `old` slot.
    pub old_mod_id: Option<u32>,
    /// Epoch pinned by active canary processes on this module.
    pub pinned_epochs: HashMap<String, u64>,
}

type GenerationPair = (Option<Vec<u8>>, Option<Vec<u8>>);

/// Integrated single-node cluster-reload participant/coordinator driver pairing
/// [`CoreClusterReload`] with [`dreamvm_core_code::CodeServer`] and canary/epoch
/// tracking.
pub struct CoreClusterNode {
    /// Node name.
    pub node_name: String,
    /// VM atom table shared with `CodeServer`.
    pub atoms: Arc<AtomTable>,
    /// Live 2-generation `CodeServer`.
    pub code_server: CodeServer,
    /// Pure 2PC state machine.
    pub machine: CoreClusterReload,
    canary_pins: HashMap<String, HashMap<String, u64>>,
    generations: HashMap<String, GenerationPair>,
}

impl CoreClusterNode {
    /// Constructs a new node driver with a fresh [`CodeServer`] and [`AtomTable`]
    /// pre-populated with the fixed 2PC protocol atoms.
    #[must_use]
    pub fn new(node_name: impl Into<String>, config: CoreClusterReloadConfig) -> Self {
        let node_name = node_name.into();
        let machine = CoreClusterReload::new(node_name.clone(), config);
        let atoms = Arc::new(AtomTable::with_bootstrap());
        intern_core_reload_protocol_atoms(&atoms);
        Self {
            node_name,
            atoms,
            code_server: CodeServer::new(),
            machine,
            canary_pins: HashMap::new(),
            generations: HashMap::new(),
        }
    }

    /// Loads initial or upgraded `.beam` bytes directly into this node's
    /// [`CodeServer`], tracking `(curr, old)` generation bytes for rollback.
    ///
    /// # Errors
    ///
    /// Returns [`CoreCodeLoadError`] if `.beam` parsing fails, `old` is
    /// unpurged, or the module declares `-on_load`
    /// ([`CoreCodeLoadError::OnLoadRunnerRequired`]; use
    /// [`Self::load_local_beam_with_on_load`]).
    pub fn load_local_beam(
        &mut self,
        bytecode: &[u8],
    ) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
        self.load_local(bytecode, NO_ON_LOAD_RUNNER)
    }

    /// Loads initial or upgraded `.beam` bytes with a transactional `on_load`
    /// hook; on `Err`, `pending` is aborted and `(curr, old)` stay untouched.
    ///
    /// # Errors
    ///
    /// Returns [`CoreCodeLoadError`] on `.beam` error, unpurged `old`, or
    /// `on_load` rejection.
    pub fn load_local_beam_with_on_load(
        &mut self,
        bytecode: &[u8],
        on_load_runner: impl FnOnce(&CodeModule) -> Result<(), String>,
    ) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
        self.load_local(bytecode, Some(on_load_runner))
    }

    fn load_local(
        &mut self,
        bytecode: &[u8],
        on_load_runner: Option<impl FnOnce(&CodeModule) -> Result<(), String>>,
    ) -> Result<Arc<CodeModule>, CoreCodeLoadError> {
        let loaded = load_beam(&mut self.code_server, &self.atoms, bytecode, on_load_runner)?;
        let mod_name = self
            .atoms
            .resolve(loaded.name_atom)
            .ok_or(CoreCodeLoadError::MissingModuleAtom)?;
        let entry = self.generations.entry(mod_name).or_insert((None, None));
        let prev_curr = entry.0.take();
        entry.1 = prev_curr;
        entry.0 = Some(bytecode.to_vec());
        Ok(loaded)
    }

    fn has_curr_epoch_pin(&self, module_name: &str) -> bool {
        let Some(mod_atom) = self.atoms.lookup(module_name) else {
            return false;
        };
        let curr_epoch = self.code_server.module_epoch_of(mod_atom);
        if curr_epoch == 0 {
            return false;
        }
        self.canary_pins
            .get(module_name)
            .is_some_and(|pins| pins.values().any(|&ep| ep >= curr_epoch))
    }

    /// Queries 2-generation readiness for `module_name`.
    ///
    /// - Forward reload (`is_rollback == false`) requires `old` to be unoccupied
    ///   (so an unpurged `old` generation pinned by a canary blocks `v3` ->
    ///   `VoteNo("not_purged")`).
    /// - Reverse rollback (`is_rollback == true`) requires `old` to exist and no
    ///   canary to be pinned to the `curr` generation that rollback discards
    ///   (while canaries still pinned to `old` allow rolling back to `old`).
    #[must_use]
    pub fn slot_status(&self, module_name: &str, is_rollback: bool) -> CoreSlotStatus {
        let blocking_pin = if is_rollback {
            self.has_curr_epoch_pin(module_name)
        } else {
            false
        };
        probe_core_slot_status(
            &self.code_server,
            &self.atoms,
            module_name,
            is_rollback,
            blocking_pin,
        )
    }

    /// Feeds an inbound 2PC message into the node's state machine using the
    /// live [`CodeServer`] slot status.
    pub fn on_message(
        &mut self,
        msg: CoreClusterReloadMsg,
        from_node: &str,
        now: Instant,
    ) -> Vec<CoreClusterReloadAction> {
        let slot = match &msg {
            CoreClusterReloadMsg::Prepare { module, .. } => self.slot_status(module, false),
            CoreClusterReloadMsg::RollbackPrepare { module, .. } => self.slot_status(module, true),
            _ => CoreSlotStatus::Ready,
        };
        self.machine.on_message(msg, from_node, now, slot)
    }

    /// Pins a canary worker onto `module`'s current `ModuleEpoch`, replacing
    /// any earlier pin of the same `canary_id` on `module`.
    ///
    /// Returns `None` when `module` has no current generation, or when the pin
    /// would be new and the node already holds [`MAX_CORE_RELOAD_CANARY_PINS`]
    /// pins across all modules.
    pub fn pin_canary(&mut self, module: &str, canary_id: impl Into<String>) -> Option<u64> {
        let mod_atom = self.atoms.lookup(module)?;
        let epoch = self.code_server.module_epoch_of(mod_atom);
        if epoch == 0 {
            return None;
        }
        let canary_id = canary_id.into();
        let replaces = self
            .canary_pins
            .get(module)
            .is_some_and(|pins| pins.contains_key(&canary_id));
        let node_pins: usize = self.canary_pins.values().map(HashMap::len).sum();
        if !replaces && node_pins >= MAX_CORE_RELOAD_CANARY_PINS {
            return None;
        }
        self.canary_pins
            .entry(module.to_owned())
            .or_default()
            .insert(canary_id, epoch);
        Some(epoch)
    }

    /// Releases a canary worker pin on `module`.
    pub fn unpin_canary(&mut self, module: &str, canary_id: &str) -> bool {
        let Some(pins) = self.canary_pins.get_mut(module) else {
            return false;
        };
        let removed = pins.remove(canary_id).is_some();
        if pins.is_empty() {
            self.canary_pins.remove(module);
        }
        removed
    }

    /// Returns the canary and 2-generation epoch snapshot for `module`.
    #[must_use]
    pub fn canary_epoch_snapshot(&self, module: &str) -> CoreCanaryEpochSnapshot {
        let (curr_epoch, curr_mod_id, old_mod_id) = match self.atoms.lookup(module) {
            Some(mod_atom) => (
                self.code_server.module_epoch_of(mod_atom),
                self.code_server.active_id_of(mod_atom),
                self.code_server.old_id_of(mod_atom),
            ),
            None => (0, None, None),
        };
        CoreCanaryEpochSnapshot {
            curr_epoch,
            curr_mod_id,
            old_mod_id,
            pinned_epochs: self.canary_pins.get(module).cloned().unwrap_or_default(),
        }
    }

    /// Runs `soft_purge` on `module`'s `old` generation, refusing if any canary
    /// remains pinned to an earlier epoch (`ep < curr_epoch`).
    pub fn soft_purge_module(&mut self, module: &str) -> bool {
        let Some(mod_atom) = self.atoms.lookup(module) else {
            return true;
        };
        let curr_epoch = self.code_server.module_epoch_of(mod_atom);
        let has_old_pin = self
            .canary_pins
            .get(module)
            .is_some_and(|pins| pins.values().any(|&ep| ep < curr_epoch));
        let purged = self.code_server.soft_purge(mod_atom, |_| has_old_pin);
        if purged && let Some(entry) = self.generations.get_mut(module) {
            entry.1 = None;
        }
        purged
    }

    /// Executes a participant [`CoreClusterReloadAction::Commit`] or
    /// [`CoreClusterReloadAction::RollbackCommit`] against [`CodeServer`].
    ///
    /// A module that declares `-on_load` is refused with
    /// [`CoreCodeLoadError::OnLoadRunnerRequired`] before anything changes; use
    /// [`Self::apply_action_with_on_load`] for it.
    ///
    /// # Errors
    ///
    /// Returns [`CoreCodeLoadError`] if loading or rolling back fails.
    pub fn apply_action(
        &mut self,
        action: &CoreClusterReloadAction,
    ) -> Result<Option<Arc<CodeModule>>, CoreCodeLoadError> {
        self.apply(action, NO_ON_LOAD_RUNNER)
    }

    /// Executes a participant [`CoreClusterReloadAction::Commit`] or
    /// [`CoreClusterReloadAction::RollbackCommit`] against [`CodeServer`],
    /// running `on_load_runner` on the module being made current.
    ///
    /// On `RollbackCommit`, purges `old` and reloads its saved bytecode as a fresh
    /// generation. A successful reload retires the rolled-back generation too.
    /// Canary pins on `old` move to the restored generation. If reloading fails,
    /// the current generation stays active and the old slot has already been
    /// purged, together with its saved bytes and canary pins.
    ///
    /// The coordinator does not learn the result: this call is the only place a
    /// failed apply is reported.
    ///
    /// # Errors
    ///
    /// Returns [`CoreCodeLoadError`] if loading, `on_load`, or rolling back fails.
    pub fn apply_action_with_on_load(
        &mut self,
        action: &CoreClusterReloadAction,
        on_load_runner: impl FnOnce(&CodeModule) -> Result<(), String>,
    ) -> Result<Option<Arc<CodeModule>>, CoreCodeLoadError> {
        self.apply(action, Some(on_load_runner))
    }

    fn apply(
        &mut self,
        action: &CoreClusterReloadAction,
        on_load_runner: Option<impl FnOnce(&CodeModule) -> Result<(), String>>,
    ) -> Result<Option<Arc<CodeModule>>, CoreCodeLoadError> {
        match action {
            CoreClusterReloadAction::Commit { bytecode, .. } => {
                let loaded = self.load_local(bytecode, on_load_runner)?;
                Ok(Some(loaded))
            }
            CoreClusterReloadAction::RollbackCommit { module, .. } => {
                let Some(mod_atom) = self.atoms.lookup(module) else {
                    return Err(CoreCodeLoadError::NoPriorGeneration(module.clone()));
                };
                let Some(old) = self.code_server.get_old(mod_atom) else {
                    return Err(CoreCodeLoadError::NoPriorGeneration(module.clone()));
                };
                if on_load_runner.is_none() && old.on_load_entry_pc.is_some() {
                    return Err(CoreCodeLoadError::OnLoadRunnerRequired(module.clone()));
                }
                let Some(old_bytes) = self
                    .generations
                    .get(module)
                    .and_then(|(_, old)| old.clone())
                else {
                    return Err(CoreCodeLoadError::NoPriorGeneration(module.clone()));
                };
                if self.has_curr_epoch_pin(module) {
                    return Err(CoreCodeLoadError::PurgeBlockedByCanary(module.clone()));
                }
                // Purging `old` retires its saved bytes and its canary pins (no pin
                // remains on `curr`, checked above); the pins move to the
                // restored generation only if the reload succeeds.
                let _ = self.code_server.purge(mod_atom, |_| 0);
                if let Some(entry) = self.generations.get_mut(module) {
                    entry.1 = None;
                }
                let old_pins = self.canary_pins.remove(module);
                // The code server loads the saved bytes as a fresh generation.
                let restored = load_beam(
                    &mut self.code_server,
                    &self.atoms,
                    &old_bytes,
                    on_load_runner,
                )?;
                let _ = self.code_server.purge(mod_atom, |_| 0);
                let restored_epoch = self.code_server.module_epoch_of(mod_atom);
                if let Some(mut pins) = old_pins {
                    pins.values_mut().for_each(|ep| *ep = restored_epoch);
                    self.canary_pins.insert(module.clone(), pins);
                }
                self.generations
                    .insert(module.clone(), (Some(old_bytes), None));
                Ok(Some(restored))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test::toolchain::OtpInstallation;

    fn ensure_canonical_otp() {
        if let Ok(otp) = OtpInstallation::discover() {
            otp.require_canonical_beam()
                .expect("discovered OTP installation must be canonical BEAM");
        }
    }

    fn v1_bytes() -> Vec<u8> {
        ensure_canonical_otp();
        dreamvm_test_support::fixtures::fixture_bytes("delete_reload_target").to_vec()
    }

    fn v2_bytes() -> Vec<u8> {
        ensure_canonical_otp();
        dreamvm_test_support::fixtures::fixture_bytes("delete_reload_target_v2").to_vec()
    }

    fn wire_roundtrip(msg: &CoreClusterReloadMsg, atoms: &AtomTable) -> CoreClusterReloadMsg {
        let bytes = encode_core_reload_msg(msg, atoms).expect("encode_core_reload_msg");
        decode_core_reload_msg(&bytes, atoms).expect("decode_core_reload_msg")
    }

    #[test]
    fn wire_codec_roundtrips_all_variants_and_rejects_oversized_atom() {
        let atoms = AtomTable::with_bootstrap();
        for msg in [
            CoreClusterReloadMsg::Prepare {
                update_id: u64::MAX,
                module: "delete_reload_target".to_owned(),
                bytecode: v1_bytes(),
                migration_fn: Some("code_change".to_owned()),
            },
            CoreClusterReloadMsg::VoteYes {
                update_id: 42,
                from_node: "n1@host".to_owned(),
            },
            CoreClusterReloadMsg::VoteNo {
                update_id: 42,
                from_node: "n2@host".to_owned(),
                reason: "not_purged".to_owned(),
            },
            CoreClusterReloadMsg::Commit { update_id: 42 },
            CoreClusterReloadMsg::Abort { update_id: 42 },
            CoreClusterReloadMsg::RollbackPrepare {
                update_id: 43,
                module: "delete_reload_target".to_owned(),
                migration_fn: None,
            },
            CoreClusterReloadMsg::RollbackCommit { update_id: 43 },
        ] {
            let decoded = wire_roundtrip(&msg, &atoms);
            assert_eq!(decoded, msg);
        }

        let too_long = CoreClusterReloadMsg::VoteYes {
            update_id: 1,
            from_node: "a".repeat(256),
        };
        assert!(matches!(
            encode_core_reload_msg(&too_long, &atoms),
            Err(CoreReloadCodecError::AtomTooLong { .. })
        ));
    }

    #[test]
    fn multi_node_2pc_prepare_commit_atomic_flip_across_3_code_server_nodes() {
        let now = Instant::now();
        let atoms = AtomTable::with_bootstrap();
        let v1 = v1_bytes();
        let v2 = v2_bytes();
        let mod_name = "delete_reload_target";

        let mut coord = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let mut nodes = [
            CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default()),
            CoreClusterNode::new("n2@host", CoreClusterReloadConfig::default()),
            CoreClusterNode::new("n3@host", CoreClusterReloadConfig::default()),
        ];

        let mut v1_epochs = Vec::new();
        for node in &mut nodes {
            let loaded = node.load_local_beam(&v1).expect("load v1");
            v1_epochs.push(node.canary_epoch_snapshot(mod_name).curr_epoch);
            assert_ne!(loaded.md5, [0; 16]);
            assert!(node.pin_canary(mod_name, "canary_session_1").is_some());
        }

        let expected = vec![
            "n1@host".to_owned(),
            "n2@host".to_owned(),
            "n3@host".to_owned(),
        ];
        let coord_actions = coord
            .submit(
                1,
                mod_name,
                v2.clone(),
                Some("code_change".to_owned()),
                expected,
                now,
            )
            .expect("submit");
        let CoreClusterReloadAction::Broadcast { msg: prepare_msg } = &coord_actions[0] else {
            panic!("expected Broadcast Prepare");
        };
        let prepare_msg = wire_roundtrip(prepare_msg, &atoms);

        let mut replies = Vec::new();
        for node in &mut nodes {
            let actions = node.on_message(prepare_msg.clone(), "n1@host", now);
            let [CoreClusterReloadAction::ReplyToCoordinator { msg, .. }] = actions.as_slice()
            else {
                panic!("expected VoteYes reply, got {actions:?}");
            };
            assert!(matches!(
                msg,
                CoreClusterReloadMsg::VoteYes { update_id: 1, .. }
            ));
            replies.push((node.node_name.clone(), wire_roundtrip(msg, &atoms)));
        }

        assert!(
            coord
                .on_message(
                    replies[0].1.clone(),
                    &replies[0].0,
                    now,
                    CoreSlotStatus::Ready
                )
                .is_empty()
        );
        assert!(
            coord
                .on_message(
                    replies[1].1.clone(),
                    &replies[1].0,
                    now,
                    CoreSlotStatus::Ready
                )
                .is_empty()
        );
        let commit_actions = coord.on_message(
            replies[2].1.clone(),
            &replies[2].0,
            now,
            CoreSlotStatus::Ready,
        );
        let [CoreClusterReloadAction::Broadcast { msg: commit_msg }] = commit_actions.as_slice()
        else {
            panic!("expected Broadcast Commit, got {commit_actions:?}");
        };
        let commit_msg = wire_roundtrip(commit_msg, &atoms);
        assert!(coord.is_idle());

        for (idx, node) in nodes.iter_mut().enumerate() {
            let actions = node.on_message(commit_msg.clone(), "n1@host", now);
            assert!(matches!(
                actions.as_slice(),
                [
                    CoreClusterReloadAction::Commit { .. },
                    CoreClusterReloadAction::DriveCodeChange {
                        direction: CoreCodeChangeDirection::Up,
                        ..
                    }
                ]
            ));
            let v2_mod = node.apply_action(&actions[0]).unwrap().unwrap();
            let mod_atom = node.atoms.intern(mod_name);
            let snap = node.canary_epoch_snapshot(mod_name);
            assert!(snap.curr_epoch > v1_epochs[idx], "epoch must advance");
            assert!(snap.curr_mod_id.is_some());
            assert!(snap.old_mod_id.is_some(), "v1 retained in old slot");
            assert_eq!(
                node.code_server.get_active(mod_atom).unwrap().md5,
                v2_mod.md5
            );
            assert_ne!(
                node.code_server.get_old(mod_atom).unwrap().md5,
                v2_mod.md5,
                "old slot must still hold v1"
            );
            // Canary pinned on v1 epoch blocks soft_purge until unpinned!
            assert!(!node.soft_purge_module(mod_name));
            assert!(node.unpin_canary(mod_name, "canary_session_1"));
            assert!(node.soft_purge_module(mod_name));
            assert!(node.canary_epoch_snapshot(mod_name).old_mod_id.is_none());
        }
    }

    #[test]
    fn participant_vote_no_aborts_and_rolls_back_all_nodes() {
        let now = Instant::now();
        let mod_name = "delete_reload_target";
        let v1 = v1_bytes();
        let v2 = v2_bytes();

        let mut coord = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let mut n1 = CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default());
        let mut n2 = CoreClusterNode::new("n2@host", CoreClusterReloadConfig::default());
        let mut n3 = CoreClusterNode::new("n3@host", CoreClusterReloadConfig::default());

        for n in [&mut n1, &mut n2, &mut n3] {
            n.load_local_beam(&v1).unwrap();
        }
        // Occupy n3's `old` slot so n3 is `Blocked` (`not_purged`) and votes VoteNo!
        n3.load_local_beam(&v2).unwrap();
        let n1_before = n1.canary_epoch_snapshot(mod_name);
        let n2_before = n2.canary_epoch_snapshot(mod_name);

        let coord_actions = coord
            .submit(
                10,
                mod_name,
                v2,
                None,
                vec![
                    "n1@host".to_owned(),
                    "n2@host".to_owned(),
                    "n3@host".to_owned(),
                ],
                now,
            )
            .unwrap();
        let CoreClusterReloadAction::Broadcast { msg: prepare } = &coord_actions[0] else {
            panic!("expected prepare");
        };

        let r1 = n1.on_message(prepare.clone(), "n1@host", now);
        let r2 = n2.on_message(prepare.clone(), "n1@host", now);
        let r3 = n3.on_message(prepare.clone(), "n1@host", now);

        let [CoreClusterReloadAction::ReplyToCoordinator { msg: v1_msg, .. }] = r1.as_slice()
        else {
            panic!("expected reply");
        };
        let [CoreClusterReloadAction::ReplyToCoordinator { msg: v2_msg, .. }] = r2.as_slice()
        else {
            panic!("expected reply");
        };
        let [CoreClusterReloadAction::ReplyToCoordinator { msg: v3_msg, .. }] = r3.as_slice()
        else {
            panic!("expected reply");
        };
        assert!(matches!(
            v3_msg,
            CoreClusterReloadMsg::VoteNo { reason, .. } if reason == "not_purged"
        ));
        assert!(n3.machine.is_idle());

        assert!(
            coord
                .on_message(v1_msg.clone(), "n1@host", now, CoreSlotStatus::Ready)
                .is_empty()
        );
        assert!(
            coord
                .on_message(v2_msg.clone(), "n2@host", now, CoreSlotStatus::Ready)
                .is_empty()
        );
        let abort_actions = coord.on_message(v3_msg.clone(), "n3@host", now, CoreSlotStatus::Ready);
        assert!(matches!(
            abort_actions.as_slice(),
            [
                CoreClusterReloadAction::Broadcast {
                    msg: CoreClusterReloadMsg::Abort { update_id: 10 }
                },
                CoreClusterReloadAction::Rollback { update_id: 10, rejection: Some((node, reason)) }
            ] if node == "n3@host" && reason == "not_purged"
        ));
        assert!(coord.is_idle());

        let abort_msg = CoreClusterReloadMsg::Abort { update_id: 10 };
        for node in [&mut n1, &mut n2] {
            let rb = node.on_message(abort_msg.clone(), "n1@host", now);
            assert_eq!(
                rb,
                vec![CoreClusterReloadAction::Rollback {
                    update_id: 10,
                    rejection: None
                }]
            );
            assert!(node.machine.is_idle());
        }
        assert_eq!(n1.canary_epoch_snapshot(mod_name), n1_before);
        assert_eq!(n2.canary_epoch_snapshot(mod_name), n2_before);
    }

    #[test]
    fn mid_prepare_nodedown_aborts_coordinator_and_self_aborts_participants() {
        let now = Instant::now();
        let mod_name = "delete_reload_target";
        let v1 = v1_bytes();
        let v2 = v2_bytes();

        let mut coord = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let mut n2 = CoreClusterNode::new("n2@host", CoreClusterReloadConfig::default());
        n2.load_local_beam(&v1).unwrap();
        let n2_before = n2.canary_epoch_snapshot(mod_name);

        let coord_actions = coord
            .submit(
                20,
                mod_name,
                v2,
                None,
                vec!["n2@host".to_owned(), "n3@host".to_owned()],
                now,
            )
            .unwrap();
        let CoreClusterReloadAction::Broadcast { msg: prepare } = &coord_actions[0] else {
            panic!("expected prepare");
        };

        let r2 = n2.on_message(prepare.clone(), "n1@host", now);
        let [CoreClusterReloadAction::ReplyToCoordinator { msg: vote_n2, .. }] = r2.as_slice()
        else {
            panic!("expected n2 VoteYes");
        };
        assert!(
            coord
                .on_message(vote_n2.clone(), "n2@host", now, CoreSlotStatus::Ready)
                .is_empty()
        );

        // n3@host drops mid-prepare before voting -> coordinator broadcasts Abort!
        let down_actions = coord.on_nodedown("n3@host");
        assert!(matches!(
            down_actions.as_slice(),
            [
                CoreClusterReloadAction::Broadcast {
                    msg: CoreClusterReloadMsg::Abort { update_id: 20 }
                },
                CoreClusterReloadAction::Rollback {
                    update_id: 20,
                    rejection: None
                }
            ]
        ));
        assert!(coord.is_idle());

        // Participant n2 sees coordinator n1@host go down before Abort arrives -> self-aborts!
        let p_down = n2.machine.on_nodedown("n1@host");
        assert_eq!(
            p_down,
            vec![CoreClusterReloadAction::Rollback {
                update_id: 20,
                rejection: None
            }]
        );
        assert!(n2.machine.is_idle());
        assert_eq!(n2.canary_epoch_snapshot(mod_name), n2_before);

        // Late Commit after self-abort surfaces Divergence loudly.
        let late = n2.on_message(
            CoreClusterReloadMsg::Commit { update_id: 20 },
            "n1@host",
            now,
        );
        assert_eq!(
            late,
            vec![CoreClusterReloadAction::Divergence { update_id: 20 }]
        );
    }

    #[test]
    fn reverse_2pc_rollback_loads_v1_as_a_fresh_generation() {
        let now = Instant::now();
        let mod_name = "delete_reload_target";
        let v1 = v1_bytes();
        let v2 = v2_bytes();

        let mut node = CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default());
        let m1 = node.load_local_beam(&v1).unwrap();
        let v1_id = node.code_server.active_id_of(m1.name_atom).unwrap();
        let m2 = node.load_local_beam(&v2).unwrap();
        assert_ne!(m1.md5, m2.md5);

        let mut coord = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let prep_actions = coord
            .submit_rollback(
                30,
                mod_name,
                Some("code_change".to_owned()),
                vec!["n1@host".to_owned()],
                now,
            )
            .unwrap();
        let CoreClusterReloadAction::Broadcast { msg: rb_prep } = &prep_actions[0] else {
            panic!("expected RollbackPrepare");
        };
        let p_actions = node.on_message(rb_prep.clone(), "n1@host", now);
        let [CoreClusterReloadAction::ReplyToCoordinator { msg: vote, .. }] = p_actions.as_slice()
        else {
            panic!("expected VoteYes");
        };
        let c_actions = coord.on_message(vote.clone(), "n1@host", now, CoreSlotStatus::Ready);
        let [CoreClusterReloadAction::Broadcast { msg: rb_commit }] = c_actions.as_slice() else {
            panic!("expected RollbackCommit");
        };
        let apply_actions = node.on_message(rb_commit.clone(), "n1@host", now);
        let restored = node.apply_action(&apply_actions[0]).unwrap().unwrap();
        assert_eq!(restored.md5, m1.md5, "rollback must restore v1 into curr");
        let mod_atom = node.atoms.lookup(mod_name).unwrap();
        assert_ne!(node.code_server.active_id_of(mod_atom).unwrap(), v1_id);
        assert!(
            node.code_server.get_old(mod_atom).is_none(),
            "rollback must discard rolled-back v2 and leave old == None"
        );

        // A second rollback with no prior generation fails loud (`ReverseMigrationFailed` + `VoteNo`).
        let prep2 = coord
            .submit_rollback(31, mod_name, None, vec!["n1@host".to_owned()], now)
            .unwrap();
        let CoreClusterReloadAction::Broadcast { msg: rb_prep2 } = &prep2[0] else {
            panic!("expected RollbackPrepare");
        };
        let p_actions2 = node.on_message(rb_prep2.clone(), "n1@host", now);
        assert!(matches!(
            p_actions2.as_slice(),
            [
                CoreClusterReloadAction::ReverseMigrationFailed { .. },
                CoreClusterReloadAction::ReplyToCoordinator {
                    msg: CoreClusterReloadMsg::VoteNo { reason, .. },
                    ..
                }
            ] if reason == "no_reverse_migration"
        ));

        // And an immediate forward reload `v1 -> v2` after rollback succeeds without needing purge!
        let mut coord_fwd = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let fwd_actions = coord_fwd
            .submit(32, mod_name, v2, None, vec!["n1@host".to_owned()], now)
            .unwrap();
        let CoreClusterReloadAction::Broadcast { msg: fwd_prep } = &fwd_actions[0] else {
            panic!("expected Prepare");
        };
        let fwd_reply = node.on_message(fwd_prep.clone(), "n1@host", now);
        assert!(matches!(
            fwd_reply.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteYes { update_id: 32, .. },
                ..
            }]
        ));
    }

    #[test]
    fn corrupt_beam_vote_no_and_bounded_prepare_timeout_self_abort() {
        let now = Instant::now();
        let mut coord = CoreClusterReload::new("n1@host", CoreClusterReloadConfig::default());
        let mut part = CoreClusterNode::new(
            "n2@host",
            CoreClusterReloadConfig {
                prepare_timeout: Duration::from_secs(5),
            },
        );

        // Corrupt bytecode -> participant votes VoteNo("decode_failed") and stays Idle.
        let bad = CoreClusterReloadMsg::Prepare {
            update_id: 40,
            module: "delete_reload_target".to_owned(),
            bytecode: vec![0xDE, 0xAD, 0xBE, 0xEF],
            migration_fn: None,
        };
        let replies = part.on_message(bad, "n1@host", now);
        assert!(matches!(
            replies.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteNo { reason, .. },
                ..
            }] if reason == "decode_failed"
        ));
        assert!(part.machine.is_idle());

        // Valid prepare followed by timeout -> self-abort, then late Commit -> Divergence.
        let v1 = v1_bytes();
        coord
            .submit(
                41,
                "delete_reload_target",
                v1.clone(),
                None,
                vec!["n2@host".to_owned()],
                now,
            )
            .unwrap();
        let good = CoreClusterReloadMsg::Prepare {
            update_id: 41,
            module: "delete_reload_target".to_owned(),
            bytecode: v1,
            migration_fn: None,
        };
        let ok_reply = part.on_message(good.clone(), "n1@host", now);
        assert!(matches!(
            ok_reply.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteYes { update_id: 41, .. },
                ..
            }]
        ));
        // Exact replay re-ACKs without altering deadline.
        let replay_reply = part.on_message(good, "n1@host", now + Duration::from_secs(2));
        assert!(matches!(
            replay_reply.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteYes { update_id: 41, .. },
                ..
            }]
        ));
        assert!(part.machine.tick(now + Duration::from_secs(4)).is_empty());
        let expired = part.machine.tick(now + Duration::from_secs(5));
        assert_eq!(
            expired,
            vec![CoreClusterReloadAction::Rollback {
                update_id: 41,
                rejection: None
            }]
        );
        assert!(part.machine.is_idle());

        let late = part.on_message(
            CoreClusterReloadMsg::Commit { update_id: 41 },
            "n1@host",
            now + Duration::from_secs(6),
        );
        assert_eq!(
            late,
            vec![CoreClusterReloadAction::Divergence { update_id: 41 }]
        );
    }

    #[test]
    fn wire_codec_safe_mode_rejects_unseen_atoms_and_malformed_frames_cleanly() {
        let writer_atoms = AtomTable::with_bootstrap();
        let sneaky = CoreClusterReloadMsg::VoteNo {
            update_id: 77,
            from_node: "unseen_attacker_node_xyz@evil".to_owned(),
            reason: "unseen_custom_reason_atom_999".to_owned(),
        };
        let sneaky_bytes = encode_core_reload_msg(&sneaky, &writer_atoms).unwrap();

        let reader_atoms = AtomTable::with_bootstrap();
        intern_core_reload_protocol_atoms(&reader_atoms);
        let _ = reader_atoms.intern("delete_reload_target");
        let _ = reader_atoms.intern("n1@host");
        let before_len = reader_atoms.with_read_slice(<[String]>::len);

        // `[safe]` decode rejects unseen atoms (`EtfDecodeErr::BadArg`) without growing `reader_atoms`!
        let err = decode_core_reload_msg_safe(&sneaky_bytes, &reader_atoms).unwrap_err();
        assert!(
            matches!(err, CoreReloadCodecError::EtfDecode(EtfDecodeErr::BadArg)),
            "expected BadArg under [safe], got {err:?}"
        );
        assert_eq!(
            reader_atoms.with_read_slice(<[String]>::len),
            before_len,
            "[safe] decode must not intern unseen atoms"
        );

        // Known atoms roundtrip cleanly under `decode_core_reload_msg_safe` with 0 new atoms.
        let known = CoreClusterReloadMsg::Prepare {
            update_id: 88,
            module: "delete_reload_target".to_owned(),
            bytecode: v1_bytes(),
            migration_fn: None,
        };
        let known_bytes = encode_core_reload_msg(&known, &writer_atoms).unwrap();
        let decoded = decode_core_reload_msg_safe(&known_bytes, &reader_atoms).unwrap();
        assert_eq!(decoded, known);
        assert_eq!(reader_atoms.with_read_slice(<[String]>::len), before_len);

        // Malformed ETF & non-protocol frames degrade to typed `CoreReloadCodecError` values.
        for bad_frame in [
            &[][..],
            &[131][..],
            &[131, 97, 42][..],        // SMALL_INTEGER_EXT (not a tuple)
            &[131, 104, 0][..],        // {} empty tuple
            &[131, 104, 1, 97, 1][..], // {1} non-atom tag
            &[131, 104, 2, 119, 2, b'o', b'k', 97, 1][..], // {ok, 1} unknown protocol tag
            &[
                131, 104, 2, 119, 17, b'h', b'o', b't', b'_', b'r', b'e', b'l', b'o', b'a', b'd',
                b'_', b'c', b'o', b'm', b'm', b'i', b't', 98, 0xFF, 0xFF, 0xFF, 0xFF,
            ][..], // negative i32 update_id
            &[
                131, 104, 3, 119, 17, b'h', b'o', b't', b'_', b'r', b'e', b'l', b'o', b'a', b'd',
                b'_', b'c', b'o', b'm', b'm', b'i', b't', 97, 1, 97, 2,
            ][..], // wrong arity for commit
        ] {
            assert!(
                decode_core_reload_msg_safe(bad_frame, &reader_atoms).is_err(),
                "frame {bad_frame:?} must be rejected"
            );
        }
        assert_eq!(reader_atoms.with_read_slice(<[String]>::len), before_len);
    }

    #[test]
    fn on_load_rejection_canary_old_pin_vote_no_and_stale_tx_id_isolation() {
        ensure_canonical_otp();
        let now = Instant::now();
        let mut node = CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default());

        // 1. Real `-on_load(init/0)` `.beam` fixture (`on_load_fail`) rejection leaves
        //    `CodeServer` `curr`/`old`/`pending` untouched via `DropGuard` + `abort_on_load`!
        let on_load_fail_bytes = dreamvm_test_support::fixtures::fixture_bytes("on_load_fail");
        let on_load_ok_bytes = dreamvm_test_support::fixtures::fixture_bytes("on_load_ok");
        let Err(err) = node.load_local_beam_with_on_load(on_load_fail_bytes, |staged| {
            assert!(
                staged.on_load_entry_pc.is_some(),
                "on_load_fail fixture must carry on_load_entry_pc"
            );
            assert!(staged.is_on_load_pending());
            Err("{error, init_failed}".to_owned())
        }) else {
            panic!("expected on_load rejection");
        };
        assert!(matches!(
            err,
            CoreCodeLoadError::OnLoadRejected { ref module, ref reason }
                if module == "on_load_fail" && reason == "{error, init_failed}"
        ));
        let fail_atom = node.atoms.lookup("on_load_fail").unwrap();
        assert!(node.code_server.get_active(fail_atom).is_none());
        assert!(node.code_server.get_pending(fail_atom).is_none());
        assert!(!node.code_server.has_any_pending_on_load());

        // Successful `on_load_ok` commits cleanly!
        let ok_mod = node
            .load_local_beam_with_on_load(on_load_ok_bytes, |staged| {
                assert!(staged.on_load_entry_pc.is_some());
                Ok(())
            })
            .unwrap();
        assert!(!ok_mod.is_on_load_pending());

        // 2. Active old-generation canary pin refuses `soft_purge_module`, causing `Prepare`
        //    for a third reload to reply `VoteNo("not_purged")`, while STILL allowing
        //    reverse-2PC rollback back to `v1` (unless `curr` `v2` itself is pinned)!
        let mod_name = "delete_reload_target";
        let v1 = v1_bytes();
        let v2 = v2_bytes();
        let m1 = node.load_local_beam(&v1).unwrap();
        assert!(node.pin_canary(mod_name, "old_gen_worker").is_some());
        let _m2 = node.load_local_beam(&v2).unwrap();

        // `soft_purge` refuses while `old_gen_worker` holds `v1` (`ep < curr_epoch`)!
        assert!(!node.soft_purge_module(mod_name));
        let v3_attempt = node.on_message(
            CoreClusterReloadMsg::Prepare {
                update_id: 50,
                module: mod_name.to_owned(),
                bytecode: v1.clone(),
                migration_fn: None,
            },
            "coord@host",
            now,
        );
        assert!(matches!(
            v3_attempt.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteNo { reason, .. },
                ..
            }] if reason == "not_purged"
        ));

        // Pinning `curr` (`v2`) blocks `RollbackPrepare`, whereas unpinning `curr` allows
        // rolling back to `v1` even while `old_gen_worker` is pinned to `v1`!
        assert!(node.pin_canary(mod_name, "curr_gen_worker").is_some());
        assert_eq!(node.slot_status(mod_name, true), CoreSlotStatus::Blocked);
        assert!(node.unpin_canary(mod_name, "curr_gen_worker"));
        assert_eq!(node.slot_status(mod_name, true), CoreSlotStatus::Ready);

        let rb_prep = node.on_message(
            CoreClusterReloadMsg::RollbackPrepare {
                update_id: 51,
                module: mod_name.to_owned(),
                migration_fn: None,
            },
            "coord@host",
            now,
        );
        assert!(matches!(
            rb_prep.as_slice(),
            [CoreClusterReloadAction::ReplyToCoordinator {
                msg: CoreClusterReloadMsg::VoteYes { update_id: 51, .. },
                ..
            }]
        ));

        // 3. Stale `tx_id` messages and spoofed `from_node` votes are ignored while `51` is staged.
        assert!(
            node.on_message(
                CoreClusterReloadMsg::RollbackCommit { update_id: 999 },
                "coord@host",
                now,
            )
            .is_empty()
        );
        assert!(
            node.on_message(
                CoreClusterReloadMsg::Abort { update_id: 999 },
                "coord@host",
                now,
            )
            .is_empty()
        );
        assert!(
            node.on_message(
                CoreClusterReloadMsg::RollbackCommit { update_id: 51 },
                "impostor@host",
                now,
            )
            .is_empty()
        );

        let rb_commit = node.on_message(
            CoreClusterReloadMsg::RollbackCommit { update_id: 51 },
            "coord@host",
            now,
        );
        let restored = node.apply_action(&rb_commit[0]).unwrap().unwrap();
        assert_eq!(restored.md5, m1.md5);
    }
    #[test]
    fn coordinator_times_out_when_a_peer_never_votes() {
        let timeout = Duration::from_secs(5);
        let mut machine = CoreClusterReload::new(
            "n1@host",
            CoreClusterReloadConfig {
                prepare_timeout: timeout,
            },
        );
        let now = Instant::now() + 2 * timeout;
        let expected = vec!["n2@host".to_owned()];
        machine
            .submit_rollback(1, "module", None, expected.clone(), now)
            .unwrap();
        assert!(
            machine
                .tick(now + timeout - Duration::from_millis(1))
                .is_empty()
        );
        assert_eq!(
            machine.tick(now + timeout),
            vec![
                CoreClusterReloadAction::Broadcast {
                    msg: CoreClusterReloadMsg::Abort { update_id: 1 }
                },
                CoreClusterReloadAction::Rollback {
                    update_id: 1,
                    rejection: None
                },
            ]
        );
        assert!(
            machine
                .submit_rollback(2, "module", None, expected, now + timeout)
                .is_ok()
        );
    }

    #[test]
    fn encoder_refuses_names_the_atom_table_will_not_admit() {
        let base_len = dreamvm_core_word::FrozenAtomBase::bootstrap().len();
        let atoms = AtomTable::with_limit(dreamvm_core_word::AtomLimit::from_exact_cap(
            u32::try_from(base_len).unwrap(),
        ));
        intern_core_reload_protocol_atoms(&atoms);
        let before = atoms.delta_len();

        let err = encode_core_reload_msg(
            &CoreClusterReloadMsg::VoteYes {
                update_id: 1,
                from_node: "fresh_node@host".to_owned(),
            },
            &atoms,
        )
        .unwrap_err();
        assert_eq!(
            err,
            CoreReloadCodecError::AtomTableFull {
                name: "fresh_node@host".to_owned()
            }
        );
        // Encoding a protocol-only message adds no atom, not even a node name.
        encode_core_reload_msg(&CoreClusterReloadMsg::Commit { update_id: 1 }, &atoms).unwrap();
        assert_eq!(atoms.delta_len(), before);
    }

    #[test]
    fn decoder_rejects_bytes_after_the_message_term() {
        let atoms = AtomTable::with_bootstrap();
        let mut bytes =
            encode_core_reload_msg(&CoreClusterReloadMsg::Abort { update_id: 9 }, &atoms).unwrap();
        bytes.push(0);
        assert_eq!(
            decode_core_reload_msg(&bytes, &atoms),
            Err(CoreReloadCodecError::EtfDecode(EtfDecodeErr::BadArg))
        );
    }

    #[test]
    fn prepare_decoder_checks_migration_before_copying_bytecode() {
        let atoms = AtomTable::with_bootstrap();
        // {hot_reload_prepare, 1, m, 42, 42}: both bytecode and migration are wrong.
        let mut bytes = vec![131, 104, 5, 119, 18];
        bytes.extend_from_slice(b"hot_reload_prepare");
        bytes.extend_from_slice(&[97, 1, 119, 1, b'm', 97, 42, 97, 42]);
        assert_eq!(
            decode_core_reload_msg(&bytes, &atoms),
            Err(CoreReloadCodecError::Malformed {
                tag: TAG_PREPARE,
                detail: "migration_fn",
            })
        );
    }

    #[test]
    fn late_decision_reports_divergence_only_for_the_abandoned_direction() {
        let now = Instant::now();
        let timeout = CoreClusterReloadConfig::default().prepare_timeout;
        let mut node = CoreClusterNode::new("n2@host", CoreClusterReloadConfig::default());
        node.load_local_beam(&v1_bytes()).unwrap();
        let prepare = CoreClusterReloadMsg::Prepare {
            update_id: 5,
            module: "delete_reload_target".to_owned(),
            bytecode: v2_bytes(),
            migration_fn: None,
        };
        assert_eq!(node.on_message(prepare, "n1@host", now).len(), 1);
        assert!(matches!(
            node.machine.tick(now + timeout).as_slice(),
            [CoreClusterReloadAction::Rollback { update_id: 5, .. }]
        ));

        let rollback_commit = CoreClusterReloadMsg::RollbackCommit { update_id: 5 };
        assert!(node.on_message(rollback_commit, "n1@host", now).is_empty());
        let commit = CoreClusterReloadMsg::Commit { update_id: 5 };
        assert_eq!(
            node.on_message(commit, "n1@host", now),
            [CoreClusterReloadAction::Divergence { update_id: 5 }]
        );

        // A replayed prepare re-stages the abandoned update; once its commit is
        // handed off, a duplicate commit is a stray message, not a divergence.
        let prepare = CoreClusterReloadMsg::Prepare {
            update_id: 6,
            module: "delete_reload_target".to_owned(),
            bytecode: v2_bytes(),
            migration_fn: None,
        };
        assert_eq!(node.on_message(prepare.clone(), "n1@host", now).len(), 1);
        assert_eq!(node.machine.tick(now + timeout).len(), 1);
        assert_eq!(node.on_message(prepare, "n1@host", now).len(), 1);
        let commit = CoreClusterReloadMsg::Commit { update_id: 6 };
        assert!(matches!(
            node.on_message(commit.clone(), "n1@host", now).as_slice(),
            [
                CoreClusterReloadAction::Commit { .. },
                CoreClusterReloadAction::DriveCodeChange { .. }
            ]
        ));
        assert!(node.on_message(commit, "n1@host", now).is_empty());
    }

    #[test]
    fn canary_pin_limit_counts_pins_across_all_modules() {
        let mut node = CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default());
        node.load_local_beam(&v1_bytes()).unwrap();
        node.load_local_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
            .unwrap();
        for idx in 0..MAX_CORE_RELOAD_CANARY_PINS - 1 {
            assert!(
                node.pin_canary("delete_reload_target", format!("c{idx}"))
                    .is_some()
            );
        }
        assert!(node.pin_canary("factorial", "last").is_some());
        assert_eq!(node.pin_canary("factorial", "one_too_many"), None);
        assert!(
            node.pin_canary("factorial", "last").is_some(),
            "re-pinning an existing canary replaces it"
        );
    }

    #[test]
    fn loads_without_a_runner_refuse_on_load_modules_untouched() {
        ensure_canonical_otp();
        let on_load_ok = dreamvm_test_support::fixtures::fixture_bytes("on_load_ok");
        let mut node = CoreClusterNode::new("n1@host", CoreClusterReloadConfig::default());
        let refused = Some(CoreCodeLoadError::OnLoadRunnerRequired(
            "on_load_ok".to_owned(),
        ));
        assert_eq!(node.load_local_beam(on_load_ok).err(), refused);
        let commit = CoreClusterReloadAction::Commit {
            module: "on_load_ok".to_owned(),
            bytecode: on_load_ok.to_vec(),
            migration_fn: None,
        };
        assert_eq!(node.apply_action(&commit).err(), refused);
        let mod_atom = node.atoms.lookup("on_load_ok").unwrap();
        assert!(node.code_server.get_active(mod_atom).is_none());
        assert!(!node.code_server.has_any_pending_on_load());

        // With a runner, the same module loads twice; rolling back without a
        // runner is refused before the old generation is purged.
        let load = |node: &mut CoreClusterNode| {
            node.load_local_beam_with_on_load(on_load_ok, |_| Ok(()))
                .unwrap();
        };
        load(&mut node);
        assert!(node.pin_canary("on_load_ok", "first").is_some());
        node.apply_action_with_on_load(&commit, |_| Ok(())).unwrap();
        let rollback = CoreClusterReloadAction::RollbackCommit {
            module: "on_load_ok".to_owned(),
            migration_fn: None,
        };
        assert_eq!(node.apply_action(&rollback).err(), refused);
        assert!(node.code_server.get_old(mod_atom).is_some());

        // A rejected rollback has purged `old`; its saved bytes and canary pin
        // go with it, so they cannot block purging a later generation.
        assert!(matches!(
            node.apply_action_with_on_load(&rollback, |_| Err("refused".to_owned())),
            Err(CoreCodeLoadError::OnLoadRejected { .. })
        ));
        assert!(node.code_server.get_old(mod_atom).is_none());
        assert!(
            node.canary_epoch_snapshot("on_load_ok")
                .pinned_epochs
                .is_empty()
        );
        assert_eq!(node.generations["on_load_ok"].1, None);
        load(&mut node);
        assert!(node.soft_purge_module("on_load_ok"));

        // A successful rollback runs the runner and moves `old`'s pins onto the
        // restored generation.
        assert!(node.pin_canary("on_load_ok", "second").is_some());
        load(&mut node);
        let mut ran = false;
        node.apply_action_with_on_load(&rollback, |_| {
            ran = true;
            Ok(())
        })
        .unwrap();
        assert!(
            ran,
            "rollback runs the on_load runner for the restored module"
        );
        let snap = node.canary_epoch_snapshot("on_load_ok");
        assert_eq!(snap.pinned_epochs["second"], snap.curr_epoch);
    }
}
