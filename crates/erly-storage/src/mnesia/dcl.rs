//! `<tab>.DCL` parser. Reads the disk_log halt-log internal-format
//! file, validates the leading `#log_header{}` term (`log_kind =
//! dcl_log`, `log_version` at least `"1.0"`), and decodes the
//! per-entry op tuples per `mnesia_log.erl:1002-1033`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::dcd::{table_unknown, validate_log_header};
use crate::mnesia::error::MnesiaError;

/// DCL log version recognised by this parser. Pinned to `mnesia_log.erl:209-216`.
pub(crate) const DCL_LOG_VERSION: &str = "1.0";

/// One op from a `<tab>.DCL` redo log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DclOp {
    Write {
        tab: Atom,
        key: Term,
        value: Term,
    },
    Delete {
        tab: Atom,
        key: Term,
        /// Mnesia ignores this field during replay (matched as `_Val`
        /// in `mnesia_log.erl:1005-1006`). Retained as the decoded
        /// term so forensic readers can still inspect what the log
        /// carried for the deleted key.
        value: Term,
    },
    DeleteObject {
        tab: Atom,
        key: Term,
        value: Term,
    },
    UpdateCounter {
        tab: Atom,
        key: Term,
        /// Record name of the counter record. Comes from the `{RecName,
        /// Incr}` 2-tuple that mnesia writes as the value field per
        /// `mnesia_log.erl:1011-1014`.
        record_name: Atom,
        /// The counter increment (may be negative; when missing or when
        /// the update would go negative, mnesia replaces the record with
        /// `{RecName, Key, max(Incr, 0)}`). From `{RecName, Incr}` per
        /// `mnesia_log.erl:1011-1024`.
        increment: i64,
    },
    ClearTable {
        tab: Atom,
    },
}

impl DclOp {
    /// The table atom embedded in this op, as written on disk.
    ///
    /// OTP's replay dispatches on this identity (`add_recs`,
    /// `mnesia_log.erl:1002-1024`); a table-bound reader uses it to
    /// reconcile each op against the directory owner.
    pub(crate) fn tab(&self) -> &Atom {
        match self {
            DclOp::Write { tab, .. }
            | DclOp::Delete { tab, .. }
            | DclOp::DeleteObject { tab, .. }
            | DclOp::UpdateCounter { tab, .. }
            | DclOp::ClearTable { tab } => tab,
        }
    }
}

/// Parse a `<tab>.DCL` byte slice. Returns the typed op stream
/// in on-disk order. Zero entries yield no ops.
///
/// # Errors
///
/// Returns [`MnesiaError::Dcl`] when the bytes are not a valid
/// `disk_log` segment, [`MnesiaError::DclBadHeader`] when the
/// leading `#log_header{}` term is missing (zero-entry logs are
/// exempt) or does not declare `log_kind = dcl_log` and a
/// `log_version` of at least `"1.0"`, the textual minimum OTP's
/// `add_recs/2` accepts (`mnesia_log.erl:1025-1028`), and
/// [`MnesiaError::DclOpShape`] when an entry is not a recognised
/// op tuple (`{{Tab, Key}, Value, write | delete | ...}`); the
/// error detail carries the offending entry's byte offset.
pub fn parse_dcl(bytes: &[u8]) -> Result<Vec<DclOp>, MnesiaError> {
    parse_dcl_for(bytes, &table_unknown())
}

