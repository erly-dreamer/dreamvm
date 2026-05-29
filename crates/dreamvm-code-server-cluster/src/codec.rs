//! The 2PC control-message codec.
//!
//! The hot-reload 2PC messages travel between nodes as ordinary DREAM terms,
//! delivered as `REG_SEND` to the well-known registered name
//! [`CODE_SERVER_CLUSTER_NAME`] on each peer (the [`crate`] doc explains why a
//! registered name rather than a pid: the coordinator does not know the peer's
//! cluster-server pid, and `DreamNode::broadcast` is a REG_SEND fan-out).
//!
//! Each message is a tagged tuple whose first element is an atom tag:
//!
//! | Message     | Term shape                                                              |
//! |-------------|-------------------------------------------------------------------------|
//! | Prepare     | `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}`          |
//! | Prepared    | `{hot_reload_prepared, UpdateId, FromNode, ok}`                          |
//! |             | `{hot_reload_prepared, UpdateId, FromNode, {error, Reason}}`            |
//! | Commit      | `{hot_reload_commit, UpdateId}`                                          |
//! | Abort       | `{hot_reload_abort, UpdateId}`                                           |
//!
//! - `UpdateId` is a small integer ([`Repr::Int`]); the coordinator allocates it
//!   per update so participants can correlate prepare/commit/abort.
//! - `Module` is an atom (the module name); `Bytecode` is a binary (the raw
//!   `.beam` bytes); `MigrationFn` is `undefined` (the atom) at D2 -- the canary
//!   / reverse-migration seam is D3.
//! - `FromNode` is the participant's node name as an atom, so the coordinator
//!   can tally one `prepared` per expected node.
//!
//! The codec is pure: encoding needs the [`AtomTable`] to intern tag/name atoms;
//! decoding reads atoms back by string. No I/O.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{Repr, Term};

use crate::machine::UpdateId;

/// The well-known registered name the cluster code-server listens on.
///
/// `DreamNode::broadcast(CODE_SERVER_CLUSTER_NAME, msg, from)` fans a 2PC term
/// out to the process registered under this name on every peer. OTP's analogue
/// is a named system process (e.g. `global_name_server`) reachable by name
/// across the cluster.
pub const CODE_SERVER_CLUSTER_NAME: &str = "dreamvm_code_server_cluster";

// Message tag atoms. Kept as `&str` constants so encode (intern) and decode
// (string compare) share one source of truth.
const TAG_PREPARE: &str = "hot_reload_prepare";
const TAG_PREPARED: &str = "hot_reload_prepared";
const TAG_COMMIT: &str = "hot_reload_commit";
const TAG_ABORT: &str = "hot_reload_abort";
const ATOM_OK: &str = "ok";
const ATOM_ERROR: &str = "error";
const ATOM_UNDEFINED: &str = "undefined";

/// The participant's verdict on a prepare request.
///
/// `Prepared` (`ok`) means the bytecode validated and is staged; `Error`
/// (`{error, Reason}`) means validation failed and the participant did NOT
/// stage -- it triggers the coordinator's abort path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareResult {
    /// The candidate validated and is staged locally.
    Prepared,
    /// Validation failed; `Reason` is a human-readable atom-friendly string.
    Error(String),
}

/// A decoded 2PC control message.
///
/// This is the on-the-wire vocabulary of the protocol, independent of which
/// role (coordinator vs participant) is interpreting it.
/// [`ClusterReload`](crate::ClusterReload) dispatches on the variant in
/// [`on_message`](crate::ClusterReload::on_message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterReloadMsg {
    /// Coordinator -> participants: validate + stage this module version.
    Prepare {
        /// Per-update correlation id.
        update_id: UpdateId,
        /// The module name being reloaded.
        module: String,
        /// The candidate `.beam` bytes.
        bytecode: Vec<u8>,
        /// Optional migration-function name (`None` == `undefined`). D3 seam.
        migration_fn: Option<String>,
    },
    /// Participant -> coordinator: prepare verdict.
    Prepared {
        /// Correlation id echoed from the prepare.
        update_id: UpdateId,
        /// The replying participant's node name.
        from_node: String,
        /// `Prepared` (`ok`) or `Error` (`{error, Reason}`).
        result: PrepareResult,
    },
    /// Coordinator -> participants: all prepared; commit the staged version.
    Commit {
        /// Correlation id.
        update_id: UpdateId,
    },
    /// Coordinator -> participants (or self-broadcast on error): roll back.
    Abort {
        /// Correlation id.
        update_id: UpdateId,
    },
}

/// Errors decoding an inbound term into a [`ClusterReloadMsg`].
///
/// A term that is not a recognised 2PC message is not an error the protocol
/// surfaces loudly -- the registered name could in principle receive unrelated
/// traffic -- so the driver treats [`MsgDecodeError`] as "not for me, ignore".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgDecodeError {
    /// The term is not a tuple, or its first element is not a known tag atom.
    NotAClusterReloadMessage,
    /// The tag matched but the tuple arity / element shapes were wrong.
    Malformed {
        /// The tag that matched.
        tag: &'static str,
        /// What was wrong.
        detail: &'static str,
    },
}

