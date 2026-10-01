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
//! | Message         | Term shape                                                          |
//! |-----------------|---------------------------------------------------------------------|
//! | Prepare         | `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}`      |
//! | Prepared        | `{hot_reload_prepared, UpdateId, FromNode, ok}`                      |
//! |                 | `{hot_reload_prepared, UpdateId, FromNode, {error, Reason}}`        |
//! | Commit          | `{hot_reload_commit, UpdateId}`                                      |
//! | Abort           | `{hot_reload_abort, UpdateId}`                                       |
//! | RollbackPrepare | `{hot_reload_rollback_prepare, UpdateId, Module, MigrationFn}`       |
//! | RollbackCommit  | `{hot_reload_rollback_commit, UpdateId}`                            |
//!
//! The rollback (reverse-2PC) request tags carry no bytecode: a rollback reverts
//! to the `old` generation already present in the two-version registry, so there
//! is nothing to distribute. The `MigrationFn` rides the rollback prepare so the
//! down-migration (`code_change({down, Vsn}, ...)`) can be driven. The rollback
//! `prepared` reply and abort reuse the forward `hot_reload_prepared` /
//! `hot_reload_abort` shapes.
//!
//! - `UpdateId` is a non-negative integer; the coordinator allocates it per
//!   update so participants can correlate prepare/commit/abort.
//! - `Module` is an atom (the module name); `Bytecode` is a binary (the raw
//!   `.beam` bytes); `MigrationFn` is the migration-function name as an atom,
//!   or `undefined` when none. It is threaded through to drive `code_change`
//!   (and, on a rollback, the reverse migration).
//! - `FromNode` is the participant's node name as an atom, so the coordinator
//!   can tally one `prepared` per expected node.
//!
//! The codec uses source-erased ETF values without a process heap or VM lease.
//! Encoding needs the [`AtomTable`] to intern tag/name atoms;
//! decoding reads atoms back by string. No I/O.

use std::sync::Arc;

use dreamvm_atom_table::{AtomTable, AtomTableError};
use erly_etf::{BigInt as EtfBigInt, Sign as EtfSign, Term};
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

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
// D3 reverse 2PC (rollback). The reply on a rollback prepare reuses the same
// `hot_reload_prepared` shape (id + node + ok/{error,_}) -- the verdict vocabulary
// is identical, only the request direction differs -- and abort reuses
// `hot_reload_abort`. Only the two *request* tags are rollback-specific.
const TAG_ROLLBACK_PREPARE: &str = "hot_reload_rollback_prepare";
const TAG_ROLLBACK_COMMIT: &str = "hot_reload_rollback_commit";
const ATOM_OK: &str = "ok";
const ATOM_ERROR: &str = "error";
const ATOM_UNDEFINED: &str = "undefined";

/// The participant's verdict on a prepare request.
///
/// `Prepared` (`ok`) means the bytecode validated and is staged; `Error`
/// (`{error, Reason}`) means validation failed and the participant did NOT
/// stage. An `Error` triggers the coordinator's abort path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareResult {
    /// The candidate validated and is staged locally.
    Prepared,
    /// Validation failed. DREAM's encoder uses a human-readable atom-friendly
    /// string; a peer's non-atom Erlang reason is normalized to
    /// `"remote_error"` during decoding so its negative vote is not lost.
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
        /// Optional migration-function name (`None` == `undefined`), carried
        /// through to drive `code_change`.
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
    /// Coordinator -> participants: prepare a REVERSE migration (rollback).
    ///
    /// Asks each participant to confirm it can revert `module` to its `old`
    /// generation (the prior version is still present in the two-version
    /// registry) and that the reverse migration is possible. A participant with
    /// no `old` generation to revert to, or one that cannot reverse-migrate,
    /// votes `{error, Reason}`; the rollback fails loud rather than leaving a
    /// half-rolled-back cluster.
    RollbackPrepare {
        /// Per-update correlation id (a fresh id for the rollback).
        update_id: UpdateId,
        /// The module to revert to its prior generation.
        module: String,
        /// The migration-function name to drive the down-migration
        /// (`code_change({down, Vsn}, State, Extra)`), or `None` == `undefined`.
        migration_fn: Option<String>,
    },
    /// Coordinator -> participants: all confirmed; perform the reverse swap.
    RollbackCommit {
        /// Correlation id.
        update_id: UpdateId,
    },
}

/// Errors decoding an inbound term into a [`ClusterReloadMsg`].
///
/// A term that is not a recognised 2PC message is not an error the protocol
/// surfaces loudly. The registered name could in principle receive unrelated
/// traffic, so the driver treats [`MsgDecodeError`] as "not for me, ignore".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgDecodeError {
    /// The ETF value is not a tuple, or its first element is not a known tag atom.
    NotAClusterReloadMessage,
    /// The tag matched but the tuple arity / element shapes were wrong.
    Malformed {
        /// The tag that matched.
        tag: &'static str,
        /// What was wrong.
        detail: &'static str,
    },
}

