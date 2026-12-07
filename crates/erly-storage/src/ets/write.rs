//! ETS snapshot writer: the inverse of [`crate::ets::parse`].
//!
//! Given an [`EtsHeader`] and an iterator of object [`Term`]s, this
//! serialises the OTP `ets:tab2file/2,3` `.ets` snapshot: the header tuple,
//! the object items, and (when `extended_info` is non-empty) the
//! `['$end_of_table', [{count, N}, {md5, Digest}]]` trailer, all framed
//! through the [`crate::disk_log`] halt-log writer.
//!
//! # Item layout
//!
//! `ets:tab2file` writes, in order:
//!
//! 1. The header item: `list_to_tuple(ets:info(Tab) ++ [{major_version,..},
//!    {minor_version,..}, {extended_info,..}])`, a tuple of `{Key, Value}`
//!    pairs.
//! 2. One item per stored object (the raw object tuples).
//! 3. When `extended_info /= []`, the trailer
//!    `['$end_of_table', [{count, N}] ++ [{md5, Digest}]]`, with `{count,N}`
//!    present when `object_count` was requested and `{md5, Digest}` present
//!    when `md5sum` was requested.
//!
//! Each item's on-disk payload is `term_to_binary(Item)` (ETF with the
//! `131` version byte), framed by [`crate::disk_log`] exactly as the read side
//! decodes it.
//!
//! # The md5 trailer
//!
//! `md5sum` covers `md5(term_to_binary(Header) ++ term_to_binary(Obj_1) ++
//! ... ++ term_to_binary(Obj_N))`: the header plus every object's ETF
//! bytes, in file order. The trailer item itself is excluded. This is the
//! same byte range [`crate::ets::EtsSnapshot::verify_md5`] recomputes on read.
//!
//! # Header key order
//!
//! `ets:file2tab/1` reads the header with `lists:keyfind/3`, so it is
//! order-independent: any tuple carrying the mandatory keys (`name`,
//! `type`, `protection`, `named_table`, `keypos`, `size`) reads back. This
//! writer emits the canonical typed keys in the order `ets:info/1`
//! documents, followed by [`EtsHeader::extras`] verbatim, so a snapshot
//! parsed by [`crate::ets::parse`] and re-written here preserves every
//! runtime key (`id`, `owner`, `node`, ...) that the parser captured.
//!
//! # Sans-io
//!
//! [`encode_snapshot`] is pure: header + objects in, bytes out.
//! [`write_snapshot`] is the thin `std::fs` whole-file wrapper, mirroring
//! the [`crate::ets::parse`] (sans-io) / [`crate::ets::open`] (`std::fs`) split.

use std::path::Path;

use crate::disk_log::HaltLogEncoder;
use erly_etf::{Term, encode_term};
use erly_symbols::Atom;
use md5::{Digest as _, Md5};

use crate::ets::error::EtsSnapshotError;
use crate::ets::types::{EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection};

const CANONICAL_HEADER_KEYS: [&str; 9] = [
    "name",
    "type",
    "protection",
    "named_table",
    "keypos",
    "size",
    "major_version",
    "minor_version",
    "extended_info",
];

fn validate_header(header: &EtsHeader) -> Result<(), EtsSnapshotError> {
    if header.major_version > 1 {
        return Err(EtsSnapshotError::UnsupportedVersion {
            major: header.major_version,
            minor: header.minor_version,
        });
    }
    if header.keypos == 0 {
        return Err(EtsSnapshotError::InvalidHeader {
            detail: "header keypos must be >= 1".to_string(),
        });
    }
    for (k, _) in &header.extras {
        if CANONICAL_HEADER_KEYS.contains(&k.as_str()) {
            return Err(EtsSnapshotError::InvalidHeader {
                detail: format!(
                    "canonical header key `{}` belongs in EtsHeader fields, not extras",
                    k.as_str()
                ),
            });
        }
    }
    Ok(())
}