/// Encode a [`ClusterReloadMsg`] into the broadcast term.
///
/// Interns the tag and any name atoms via `atom_table`. Returns the term to
/// hand to `DreamNode::broadcast` / `DreamNode::send`.
pub fn encode_message(msg: &ClusterReloadMsg, atom_table: &Arc<AtomTable>) -> Term {
    let atom = |s: &str| Term(Repr::Atom(atom_table.intern(s).expect("atom table cap")));
    match msg {
        ClusterReloadMsg::Prepare {
            update_id,
            module,
            bytecode,
            migration_fn,
        } => {
            let migration = match migration_fn {
                Some(name) => atom(name),
                None => atom(ATOM_UNDEFINED),
            };
            Term(Repr::Tuple(vec![
                atom(TAG_PREPARE),
                update_id_term(*update_id),
                atom(module),
                Term(Repr::Binary(bytecode.clone())),
                migration,
            ]))
        }
        ClusterReloadMsg::Prepared {
            update_id,
            from_node,
            result,
        } => {
            let result_term = match result {
                PrepareResult::Prepared => atom(ATOM_OK),
                PrepareResult::Error(reason) => {
                    // `{error, Reason}` -- Reason as an atom for wire simplicity
                    // (the validation diagnostics are short, atom-friendly tags).
                    Term(Repr::Tuple(vec![atom(ATOM_ERROR), atom(reason)]))
                }
            };
            Term(Repr::Tuple(vec![
                atom(TAG_PREPARED),
                update_id_term(*update_id),
                atom(from_node),
                result_term,
            ]))
        }
        ClusterReloadMsg::Commit { update_id } => Term(Repr::Tuple(vec![
            atom(TAG_COMMIT),
            update_id_term(*update_id),
        ])),
        ClusterReloadMsg::Abort { update_id } => Term(Repr::Tuple(vec![
            atom(TAG_ABORT),
            update_id_term(*update_id),
        ])),
    }
}