/// Errors encoding a [`ClusterReloadMsg`] into its broadcast term.
///
/// Every name on the wire becomes an atom, and the module and node names in an
/// inbound `Prepare` or `Prepared` come from a peer. A peer that is confused,
/// out of date, or hostile can therefore drive this VM's atom table to its cap,
/// which is a refusal to encode, not a reason to take the node down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgEncodeError {
    /// The name that could not be interned.
    pub name: String,
    /// Why the atom table refused it.
    pub source: AtomTableError,
}

impl std::fmt::Display for MsgEncodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "cannot intern 2PC message name {:?}: {}",
            self.name, self.source
        )
    }
}

impl std::error::Error for MsgEncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Encode a [`ClusterReloadMsg`] into its source-erased ETF payload.
///
/// Interns the tag and any name atoms via `atom_table`. Returns the term to
/// encode for transport (coordinator legs or the participant reply)
/// as REG_SEND to the coordinator's registered cluster-server name.
/// The returned [`erly_etf::Term`] can be encoded directly as ETF. An inbound
/// immutable VM owner can be projected with `dreamvm_etf::owned_to_etf` before
/// calling [`decode_message`]; this codec never retains a resident word.
///
/// # Errors
///
/// Returns [`MsgEncodeError`] when a tag, module, node, or reason name cannot
/// be interned: the atom table is at its cap, the process-wide registry is
/// full, or the name exceeds the 255-character atom limit.
pub fn encode_message(
    msg: &ClusterReloadMsg,
    atom_table: &Arc<AtomTable>,
) -> Result<Term, MsgEncodeError> {
    let atom = |s: &str| -> Result<Term, MsgEncodeError> {
        atom_table
            .intern(s)
            .map(|index| Term::Atom(index.atom().clone()))
            .map_err(|source| MsgEncodeError {
                name: s.to_string(),
                source,
            })
    };
    let term = match msg {
        ClusterReloadMsg::Prepare {
            update_id,
            module,
            bytecode,
            migration_fn,
        } => {
            let migration = match migration_fn {
                Some(name) => atom(name)?,
                None => atom(ATOM_UNDEFINED)?,
            };
            Term::Tuple(vec![
                atom(TAG_PREPARE)?,
                update_id_term(*update_id),
                atom(module)?,
                Term::Binary(bytecode.clone()),
                migration,
            ])
        }
        ClusterReloadMsg::Prepared {
            update_id,
            from_node,
            result,
        } => {
            let result_term = match result {
                PrepareResult::Prepared => atom(ATOM_OK)?,
                PrepareResult::Error(reason) => {
                    // `{error, Reason}` -- Reason as an atom for wire simplicity
                    // (the validation diagnostics are short, atom-friendly tags).
                    Term::Tuple(vec![atom(ATOM_ERROR)?, atom(reason)?])
                }
            };
            Term::Tuple(vec![
                atom(TAG_PREPARED)?,
                update_id_term(*update_id),
                atom(from_node)?,
                result_term,
            ])
        }
        ClusterReloadMsg::Commit { update_id } => {
            Term::Tuple(vec![atom(TAG_COMMIT)?, update_id_term(*update_id)])
        }
        ClusterReloadMsg::Abort { update_id } => {
            Term::Tuple(vec![atom(TAG_ABORT)?, update_id_term(*update_id)])
        }
        ClusterReloadMsg::RollbackPrepare {
            update_id,
            module,
            migration_fn,
        } => {
            let migration = match migration_fn {
                Some(name) => atom(name)?,
                None => atom(ATOM_UNDEFINED)?,
            };
            Term::Tuple(vec![
                atom(TAG_ROLLBACK_PREPARE)?,
                update_id_term(*update_id),
                atom(module)?,
                migration,
            ])
        }
        ClusterReloadMsg::RollbackCommit { update_id } => {
            Term::Tuple(vec![atom(TAG_ROLLBACK_COMMIT)?, update_id_term(*update_id)])
        }
    };
    Ok(term)
}

