//! Core ETS snapshot parser.
//!
//! Parsing flow:
//!   1. Feed bytes through `crate::disk_log::parse_segment` to validate the
//!      disk_log file header and obtain a `DiskLogSegment`.
//!   2. Walk the segment's entry iterator. The first entry is the ETS header
//!      tuple; subsequent entries are objects; the last entry (when
//!      `extended_info` is non-empty) is the `$end_of_table` trailer.
//!   3. Decode the header from the tuple-of-2-tuples shape
//!      `{ {k1, v1}, {k2, v2}, ... }` into typed fields. This shape comes
//!      from `list_to_tuple(ets:info(Tab))`: a proplist of pairs, not a
//!      flat alternating sequence.
//!   4. Classify each remaining entry as an object or the trailer based on
//!      its decoded shape.

use crate::disk_log::parse_segment;
use erly_etf::{Term, term_to_u64};
use erly_symbols::Atom;
use md5::{Digest as _, Md5};

use crate::ets::error::EtsSnapshotError;
use crate::ets::types::{
    EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, EtsSnapshot, EtsTrailer,
};

const DISK_LOG_HEADER_BYTES: usize = 8;
const MIN_FRAMED_TERM_BYTES: usize = 10;

/// Parse ETS snapshot bytes (sans-io entry point).
pub(crate) fn parse_bytes(bytes: &[u8]) -> Result<EtsSnapshot, EtsSnapshotError> {
    // Step 1: validate disk_log framing.
    let segment = parse_segment(bytes)?;

    // Step 2: walk entries.
    let mut iter = segment.entries().enumerate();

    // Step 3: first entry must be the header tuple.
    // Record its (payload_offset, payload_size) for MD5 coverage.
    let (header_term, header_range) = match iter.next() {
        None => {
            return Err(EtsSnapshotError::InvalidHeader {
                detail: "file is empty -- no header item".to_string(),
            });
        }
        Some((idx, Err(e))) => {
            // disk_log or ETF decode error on the header item.
            return Err(map_entry_error(e, idx));
        }
        Some((_, Ok(entry))) => {
            let range = (entry.payload_offset, entry.payload_size);
            (entry.term, range)
        }
    };

    let header = decode_header(header_term)?;

    // Reject unsupported major versions before consuming any objects.
    // Reference: ets.erl line 3164-3165.
    if header.major_version > 1 {
        return Err(EtsSnapshotError::UnsupportedVersion {
            major: header.major_version,
            minor: header.minor_version,
        });
    }

    // Step 4: collect objects and detect the trailer.
    // item_ranges collects (payload_offset, payload_size) for header +
    // each object, in file order. The trailer entry is excluded per the
    // OTP MD5 formula (ets.erl lines 2958-2963).
    let expects_trailer = !header.extended_info.is_empty();
    let object_capacity = declared_object_capacity(header.size, bytes.len());
    let mut objects: Vec<Term> = Vec::with_capacity(object_capacity);
    let mut trailer: Option<EtsTrailer> = None;
    let mut item_ranges: Vec<(u64, u32)> = Vec::with_capacity(object_capacity.saturating_add(1));
    item_ranges.push(header_range);

    // item_index tracks the item number across the whole file (header = 0).
    while let Some((raw_idx, result)) = iter.next() {
        let item_index = raw_idx; // raw_idx already skips 0 (the header)
        let entry = match result {
            Ok(e) => e,
            Err(e) => return Err(map_entry_error(e, item_index)),
        };

        // Detect trailer shape: a List whose first element is the atom
        // '$end_of_table'. This covers both the extended_info trailer and
        // the permissive "last entry is $end_of_table even without
        // extended_info" case.
        if is_end_of_table(&entry.term) {
            let trailer_end = entry.payload_offset as usize + entry.payload_size as usize;
            // Trailer is excluded from item_ranges (not part of MD5 input).
            let decoded = decode_trailer(entry.term)?;
            // Reject any further frames or unframed trailing bytes after the
            // terminal '$end_of_table' trailer.
            if let Some((next_idx, next_res)) = iter.next() {
                match next_res {
                    Ok(_) => {
                        return Err(EtsSnapshotError::InvalidTrailer {
                            detail: "unexpected entry after '$end_of_table' trailer".to_string(),
                        });
                    }
                    // A short unframed tail is reported below as trailing bytes.
                    Err(crate::disk_log::DiskLogError::EntryHeaderTruncated { .. }) => {}
                    Err(e) => return Err(map_entry_error(e, next_idx)),
                }
            }
            if trailer_end != bytes.len() {
                return Err(EtsSnapshotError::InvalidTrailer {
                    detail: format!(
                        "unexpected {} trailing byte(s) after '$end_of_table' trailer",
                        bytes.len() - trailer_end
                    ),
                });
            }
            trailer = Some(decoded);
            break;
        } else {
            item_ranges.push((entry.payload_offset, entry.payload_size));
            objects.push(entry.term);
        }
    }

    // Step 5: require a trailer when extended_info is non-empty, and verify
    // that the trailer carries every field promised by `extended_info`.
    if expects_trailer && trailer.is_none() {
        return Err(EtsSnapshotError::MissingTrailer {
            extended_info: header.extended_info.clone(),
        });
    }
    if let Some(ref tr) = trailer {
        for flag in &header.extended_info {
            match flag {
                EtsExtendedInfo::ObjectCount if tr.object_count.is_none() => {
                    return Err(EtsSnapshotError::InvalidTrailer {
                        detail: "header declared `object_count` in `extended_info` \
                                 but trailer omitted `{count, N}`"
                            .to_string(),
                    });
                }
                EtsExtendedInfo::Md5Sum if tr.md5.is_none() => {
                    return Err(EtsSnapshotError::InvalidTrailer {
                        detail: "header declared `md5sum` in `extended_info` \
                                 but trailer omitted `{md5, Digest}`"
                            .to_string(),
                    });
                }
                _ => {}
            }
        }
    }

    let computed_md5 = trailer
        .as_ref()
        .and_then(|value| value.md5)
        .map(|_| digest_item_ranges(bytes, &item_ranges));

    Ok(EtsSnapshot {
        path: None,
        header,
        objects,
        trailer,
        computed_md5,
    })
}