/// Decode an inbound term into a [`ClusterReloadMsg`].
///
/// Returns [`MsgDecodeError::NotAClusterReloadMessage`] for any term that is not
/// one of our tagged tuples -- the caller ignores those. A recognised tag with
/// a wrong shape is [`MsgDecodeError::Malformed`] (a protocol bug or a version
/// skew, surfaced for diagnostics).
pub fn decode_message(term: &Term) -> Result<ClusterReloadMsg, MsgDecodeError> {
    let elems = match &term.0 {
        Repr::Tuple(elems) => elems,
        _ => return Err(MsgDecodeError::NotAClusterReloadMessage),
    };
    let tag = match elems.first() {
        Some(Term(Repr::Atom(idx))) => idx.atom().as_str().to_string(),
        _ => return Err(MsgDecodeError::NotAClusterReloadMessage),
    };

    match tag.as_str() {
        TAG_PREPARE => {
            if elems.len() != 5 {
                return Err(MsgDecodeError::Malformed {
                    tag: TAG_PREPARE,
                    detail: "expected 5-tuple {tag, id, module, bytecode, migration}",
                });
            }
            let update_id = decode_update_id(&elems[1], TAG_PREPARE)?;
            let module = decode_atom_str(&elems[2], TAG_PREPARE, "module")?;
            let bytecode = match &elems[3].0 {
                Repr::Binary(bytes) => bytes.clone(),
                _ => {
                    return Err(MsgDecodeError::Malformed {
                        tag: TAG_PREPARE,
                        detail: "bytecode element must be a binary",
                    });
                }
            };
            let migration_fn = match &elems[4].0 {
                Repr::Atom(idx) if idx.atom().as_str() == ATOM_UNDEFINED => None,
                Repr::Atom(idx) => Some(idx.atom().as_str().to_string()),
                _ => {
                    return Err(MsgDecodeError::Malformed {
                        tag: TAG_PREPARE,
                        detail: "migration element must be an atom (fn name or undefined)",
                    });
                }
            };
            Ok(ClusterReloadMsg::Prepare {
                update_id,
                module,
                bytecode,
                migration_fn,
            })
        }
        TAG_PREPARED => {
            if elems.len() != 4 {
                return Err(MsgDecodeError::Malformed {
                    tag: TAG_PREPARED,
                    detail: "expected 4-tuple {tag, id, from_node, result}",
                });
            }
            let update_id = decode_update_id(&elems[1], TAG_PREPARED)?;
            let from_node = decode_atom_str(&elems[2], TAG_PREPARED, "from_node")?;
            let result = match &elems[3].0 {
                Repr::Atom(idx) if idx.atom().as_str() == ATOM_OK => PrepareResult::Prepared,
                Repr::Tuple(t) if t.len() == 2 => {
                    let is_error =
                        matches!(&t[0].0, Repr::Atom(a) if a.atom().as_str() == ATOM_ERROR);
                    if !is_error {
                        return Err(MsgDecodeError::Malformed {
                            tag: TAG_PREPARED,
                            detail: "result tuple must be tagged `error`",
                        });
                    }
                    let reason = match &t[1].0 {
                        Repr::Atom(a) => a.atom().as_str().to_string(),
                        _ => "unknown".to_string(),
                    };
                    PrepareResult::Error(reason)
                }
                _ => {
                    return Err(MsgDecodeError::Malformed {
                        tag: TAG_PREPARED,
                        detail: "result must be `ok` or `{error, Reason}`",
                    });
                }
            };
            Ok(ClusterReloadMsg::Prepared {
                update_id,
                from_node,
                result,
            })
        }
        TAG_COMMIT => {
            let update_id = decode_unary_id(elems, TAG_COMMIT)?;
            Ok(ClusterReloadMsg::Commit { update_id })
        }
        TAG_ABORT => {
            let update_id = decode_unary_id(elems, TAG_ABORT)?;
            Ok(ClusterReloadMsg::Abort { update_id })
        }
        _ => Err(MsgDecodeError::NotAClusterReloadMessage),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode an [`UpdateId`] (u64) as a DREAM integer term.
///
/// The wire form is `Repr::Int`, an i64, so an id above `i64::MAX` would wrap
/// negative and fail [`decode_update_id`]'s non-negative check. This is a
/// non-issue in practice: `UpdateId` is a coordinator-allocated monotonic
/// counter (see [`UpdateId`]'s driver contract) that stays well under
/// `i64::MAX`.
fn update_id_term(id: UpdateId) -> Term {
    Term(Repr::Int(id as i64))
}

fn decode_update_id(term: &Term, tag: &'static str) -> Result<UpdateId, MsgDecodeError> {
    match &term.0 {
        Repr::Int(n) if *n >= 0 => Ok(*n as UpdateId),
        _ => Err(MsgDecodeError::Malformed {
            tag,
            detail: "update id must be a non-negative integer",
        }),
    }
}

fn decode_atom_str(
    term: &Term,
    tag: &'static str,
    detail: &'static str,
) -> Result<String, MsgDecodeError> {
    match &term.0 {
        Repr::Atom(idx) => Ok(idx.atom().as_str().to_string()),
        _ => Err(MsgDecodeError::Malformed { tag, detail }),
    }
}

fn decode_unary_id(elems: &[Term], tag: &'static str) -> Result<UpdateId, MsgDecodeError> {
    if elems.len() != 2 {
        return Err(MsgDecodeError::Malformed {
            tag,
            detail: "expected 2-tuple {tag, id}",
        });
    }
    decode_update_id(&elems[1], tag)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn roundtrip(msg: ClusterReloadMsg) {
        let table = at();
        let term = encode_message(&msg, &table);
        let decoded = decode_message(&term).expect("decode must succeed for our own encoding");
        assert_eq!(decoded, msg, "encode -> decode must be the identity");
    }

    #[test]
    fn prepare_roundtrips() {
        roundtrip(ClusterReloadMsg::Prepare {
            update_id: 7,
            module: "my_mod".to_string(),
            bytecode: vec![1, 2, 3, 4, 5],
            migration_fn: None,
        });
    }

    #[test]
    fn prepare_with_migration_fn_roundtrips() {
        roundtrip(ClusterReloadMsg::Prepare {
            update_id: 9,
            module: "my_mod".to_string(),
            bytecode: vec![0xde, 0xad],
            migration_fn: Some("migrate".to_string()),
        });
    }

    #[test]
    fn prepared_ok_roundtrips() {
        roundtrip(ClusterReloadMsg::Prepared {
            update_id: 1,
            from_node: "dream@host".to_string(),
            result: PrepareResult::Prepared,
        });
    }

    #[test]
    fn prepared_error_roundtrips() {
        roundtrip(ClusterReloadMsg::Prepared {
            update_id: 2,
            from_node: "dream@host".to_string(),
            result: PrepareResult::Error("decode_failed".to_string()),
        });
    }

    #[test]
    fn commit_roundtrips() {
        roundtrip(ClusterReloadMsg::Commit { update_id: 42 });
    }

    #[test]
    fn abort_roundtrips() {
        roundtrip(ClusterReloadMsg::Abort { update_id: 42 });
    }

    #[test]
    fn unrelated_tuple_is_not_a_cluster_message() {
        let table = at();
        let term = Term(Repr::Tuple(vec![
            Term(Repr::Atom(table.intern("some_other_msg").unwrap())),
            Term(Repr::Int(1)),
        ]));
        assert_eq!(
            decode_message(&term),
            Err(MsgDecodeError::NotAClusterReloadMessage)
        );
    }

    #[test]
    fn non_tuple_is_not_a_cluster_message() {
        assert_eq!(
            decode_message(&Term(Repr::Int(5))),
            Err(MsgDecodeError::NotAClusterReloadMessage)
        );
    }

    #[test]
    fn prepare_wrong_arity_is_malformed() {
        let table = at();
        let term = Term(Repr::Tuple(vec![
            Term(Repr::Atom(table.intern(TAG_PREPARE).unwrap())),
            Term(Repr::Int(1)),
        ]));
        assert!(matches!(
            decode_message(&term),
            Err(MsgDecodeError::Malformed { .. })
        ));
    }
}
