//! ETS snapshot writer: the byte-faithful inverse of [`crate::parse`].
//!
//! Given an [`EtsHeader`] and an iterator of object [`Term`]s, this
//! serialises the OTP `ets:tab2file/2,3` `.ets` snapshot: the header tuple,
//! the object items, and -- when `extended_info` is non-empty -- the
//! `['$end_of_table', [{count, N}, {md5, Digest}]]` trailer, all framed
//! through the [`erly_disk_log`] halt-log writer.
//!
//! # Item layout (matches OTP's write path)
//!
//! `ets:tab2file` writes, in order (`ets.erl:2900-2962`, OTP 29):
//!
//! 1. The header item: `list_to_tuple(ets:info(Tab) ++ [{major_version,..},
//!    {minor_version,..}, {extended_info,..}])` -- a tuple of `{Key, Value}`
//!    pairs.
//! 2. One item per stored object (the raw object tuples).
//! 3. When `extended_info /= []`, the trailer
//!    `['$end_of_table', [{count, N}] ++ [{md5, Digest}]]`, with `{count,N}`
//!    present iff `object_count` was requested and `{md5, Digest}` present
//!    iff `md5sum` was requested (`ets.erl:2944-2960`).
//!
//! Each item's on-disk payload is `term_to_binary(Item)` -- ETF with the
//! `131` version byte -- framed by `erly_disk_log` exactly as the read side
//! decodes it.
//!
//! # The md5 trailer
//!
//! `md5sum` covers `md5(term_to_binary(Header) ++ term_to_binary(Obj_1) ++
//! ... ++ term_to_binary(Obj_N))` -- the header plus every object's ETF
//! bytes, in file order; the trailer item itself is excluded
//! (`ets.erl:2911-2960`, the `md5terms/2` fold). This is the same byte range
//! [`crate::EtsSnapshot::verify_md5`] recomputes on read.
//!
//! # Header key order
//!
//! `ets:file2tab/1` reads the header with `lists:keyfind/3`
//! (`ets.erl:3140-3340`), so it is order-independent: any tuple carrying the
//! mandatory keys (`name`, `type`, `protection`, `named_table`, `keypos`,
//! `size`) reads back. This writer emits the canonical typed keys in OTP's
//! documented order followed by [`EtsHeader::extras`] verbatim, so a
//! snapshot parsed by [`crate::parse`] and re-written here preserves every
//! runtime key (`id`, `owner`, `node`, ...) that the parser captured.
//!
//! # Sans-io
//!
//! [`encode_snapshot`] is pure: header + objects in, bytes out.
//! [`write_snapshot`] is the thin `std::fs` whole-file wrapper, mirroring the
//! [`crate::parse`] (sans-io) / [`crate::open`] (`std::fs`) split.

use std::io;
use std::path::Path;

use erly_etf::{Term, encode_with_prefix};
use erly_symbols::Atom;
use md5::{Digest as _, Md5};

use crate::types::{EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection};

/// Build the header tuple term from an [`EtsHeader`].
///
/// Emits the canonical typed keys in OTP's `ets:info/1` documented order,
/// then `extras` verbatim. `major_version` / `minor_version` /
/// `extended_info` are always emitted (OTP appends them unconditionally in
/// `ets.erl:2903-2906`).
fn header_term(header: &EtsHeader) -> Term {
    let mut pairs: Vec<Term> = Vec::new();

    let pair = |k: &str, v: Term| -> Term { Term::Tuple(vec![Term::Atom(atom(k)), v]) };

    // Runtime / structural keys first, mirroring the start of an
    // `ets:info/1` proplist that DREAM produces for a freshly created table.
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
/// `{count, N}` is present iff `object_count` was requested; `{md5, Digest}`
/// iff `md5sum` was requested. The key order (count before md5) matches
/// OTP's `EndInfo` construction (`ets.erl:2944-2956`).
fn trailer_term(header: &EtsHeader, object_count: u64, md5: [u8; 16]) -> Term {
    let mut info: Vec<Term> = Vec::new();
    if header.extended_info.contains(&EtsExtendedInfo::ObjectCount) {
        info.push(Term::Tuple(vec![
            Term::Atom(atom("count")),
            u64_term(object_count),
        ]));
    }
    if header.extended_info.contains(&EtsExtendedInfo::Md5Sum) {
        info.push(Term::Tuple(vec![
            Term::Atom(atom("md5")),
            Term::Binary(md5.to_vec()),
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
/// `objects` yields the stored object terms in file order. The returned
/// bytes round-trip exactly through [`crate::parse`].
///
/// The trailer is emitted iff `header.extended_info` is non-empty, matching
/// OTP (`ets.erl:2957-2962`: an empty `EndInfo` writes no trailer). When
/// `object_count` is in `extended_info`, the count recorded is the actual
/// number of objects written; when `md5sum` is in `extended_info`, the
/// digest covers the header plus every object's ETF bytes.
pub fn encode_snapshot<I>(header: &EtsHeader, objects: I) -> Vec<u8>
where
    I: IntoIterator<Item = Term>,
{
    // Encode every item's payload once. The header feeds the md5; so does
    // each object. The trailer never does.
    let header_payload = encode_with_prefix(&header_term(header));

    let mut hasher = Md5::new();
    hasher.update(&header_payload);

    let mut payloads: Vec<Vec<u8>> = Vec::new();
    payloads.push(header_payload);

    let mut object_count: u64 = 0;
    for obj in objects {
        let payload = encode_with_prefix(&obj);
        hasher.update(&payload);
        payloads.push(payload);
        object_count += 1;
    }

    // Trailer (only when extended_info is non-empty). The md5 finalises the
    // header+objects digest; the trailer payload is appended unhashed.
    if !header.extended_info.is_empty() {
        let digest: [u8; 16] = hasher.finalize().into();
        let trailer = trailer_term(header, object_count, digest);
        payloads.push(encode_with_prefix(&trailer));
    }

    erly_disk_log::encode_halt_log(payloads)
}

/// Encode a snapshot and write it to `path` as a single whole-file
/// `std::fs::write`.
///
/// Thin I/O wrapper over [`encode_snapshot`]; the framing is identical. Any
/// pre-existing file at `path` is truncated and replaced, matching the
/// `{repair, truncate}` log `ets:tab2file` opens (`ets.erl:2894`).
pub fn write_snapshot<P, I>(path: P, header: &EtsHeader, objects: I) -> io::Result<()>
where
    P: AsRef<Path>,
    I: IntoIterator<Item = Term>,
{
    let bytes = encode_snapshot(header, objects);
    std::fs::write(path, bytes)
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