pub(crate) fn parse_dcl_for(bytes: &[u8], table: &Atom) -> Result<Vec<DclOp>, MnesiaError> {
    let segment = crate::disk_log::parse_segment(bytes).map_err(|source| MnesiaError::Dcl {
        table: table.clone(),
        source,
    })?;
    let mut entries = segment.entries();

    // Mirror parse_dcd_for: a zero-entry DCL (just the 8-byte file
    // header, no header term or ops) is accepted and yields no ops.
    let Some(header) = entries.next() else {
        return Ok(Vec::new());
    };
    let header = header.map_err(|source| MnesiaError::Dcl {
        table: table.clone(),
        source,
    })?;
    validate_log_header(&header.term, "dcl_log", DCL_LOG_VERSION).map_err(|(kind, version)| {
        MnesiaError::DclBadHeader {
            table: table.clone(),
            kind,
            version,
        }
    })?;

    let mut ops = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| MnesiaError::Dcl {
            table: table.clone(),
            source,
        })?;
        // OTP's replay walker accepts a complete current `#log_header{}`
        // record anywhere in the op stream and skips it while retaining
        // the surrounding operations (`add_recs`,
        // `mnesia_log.erl:1025-1029`). Mirror that: a valid header is
        // replay metadata, not an op; anything else must decode as an op.
        if validate_log_header(&entry.term, "dcl_log", DCL_LOG_VERSION).is_ok() {
            continue;
        }
        let frame_offset = entry.offset;
        let op = decode_op(entry.term, table).map_err(|err| attach_op_offset(err, frame_offset))?;
        ops.push(op);
    }
    Ok(ops)
}

/// Attach the offending frame's on-disk offset to a shape error, so
/// the diagnostic names the exact frame to inspect instead of leaving
/// every malformed entry with the same text.
fn attach_op_offset(err: MnesiaError, frame_offset: u64) -> MnesiaError {
    match err {
        MnesiaError::DclOpShape { table, detail } => MnesiaError::DclOpShape {
            table,
            detail: format!("{detail} (entry byte offset {frame_offset})"),
        },
        other => other,
    }
}

fn decode_op(mut term: Term, table: &Atom) -> Result<DclOp, MnesiaError> {
    // Op tuples are `{{Tab, Key}, Value, Op}` per `mnesia_log.erl:1002-1033`.
    let fields = match &mut term {
        Term::Tuple(fields) if fields.len() == 3 => std::mem::take(fields),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "expected 3-tuple `{{Tab, Key}, Value, Op}`".into(),
            });
        }
    };
    let [mut key_pair, value, op] = fields.try_into().expect("tuple length checked");
    let key_pair = match &mut key_pair {
        Term::Tuple(pair) if pair.len() == 2 => std::mem::take(pair),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "expected first element to be `{Tab, Key}` 2-tuple".into(),
            });
        }
    };
    let [tab, key] = key_pair.try_into().expect("tuple length checked");
    let tab = match &tab {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "Tab field is not an atom".into(),
            });
        }
    };
    let op_atom = match &op {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "Op field is not an atom".into(),
            });
        }
    };

    Ok(match op_atom.as_str() {
        "write" => DclOp::Write { tab, key, value },
        "delete" => DclOp::Delete { tab, key, value },
        "delete_object" => DclOp::DeleteObject { tab, key, value },
        "update_counter" => {
            // Value is `{RecName, Incr}` per `mnesia_log.erl:1011-1014`.
            let (record_name, increment) = decode_update_counter_value(value, table)?;
            DclOp::UpdateCounter {
                tab,
                key,
                record_name,
                increment,
            }
        }
        "clear_table" => DclOp::ClearTable { tab },
        other => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: format!("unrecognised op `{other}`"),
            });
        }
    })
}

/// Destructure the `{RecName, Incr}` 2-tuple that mnesia writes as
/// the value field of an `update_counter` op per
/// `mnesia_log.erl:1011-1014`. Returns `(record_name, increment)`.
fn decode_update_counter_value(mut term: Term, table: &Atom) -> Result<(Atom, i64), MnesiaError> {
    let fields = match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => std::mem::take(fields),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "update_counter value must be a `{RecName, Incr}` 2-tuple".into(),
            });
        }
    };
    let [record_name, increment] = fields.try_into().expect("tuple length checked");
    let record_name = match &record_name {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "update_counter RecName must be an atom".into(),
            });
        }
    };
    let increment = if let Some(n) = erly_etf::term_to_i64(&increment) {
        n
    } else if matches!(&increment, Term::BigInt(_)) {
        return Err(MnesiaError::DclOpShape {
            table: table.clone(),
            detail: "update_counter Incr is out of supported i64 range".into(),
        });
    } else {
        return Err(MnesiaError::DclOpShape {
            table: table.clone(),
            detail: "update_counter Incr must be an integer".into(),
        });
    };
    Ok((record_name, increment))
}