fn digest_item_ranges(bytes: &[u8], ranges: &[(u64, u32)]) -> [u8; 16] {
    let mut hasher = Md5::new();
    for &(offset, size) in ranges {
        let start = offset as usize;
        let end = start + size as usize;
        // Disk-log parsing validates each recorded payload range against the
        // same borrowed byte slice.
        hasher.update(&bytes[start..end]);
    }
    hasher.finalize().into()
}

fn declared_object_capacity(declared: u64, input_len: usize) -> usize {
    let declared = usize::try_from(declared).unwrap_or(usize::MAX);
    let physical_max = input_len.saturating_sub(DISK_LOG_HEADER_BYTES) / MIN_FRAMED_TERM_BYTES;
    declared.min(physical_max)
}

/// Map a `DiskLogError` from an entry iterator to an `EtsSnapshotError`.
///
/// `DiskLogError::Etf` errors become `EtsSnapshotError::Etf` so the
/// caller can see which item failed. All other disk_log errors become
/// `EtsSnapshotError::DiskLog`.
fn map_entry_error(e: crate::disk_log::DiskLogError, item_index: usize) -> EtsSnapshotError {
    match e {
        crate::disk_log::DiskLogError::Etf { source, .. } => {
            EtsSnapshotError::Etf { item_index, source }
        }
        other => EtsSnapshotError::DiskLog(other),
    }
}

/// Returns `true` if `term` is a `$end_of_table` trailer list.
///
/// The trailer shape is `['$end_of_table', InfoList]`, a 2-element
/// proper list whose head is the atom `$end_of_table`.
fn is_end_of_table(term: &Term) -> bool {
    match term {
        Term::List { elements, tail } => {
            if elements.is_empty() {
                return false;
            }
            // Must be a proper list (tail is Nil).
            if !matches!(tail.as_ref(), Term::Nil) {
                return false;
            }
            matches!(&elements[0], Term::Atom(a) if a.as_str() == "$end_of_table")
        }
        _ => false,
    }
}