/// Build the header tuple term from an [`EtsHeader`].
///
/// Emits the canonical typed keys in OTP's `ets:info/1` documented order,
/// then `extras` verbatim. `major_version` / `minor_version` /
/// `extended_info` are always emitted (OTP appends them unconditionally).
fn header_term(header: &EtsHeader) -> Term {
    let mut pairs: Vec<Term> = Vec::new();

    let pair = |k: &str, v: Term| -> Term { Term::Tuple(vec![Term::Atom(atom(k)), v]) };

    // Runtime / structural keys first, mirroring the start of an
    // `ets:info/1` proplist that OTP produces for a table.
    pairs.push(pair("name", Term::Atom(header.name.clone())));
    pairs.push(pair("type", Term::Atom(atom(kind_str(header.kind)))));
    pairs.push(pair(
        "protection",
        Term::Atom(atom(protection_str(header.protection))),
    ));
    pairs.push(pair(
        "named_table",
        Term::Atom(atom(if header.named_table { "true" } else { "false" })),
    ));
    pairs.push(pair("keypos", u64_term(u64::from(header.keypos))));
    pairs.push(pair("size", u64_term(header.size)));

    // Any keys the parser stashed verbatim (id, owner, node, memory, ...).
    for (k, v) in &header.extras {
        pairs.push(Term::Tuple(vec![Term::Atom(k.clone()), v.clone()]));
    }

    // OTP appends the file-format trio last (`ets.erl:2903-2906`).
    pairs.push(pair(
        "major_version",
        u64_term(u64::from(header.major_version)),
    ));
    pairs.push(pair(
        "minor_version",
        u64_term(u64::from(header.minor_version)),
    ));
    pairs.push(pair(
        "extended_info",
        extended_info_list(&header.extended_info),
    ));

    Term::Tuple(pairs)
}

/// Build the `extended_info` value list: a proper list of atoms.
fn extended_info_list(info: &[EtsExtendedInfo]) -> Term {
    if info.is_empty() {
        return Term::Nil;
    }
    let elements = info
        .iter()
        .map(|e| Term::Atom(atom(extended_info_str(*e))))
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build the trailer term `['$end_of_table', [{count,N}] ++ [{md5,Digest}]]`.
///
/// `{count, N}` is present when `object_count` was requested; `{md5, Digest}`
/// when `md5sum` was requested (signalled by a `Some` digest). The key order
/// (count before md5) matches OTP's `EndInfo` construction.
fn trailer_term(header: &EtsHeader, object_count: u64, md5: Option<[u8; 16]>) -> Term {
    let mut info: Vec<Term> = Vec::new();
    if header.extended_info.contains(&EtsExtendedInfo::ObjectCount) {
        info.push(Term::Tuple(vec![
            Term::Atom(atom("count")),
            u64_term(object_count),
        ]));
    }
    if let Some(digest) = md5 {
        info.push(Term::Tuple(vec![
            Term::Atom(atom("md5")),
            Term::Binary(digest.to_vec()),
        ]));
    }
    let info_list = Term::List {
        elements: info,
        tail: Box::new(Term::Nil),
    };
    Term::List {
        elements: vec![Term::Atom(atom("$end_of_table")), info_list],
        tail: Box::new(Term::Nil),
    }
}

/// Encode a complete ETS snapshot to halt-log bytes (sans-io).
///
/// `objects` yields the stored object tuples in file order. The returned
/// bytes round-trip through [`crate::ets::parse`] and load into OTP
/// `ets:file2tab/1,2`.
///
/// The trailer is emitted when `header.extended_info` is non-empty, matching
/// OTP (an empty `EndInfo` writes no trailer). When `object_count` is in
/// `extended_info`, the count recorded is the actual number of objects
/// written; when `md5sum` is in `extended_info`, the digest covers the
/// header plus every object's ETF bytes.
///
/// # Errors
///
/// Returns [`EtsSnapshotError::UnsupportedVersion`] if `header.major_version > 1`,
/// [`EtsSnapshotError::InvalidHeader`] if `header.keypos == 0` or `header.extras`
/// contains a canonical header key, [`EtsSnapshotError::InvalidObject`] if
/// any item in `objects` is not a tuple of arity at least `header.keypos`, and
/// [`EtsSnapshotError::DiskLog`] when an encoded item is too long to frame.
pub fn encode_snapshot<I>(header: &EtsHeader, objects: I) -> Result<Vec<u8>, EtsSnapshotError>
where
    I: IntoIterator<Item = Term>,
{
    validate_header(header)?;

    let mut log = HaltLogEncoder::new();
    let mut payload = Vec::new();

    // The payload digest is only emitted when `md5sum` was requested, so the
    // hash state is only built (and fed every header/object payload) then.
    let md5_requested = header.extended_info.contains(&EtsExtendedInfo::Md5Sum);
    let mut hasher = md5_requested.then(Md5::new);
    encode_payload(&header_term(header), &mut payload);
    if let Some(hasher) = hasher.as_mut() {
        hasher.update(&payload);
    }
    log.append_item(&payload)?;

    let min_arity = header.keypos as usize;
    let mut object_count: u64 = 0;
    for (index, obj) in objects.into_iter().enumerate() {
        match &obj {
            Term::Tuple(fields) if fields.len() >= min_arity => {}
            Term::Tuple(fields) => {
                return Err(EtsSnapshotError::InvalidObject {
                    index,
                    detail: format!(
                        "tuple arity {} is less than keypos {}",
                        fields.len(),
                        header.keypos
                    ),
                });
            }
            _ => {
                return Err(EtsSnapshotError::InvalidObject {
                    index,
                    detail: "ETS object must be a tuple".to_string(),
                });
            }
        }
        encode_payload(&obj, &mut payload);
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&payload);
        }
        log.append_item(&payload)?;
        object_count += 1;
    }

    // Trailer (only when extended_info is non-empty). The md5 finalises the
    // header+objects digest; the trailer payload is appended unhashed.
    if !header.extended_info.is_empty() {
        let digest = hasher.map(|hasher| hasher.finalize().into());
        let trailer = trailer_term(header, object_count, digest);
        encode_payload(&trailer, &mut payload);
        log.append_item(&payload)?;
    }

    Ok(log.finish())
}