/// Decode an inbound ETF value into a [`ClusterReloadMsg`].
///
/// # Errors
///
/// Returns [`MsgDecodeError::NotAClusterReloadMessage`] for any term that is
/// not one of the tagged tuples; the caller ignores those. A recognised tag
/// with a wrong shape returns [`MsgDecodeError::Malformed`] (a protocol bug or
/// version skew, surfaced for diagnostics).
pub fn decode_message(term: &Term) -> Result<ClusterReloadMsg, MsgDecodeError> {
    let elems = match term {
        Term::Tuple(elems) => elems,
        _ => return Err(MsgDecodeError::NotAClusterReloadMessage),
    };
    let Some(Term::Atom(idx)) = elems.first() else {
        return Err(MsgDecodeError::NotAClusterReloadMessage);
    };
    let tag = idx;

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
            let bytecode = match &elems[3] {
                Term::Binary(bytes) => bytes.to_vec(),
                _ => {
                    return Err(MsgDecodeError::Malformed {
                        tag: TAG_PREPARE,
                        detail: "bytecode element must be a binary",
                    });
                }
            };
            let migration_fn = match &elems[4] {
                Term::Atom(idx) if idx.as_str() == ATOM_UNDEFINED => None,
                Term::Atom(idx) => Some(idx.as_str().to_string()),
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
            let result = match &elems[3] {
                Term::Atom(idx) if idx.as_str() == ATOM_OK => PrepareResult::Prepared,
                Term::Tuple(t) if t.len() == 2 => {
                    let is_error =
                        matches!(&t[0], Term::Atom(a) if a.as_str() == ATOM_ERROR);
                    if !is_error {
                        return Err(MsgDecodeError::Malformed {
                            tag: TAG_PREPARED,
                            detail: "result tuple must be tagged `error`",
                        });
                    }
                    // `{error, Reason}` conventionally permits any Erlang term.
                    // DREAM emits short atom reasons itself, but an expected
                    // peer's structured reason is still a decisive negative
                    // vote. Normalizing its diagnostic keeps the wire model
                    // compact without dropping the vote and wedging the
                    // coordinator in `Coordinating`.
                    let reason = match &t[1] {
                        Term::Atom(a) => a.as_str().to_string(),
                        _ => "remote_error".to_string(),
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
        TAG_ROLLBACK_PREPARE => {
            if elems.len() != 4 {
                return Err(MsgDecodeError::Malformed {
                    tag: TAG_ROLLBACK_PREPARE,
                    detail: "expected 4-tuple {tag, id, module, migration}",
                });
            }
            let update_id = decode_update_id(&elems[1], TAG_ROLLBACK_PREPARE)?;
            let module = decode_atom_str(&elems[2], TAG_ROLLBACK_PREPARE, "module")?;
            let migration_fn = match &elems[3] {
                Term::Atom(idx) if idx.as_str() == ATOM_UNDEFINED => None,
                Term::Atom(idx) => Some(idx.as_str().to_string()),
                _ => {
                    return Err(MsgDecodeError::Malformed {
                        tag: TAG_ROLLBACK_PREPARE,
                        detail: "migration element must be an atom (fn name or undefined)",
                    });
                }
            };
            Ok(ClusterReloadMsg::RollbackPrepare {
                update_id,
                module,
                migration_fn,
            })
        }
        TAG_ROLLBACK_COMMIT => {
            let update_id = decode_unary_id(elems, TAG_ROLLBACK_COMMIT)?;
            Ok(ClusterReloadMsg::RollbackCommit { update_id })
        }
        _ => Err(MsgDecodeError::NotAClusterReloadMessage),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode an [`UpdateId`] (u64) as an ETF integer.
///
/// Values fitting the ETF scalar integer tags use them; larger values
/// retain their full magnitude as ETF bignums. This preserves the full public `u64`
/// domain without imposing a hidden signed wire limit.
fn update_id_term(id: UpdateId) -> Term {
    if let Ok(value) = u8::try_from(id) {
        Term::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(id) {
        Term::Integer(value)
    } else {
        integer_term(BigInt::from(id))
    }
}

fn integer_term(value: BigInt) -> Term {
    let (sign, digits) = value.to_bytes_le();
    Term::BigInt(EtfBigInt {
        sign: if sign == Sign::Minus {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits,
    })
}

fn decode_update_id(term: &Term, tag: &'static str) -> Result<UpdateId, MsgDecodeError> {
    match term {
        Term::SmallInteger(n) => Ok(u64::from(*n)),
        Term::Integer(n) if *n >= 0 => Ok(*n as UpdateId),
        Term::BigInt(n) => BigInt::from_bytes_le(
            if n.sign == EtfSign::Negative {
                Sign::Minus
            } else {
                Sign::Plus
            },
            &n.digits,
        )
        .to_u64()
        .ok_or(MsgDecodeError::Malformed {
            tag,
            detail: "update id must be a non-negative integer no larger than u64::MAX",
        }),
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
    match term {
        Term::Atom(idx) => Ok(idx.as_str().to_string()),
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

    /// A name the atom table refuses is a typed encode failure, not a panic.
    ///
    /// `module` and `from_node` arrive from a peer, so a confused or hostile
    /// node can present a name past the 255-character atom cap or one that
    /// would overflow this VM's table. Taking the encoding thread down over
    /// that would hand a remote node a way to stop the local one.
    #[test]
    fn an_uninternable_name_reports_rather_than_panics() {
        let table = at();
        let error = encode_message(
            &ClusterReloadMsg::Prepared {
                update_id: 1,
                from_node: "n".repeat(256),
                result: PrepareResult::Prepared,
            },
            &table,
        )
        .expect_err("a 256-character node name exceeds the atom cap");
        assert_eq!(error.name.len(), 256);
        assert!(matches!(
            error.source,
            dreamvm_atom_table::AtomTableError::NameTooLong { .. }
        ));

        // A table with no room left refuses even a short name.
        let full = Arc::new(AtomTable::new(0));
        assert!(matches!(
            encode_message(&ClusterReloadMsg::Commit { update_id: 1 }, &full)
                .expect_err("a zero-capacity table admits nothing")
                .source,
            dreamvm_atom_table::AtomTableError::CapExceeded { .. }
        ));
    }

    fn roundtrip(msg: ClusterReloadMsg) {
        let table = at();
        let term = encode_message(&msg, &table).expect("the test table has room");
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
    fn rollback_prepare_roundtrips() {
        roundtrip(ClusterReloadMsg::RollbackPrepare {
            update_id: 11,
            module: "my_mod".to_string(),
            migration_fn: Some("migrate".to_string()),
        });
    }

    #[test]
    fn rollback_prepare_without_migration_roundtrips() {
        roundtrip(ClusterReloadMsg::RollbackPrepare {
            update_id: 12,
            module: "my_mod".to_string(),
            migration_fn: None,
        });
    }

    #[test]
    fn rollback_commit_roundtrips() {
        roundtrip(ClusterReloadMsg::RollbackCommit { update_id: 13 });
    }

    #[test]
    fn update_ids_preserve_the_full_u64_domain() {
        roundtrip(ClusterReloadMsg::Commit {
            update_id: u64::MAX,
        });
    }

    #[test]
    fn update_ids_reject_negative_and_out_of_range_bignums() {
        let table = at();
        for update_id in [
            integer_term(BigInt::from(-1)),
            integer_term(BigInt::from(u64::MAX) + BigInt::from(1_u8)),
        ] {
            let term = Term::Tuple(vec![
                Term::Atom(table.intern(TAG_COMMIT).unwrap().atom().clone()),
                update_id,
            ]);
            assert!(matches!(
                decode_message(&term),
                Err(MsgDecodeError::Malformed {
                    tag: TAG_COMMIT,
                    ..
                })
            ));
        }
    }

    #[test]
    fn unrelated_tuple_is_not_a_cluster_message() {
        let table = at();
        let term = Term::Tuple(vec![
            Term::Atom(table.intern("some_other_msg").unwrap().atom().clone()),
            Term::Integer(1),
        ]);
        assert_eq!(
            decode_message(&term),
            Err(MsgDecodeError::NotAClusterReloadMessage)
        );
    }

    #[test]
    fn non_tuple_is_not_a_cluster_message() {
        assert_eq!(
            decode_message(&Term::Integer(5)),
            Err(MsgDecodeError::NotAClusterReloadMessage)
        );
    }

    #[test]
    fn prepare_wrong_arity_is_malformed() {
        let table = at();
        let term = Term::Tuple(vec![
            Term::Atom(table.intern(TAG_PREPARE).unwrap().atom().clone()),
            Term::Integer(1),
        ]);
        assert!(matches!(
            decode_message(&term),
            Err(MsgDecodeError::Malformed { .. })
        ));
    }

    #[test]
    fn prepared_error_with_non_atom_reason_remains_a_negative_vote() {
        // `{hot_reload_prepared, Id, FromNode, {error, Reason}}` where Reason is
        // not an atom is valid Erlang error vocabulary. DREAM does not need to
        // retain the arbitrary payload, but it must retain the negative vote.
        let table = at();
        let term = Term::Tuple(vec![
            Term::Atom(table.intern(TAG_PREPARED).unwrap().atom().clone()),
            Term::Integer(1),
            Term::Atom(table.intern("dream@host").unwrap().atom().clone()),
            Term::Tuple(vec![
                Term::Atom(table.intern(ATOM_ERROR).unwrap().atom().clone()),
                // A non-atom Reason (an integer): the wrong shape.
                Term::Integer(42),
            ]),
        ]);
        assert_eq!(
            decode_message(&term),
            Ok(ClusterReloadMsg::Prepared {
                update_id: 1,
                from_node: "dream@host".to_string(),
                result: PrepareResult::Error("remote_error".to_string()),
            }),
            "a structured error reason must still reach the coordinator as a negative vote"
        );
    }
}