/// Decode the `$end_of_table` trailer term into an [`EtsTrailer`].
///
/// Expected shape: `['$end_of_table', [{count, N}, {md5, <<16-byte>>}]]`,
/// a 2-element proper list whose second element is a proper list of
/// `{count, N}` and/or `{md5, Binary}` tuples.
fn decode_trailer(mut term: Term) -> Result<EtsTrailer, EtsSnapshotError> {
    let elements = match &mut term {
        Term::List { elements, .. } => std::mem::take(elements),
        _ => {
            return Err(EtsSnapshotError::InvalidTrailer {
                detail: "trailer is not a list".to_string(),
            });
        }
    };

    // OTP writes the trailer as the exact two-element list
    // `['$end_of_table', List]` (ets.erl write path); every read path
    // pattern-matches that exact shape. Anything else -- a one-element
    // list, or extra elements past the info list -- is malformed; fail
    // loud rather than silently discarding the tail.
    if elements.len() != 2 {
        return Err(EtsSnapshotError::InvalidTrailer {
            detail: format!(
                "trailer list has {} element(s); expected exactly 2",
                elements.len()
            ),
        });
    }

    // elements[0] is '$end_of_table' (already validated by is_end_of_table).
    // elements[1] is the info proplist.
    let info_term = elements.into_iter().nth(1).expect("len == 2");
    let info_pairs = proplist_terms(info_term)?;

    let mut object_count: Option<u64> = None;
    let mut md5: Option<[u8; 16]> = None;

    for (key, val) in info_pairs {
        match key.as_str() {
            "count" => {
                if object_count.is_some() {
                    return Err(EtsSnapshotError::InvalidTrailer {
                        detail: "duplicate trailer key `count`".to_string(),
                    });
                }
                let n = term_to_u64(&val).ok_or_else(|| EtsSnapshotError::InvalidTrailer {
                    detail: format!("trailer {{count, N}}: N is not an integer: {val:?}"),
                })?;
                object_count = Some(n);
            }
            "md5" => {
                if md5.is_some() {
                    return Err(EtsSnapshotError::InvalidTrailer {
                        detail: "duplicate trailer key `md5`".to_string(),
                    });
                }
                let bytes = match &val {
                    Term::Binary(b) => b,
                    other => {
                        return Err(EtsSnapshotError::InvalidTrailer {
                            detail: format!(
                                "trailer {{md5, Digest}}: Digest is not a binary: {other:?}"
                            ),
                        });
                    }
                };
                if bytes.len() != 16 {
                    return Err(EtsSnapshotError::InvalidTrailer {
                        detail: format!("trailer md5 binary is {} bytes; expected 16", bytes.len()),
                    });
                }
                let mut arr = [0u8; 16];
                arr.copy_from_slice(bytes);
                md5 = Some(arr);
            }
            _ => {
                // Unknown trailer key -- forward-compatible ignore.
            }
        }
    }

    Ok(EtsTrailer { object_count, md5 })
}

/// Collect the elements of a proper list as `Vec<Term>`. Returns an
/// `InvalidTrailer` error if the term is not a proper list.
fn proplist_terms(mut term: Term) -> Result<Vec<(Atom, Term)>, EtsSnapshotError> {
    let elems: Vec<Term> = match &mut term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(EtsSnapshotError::InvalidTrailer {
                    detail: "trailer info list is improper".to_string(),
                });
            }
            std::mem::take(elements)
        }
        other => {
            return Err(EtsSnapshotError::InvalidTrailer {
                detail: format!("trailer info is not a list: {other:?}"),
            });
        }
    };

    let mut pairs = Vec::with_capacity(elems.len());
    for mut elem in elems {
        match &mut elem {
            Term::Tuple(v) if v.len() == 2 => {
                let key = match &v[0] {
                    Term::Atom(a) => a.clone(),
                    other => {
                        return Err(EtsSnapshotError::InvalidTrailer {
                            detail: format!("trailer info tuple key is not an atom: {other:?}"),
                        });
                    }
                };
                let val = v.pop().expect("len == 2");
                pairs.push((key, val));
            }
            other => {
                return Err(EtsSnapshotError::InvalidTrailer {
                    detail: format!("trailer info list element is not a 2-tuple: {other:?}"),
                });
            }
        }
    }
    Ok(pairs)
}

