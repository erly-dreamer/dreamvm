//! `<tab>.DCD` parser. Reads the disk_log halt-log internal-format
//! file, validates the leading `#log_header{}` term (`log_kind =
//! dcd_log`, `log_version` at least `"1.0"`), and returns the
//! remaining records in on-disk order.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::error::MnesiaError;

/// DCD log version recognised by this parser. Pinned to `mnesia_log.erl:209-216`.
pub(crate) const DCD_LOG_VERSION: &str = "1.0";

/// Parse a `<tab>.DCD` byte slice. Returns the records in
/// on-disk order, with the leading log-header term consumed. A
/// zero-entry DCD is a success returning no records ("no snapshot
/// yet").
///
/// # Errors
///
/// Returns [`MnesiaError::Dcd`] when the bytes are not a valid
/// `disk_log` segment, and [`MnesiaError::DcdBadHeader`] when the
/// leading `#log_header{}` term is missing (zero-entry logs are
/// exempt) or does not declare `log_kind = dcd_log` and a
/// `log_version` of at least `"1.0"` -- the textual minimum OTP's
/// `insert_dcdchunk/3` accepts (`mnesia_log.erl:965-968`).
pub fn parse_dcd(bytes: &[u8]) -> Result<Vec<Term>, MnesiaError> {
    parse_dcd_for(bytes, &table_unknown())
}

pub(crate) fn parse_dcd_for(bytes: &[u8], table: &Atom) -> Result<Vec<Term>, MnesiaError> {
    let segment = crate::disk_log::parse_segment(bytes).map_err(|source| MnesiaError::Dcd {
        table: table.clone(),
        source,
    })?;
    let mut entries = segment.entries();

    // A zero-entry DCD (just the 8-byte file header, no records at
    // all) is accepted as "no snapshot yet": the table's committed
    // data then lives entirely in the DCL redo log until the first
    // `ets2dcd` dump lands. Note this is a tolerated artefact, not a
    // documented producer state: when mnesia creates one of these
    // logs it writes the log header immediately (`open_log`,
    // `mnesia_log.erl:335-348`), so a header-less DCD means a
    // truncated or very-early-crash file.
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
    // record-as-tuple has 6 slots (record tag + 5 fields). OTP
    // recognises a current header with `is_record(LogH, log_header)`
    // (`mnesia_log.erl:965-969,1025-1029`), which demands the exact
    // 6-slot arity, so shorter or longer tuples are rejected here too.
    let fields = match term {
        Term::Tuple(fields) => fields,
        _ => return Err((None, None)),
    };
    if fields.len() != 6 {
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

/// Placeholder table atom for table-agnostic parse entry points
/// (where the caller has not named a table). Shared by the DCD, DCL,
/// and disc-only parsers.
pub(crate) fn table_unknown() -> Atom {
    Atom::from_latin1(b"<unknown>").expect("static")
}