/// Encode one standalone ETF payload into reusable storage.
fn encode_payload(term: &Term, out: &mut Vec<u8>) {
    out.clear();
    out.push(131);
    encode_term(term, out);
}

/// Encode a snapshot and write it to `path` as a single whole-file
/// `std::fs::write`.
///
/// Thin I/O wrapper over [`encode_snapshot`]; the framing is identical. Any
/// pre-existing file at `path` is truncated and replaced, matching the
/// `{repair, truncate}` mode `ets:tab2file` opens its log with.
///
/// # Filesystem caveat
///
/// The write is a single truncating `std::fs::write`, not an atomic
/// publication: an I/O failure mid-write can leave a truncated file
/// whose 8-byte header already carries the terminal `?CLOSED` status.
/// Readers recover per OTP's opened/truncated-file semantics; callers
/// that need all-or-nothing publication stage the bytes themselves.
///
/// # Errors
///
/// Propagates validation errors from [`encode_snapshot`] and wraps any
/// filesystem write failure in [`EtsSnapshotError::Io`].
pub fn write_snapshot<P, I>(path: P, header: &EtsHeader, objects: I) -> Result<(), EtsSnapshotError>
where
    P: AsRef<Path>,
    I: IntoIterator<Item = Term>,
{
    let path = path.as_ref();
    let bytes = encode_snapshot(header, objects)?;
    std::fs::write(path, bytes).map_err(|source| EtsSnapshotError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Intern an atom from a `&str`. The names here are all valid ASCII ETS /
/// header atoms, so `from_utf8` cannot fail; an invariant violation panics
/// rather than silently mis-encoding the header.
fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("static header atom is valid UTF-8")
}

/// Build the smallest ETF integer term for a non-negative `u64`, matching
/// how OTP's `term_to_binary` would encode the same integer (small-int for
/// 0..=255, 32-bit int up to `i32::MAX`, big otherwise). The header / trailer
/// integers (`keypos`, `size`, `count`, versions) are small in practice; the
/// wider arms keep the encoding correct for large tables.
fn u64_term(n: u64) -> Term {
    if let Ok(b) = u8::try_from(n) {
        Term::SmallInteger(b)
    } else if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        // erly-etf encodes a BigInt for values beyond i32::MAX; build one
        // from the little-endian magnitude bytes OTP's SMALL_BIG_EXT uses.
        big_u64_term(n)
    }
}

/// Build a positive `BigInt` term from a `u64` magnitude (little-endian
/// bytes, trimmed), matching OTP's `SMALL_BIG_EXT` encoding for values
/// above `i32::MAX`.
fn big_u64_term(n: u64) -> Term {
    use erly_etf::{BigInt, Sign};
    let mut digits = n.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

fn kind_str(kind: EtsKind) -> &'static str {
    match kind {
        EtsKind::Set => "set",
        EtsKind::Bag => "bag",
        EtsKind::DuplicateBag => "duplicate_bag",
        EtsKind::OrderedSet => "ordered_set",
    }
}

fn protection_str(p: EtsProtection) -> &'static str {
    match p {
        EtsProtection::Public => "public",
        EtsProtection::Protected => "protected",
        EtsProtection::Private => "private",
    }
}

fn extended_info_str(e: EtsExtendedInfo) -> &'static str {
    match e {
        EtsExtendedInfo::ObjectCount => "object_count",
        EtsExtendedInfo::Md5Sum => "md5sum",
    }
}