/// Decode the header entry term into an [`EtsHeader`].
///
/// The header term is a tuple of 2-tuples `{{k1,v1}, {k2,v2}, ...}`
/// produced by `ets:tab2file` via `list_to_tuple(ets:info(Table) ++ ExtraKVs)`.
/// `ets:info/1` returns a proplist `[{k,v}, ...]`, so `list_to_tuple` of
/// that proplist yields a tuple of 2-tuples, not a flat alternating sequence.
fn decode_header(mut term: Term) -> Result<EtsHeader, EtsSnapshotError> {
    let elements = match &mut term {
        Term::Tuple(v) => std::mem::take(v),
        _ => {
            return Err(EtsSnapshotError::InvalidHeader {
                detail: "header item is not a tuple".to_string(),
            });
        }
    };

    // Walk each element as a 2-tuple {K, V}.
    let mut name: Option<Atom> = None;
    let mut kind: Option<EtsKind> = None;
    let mut protection: Option<EtsProtection> = None;
    let mut named_table: Option<bool> = None;
    let mut keypos: Option<u32> = None;
    let mut size: Option<u64> = None;
    let mut major_version: Option<u32> = None;
    let mut minor_version: Option<u32> = None;
    let mut extended_info: Option<Vec<EtsExtendedInfo>> = None;
    let mut extras: Vec<(Atom, Term)> = Vec::new();

    for mut elem in elements {
        // Each element must be a 2-tuple {K, V}.
        let (k_term, v_term) = match &mut elem {
            Term::Tuple(v) if v.len() == 2 => {
                let vt = v.pop().expect("len == 2");
                let kt = v.pop().expect("len == 1");
                (kt, vt)
            }
            other => {
                return Err(EtsSnapshotError::InvalidHeader {
                    detail: format!("header tuple element is not a 2-tuple: {other:?}"),
                });
            }
        };

        let key_atom = match &k_term {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(EtsSnapshotError::InvalidHeader {
                    detail: format!("header key is not an atom: {other:?}"),
                });
            }
        };

        match key_atom.as_str() {
            "name" => {
                reject_duplicate(&name, "name")?;
                name = Some(atom_from_term(v_term, "name")?);
            }
            "type" => {
                reject_duplicate(&kind, "type")?;
                kind = Some(decode_kind(v_term)?);
            }
            "protection" => {
                reject_duplicate(&protection, "protection")?;
                protection = Some(decode_protection(v_term)?);
            }
            "named_table" => {
                reject_duplicate(&named_table, "named_table")?;
                named_table = Some(bool_from_term(v_term, "named_table")?);
            }
            "keypos" => {
                reject_duplicate(&keypos, "keypos")?;
                keypos = Some(u32_from_term(v_term, "keypos")?);
            }
            "size" => {
                reject_duplicate(&size, "size")?;
                let n = term_to_u64(&v_term).ok_or_else(|| EtsSnapshotError::InvalidHeader {
                    detail: format!("header key `size` value is not an integer: {v_term:?}"),
                })?;
                size = Some(n);
            }
            "major_version" => {
                reject_duplicate(&major_version, "major_version")?;
                major_version = Some(u32_from_term(v_term, "major_version")?);
            }
            "minor_version" => {
                reject_duplicate(&minor_version, "minor_version")?;
                minor_version = Some(u32_from_term(v_term, "minor_version")?);
            }
            "extended_info" => {
                reject_duplicate(&extended_info, "extended_info")?;
                extended_info = Some(decode_extended_info(v_term)?);
            }
            _ => {
                extras.push((key_atom, v_term));
            }
        }
    }

    // Mandatory key checks (ets.erl verify_header_mandatory/1, lines 3318-3331).
    let name = name.ok_or(EtsSnapshotError::MissingHeaderKey { key: "name" })?;
    let kind = kind.ok_or(EtsSnapshotError::MissingHeaderKey { key: "type" })?;
    let protection = protection.ok_or(EtsSnapshotError::MissingHeaderKey { key: "protection" })?;
    let named_table =
        named_table.ok_or(EtsSnapshotError::MissingHeaderKey { key: "named_table" })?;
    let keypos = keypos.ok_or(EtsSnapshotError::MissingHeaderKey { key: "keypos" })?;
    let size = size.ok_or(EtsSnapshotError::MissingHeaderKey { key: "size" })?;

    // Optional canonical keys default to 0 / [] when absent.
    let major_version = major_version.unwrap_or(0);
    let minor_version = minor_version.unwrap_or(0);
    let extended_info = extended_info.unwrap_or_default();

    Ok(EtsHeader {
        name,
        kind,
        protection,
        named_table,
        keypos,
        size,
        major_version,
        minor_version,
        extended_info,
        extras,
    })
}

