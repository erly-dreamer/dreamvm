//! `<tab>.DCL` parser. Reads the disk_log halt-log internal-format
//! file, validates the leading `#log_header{log_kind = dcl_log,
//! log_version = "1.0"}` term, and decodes the per-entry op tuples
//! per `mnesia_log.erl:1002-1033`.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::dcd::validate_log_header;
use crate::error::MnesiaError;

/// DCL log version recognised by v0.1. Pinned to `mnesia_log.erl:209-216`.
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
    },
    DeleteObject {
        tab: Atom,
        key: Term,
        value: Term,
    },
    UpdateCounter {
        tab: Atom,
        key: Term,
        increment: Term,
    },
    ClearTable {
        tab: Atom,
    },
}

/// Parse a `<tab>.DCL` byte slice. Returns the typed op stream
/// in on-disk order.
pub fn parse_dcl(bytes: &[u8]) -> Result<Vec<DclOp>, MnesiaError> {
    parse_dcl_for(bytes, &table_unknown())
}

pub(crate) fn parse_dcl_for(bytes: &[u8], table: &Atom) -> Result<Vec<DclOp>, MnesiaError> {
    let segment = rizer_disk_log::parse_segment(bytes).map_err(|source| MnesiaError::Dcl {
        table: table.clone(),
        source,
    })?;
    let mut entries = segment.entries();

    // Mirror parse_dcd_for: an empty DCL (just the 8-byte file
    // header) is legitimate; mnesia creates the file at table-load
    // time and only writes the log_header + ops on the first
    // dump_log. Treat zero-entry DCLs as "no pending replay".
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
        let op = decode_op(&entry.term, table)?;
        ops.push(op);
    }
    Ok(ops)
}

fn decode_op(term: &Term, table: &Atom) -> Result<DclOp, MnesiaError> {
    // Op tuples are `{{Tab, Key}, Value, Op}` per `mnesia_log.erl:1002-1033`.
    let fields = match term {
        Term::Tuple(fields) if fields.len() == 3 => fields,
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "expected 3-tuple `{{Tab, Key}, Value, Op}`".into(),
            });
        }
    };
    let key_pair = match &fields[0] {
        Term::Tuple(pair) if pair.len() == 2 => pair,
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "expected first element to be `{Tab, Key}` 2-tuple".into(),
            });
        }
    };
    let tab = match &key_pair[0] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: "Tab field is not an atom".into(),
            });
        }
    };
    let key = key_pair[1].clone();
    let value = fields[1].clone();
    let op_atom = match &fields[2] {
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
        "delete" => DclOp::Delete { tab, key },
        "delete_object" => DclOp::DeleteObject { tab, key, value },
        "update_counter" => DclOp::UpdateCounter {
            tab,
            key,
            increment: value,
        },
        "clear_table" => DclOp::ClearTable { tab },
        other => {
            return Err(MnesiaError::DclOpShape {
                table: table.clone(),
                detail: format!("unrecognised op `{other}`"),
            });
        }
    })
}

fn table_unknown() -> Atom {
    Atom::from_latin1(b"<unknown>").expect("static")
}
