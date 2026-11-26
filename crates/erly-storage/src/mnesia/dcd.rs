//! `<tab>.DCD` parser. Reads the disk_log halt-log internal-format
//! file, validates the leading `#log_header{log_kind = dcd_log,
//! log_version = "1.0"}` term, and returns the remaining records
//! in on-disk order.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::error::MnesiaError;

/// DCD log version recognised by this parser. Pinned to `mnesia_log.erl:209-216`.
pub(crate) const DCD_LOG_VERSION: &str = "1.0";

/// Parse a `<tab>.DCD` byte slice. Returns the records in
/// on-disk order, with the leading log-header term consumed.
///
/// # Errors
///
/// Returns [`MnesiaError::Dcd`] when the bytes are not a valid
/// `disk_log` segment, and [`MnesiaError::DcdBadHeader`] when the
/// leading `#log_header{}` term is missing or does not declare
/// `log_kind = dcd_log` and `log_version = "1.0"`.
pub fn parse_dcd(bytes: &[u8]) -> Result<Vec<Term>, MnesiaError> {
    parse_dcd_for(bytes, &table_unknown())
}

pub(crate) fn parse_dcd_for(bytes: &[u8], table: &Atom) -> Result<Vec<Term>, MnesiaError> {
    let segment = crate::disk_log::parse_segment(bytes).map_err(|source| MnesiaError::Dcd {
        table: table.clone(),
        source,
    })?;
    let mut entries = segment.entries();

    // An empty DCD (just the 8-byte file header, zero entries) is a
    // legitimate state: mnesia creates the file at table-load time
    // and only writes the log_header + records on `ets2dcd`. Until
    // the first snapshot, the DCD stays empty and all data lives in
    // the DCL. Treat zero-entry DCDs as "no snapshot yet".
    let Some(header) = entries.next() else {
        return Ok(Vec::new());
    };
    let header = header.map_err(|source| MnesiaError::Dcd {
        table: table.clone(),
        source,
    })?;
    validate_log_header(&header.term, "dcd_log", DCD_LOG_VERSION).map_err(|(kind, version)| {
        MnesiaError::DcdBadHeader {
            table: table.clone(),
            kind,
            version,
        }
    })?;

    let mut records = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| MnesiaError::Dcd {
            table: table.clone(),
            source,
        })?;
        records.push(entry.term);
    }
    Ok(records)
}

/// Returns `Ok(())` if `term` matches `#log_header{log_kind =
/// expected_kind, log_version >= expected_version}`. Returns the
/// observed kind / version (when extractable) otherwise so the
/// caller can build a typed error.
pub(crate) fn validate_log_header(
    term: &Term,
    expected_kind: &str,
    expected_version: &str,
) -> Result<(), (Option<Atom>, Option<String>)> {
    // mnesia's `#log_header{}` (mnesia.hrl:114) declares 5 fields
    // (log_kind, log_version, mnesia_version, node, now), so the
    // record-as-tuple has 6 slots (record tag + 5 fields). We need
    // only the first three (tag, kind, version) to validate; the
    // remaining slots are informational. Accepting `>= 3` tolerates
    // hypothetical older OTP revisions that recorded fewer fields,
    // without rejecting the modern 6-slot shape.
    let fields = match term {
        Term::Tuple(fields) => fields,
        _ => return Err((None, None)),
    };
    if fields.len() < 3 {
        return Err((None, None));
    }
    match &fields[0] {
        Term::Atom(a) if a.as_str() == "log_header" => {}
        _ => return Err((None, None)),
    }
    let kind = match &fields[1] {
        Term::Atom(a) => Some(a.clone()),
        _ => None,
    };
    let version = match &fields[2] {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            // Erlang strings are lists of small integers.
            let mut s = String::with_capacity(elements.len());
            for el in elements {
                match el {
                    Term::SmallInteger(b) => s.push(*b as char),
                    Term::Integer(i) if (0..=255).contains(i) => s.push(*i as u8 as char),
                    _ => return Err((kind, None)),
                }
            }
            Some(s)
        }
        _ => None,
    };

    let kind_ok = kind
        .as_ref()
        .map(|a| a.as_str() == expected_kind)
        .unwrap_or(false);
    // Lexicographic comparison is correct for the version strings
    // mnesia emits today ("1.0" for both DCD and DCL per
    // `mnesia_log.erl:209-216`). It would mis-order "1.10" as less
    // than "1.9"; mnesia has not bumped past single-digit minors,
    // and the comparison is rewritten if it ever does.
    let version_ok = version
        .as_ref()
        .map(|v| v.as_str() >= expected_version)
        .unwrap_or(false);
    if kind_ok && version_ok {
        Ok(())
    } else {
        Err((kind, version))
    }
}

fn table_unknown() -> Atom {
    Atom::from_latin1(b"<unknown>").expect("static")
}