fn reject_duplicate<T>(slot: &Option<T>, key: &str) -> Result<(), EtsSnapshotError> {
    if slot.is_some() {
        return Err(EtsSnapshotError::InvalidHeader {
            detail: format!("duplicate header key `{key}`"),
        });
    }
    Ok(())
}

/// Extract an `Atom` from a `Term::Atom`, or return `InvalidHeader`.
fn atom_from_term(term: Term, key: &str) -> Result<Atom, EtsSnapshotError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(EtsSnapshotError::InvalidHeader {
            detail: format!("header key `{key}` value is not an atom: {other:?}"),
        }),
    }
}

/// Decode `type` atom to `EtsKind`.
fn decode_kind(term: Term) -> Result<EtsKind, EtsSnapshotError> {
    let a = atom_from_term(term, "type")?;
    match a.as_str() {
        "set" => Ok(EtsKind::Set),
        "bag" => Ok(EtsKind::Bag),
        "duplicate_bag" => Ok(EtsKind::DuplicateBag),
        "ordered_set" => Ok(EtsKind::OrderedSet),
        other => Err(EtsSnapshotError::InvalidHeader {
            detail: format!("unknown ETS type `{other}`"),
        }),
    }
}

/// Decode `protection` atom to `EtsProtection`.
fn decode_protection(term: Term) -> Result<EtsProtection, EtsSnapshotError> {
    let a = atom_from_term(term, "protection")?;
    match a.as_str() {
        "public" => Ok(EtsProtection::Public),
        "protected" => Ok(EtsProtection::Protected),
        "private" => Ok(EtsProtection::Private),
        other => Err(EtsSnapshotError::InvalidHeader {
            detail: format!("unknown ETS protection `{other}`"),
        }),
    }
}

/// Decode `named_table` atom (`true` / `false`) to `bool`.
fn bool_from_term(term: Term, key: &str) -> Result<bool, EtsSnapshotError> {
    let a = atom_from_term(term, key)?;
    match a.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(EtsSnapshotError::InvalidHeader {
            detail: format!("header key `{key}` expected `true` or `false`, got `{other}`"),
        }),
    }
}

/// Decode a small non-negative integer term to `u32`.
fn u32_from_term(term: Term, key: &str) -> Result<u32, EtsSnapshotError> {
    term_to_u64(&term)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| EtsSnapshotError::InvalidHeader {
            detail: format!("header key `{key}` value is not a u32-range integer: {term:?}"),
        })
}

/// Decode the `extended_info` list of atoms to `Vec<EtsExtendedInfo>`.
///
/// Unknown atoms are silently ignored for forward compatibility.
fn decode_extended_info(mut term: Term) -> Result<Vec<EtsExtendedInfo>, EtsSnapshotError> {
    let elements: Vec<Term> = match &mut term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(EtsSnapshotError::InvalidHeader {
                    detail: "header `extended_info` is an improper list".to_string(),
                });
            }
            std::mem::take(elements)
        }
        other => {
            return Err(EtsSnapshotError::InvalidHeader {
                detail: format!("header `extended_info` is not a list: {other:?}"),
            });
        }
    };

    let mut result = Vec::with_capacity(elements.len());
    for elem in elements {
        match &elem {
            Term::Atom(a) => match a.as_str() {
                "object_count" => result.push(EtsExtendedInfo::ObjectCount),
                "md5sum" => result.push(EtsExtendedInfo::Md5Sum),
                _ => {
                    // Unknown extended_info atom: forward-compatible ignore.
                }
            },
            other => {
                return Err(EtsSnapshotError::InvalidHeader {
                    detail: format!(
                        "header `extended_info` list element is not an atom: {other:?}"
                    ),
                });
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::declared_object_capacity;

    #[test]
    fn declared_capacity_uses_header_size_when_input_can_hold_it() {
        assert_eq!(declared_object_capacity(5, 1_000), 5);
    }

    #[test]
    fn declared_capacity_is_bounded_by_input_framing() {
        assert_eq!(declared_object_capacity(u64::MAX, 108), 10);
        assert_eq!(declared_object_capacity(1, 8), 0);
    }
}
