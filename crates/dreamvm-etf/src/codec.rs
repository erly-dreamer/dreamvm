//! The `term_to_binary` / `binary_to_term` external-format codec.
//!
//! These produce and consume the 131-version-prefixed external term format
//! used by OTP's `erlang:term_to_binary/1,2` and
//! `erlang:binary_to_term/1,2`. Encoding and decoding walk DREAM terms
//! directly; [`crate::conv`] remains available to callers that need an
//! `erly_etf::Term` tree.
//!
//! No `AtomTable` is threaded through: an `AtomIndex` carries its canonical
//! `erly_symbols::Atom`, so encoding reads the atom name straight from the
//! term and decoding rebuilds atoms from their canonical identity
//! (`AtomIndex::pack(a, 0, 0)`). Atom equality, ordering, and MFA dispatch
//! all key off the canonical `Atom`, so a decoded atom behaves identically to
//! a table-interned one. This is what lets the codec run inside the plain
//! `BifFn` shim (which has no atom table in scope).
//!
//! Option-aware validation uses a separate explicit-frame structural scanner.
//! It sizes exactly one term, enforces configured depth without Rust-stack
//! recursion, and can visit atoms in wire order. The scanner deliberately does
//! not share frames with the direct term decoder: structural validation and
//! term construction have different state and failure contracts.
//!
//! OTP source: `erts/emulator/beam/external.c` `term_to_binary_1` /
//! `binary_to_term_1`. The leading `131` byte is `VERSION_MAGIC`
//! (`erts/emulator/beam/external.h`).

use std::io::Read as _;

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{ExternalNodeLease, Term, VmIdentityDomain};
use erly_etf::MinorVersion;
use erly_symbols::Atom;

use crate::error::EtfError;

/// Limits applied during `binary_to_term` decoding.
///
/// The size limit covers the version-prefixed term the call actually decodes
/// and a compressed term's declared inflated size. Trailing bytes after that
/// term are outside the bound, matching `binary_to_term/1,2`, which stops at
/// the first complete term. Decoding has no default depth ceiling. A caller
/// may still select a finite depth limit; that option is a DREAM extension
/// because OTP's decoder has no equivalent user option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum nesting depth (tuples, lists, maps count as one level each).
    ///
    /// Defaults to [`DecodeLimits::UNLIMITED_DEPTH`]. Set a smaller value when
    /// the caller wants a protocol- or application-specific nesting bound.
    pub max_depth: u32,
    /// Maximum input or declared inflated size in bytes. Defaults to 32 MiB.
    pub max_size_bytes: usize,
}

impl DecodeLimits {
    /// Sentinel used when decoding has no caller-selected depth limit.
    ///
    /// The default 32 MiB size bound makes this sentinel unreachable as an
    /// actual ETF nesting depth while keeping the scanner's hot frame state a
    /// plain integer.
    pub const UNLIMITED_DEPTH: u32 = u32::MAX;
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_depth: Self::UNLIMITED_DEPTH,
            max_size_bytes: 32 * 1024 * 1024,
        }
    }
}

// ---------------------------------------------------------------------------
// Atom tag constants used by the safe prescan
//
// OTP source: erts/emulator/beam/external.h (tag values) and external.c
// `binary_to_term_2`: atom tags checked by the ERTS_DIST_EXT_BTT_SAFE guard.
// The four atom tags that can introduce new atoms into the table are:
//   ATOM_EXT (100), SMALL_ATOM_EXT (115), ATOM_UTF8_EXT (118),
//   SMALL_ATOM_UTF8_EXT (119).
// ---------------------------------------------------------------------------

const TAG_ATOM_EXT: u8 = 100;
const TAG_SMALL_ATOM_EXT: u8 = 115;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;

// Other tags we need to skip over their fixed or length-prefixed bodies
// so the prescan can navigate the byte stream correctly.
const TAG_COMPRESSED: u8 = 80;
/// `ATOM_INTERNAL_REF2`: a 16-bit index into an atom table, not a name. It
/// introduces no atom, so the prescan skips its body without visiting.
const TAG_ATOM_INTERNAL_REF2: u8 = 73;
/// `ATOM_INTERNAL_REF3`: the same with a 24-bit index.
const TAG_ATOM_INTERNAL_REF3: u8 = 75;
const TAG_ATOM_CACHE_REF: u8 = 82;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_FLOAT_EXT: u8 = 99;
const TAG_RECORD_EXT: u8 = 67;
const TAG_NEW_FLOAT_EXT: u8 = 70;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_LARGE_TUPLE_EXT: u8 = 105;
const TAG_NIL_EXT: u8 = 106;
const TAG_STRING_EXT: u8 = 107;
const TAG_LIST_EXT: u8 = 108;
const TAG_BINARY_EXT: u8 = 109;
const TAG_SMALL_BIG_EXT: u8 = 110;
const TAG_LARGE_BIG_EXT: u8 = 111;
const TAG_NEW_FUN_EXT: u8 = 112;
const TAG_EXPORT_EXT: u8 = 113;
const TAG_NEW_REFERENCE_EXT: u8 = 114;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_REFERENCE_EXT: u8 = 101;
const TAG_MAP_EXT: u8 = 116;
const TAG_BIT_BINARY_EXT: u8 = 77;
const TAG_PID_EXT: u8 = 103;
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_PORT_EXT: u8 = 102;
const TAG_NEW_PORT_EXT: u8 = 89;
const TAG_V4_PORT_EXT: u8 = 120;
const TAG_FUN_EXT: u8 = 117;
const TAG_LOCAL_EXT: u8 = 121;

// ---------------------------------------------------------------------------
// Wire bounds the structural scanner shares with OTP's `decoded_size`
//
// `decoded_size` rejects these before `dec_term` builds anything, so a payload
// that violates one has no atom-admission or export-staging side effect on a
// reference node. The direct term decoder enforces the same bounds again; the
// scanner needs them so DREAM's side-effect boundary lands where OTP's does.
//
// OTP source: `erts/emulator/beam/external.c` `decoded_size` (ATOM_EXT,
// ATOM_UTF8_EXT, LARGE_BIG_EXT, NEW_REFERENCE_EXT / NEWER_REFERENCE_EXT arms),
// `erts/emulator/beam/atom.h` (`MAX_ATOM_CHARACTERS`, `MAX_ATOM_SZ_LIMIT`) and
// `erts/emulator/beam/erl_term.h` (`BIG_ARITY_MAX`, `ERTS_MAX_REF_NUMBERS`).
// ---------------------------------------------------------------------------

/// Latin-1 atom byte cap (`MAX_ATOM_CHARACTERS`), one byte per character.
const MAX_ATOM_CHARACTERS: usize = 255;
/// UTF-8 atom byte cap (`MAX_ATOM_SZ_LIMIT`), four bytes per character.
const MAX_ATOM_SZ_LIMIT: usize = 4 * MAX_ATOM_CHARACTERS;
/// `LARGE_BIG_EXT` digit-byte cap (`BIG_ARITY_MAX * sizeof(ErtsDigit)` on
/// 64-bit BEAM). Mirrors `crate::decode`'s constant of the same name.
const LARGE_BIG_DIGIT_BYTE_CAP: usize = 65535 * 8;
/// Reference id-word cap (`ERTS_MAX_REF_NUMBERS`).
const MAX_REF_ID_WORDS: usize = 5;

// ---------------------------------------------------------------------------
// Safe atom prescan
// ---------------------------------------------------------------------------

/// Pre-scan the raw ETF payload (after the `131` version byte) for any atom
/// tag that would introduce a new atom.  If any atom name is not already
/// present in `atom_table`, return `EtfError::SafeAtomRejected`.
///
/// This is the DREAM implementation of OTP's `ERTS_DIST_EXT_BTT_SAFE` atom
/// check: OTP calls `erts_atom_get` (lookup-only) instead of `erts_atom_put`
/// (create-or-lookup) when the safe flag is set, and jumps to the error path
/// if the atom is not in the table.
///
/// OTP source: `erts/emulator/beam/external.c` `dec_term` ATOM_UTF8_EXT /
/// SMALL_ATOM_UTF8_EXT / ATOM_EXT / SMALL_ATOM_EXT arms:
/// `if (flags & ERTS_DIST_EXT_BTT_SAFE) { if (!erts_atom_get(...)) goto error; }`.
///
/// The scan is a single linear pass over the raw bytes using a stack-based
/// work queue to handle nested containers without recursion, so it is safe for
/// deeply-nested inputs.  Skipped terms follow the same width rules as the
/// `erly_etf` decoder.
///
/// # Errors
///
/// Returns [`EtfError::SafeAtomRejected`] for the first atom name encountered
/// that is not already in `atom_table`. Returns [`EtfError::Decode`] if
/// `payload` is structurally malformed (truncated, an unknown tag) before the
/// scan reaches that point.
pub fn prescan_atoms_safe(payload: &[u8], atom_table: &AtomTable) -> Result<(), EtfError> {
    prescan_atoms_safe_with_limits(payload, atom_table, DecodeLimits::default())
}

fn prescan_atoms_safe_with_limits(
    payload: &[u8],
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<(), EtfError> {
    // Lookup-only visitor: reject the payload the moment an atom name is not
    // already present in the node table (OTP `erts_atom_get`).
    walk_atoms(payload, limits, None, &mut |name: String| {
        if atom_table.by_name(&name).is_none() {
            Err(EtfError::SafeAtomRejected { name })
        } else {
            Ok(())
        }
    })
}

/// Intern every atom carried by a non-safe ETF payload into `atom_table`.
///
/// This is the node-table half of a NON-safe `binary_to_term` decode.  OTP's
/// `dec_atom` calls `erts_atom_put` for each decoded atom when the safe flag is
/// clear, so a novel atom decoded under `binary_to_term/1` (or
/// `binary_to_term(Bin, [])`) becomes a permanent member of the node atom
/// table -- and a later `binary_to_term(Bin, [safe])` of the same atom then
/// succeeds.  DREAM's decoder rebuilds atoms from their canonical
/// `erly_symbols::Atom` identity (the global table), but never populates the
/// per-node `AtomTable`; this walk closes that gap so the safe/non-safe
/// ordering matches C BEAM.
///
/// The byte-walk mirrors [`prescan_atoms_safe`] exactly (same tag coverage,
/// same nested-container navigation), but interns each decoded name instead of
/// checking membership.  A truncated or unscannable payload is surfaced as a
/// decode error; the caller (which is about to run the full decode anyway)
/// treats that as `badarg`, matching OTP rejecting the same bytes.
///
/// OTP source: `erts/emulator/beam/external.c` `dec_atom` `dec_atom_common`
/// arm -- `erts_atom_put(ep, len, char_enc, 0)` when `ERTS_DIST_EXT_BTT_SAFE`
/// is not set (`external.c` ~3055-3067).
///
/// # Errors
///
/// Returns [`EtfError::AtomTableCapExceeded`] when `atom_table` is full and
/// the walk reaches a name it has not interned before
/// (`AtomTableError::CapExceeded` / `ProcessCapacityExceeded`), and
/// [`EtfError::Decode`] both for an atom name over OTP's 255-character limit
/// (`AtomTableError::NameTooLong`, reported as `DecodeError::InvalidAtom`)
/// and for a structurally malformed payload (truncated, an unknown tag).
pub fn intern_atoms(payload: &[u8], atom_table: &AtomTable) -> Result<(), EtfError> {
    walk_atoms(
        payload,
        DecodeLimits::default(),
        None,
        &mut |name: String| {
            atom_table.intern(&name).map(|_| ()).map_err(|error| {
                use dreamvm_atom_table::AtomTableError;

                match error {
                    AtomTableError::CapExceeded { .. }
                    | AtomTableError::ProcessCapacityExceeded { .. } => {
                        EtfError::AtomTableCapExceeded
                    }
                    AtomTableError::NameTooLong { .. } => {
                        EtfError::Decode(erly_etf::DecodeError::InvalidAtom)
                    }
                }
            })
        },
    )
}

/// Shared structural byte-walk over a raw ETF payload that visits every atom
/// name introduced by the term.  `on_atom` is invoked once per decoded atom
/// (in tuples, lists, maps, references, pids/ports, and `NEW_FUN_EXT`
/// module/free-var positions); container navigation is identical across the
/// safe-prescan and node-intern callers so it lives here once.
///
/// A side-effect-free pass first validates the complete first term. A second
/// pass invokes the visitor in wire order, preserving the rule that deepest
/// truncation cannot expose a partial safe lookup or trusted interning walk.
/// Both passes use the same explicit-frame scanner and are linear in the term.
fn walk_atoms(
    payload: &[u8],
    limits: DecodeLimits,
    identity_domain: Option<&VmIdentityDomain>,
    on_atom: &mut dyn FnMut(String) -> Result<(), EtfError>,
) -> Result<(), EtfError> {
    // Preserve fail-closed ordering: a truncated later sibling is reported
    // before a safe lookup or trusted interning callback sees an earlier atom.
    scan_structure(
        payload,
        limits,
        CompressionPolicy::AllowRoot,
        None,
        identity_domain,
    )?;
    scan_structure(
        payload,
        limits,
        CompressionPolicy::AllowRoot,
        Some(on_atom),
        identity_domain,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Prescan helpers
// ---------------------------------------------------------------------------

fn read_u8(buf: &[u8], pos: usize) -> Result<u8, EtfError> {
    buf.get(pos)
        .copied()
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))
}

fn read_u16(buf: &[u8], pos: usize) -> Result<u16, EtfError> {
    buf.get(pos..pos + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))
}

fn read_u32(buf: &[u8], pos: usize) -> Result<u32, EtfError> {
    buf.get(pos..pos + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))
}

fn read_bytes(buf: &[u8], pos: usize, len: usize) -> Result<&[u8], EtfError> {
    // `len` comes from a 32-bit wire field, so `pos + len` can wrap on a 32-bit
    // `usize`. A wrapped end would slice a short prefix instead of failing.
    let end = pos
        .checked_add(len)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    buf.get(pos..end)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))
}

/// Decode a Latin-1 byte slice to a UTF-8 `String`.
///
/// OTP's Latin-1 atoms (`ATOM_EXT`, `SMALL_ATOM_EXT`) encode each code point
/// as a single byte in ISO 8859-1; code points 0x80-0xFF become two-byte
/// sequences in UTF-8. This mirrors `erly_symbols::Atom::from_latin1`.
fn latin1_to_utf8(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

#[derive(Clone, Copy)]
enum CompressionPolicy {
    AllowRoot,
    RejectAny,
}

enum ScanFrame {
    Terms { remaining: usize, depth: u32 },
    Skip(usize),
    FinishLocal { expected: u32, body_start: usize },
}

/// Validate and size one ETF term with an explicit frame stack.
///
/// The cursor advances exactly once over each wire byte. `Terms` frames retain
/// sibling position without pre-sizing later children, so atom callbacks run
/// in wire order and a deep/wide term remains linear rather than being sized
/// again at every ancestor.
fn scan_structure(
    payload: &[u8],
    limits: DecodeLimits,
    compression: CompressionPolicy,
    on_atom: Option<&mut dyn FnMut(String) -> Result<(), EtfError>>,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<usize, EtfError> {
    scan_structure_with_local_hashes(payload, limits, compression, on_atom, identity_domain, true)
}

fn scan_structure_with_local_hashes(
    payload: &[u8],
    limits: DecodeLimits,
    compression: CompressionPolicy,
    on_atom: Option<&mut dyn FnMut(String) -> Result<(), EtfError>>,
    identity_domain: Option<&VmIdentityDomain>,
    validate_local_hashes: bool,
) -> Result<usize, EtfError> {
    if payload.first() == Some(&TAG_COMPRESSED) {
        if matches!(compression, CompressionPolicy::RejectAny) {
            return Err(EtfError::UnsupportedTermShape {
                reason: "COMPRESSED_EXT is not accepted by enif_binary_to_term",
            });
        }
        let (inflated, end) = inflate_compressed_payload(payload, 1, limits)?;
        scan_uncompressed_structure(
            &inflated,
            limits,
            compression,
            on_atom,
            identity_domain,
            validate_local_hashes,
        )?;
        return Ok(end);
    }

    scan_uncompressed_structure(
        payload,
        limits,
        compression,
        on_atom,
        identity_domain,
        validate_local_hashes,
    )
}

fn scan_uncompressed_structure(
    payload: &[u8],
    limits: DecodeLimits,
    compression: CompressionPolicy,
    mut on_atom: Option<&mut dyn FnMut(String) -> Result<(), EtfError>>,
    identity_domain: Option<&VmIdentityDomain>,
    validate_local_hashes: bool,
) -> Result<usize, EtfError> {
    let mut pos = 0;
    let mut stack = vec![ScanFrame::Terms {
        remaining: 1,
        depth: 0,
    }];

    while let Some(frame) = stack.pop() {
        let (remaining, depth) = match frame {
            ScanFrame::Skip(bytes) => {
                pos = checked_advance(payload, pos, bytes)?;
                continue;
            }
            ScanFrame::FinishLocal {
                expected,
                body_start,
            } => {
                let domain = identity_domain.ok_or(EtfError::LocalExtRequiresVm)?;
                if validate_local_hashes {
                    let observed = crate::block_hash::block_hash(
                        &payload[body_start..pos],
                        domain.local_ext_seed(),
                    );
                    if observed != expected {
                        return Err(EtfError::LocalExtHashMismatch);
                    }
                }
                continue;
            }
            ScanFrame::Terms { remaining: 0, .. } => continue,
            ScanFrame::Terms { remaining, depth } => (remaining, depth),
        };
        if remaining > 1 {
            stack.push(ScanFrame::Terms {
                remaining: remaining - 1,
                depth,
            });
        }

        let tag = read_u8(payload, pos)?;
        pos += 1;
        match tag {
            TAG_NIL_EXT => {}
            TAG_ATOM_CACHE_REF | TAG_SMALL_INTEGER_EXT => {
                pos = checked_advance(payload, pos, 1)?;
            }
            TAG_ATOM_INTERNAL_REF2 => pos = checked_advance(payload, pos, 2)?,
            TAG_ATOM_INTERNAL_REF3 => pos = checked_advance(payload, pos, 3)?,
            TAG_INTEGER_EXT => pos = checked_advance(payload, pos, 4)?,
            TAG_FLOAT_EXT => pos = checked_advance(payload, pos, 31)?,
            TAG_NEW_FLOAT_EXT => pos = checked_advance(payload, pos, 8)?,
            TAG_BIT_BINARY_EXT => {
                let len = read_u32(payload, pos)? as usize;
                pos = checked_advance(payload, pos, checked_width(len, 5)?)?;
            }
            TAG_SMALL_BIG_EXT => {
                let len = read_u8(payload, pos)? as usize;
                pos = checked_advance(payload, pos, checked_width(len, 2)?)?;
            }
            TAG_LARGE_BIG_EXT => {
                let len = read_u32(payload, pos)? as usize;
                check_wire_bound("LARGE_BIG_EXT digit bytes", len, LARGE_BIG_DIGIT_BYTE_CAP)?;
                pos = checked_advance(payload, pos, checked_width(len, 5)?)?;
            }
            TAG_BINARY_EXT => {
                let len = read_u32(payload, pos)? as usize;
                pos = checked_advance(payload, pos, checked_width(len, 4)?)?;
            }
            TAG_STRING_EXT => {
                let len = read_u16(payload, pos)? as usize;
                pos = checked_advance(payload, pos, checked_width(len, 2)?)?;
            }
            TAG_ATOM_EXT | TAG_ATOM_UTF8_EXT => {
                let len = read_u16(payload, pos)? as usize;
                if tag == TAG_ATOM_EXT {
                    check_wire_bound("ATOM_EXT length", len, MAX_ATOM_CHARACTERS)?;
                } else {
                    check_wire_bound("ATOM_UTF8_EXT length", len, MAX_ATOM_SZ_LIMIT)?;
                }
                let bytes = read_bytes(payload, pos + 2, len)?;
                let name = if tag == TAG_ATOM_EXT {
                    latin1_to_utf8(bytes)
                } else {
                    String::from_utf8(bytes.to_vec())
                        .map_err(|_| EtfError::Decode(erly_etf::DecodeError::InvalidAtom))?
                };
                pos = checked_advance(payload, pos, checked_width(len, 2)?)?;
                if let Some(visitor) = on_atom.as_deref_mut() {
                    visitor(name)?;
                }
            }
            TAG_SMALL_ATOM_EXT | TAG_SMALL_ATOM_UTF8_EXT => {
                let len = read_u8(payload, pos)? as usize;
                let bytes = read_bytes(payload, pos + 1, len)?;
                let name = if tag == TAG_SMALL_ATOM_EXT {
                    latin1_to_utf8(bytes)
                } else {
                    String::from_utf8(bytes.to_vec())
                        .map_err(|_| EtfError::Decode(erly_etf::DecodeError::InvalidAtom))?
                };
                pos = checked_advance(payload, pos, checked_width(len, 1)?)?;
                if let Some(visitor) = on_atom.as_deref_mut() {
                    visitor(name)?;
                }
            }
            TAG_SMALL_TUPLE_EXT => {
                let arity = read_u8(payload, pos)? as usize;
                pos += 1;
                push_children(&mut stack, arity, depth, limits)?;
            }
            TAG_LARGE_TUPLE_EXT => {
                let arity = read_u32(payload, pos)? as usize;
                pos += 4;
                push_children(&mut stack, arity, depth, limits)?;
            }
            TAG_LIST_EXT => {
                let len = read_u32(payload, pos)? as usize;
                pos += 4;
                let child_count = len
                    .checked_add(1)
                    .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                push_children(&mut stack, child_count, depth, limits)?;
            }
            TAG_MAP_EXT => {
                let arity = read_u32(payload, pos)? as usize;
                pos += 4;
                let child_count = arity
                    .checked_mul(2)
                    .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                push_children(&mut stack, child_count, depth, limits)?;
            }
            TAG_RECORD_EXT => {
                let field_count = read_u32(payload, pos)? as usize;
                let typed_count = field_count
                    .checked_add(2)
                    .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                read_u8(payload, pos + 4)?;
                pos += 5;
                if field_count > 0 {
                    stack.push(ScanFrame::Terms {
                        remaining: field_count,
                        depth: checked_child_depth(depth, limits)?,
                    });
                }
                stack.push(ScanFrame::Terms {
                    remaining: typed_count,
                    depth,
                });
            }
            TAG_PID_EXT => push_typed_child_then_skip(&mut stack, depth, 9),
            TAG_NEW_PID_EXT => push_typed_child_then_skip(&mut stack, depth, 12),
            TAG_PORT_EXT => push_typed_child_then_skip(&mut stack, depth, 5),
            TAG_NEW_PORT_EXT => push_typed_child_then_skip(&mut stack, depth, 8),
            TAG_V4_PORT_EXT => push_typed_child_then_skip(&mut stack, depth, 12),
            TAG_REFERENCE_EXT => push_typed_child_then_skip(&mut stack, depth, 3),
            TAG_NEW_REFERENCE_EXT | TAG_NEWER_REFERENCE_EXT => {
                let id_len = read_u16(payload, pos)? as usize;
                check_wire_bound("reference id words", id_len, MAX_REF_ID_WORDS)?;
                pos += 2;
                let creation_bytes = if tag == TAG_NEW_REFERENCE_EXT { 1 } else { 4 };
                let suffix = id_len
                    .checked_mul(4)
                    .and_then(|ids| ids.checked_add(creation_bytes))
                    .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                push_typed_child_then_skip(&mut stack, depth, suffix);
            }
            TAG_EXPORT_EXT => {
                stack.push(ScanFrame::Terms {
                    remaining: 1,
                    depth: checked_child_depth(depth, limits)?,
                });
                stack.push(ScanFrame::Terms {
                    remaining: 2,
                    depth,
                });
            }
            TAG_NEW_FUN_EXT => {
                let num_free = read_u32(payload, pos + 25)? as usize;
                if num_free > 255 {
                    return Err(EtfError::WireLimitExceeded {
                        field: "NEW_FUN_EXT num_free",
                        value: num_free as u64,
                        max: 255,
                    });
                }
                pos += 29;
                stack.push(ScanFrame::Terms {
                    remaining: num_free + 3,
                    depth: checked_child_depth(depth, limits)?,
                });
                stack.push(ScanFrame::Terms {
                    remaining: 1,
                    depth,
                });
            }
            TAG_FUN_EXT => {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "FUN_EXT width not scannable in safe prescan",
                });
            }
            TAG_LOCAL_EXT => {
                let domain = identity_domain.ok_or(EtfError::LocalExtRequiresVm)?;
                if !domain.accepts_local_identity() {
                    return Err(EtfError::LocalExtRequiresVm);
                }
                let expected = read_u32(payload, pos)?;
                pos += 4;
                stack.push(ScanFrame::FinishLocal {
                    expected,
                    body_start: pos,
                });
                push_children(&mut stack, 1, depth, limits)?;
            }
            TAG_COMPRESSED => {
                let reason = match compression {
                    CompressionPolicy::RejectAny => {
                        "COMPRESSED_EXT is not accepted by enif_binary_to_term"
                    }
                    CompressionPolicy::AllowRoot => {
                        "nested COMPRESSED_EXT is not accepted by binary_to_term"
                    }
                };
                return Err(EtfError::UnsupportedTermShape { reason });
            }
            _other => return Err(EtfError::Decode(erly_etf::DecodeError::Truncated)),
        }
    }

    Ok(pos)
}

/// Add a length-prefixed body's `len` to its fixed header width.
///
/// `len` comes from a 32-bit wire field, so `header + len` can wrap a 32-bit
/// `usize` down to a small value that then passes [`checked_advance`]'s bounds
/// test. OTP's `decoded_size` guards the same shape with its `SKIP2` macro.
fn checked_width(len: usize, header: usize) -> Result<usize, EtfError> {
    len.checked_add(header)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))
}

/// Reject a wire count that exceeds the bound OTP's `decoded_size` applies.
fn check_wire_bound(field: &'static str, value: usize, max: usize) -> Result<(), EtfError> {
    if value > max {
        return Err(EtfError::WireLimitExceeded {
            field,
            value: value as u64,
            max: max as u64,
        });
    }
    Ok(())
}

fn checked_advance(payload: &[u8], pos: usize, bytes: usize) -> Result<usize, EtfError> {
    let end = pos
        .checked_add(bytes)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    if end > payload.len() {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    Ok(end)
}

fn checked_child_depth(depth: u32, limits: DecodeLimits) -> Result<u32, EtfError> {
    let child_depth = depth.saturating_add(1);
    if child_depth > limits.max_depth {
        return Err(EtfError::DepthLimitExceeded {
            depth: child_depth,
            max: limits.max_depth,
        });
    }
    Ok(child_depth)
}

fn push_children(
    stack: &mut Vec<ScanFrame>,
    count: usize,
    depth: u32,
    limits: DecodeLimits,
) -> Result<(), EtfError> {
    if count > 0 {
        stack.push(ScanFrame::Terms {
            remaining: count,
            depth: checked_child_depth(depth, limits)?,
        });
    }
    Ok(())
}

fn push_typed_child_then_skip(stack: &mut Vec<ScanFrame>, depth: u32, suffix: usize) {
    stack.push(ScanFrame::Skip(suffix));
    stack.push(ScanFrame::Terms {
        remaining: 1,
        depth,
    });
}

fn inflate_compressed_payload(
    payload: &[u8],
    rest: usize,
    limits: DecodeLimits,
) -> Result<(Vec<u8>, usize), EtfError> {
    let uncompressed_size = read_u32(payload, rest)? as usize;
    if uncompressed_size > limits.max_size_bytes {
        return Err(EtfError::SizeLimitExceeded {
            size: uncompressed_size,
            max: limits.max_size_bytes,
        });
    }

    let compressed_at = rest
        .checked_add(4)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    let compressed = payload
        .get(compressed_at..)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    let mut inflated = Vec::with_capacity(uncompressed_size);
    let mut decoder = flate2::read::ZlibDecoder::new(compressed);
    {
        let limit = (uncompressed_size as u64).saturating_add(1);
        let mut limited = (&mut decoder).take(limit);
        limited
            .read_to_end(&mut inflated)
            .map_err(|err| EtfError::Decode(erly_etf::DecodeError::Decompress(err.to_string())))?;
    }
    let consumed = decoder.total_in() as usize;
    if inflated.len() != uncompressed_size {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    Ok((inflated, compressed_at + consumed))
}

// ---------------------------------------------------------------------------
// Codec entry points
// ---------------------------------------------------------------------------

/// Serialise a DREAM term to the 131-prefixed external term format.
///
/// The building block for `erlang:term_to_binary/1,2`. Compression is not
/// applied here; `dreamvm-bif-erlang` applies the requested compression and
/// falls back to this uncompressed form when compression would not shrink it.
///
/// # Errors
///
/// Returns [`EtfError::UnsupportedTermShape`] for terms ETF cannot carry
/// (non-finite floats, resource records, internal sentinels) and
/// [`EtfError::WireLimitExceeded`] when a count or byte length does not fit
/// its wire field.
///
/// OTP source: `erts/emulator/beam/external.c` `erts_term_to_binary_int` ->
/// `enc_term`, prefixed with `VERSION_MAGIC` (131).
pub fn term_to_binary(term: &Term) -> Result<Vec<u8>, EtfError> {
    crate::encode::term_to_binary(term, MinorVersion::default())
}

/// Serialise a DREAM term to the 131-prefixed external term format under an
/// explicit ETF `minor_version`.
///
/// The building block for `erlang:term_to_binary/2`'s `{minor_version, V}`
/// option. `V2` is OTP's modern default (UTF-8 atoms, `NEW_FLOAT_EXT` floats)
/// and is identical to [`term_to_binary`]. `V1`/`V0` select the legacy
/// latin-1 `ATOM_EXT` (and, for `V0`, ASCII `FLOAT_EXT`) tags -- see
/// [`MinorVersion`].
///
/// OTP source: `external.c` `term_to_binary_2` maps `minor_version` to the
/// encode `dflags` (`DFLAG_UTF8_ATOMS` / `DFLAG_NEW_FLOATS`).
///
/// # Errors
///
/// Returns [`EtfError::UnsupportedTermShape`] for terms ETF cannot carry
/// (non-finite floats, resource records, internal sentinels) and
/// [`EtfError::WireLimitExceeded`] when a count or byte length does not fit
/// its wire field. Same error surface as [`term_to_binary`].
pub fn term_to_binary_opts(term: &Term, minor_version: MinorVersion) -> Result<Vec<u8>, EtfError> {
    crate::encode::term_to_binary(term, minor_version)
}

/// Return the uncompressed ETF byte size without publishing recoverable magic
/// payload state.
///
/// OTP's sizing pass does not call its magic-reference save hook; only an
/// operation that actually exposes the encoded identity does.
#[doc(hidden)]
pub fn external_size_opts(term: &Term, minor_version: MinorVersion) -> Result<usize, EtfError> {
    crate::encode::external_size(term, minor_version)
}

/// Encode one term in OTP's VM-local external format.
///
/// The wrapper is not portable: its block hash is seeded by `domain`, and
/// Internal pid, port, and reference node fields are compressed to
/// `NIL_EXT`. Internal identities owned by another VM are rejected rather
/// than silently rebound.
#[doc(hidden)]
pub fn term_to_binary_local_in_domain(
    term: &Term,
    minor_version: MinorVersion,
    domain: &VmIdentityDomain,
) -> Result<Vec<u8>, EtfError> {
    crate::encode::term_to_binary_local(term, minor_version, domain)
}

/// Return the uncompressed VM-local ETF byte size without publishing
/// recoverable magic payload state.
#[doc(hidden)]
pub fn external_size_local_in_domain(
    term: &Term,
    minor_version: MinorVersion,
    domain: &VmIdentityDomain,
) -> Result<usize, EtfError> {
    crate::encode::external_size_local(term, minor_version, domain)
}

/// Decode one 131-prefixed ETF term from `bytes`, allowing trailing bytes.
///
/// OTP's `binary_to_term/1,2` silently ignores any bytes that follow the
/// successfully-decoded term.  This matters for callers like `dets_v9`'s
/// `do_trav_bins`, which passes sub-binaries that may contain padding or
/// subsequent bucket data after the encoded object. This helper mirrors OTP by
/// discarding the remainder.
///
/// A missing or wrong version byte is still a hard error (no silent
/// correction), matching OTP's behaviour for structurally invalid input.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1` ->
/// `dec_term`; `dec_term` stops at the end of one term and returns the rest
/// to the caller, which simply ignores it.
fn decode_one_term_from_prefix(bytes: &[u8]) -> Result<Term, EtfError> {
    crate::decode::binary_to_term(bytes)
}

/// Decode one 131-prefixed ETF term and report how many input bytes it
/// consumed (the leading version byte plus the term body, but not any trailing
/// bytes).
///
/// This backs `binary_to_term/2`'s `used` option, which returns
/// `{Term, BytesUsed}`.  For a COMPRESSED_EXT payload the count is the
/// *compressed* outer length (version byte + COMPRESSED framing + deflate
/// stream), NOT the decompressed size -- matching OTP, which reports the bytes
/// physically read from the input binary. The direct decoder reports the outer
/// cursor position, so the result is exact for plain and compressed forms.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_int` -- with
/// `ERTS_DIST_EXT_BTT_USED`, returns `{Term, size}` where `size` is the byte
/// offset of the decode cursor relative to the start of the input binary.
fn decode_one_term_used_from_prefix(bytes: &[u8]) -> Result<(Term, usize), EtfError> {
    crate::decode::binary_to_term_used(bytes)
}

/// Decode 131-prefixed external-format bytes into a DREAM term.
///
/// Trailing bytes after the first complete term are silently ignored, matching
/// OTP's `binary_to_term/1` semantics.
///
/// # Errors
///
/// Returns [`EtfError::Decode`] when `bytes` is not a well-formed term: a
/// missing or wrong version prefix, a truncated body, an unknown tag, or a
/// duplicate map key. [`EtfError::SizeLimitExceeded`] reports a first term
/// wider than the 32 MiB default bound. [`EtfError::UnsupportedTermShape`]
/// reports a valid ETF shape with no DREAM analogue, and
/// [`EtfError::AtomTableCapExceeded`] an atom the node atom table had no room
/// for. Every one of these is `badarg` at the BIF tier, except the atom-table
/// cap, which is `system_limit`.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1` ->
/// `dec_term`; OTP ignores the remaining bytes after a successful decode.
pub fn binary_to_term(bytes: &[u8]) -> Result<Term, EtfError> {
    decode_one_term_from_prefix(bytes)
}

/// Decode source-erased ETF bytes under one VM's identity policy.
#[doc(hidden)]
pub fn binary_to_term_in_domain(
    bytes: &[u8],
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<Term, EtfError> {
    crate::decode::binary_to_term_in_domain(bytes, domain, peer_lease)
}

/// Decode 131-prefixed external-format bytes, returning the decoded term and
/// the number of input bytes consumed (`binary_to_term/2`'s `used` option).
///
/// For a compressed payload, the count is the number of compressed bytes read,
/// not the decompressed size. This is the non-safe form: atoms are decoded from
/// their canonical identity, as in [`binary_to_term`]. The BIF tier handles atom interning and
/// the `safe` prescan separately.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_2` with
/// `ERTS_DIST_EXT_BTT_USED`.
///
/// # Errors
///
/// Same error surface as [`binary_to_term`]: [`EtfError::Decode`] for a
/// malformed payload, [`EtfError::SizeLimitExceeded`] for a first term wider
/// than the 32 MiB default bound, [`EtfError::UnsupportedTermShape`] for a
/// valid ETF shape with no DREAM analogue, and
/// [`EtfError::AtomTableCapExceeded`] when decoding exhausts the global atom
/// admission table.
pub fn binary_to_term_used(bytes: &[u8]) -> Result<(Term, usize), EtfError> {
    decode_one_term_used_from_prefix(bytes)
}

/// Decode one ETF term with limits and safe-atom checking, returning the
/// number of input bytes consumed.
///
/// This is the option-aware counterpart to [`binary_to_term_used`]. It applies
/// the same validation as [`binary_to_term_with_opts`] before decoding, so a
/// caller cannot accidentally omit a limit when implementing a `used`-style
/// API.
///
/// # Errors
///
/// Same error surface as [`binary_to_term_with_opts`]: [`EtfError::Decode`]
/// for an empty or structurally malformed payload,
/// [`EtfError::SizeLimitExceeded`] when the first term exceeds
/// `limits.max_size_bytes`, [`EtfError::DepthLimitExceeded`] when it exceeds
/// `limits.max_depth`, [`EtfError::SafeAtomRejected`] when `safe` is `true`
/// and an atom in the term is not already in `atom_table`, and
/// [`EtfError::AtomTableCapExceeded`] when decoding exhausts the global atom
/// admission table.
pub fn binary_to_term_used_with_opts(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<(Term, usize), EtfError> {
    validate_decode_options(bytes, safe, atom_table, limits, None)?;
    decode_one_term_used_from_prefix(bytes)
}

/// Decode one ETF term with limits and safe-atom checking under one VM's
/// identity policy, returning the number of input bytes consumed.
#[doc(hidden)]
pub fn binary_to_term_used_with_opts_in_domain(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    validate_decode_options(bytes, safe, atom_table, limits, Some(domain))?;
    crate::decode::binary_to_term_used_prevalidated_in_domain(bytes, domain, peer_lease)
}

/// Decode a trusted term while admitting atoms and reporting each valid
/// `EXPORT_EXT` in wire order as the decoder reaches them.
///
/// The hook is intentionally incremental: OTP may create an export stub before
/// a later sibling makes the complete term invalid, and that earlier staging
/// side effect survives the failed decode. Returning `false` from `atom_hook`
/// stops traversal before later atoms or exports and reports
/// [`EtfError::AtomTableCapExceeded`]. Module and function atoms are admitted
/// before their export hook. This entry point deliberately has no `safe`
/// selector: mutating hooks are only valid for trusted decoding.
#[doc(hidden)]
pub fn binary_to_term_used_trusted_with_hooks(
    bytes: &[u8],
    atom_table: &AtomTable,
    limits: DecodeLimits,
    atom_hook: &mut dyn FnMut(&Atom) -> bool,
    hook: &mut dyn FnMut(Atom, Atom, u32),
) -> Result<(Term, usize), EtfError> {
    validate_decode_options(bytes, false, atom_table, limits, None)?;
    crate::decode::binary_to_term_used_trusted_with_hooks(bytes, atom_hook, hook)
}

/// Trusted ordered-hook decode under one VM's identity policy.
#[doc(hidden)]
pub fn binary_to_term_used_trusted_with_hooks_in_domain(
    bytes: &[u8],
    atom_table: &AtomTable,
    limits: DecodeLimits,
    atom_hook: &mut dyn FnMut(&Atom) -> bool,
    hook: &mut dyn FnMut(Atom, Atom, u32),
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    validate_decode_options(bytes, false, atom_table, limits, Some(domain))?;
    crate::decode::binary_to_term_used_prevalidated_trusted_with_hooks_in_domain(
        bytes, atom_hook, hook, domain, peer_lease,
    )
}

/// Run the trusted ordered-hook decoder after the caller has already validated
/// and sliced one complete structural prefix with
/// [`external_term_prefix_len_with_opts`].
///
/// Rustler compatibility seam. This split validation/decode entry exists for
/// `enif_binary_to_term`'s one-prefix side-effect order; ordinary DREAM code
/// should use [`binary_to_term_with_opts`] or
/// [`binary_to_term_used_with_opts`].
#[doc(hidden)]
pub fn binary_to_term_used_structurally_validated_trusted_with_hooks(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&Atom) -> bool,
    hook: &mut dyn FnMut(Atom, Atom, u32),
) -> Result<(Term, usize), EtfError> {
    crate::decode::binary_to_term_used_trusted_with_hooks(bytes, atom_hook, hook)
}

/// Structurally prevalidated Rustler decode under one VM's identity policy.
#[doc(hidden)]
pub fn binary_to_term_used_structurally_validated_trusted_with_hooks_in_domain(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&Atom) -> bool,
    hook: &mut dyn FnMut(Atom, Atom, u32),
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    crate::decode::binary_to_term_used_prevalidated_trusted_with_hooks_in_domain(
        bytes, atom_hook, hook, domain, peer_lease,
    )
}

/// Safe Rustler decode after the caller has validated and sliced one complete
/// structural prefix.
#[doc(hidden)]
pub fn binary_to_term_used_structurally_validated_safe_in_domain(
    bytes: &[u8],
    atom_table: &AtomTable,
    limits: DecodeLimits,
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    let payload = bytes
        .get(1..)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    let mut check = |name: String| {
        if atom_table.by_name(&name).is_none() {
            Err(EtfError::SafeAtomRejected { name })
        } else {
            Ok(())
        }
    };
    scan_structure_with_local_hashes(
        payload,
        limits,
        CompressionPolicy::RejectAny,
        Some(&mut check),
        Some(domain),
        false,
    )?;
    crate::decode::binary_to_term_used_prevalidated_in_domain(bytes, domain, peer_lease)
}

/// Return the exact byte length of the first version-prefixed ETF term while
/// applying DREAM's decode limits to that term alone.
///
/// Trailing bytes are deliberately outside the size bound. This is the sizing
/// contract used by `enif_binary_to_term`: ERTS validates and decodes one term,
/// reports its consumed prefix, and ignores the rest of the input binary. The
/// explicit-frame scanner does not recurse on the Rust stack or pre-size later
/// siblings.
///
/// Rustler compatibility seam. This scanner exists for
/// `enif_binary_to_term`'s exact consumed-prefix contract; ordinary DREAM code
/// should use [`binary_to_term_with_opts`] or
/// [`binary_to_term_used_with_opts`].
#[doc(hidden)]
pub fn external_term_prefix_len_with_opts(
    bytes: &[u8],
    limits: DecodeLimits,
) -> Result<usize, EtfError> {
    if bytes.first() != Some(&131) {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    let payload = bytes
        .get(1..)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    // NIF decoding rejects compressed tags before zlib work, including tags in
    // nested generic children. The scanner returns the exact first-term width
    // without considering trailing bytes.
    let payload_end = scan_structure(payload, limits, CompressionPolicy::RejectAny, None, None)?;
    checked_prefix_len(bytes, payload_end, limits)
}

/// VM-bound form of [`external_term_prefix_len_with_opts`] which validates
/// `LOCAL_EXT` wrappers against the exact domain.
#[doc(hidden)]
pub fn external_term_prefix_len_with_opts_in_domain(
    bytes: &[u8],
    limits: DecodeLimits,
    domain: &VmIdentityDomain,
) -> Result<usize, EtfError> {
    if bytes.first() != Some(&131) {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    let payload = bytes
        .get(1..)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    let payload_end = scan_structure(
        payload,
        limits,
        CompressionPolicy::RejectAny,
        None,
        Some(domain),
    )?;
    checked_prefix_len(bytes, payload_end, limits)
}

fn checked_prefix_len(
    bytes: &[u8],
    payload_end: usize,
    limits: DecodeLimits,
) -> Result<usize, EtfError> {
    let used = payload_end
        .checked_add(1)
        .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
    if used > bytes.len() {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    if used > limits.max_size_bytes {
        return Err(EtfError::SizeLimitExceeded {
            size: used,
            max: limits.max_size_bytes,
        });
    }
    Ok(used)
}

/// Decode 131-prefixed ETF bytes into a DREAM term, with optional limits and
/// safe-mode atom checking.
///
/// This is the extended form used by `erlang:binary_to_term/2`.
///
/// # Arguments
///
/// - `bytes`: the 131-prefixed ETF payload.
/// - `safe`: if `true`, reject the payload if it contains any atom not already
///   in `atom_table`. Mirrors OTP's `binary_to_term(Bin, [safe])` restriction
///   (`ERTS_DIST_EXT_BTT_SAFE` in `external.c`).
/// - `atom_table`: the node-level atom table for safe-mode pre-scan lookups.
///   Only consulted when `safe = true`.
/// - `limits`: caller-selected depth and size caps. Enforced before the full
///   decode; a first term whose byte width exceeds `limits.max_size_bytes` is
///   rejected without decode, while trailing bytes past that term are outside
///   the bound. [`DecodeLimits::default`] retains the 32 MiB size cap but
///   applies no depth cap.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_2`;
/// `ERTS_DIST_EXT_BTT_SAFE` guard; `dest_len > 32*1024*1024` compressed-size
/// guard.
///
/// # Errors
///
/// Returns [`EtfError::Decode`] for an empty or structurally malformed
/// payload, [`EtfError::SizeLimitExceeded`] when the first term exceeds
/// `limits.max_size_bytes`, [`EtfError::DepthLimitExceeded`] when it exceeds
/// `limits.max_depth`, [`EtfError::SafeAtomRejected`] when `safe` is `true`
/// and an atom in the term is not already in `atom_table`, and
/// [`EtfError::AtomTableCapExceeded`] when decoding exhausts the global atom
/// admission table.
pub fn binary_to_term_with_opts(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<Term, EtfError> {
    validate_decode_options(bytes, safe, atom_table, limits, None)?;
    decode_one_term_from_prefix(bytes)
}

fn validate_decode_options(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<(), EtfError> {
    // Minimum valid payload: 1 version byte + 1 tag byte.
    if bytes.is_empty() {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }

    // Structural pass: sizes exactly the first term, validates a compressed
    // term's declared inflated size against the same bound, and enforces a
    // finite caller-selected depth limit before construction. The direct
    // decoder itself is iterative and has no separate depth ceiling.
    let payload = if bytes.len() > 1 { &bytes[1..] } else { &[] };
    let payload_end = check_prefix_structure(payload, limits, identity_domain)?;

    // Size cap: bound the term this call decodes, not whatever else the caller
    // happens to be holding after it. `binary_to_term/1,2` stops at the first
    // complete term and ignores trailing bytes (`external.c` `binary_to_term_1`),
    // so counting those bytes would reject a small term that OTP decodes. The
    // bound itself is a DREAM policy: OTP caps only a COMPRESSED_EXT term's
    // declared `dest_len` (`external.c` `dest_len > 32*1024*1024`).
    checked_prefix_len(bytes, payload_end, limits)?;

    // Safe-mode atom prescan: must run BEFORE the full decode so that no new
    // atoms are interned. The direct decoder interns canonical symbols while
    // decoding, which cannot be undone afterward. The prescan catches all atom
    // tags and rejects if any name is absent from `atom_table`.
    //
    // OTP source: `external.c` `binary_to_term_2` atom tag handling with
    // `ERTS_DIST_EXT_BTT_SAFE` set.
    if safe {
        walk_atoms(payload, limits, identity_domain, &mut |name: String| {
            if atom_table.by_name(&name).is_none() {
                Err(EtfError::SafeAtomRejected { name })
            } else {
                Ok(())
            }
        })?;
    }

    Ok(())
}

/// Validate the first term's structure and return its end offset within
/// `payload` (the bytes after the version prefix).
fn check_prefix_structure(
    payload: &[u8],
    limits: DecodeLimits,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<usize, EtfError> {
    scan_structure(
        payload,
        limits,
        CompressionPolicy::AllowRoot,
        None,
        identity_domain,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{
        AtomIndex, ExternalNodeLease, FunClosure, FunKind, IdentityClassificationError,
        NodeIdentityReservation, NodeName, Pid as DreamPid, ReprView, Term,
    };
    use erly_symbols::Pid as ErlPid;

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    /// `binary_to_term/1,2` decodes the first term and ignores the rest of the
    /// input binary (`external.c` `binary_to_term_1`). The size bound therefore
    /// applies to that term, not to bytes the call never reads.
    #[test]
    fn size_bound_covers_the_decoded_term_and_not_its_trailing_bytes() {
        let table = AtomTable::new(0);
        let limits = DecodeLimits {
            max_size_bytes: 16,
            ..DecodeLimits::default()
        };

        let mut with_trailing = vec![131, TAG_SMALL_INTEGER_EXT, 7];
        with_trailing.extend(std::iter::repeat_n(0xAA, 64));
        assert_eq!(
            binary_to_term_with_opts(&with_trailing, false, &table, limits).unwrap(),
            Term::int(7)
        );

        // The term itself is still bounded: a 32-byte binary exceeds the cap.
        let mut oversized = vec![131, TAG_BINARY_EXT];
        oversized.extend_from_slice(&32u32.to_be_bytes());
        oversized.extend(std::iter::repeat_n(0u8, 32));
        assert!(matches!(
            binary_to_term_with_opts(&oversized, false, &table, limits),
            Err(EtfError::SizeLimitExceeded { max: 16, .. })
        ));
    }

    /// The structural scanner enforces the same wire bounds OTP's
    /// `decoded_size` rejects before `dec_term` runs, so a payload that
    /// violates one produces no atom-admission side effect.
    #[test]
    fn structural_scanner_applies_otp_decoded_size_wire_bounds() {
        let limits = DecodeLimits::default();
        let scan = |payload: &[u8]| check_prefix_structure(payload, limits, None);

        // ATOM_EXT length > MAX_ATOM_CHARACTERS (255).
        let mut long_latin1 = vec![TAG_ATOM_EXT];
        long_latin1.extend_from_slice(&256u16.to_be_bytes());
        long_latin1.extend(std::iter::repeat_n(b'a', 256));
        assert!(matches!(
            scan(&long_latin1),
            Err(EtfError::WireLimitExceeded {
                field: "ATOM_EXT length",
                value: 256,
                max: 255,
            })
        ));

        // ATOM_UTF8_EXT length > MAX_ATOM_SZ_LIMIT (4 * 255).
        let mut long_utf8 = vec![TAG_ATOM_UTF8_EXT];
        long_utf8.extend_from_slice(&1021u16.to_be_bytes());
        long_utf8.extend(std::iter::repeat_n(b'a', 1021));
        assert!(matches!(
            scan(&long_utf8),
            Err(EtfError::WireLimitExceeded {
                field: "ATOM_UTF8_EXT length",
                max: 1020,
                ..
            })
        ));

        // LARGE_BIG_EXT digit bytes > BIG_ARITY_MAX * sizeof(ErtsDigit).
        let mut wide_big = vec![TAG_LARGE_BIG_EXT];
        wide_big.extend_from_slice(&(LARGE_BIG_DIGIT_BYTE_CAP as u32 + 1).to_be_bytes());
        wide_big.push(0);
        assert!(matches!(
            scan(&wide_big),
            Err(EtfError::WireLimitExceeded {
                field: "LARGE_BIG_EXT digit bytes",
                ..
            })
        ));

        // NEWER_REFERENCE_EXT id words > ERTS_MAX_REF_NUMBERS (5).
        let mut wide_ref = vec![TAG_NEWER_REFERENCE_EXT];
        wide_ref.extend_from_slice(&6u16.to_be_bytes());
        assert!(matches!(
            scan(&wide_ref),
            Err(EtfError::WireLimitExceeded {
                field: "reference id words",
                value: 6,
                max: 5,
            })
        ));
    }

    /// A UTF-8 atom tag carrying invalid bytes is an invalid atom, not a
    /// truncated payload; the direct decoder reports the same error.
    #[test]
    fn structural_scanner_reports_invalid_utf8_atoms_as_invalid_atoms() {
        let limits = DecodeLimits::default();
        let payload = vec![TAG_SMALL_ATOM_UTF8_EXT, 2, 0xFF, 0xFE];
        assert!(matches!(
            check_prefix_structure(&payload, limits, None),
            Err(EtfError::Decode(erly_etf::DecodeError::InvalidAtom))
        ));
    }

    #[test]
    fn local_ext_round_trips_only_in_its_exact_vm_and_keeps_raw_codec_closed() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let term = Term::tuple(vec![
            Term::int(42),
            Term::pid(domain.mint_pid(7, 3).unwrap()),
            Term::port(domain.mint_port(11).unwrap()),
            Term::reference(domain.mint_ref([13, 0, 0]).unwrap()),
        ]);

        let bytes = term_to_binary_local_in_domain(&term, MinorVersion::V2, &domain).unwrap();
        assert_eq!(&bytes[..2], &[131, TAG_LOCAL_EXT]);
        assert_eq!(
            u32::from_be_bytes(bytes[2..6].try_into().unwrap()),
            crate::block_hash::block_hash(&bytes[6..], domain.local_ext_seed())
        );
        assert_eq!(
            binary_to_term_in_domain(&bytes, &domain, None).unwrap(),
            term
        );
        assert!(matches!(
            binary_to_term_in_domain(&bytes, &foreign, None),
            Err(EtfError::LocalExtHashMismatch)
        ));
        assert!(matches!(
            binary_to_term(&bytes),
            Err(EtfError::LocalExtRequiresVm)
        ));

        // Internal identities are compressed to NIL_EXT plus creation zero.
        assert!(
            bytes
                .windows(2)
                .any(|window| window == [TAG_NEW_PID_EXT, TAG_NIL_EXT])
        );
        assert!(
            bytes
                .windows(2)
                .any(|window| window == [TAG_V4_PORT_EXT, TAG_NIL_EXT])
        );
        assert!(
            bytes
                .windows(4)
                .any(|window| window == [TAG_NEWER_REFERENCE_EXT, 0, 3, TAG_NIL_EXT])
        );
    }

    #[test]
    fn local_ext_supports_nested_wrappers_trailing_bytes_and_outer_compression() {
        use std::io::Write as _;

        let domain = VmIdentityDomain::new();
        let leaf = Term::pid(domain.mint_pid(19, 2).unwrap());
        let local = term_to_binary_local_in_domain(&leaf, MinorVersion::V2, &domain).unwrap();

        let mut nested = vec![131, TAG_SMALL_TUPLE_EXT, 1];
        nested.extend_from_slice(&local[1..]);
        let expected = Term::tuple(vec![leaf.clone()]);
        assert_eq!(
            binary_to_term_in_domain(&nested, &domain, None).unwrap(),
            expected
        );

        nested.extend_from_slice(&[0xde, 0xad]);
        let (decoded, used) = binary_to_term_used_with_opts_in_domain(
            &nested,
            false,
            &AtomTable::default(),
            DecodeLimits::default(),
            &domain,
            None,
        )
        .unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(used, nested.len() - 2);

        let raw = &local[1..];
        let mut deflater =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        deflater.write_all(raw).unwrap();
        let compressed = deflater.finish().unwrap();
        let mut outer = vec![131, TAG_COMPRESSED];
        outer.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        outer.extend_from_slice(&compressed);
        assert_eq!(
            binary_to_term_in_domain(&outer, &domain, None).unwrap(),
            leaf
        );
    }

    #[test]
    fn local_ext_rejects_corruption_and_internal_identity_from_another_vm() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let term = Term::pid(domain.mint_pid(23, 1).unwrap());
        let mut bytes = term_to_binary_local_in_domain(&term, MinorVersion::V2, &domain).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(matches!(
            binary_to_term_in_domain(&bytes, &domain, None),
            Err(EtfError::LocalExtHashMismatch)
        ));
        assert!(matches!(
            term_to_binary_local_in_domain(&term, MinorVersion::V2, &foreign),
            Err(EtfError::ForeignVmLocalIdentity)
        ));
    }

    #[test]
    fn local_ext_tracks_one_vm_across_node_transitions_and_rejects_terminal_encode() {
        let domain = VmIdentityDomain::new();
        let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let term = Term::pid(domain.mint_pid(31, 4).unwrap());
        let before = term_to_binary_local_in_domain(&term, MinorVersion::V2, &domain).unwrap();
        assert_eq!(
            binary_to_term_in_domain(&before, &domain, None).unwrap(),
            term
        );

        for (node, creation) in [
            ("local-one@identity.test", 7),
            ("local-two@identity.test", 8),
        ] {
            let token = domain.begin_distribution_incarnation().unwrap();
            let mut reservation =
                NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), creation).unwrap();
            domain
                .activate_distribution(&token, &mut reservation)
                .unwrap();
            // NIL_EXT reconstructs through the owning domain, not through a
            // node-name snapshot captured when the bytes were produced.
            assert_eq!(
                binary_to_term_in_domain(&before, &domain, None).unwrap(),
                term
            );
            assert_eq!(
                term_to_binary_local_in_domain(&term, MinorVersion::V2, &domain).unwrap(),
                before
            );
            domain.finish_distribution_stop(token).unwrap();
        }

        drop(runtime_owner);
        assert!(matches!(
            term_to_binary_local_in_domain(&term, MinorVersion::V2, &domain),
            Err(EtfError::ForeignVmLocalIdentity)
        ));
    }

    #[test]
    fn raw_and_vm_bound_direct_decode_keep_distinct_identity_policies() {
        let domain = VmIdentityDomain::new();
        let source = Term::pid(DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("nonode@nohost"),
            17,
            2,
            0,
        )));
        let bytes = term_to_binary_opts(&source, MinorVersion::V2).unwrap();

        let raw = binary_to_term(&bytes).unwrap();
        let ReprView::Pid(raw_pid) = raw.view() else {
            panic!("decoded pid");
        };
        assert_eq!(raw_pid.local_parts(&domain), None);

        let bound = binary_to_term_in_domain(&bytes, &domain, None).unwrap();
        let ReprView::Pid(bound_pid) = bound.view() else {
            panic!("decoded pid");
        };
        assert_eq!(bound_pid.local_parts(&domain), Some((17, 2)));
    }

    #[test]
    fn direct_identity_policy_covers_exact_stale_foreign_nested_fun_bounds_and_compression() {
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(
            NodeName::parse("direct-current@identity.test").unwrap(),
            11,
        )
        .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let current = erly_symbols::Atom::known("direct-current@identity.test");
        let foreign = erly_symbols::Atom::known("direct-foreign@identity.test");
        let exact = ErlPid::new(current.clone(), 41, 2, 11);
        let stale = ErlPid::new(current.clone(), 42, 3, 10);
        let remote = ErlPid::new(foreign.clone(), 43, 4, 7);
        let peer_lease = ExternalNodeLease::acquire_atom(foreign, 7);
        let module = AtomIndex::pack(erly_symbols::Atom::known("identity_fun"), 0, 0);
        let fun = FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: 0,
            env: vec![Term::pid(DreamPid::external(exact.clone()))],
            index: 2,
            old_index: 2,
            old_uniq: 3,
            new_uniq: Some(Box::new([9; 16])),
            kind: FunKind::Local,
            creator: Some(DreamPid::external(exact.clone())),
        };
        let source = Term::tuple(vec![
            Term::pid(DreamPid::external(exact)),
            Term::pid(DreamPid::external(stale.clone())),
            Term::pid(DreamPid::external(remote.clone())),
            Term::fun(fun),
        ]);
        let bytes = term_to_binary_opts(&source, MinorVersion::V2).unwrap();

        let raw = binary_to_term(&bytes).unwrap();
        let ReprView::Tuple(raw_fields) = raw.view() else {
            panic!("raw tuple");
        };
        assert!(raw_fields.iter().take(3).all(
            |term| matches!(term.view(), ReprView::Pid(pid) if pid.local_parts(&domain).is_none())
        ));

        let assert_bound = |bound: &Term| {
            let ReprView::Tuple(fields) = bound.view() else {
                panic!("bound tuple");
            };
            assert!(matches!(
                fields[0].view(),
                ReprView::Pid(pid) if pid.local_parts(&domain) == Some((41, 2))
            ));
            assert!(matches!(
                fields[1].view(),
                ReprView::Pid(pid)
                    if pid.local_parts(&domain).is_none() && pid.to_erly() == stale
            ));
            assert!(matches!(
                fields[2].view(),
                ReprView::Pid(pid)
                    if pid.local_parts(&domain).is_none()
                        && pid.to_erly() == remote
                        && pid.retains_external_lease(&peer_lease)
            ));
            let ReprView::Fun(fun) = fields[3].view() else {
                panic!("fun");
            };
            assert_eq!(
                fun.creator
                    .as_ref()
                    .and_then(|pid| pid.local_parts(&domain)),
                Some((0, 0))
            );
            assert!(matches!(
                fun.env[0].view(),
                ReprView::Pid(pid) if pid.local_parts(&domain) == Some((41, 2))
            ));
        };
        let bound = binary_to_term_in_domain(&bytes, &domain, Some(&peer_lease)).unwrap();
        assert_bound(&bound);

        let compressed = compressed_binary(&source);
        let compressed_bound =
            binary_to_term_in_domain(&compressed, &domain, Some(&peer_lease)).unwrap();
        assert_bound(&compressed_bound);

        let oversized = Term::pid(DreamPid::external(ErlPid::new(current, 1 << 28, 0, 11)));
        let oversized_bytes = term_to_binary_opts(&oversized, MinorVersion::V2).unwrap();
        assert!(matches!(
            binary_to_term_in_domain(&oversized_bytes, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::PidNumberOutOfRange
            ))
        ));
        assert!(matches!(
            binary_to_term(&oversized_bytes).unwrap().view(),
            ReprView::Pid(pid) if pid.local_parts(&domain).is_none()
        ));
    }

    #[test]
    fn direct_port_and_reference_policy_matrix_covers_shapes_and_bounds() {
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;

        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(
            NodeName::parse("direct-kinds@identity.test").unwrap(),
            15,
        )
        .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        let current = erly_symbols::Atom::known("direct-kinds@identity.test");
        let foreign = erly_symbols::Atom::known("direct-kinds-foreign@identity.test");
        let ordinary = [71, 0, 0];
        let magic = [72, MAGIC_MARKER, 0];
        let pid_ref = [73, PID_MARKER, 0, 0x43, 0];
        let source = Term::tuple(vec![
            Term::port(dreamvm_term::Port::external(erly_symbols::Port::new(
                current.clone(),
                81,
                15,
            ))),
            Term::port(dreamvm_term::Port::external(erly_symbols::Port::new(
                current.clone(),
                82,
                14,
            ))),
            Term::port(dreamvm_term::Port::external(erly_symbols::Port::new(
                foreign.clone(),
                83,
                7,
            ))),
            Term::reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(current.clone(), 15, &ordinary).unwrap(),
            )),
            Term::reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(current.clone(), 15, &magic).unwrap(),
            )),
            Term::reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(current.clone(), 15, &pid_ref).unwrap(),
            )),
            Term::reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(current.clone(), 14, &ordinary).unwrap(),
            )),
            Term::reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(foreign, 7, &ordinary).unwrap(),
            )),
        ]);
        let bytes = term_to_binary_opts(&source, MinorVersion::V2).unwrap();
        let bound = binary_to_term_in_domain(&bytes, &domain, None).unwrap();
        let ReprView::Tuple(fields) = bound.view() else {
            panic!("tuple");
        };
        assert!(matches!(
            fields[0].view(),
            ReprView::Port(port) if port.local_parts(&domain) == Some(81)
        ));
        assert!(matches!(
            fields[1].view(),
            ReprView::Port(port) if port.local_parts(&domain).is_none()
        ));
        assert!(matches!(
            fields[2].view(),
            ReprView::Port(port) if port.local_parts(&domain).is_none()
        ));
        for (index, expected) in [(3, &ordinary[..]), (4, &magic[..]), (5, &pid_ref[..])] {
            assert!(matches!(
                fields[index].view(),
                ReprView::Ref(reference)
                    if reference.local_parts(&domain) == Some(expected)
            ));
        }
        assert!(matches!(
            fields[6].view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));
        assert!(matches!(
            fields[7].view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));

        let raw = binary_to_term(&bytes).unwrap();
        let ReprView::Tuple(raw_fields) = raw.view() else {
            panic!("raw tuple");
        };
        assert!(raw_fields.iter().all(|term| match term.view() {
            ReprView::Port(port) => port.local_parts(&domain).is_none(),
            ReprView::Ref(reference) => reference.local_parts(&domain).is_none(),
            _ => false,
        }));

        let oversized_port = Term::port(dreamvm_term::Port::external(erly_symbols::Port::new(
            current.clone(),
            1 << 60,
            15,
        )));
        let oversized_port_bytes = term_to_binary_opts(&oversized_port, MinorVersion::V2).unwrap();
        assert!(matches!(
            binary_to_term_in_domain(&oversized_port_bytes, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::PortNumberOutOfRange
            ))
        ));
        assert!(binary_to_term(&oversized_port_bytes).is_ok());

        let oversized_ref = Term::reference(dreamvm_term::Ref::external(
            erly_symbols::Ref::new(current.clone(), 15, &[1 << 18]).unwrap(),
        ));
        let oversized_ref_bytes = term_to_binary_opts(&oversized_ref, MinorVersion::V2).unwrap();
        assert!(matches!(
            binary_to_term_in_domain(&oversized_ref_bytes, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::ReferenceNumberOutOfRange
            ))
        ));
        assert!(binary_to_term(&oversized_ref_bytes).is_ok());

        let stale_oversized = Term::reference(dreamvm_term::Ref::external(
            erly_symbols::Ref::new(current, 14, &[1 << 18]).unwrap(),
        ));
        let stale_bytes = term_to_binary_opts(&stale_oversized, MinorVersion::V2).unwrap();
        assert!(matches!(
            binary_to_term_in_domain(&stale_bytes, &domain, None)
                .unwrap()
                .view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));
    }

    #[test]
    fn direct_decoder_enforces_legacy_reference_word_bound_by_tag() {
        let node = small_atom_bytes(b"legacy@identity.test");
        let wide = 1_u32 << 18;

        let mut old = vec![131, TAG_REFERENCE_EXT];
        old.extend_from_slice(&node);
        old.extend_from_slice(&wide.to_be_bytes());
        old.push(0);
        assert!(matches!(
            binary_to_term(&old),
            Err(EtfError::LegacyReferenceNumberOutOfRange)
        ));

        let mut new = vec![131, TAG_NEW_REFERENCE_EXT];
        new.extend_from_slice(&1_u16.to_be_bytes());
        new.extend_from_slice(&node);
        new.push(0);
        new.extend_from_slice(&wide.to_be_bytes());
        assert!(matches!(
            binary_to_term(&new),
            Err(EtfError::LegacyReferenceNumberOutOfRange)
        ));

        let mut newer = vec![131, TAG_NEWER_REFERENCE_EXT];
        newer.extend_from_slice(&1_u16.to_be_bytes());
        newer.extend_from_slice(&node);
        newer.extend_from_slice(&0_u32.to_be_bytes());
        newer.extend_from_slice(&wide.to_be_bytes());
        assert!(matches!(
            binary_to_term(&newer).unwrap().view(),
            ReprView::Ref(_)
        ));
    }

    fn small_atom_bytes(name: &[u8]) -> Vec<u8> {
        let mut bytes = vec![TAG_SMALL_ATOM_UTF8_EXT, name.len() as u8];
        bytes.extend_from_slice(name);
        bytes
    }

    fn unary_tuple_payload(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(depth * 2 + leaf.len());
        for _ in 0..depth {
            payload.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, 1]);
        }
        payload.extend_from_slice(leaf);
        payload
    }

    #[test]
    fn structural_scanner_handles_100k_depth_and_exact_prefix() {
        const DEPTH: usize = 100_000;
        let payload = unary_tuple_payload(DEPTH, &[TAG_NIL_EXT]);
        let mut bytes = Vec::with_capacity(payload.len() + 2);
        bytes.push(131);
        bytes.extend_from_slice(&payload);
        bytes.push(0xff);
        let limits = DecodeLimits {
            max_depth: DEPTH as u32,
            max_size_bytes: bytes.len(),
        };

        assert_eq!(
            external_term_prefix_len_with_opts(&bytes, limits).unwrap(),
            1 + payload.len(),
            "prefix sizing must ignore trailing bytes after a 100k-deep term"
        );
        assert_eq!(
            scan_structure(&payload, limits, CompressionPolicy::AllowRoot, None, None).unwrap(),
            payload.len()
        );

        let truncated = &payload[..payload.len() - 1];
        assert!(matches!(
            scan_structure(truncated, limits, CompressionPolicy::AllowRoot, None, None),
            Err(EtfError::Decode(erly_etf::DecodeError::Truncated))
        ));
    }

    #[test]
    fn structural_depth_limit_accepts_n_and_rejects_n_plus_one() {
        const LIMIT: u32 = 64;
        let limits = DecodeLimits {
            max_depth: LIMIT,
            ..DecodeLimits::default()
        };
        let at_limit = unary_tuple_payload(LIMIT as usize, &[TAG_NIL_EXT]);
        let over_limit = unary_tuple_payload(LIMIT as usize + 1, &[TAG_NIL_EXT]);

        assert!(check_prefix_structure(&at_limit, limits, None).is_ok());
        assert!(matches!(
            check_prefix_structure(&over_limit, limits, None),
            Err(EtfError::DepthLimitExceeded {
                depth,
                max: LIMIT,
            }) if depth == LIMIT + 1
        ));
    }

    #[test]
    fn structural_scanner_keeps_deep_wide_sibling_navigation_linear() {
        const DEPTH: usize = 25_000;
        // {{...{nil, 0}, 0}..., 0}: every ancestor has a later sibling. The
        // former pre-sizing walk rescanned the nested first child at each
        // level, while the frame scanner consumes this byte stream once.
        let mut payload = Vec::with_capacity(DEPTH * 4 + 1);
        for _ in 0..DEPTH {
            payload.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, 2]);
        }
        payload.push(TAG_NIL_EXT);
        for _ in 0..DEPTH {
            payload.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 0]);
        }
        let limits = DecodeLimits {
            max_depth: DEPTH as u32,
            max_size_bytes: payload.len() + 1,
        };

        assert_eq!(
            scan_structure(&payload, limits, CompressionPolicy::AllowRoot, None, None).unwrap(),
            payload.len()
        );
    }

    #[test]
    fn scanner_visits_record_identity_and_zero_list_tail_atoms_in_wire_order() {
        let mut payload = vec![TAG_SMALL_TUPLE_EXT, 3, TAG_RECORD_EXT];
        payload.extend_from_slice(&1_u32.to_be_bytes());
        payload.push(0);
        for name in [
            b"record_mod".as_slice(),
            b"record".as_slice(),
            b"field".as_slice(),
        ] {
            payload.extend_from_slice(&small_atom_bytes(name));
        }
        payload.extend_from_slice(&small_atom_bytes(b"value"));
        payload.push(TAG_PID_EXT);
        payload.extend_from_slice(&small_atom_bytes(b"node@host"));
        payload.extend_from_slice(&[0; 9]);
        payload.push(TAG_LIST_EXT);
        payload.extend_from_slice(&0_u32.to_be_bytes());
        payload.extend_from_slice(&small_atom_bytes(b"tail"));

        let mut visited = Vec::new();
        scan_structure(
            &payload,
            DecodeLimits::default(),
            CompressionPolicy::AllowRoot,
            Some(&mut |name| {
                visited.push(name);
                Ok(())
            }),
            None,
        )
        .unwrap();

        assert_eq!(
            visited,
            [
                "record_mod",
                "record",
                "field",
                "value",
                "node@host",
                "tail"
            ]
        );
    }

    #[test]
    fn option_scanner_accepts_only_top_level_compressed_ext_like_otp() {
        let at = make_atom_table();
        let compressed = compressed_binary(&Term::from(1_i64));
        assert!(
            binary_to_term_with_opts(&compressed, false, &at, DecodeLimits::default()).is_ok(),
            "OTP binary2term_prepare accepts top-level COMPRESSED_EXT"
        );

        let mut nested = vec![131, TAG_SMALL_TUPLE_EXT, 1];
        nested.extend_from_slice(&compressed[1..]);
        assert!(matches!(
            binary_to_term_with_opts(&nested, false, &at, DecodeLimits::default()),
            Err(EtfError::UnsupportedTermShape { reason })
                if reason.contains("nested COMPRESSED_EXT")
        ));
    }

    #[test]
    fn trusted_hooks_stop_atom_admission_at_a_later_semantic_failure() {
        let mut bytes = vec![131, TAG_SMALL_TUPLE_EXT, 3];
        bytes.extend_from_slice(&small_atom_bytes(b"first"));
        bytes.push(TAG_EXPORT_EXT);
        bytes.extend_from_slice(&small_atom_bytes(b"module"));
        bytes.extend_from_slice(&small_atom_bytes(b"function"));
        // Structurally valid atom where EXPORT_EXT requires an integer arity.
        bytes.extend_from_slice(&small_atom_bytes(b"bad_arity"));
        bytes.extend_from_slice(&small_atom_bytes(b"unreached"));

        let admitted = std::cell::RefCell::new(Vec::new());
        let exports = std::cell::RefCell::new(Vec::new());
        let mut admit = |atom: &Atom| {
            admitted.borrow_mut().push(atom.as_str().to_owned());
            true
        };
        let mut export = |module: Atom, function: Atom, arity: u32| {
            exports.borrow_mut().push((
                module.as_str().to_owned(),
                function.as_str().to_owned(),
                arity,
            ));
        };

        assert!(
            binary_to_term_used_trusted_with_hooks(
                &bytes,
                &AtomTable::default(),
                DecodeLimits::default(),
                &mut admit,
                &mut export,
            )
            .is_err()
        );
        assert_eq!(
            admitted.into_inner(),
            ["first", "module", "function", "bad_arity"],
            "the arity child is fully decoded, but the later sibling is unreached"
        );
        assert!(exports.into_inner().is_empty());
    }

    #[test]
    fn trusted_atom_capacity_short_circuits_before_export_staging() {
        let mut bytes = vec![131, TAG_EXPORT_EXT];
        bytes.extend_from_slice(&small_atom_bytes(b"module"));
        bytes.extend_from_slice(&small_atom_bytes(b"function"));
        bytes.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 0]);

        let attempts = std::cell::RefCell::new(Vec::new());
        let mut admitted_count = 0;
        let mut admit = |atom: &Atom| {
            attempts.borrow_mut().push(atom.as_str().to_owned());
            if admitted_count == 1 {
                false
            } else {
                admitted_count += 1;
                true
            }
        };
        let mut export_count = 0;
        let mut export = |_: Atom, _: Atom, _: u32| export_count += 1;

        let error = binary_to_term_used_trusted_with_hooks(
            &bytes,
            &AtomTable::default(),
            DecodeLimits::default(),
            &mut admit,
            &mut export,
        )
        .unwrap_err();
        assert!(matches!(error, EtfError::AtomTableCapExceeded));
        assert_eq!(attempts.into_inner(), ["module", "function"]);
        assert_eq!(export_count, 0, "M/F admission precedes stub staging");
    }

    #[test]
    fn trusted_depth_limit_rejects_nested_export_arity_before_hooks() {
        let mut bytes = vec![131, TAG_EXPORT_EXT];
        bytes.extend_from_slice(&small_atom_bytes(b"outer_module"));
        bytes.extend_from_slice(&small_atom_bytes(b"outer_function"));
        bytes.push(TAG_EXPORT_EXT);
        bytes.extend_from_slice(&small_atom_bytes(b"inner_module"));
        bytes.extend_from_slice(&small_atom_bytes(b"inner_function"));
        bytes.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 0]);

        let mut atom_count = 0;
        let mut export_count = 0;
        let error = binary_to_term_used_trusted_with_hooks(
            &bytes,
            &AtomTable::default(),
            DecodeLimits {
                max_depth: 1,
                ..DecodeLimits::default()
            },
            &mut |_| {
                atom_count += 1;
                true
            },
            &mut |_, _, _| export_count += 1,
        )
        .unwrap_err();

        assert!(matches!(error, EtfError::DepthLimitExceeded { .. }));
        assert_eq!(
            atom_count, 0,
            "structural rejection precedes atom admission"
        );
        assert_eq!(
            export_count, 0,
            "structural rejection precedes stub staging"
        );
    }

    #[test]
    fn trusted_new_fun_integer_slot_fully_decodes_before_type_failure() {
        let mut bytes = vec![131, TAG_NEW_FUN_EXT];
        bytes.extend_from_slice(&0_u32.to_be_bytes()); // ignored size
        bytes.push(0); // arity
        bytes.extend_from_slice(&[0; 16]); // uniq
        bytes.extend_from_slice(&0_u32.to_be_bytes()); // index
        bytes.extend_from_slice(&0_u32.to_be_bytes()); // num_free
        bytes.extend_from_slice(&small_atom_bytes(b"owner"));
        bytes.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 0]); // old_index
        // old_uniq is semantically invalid, but OTP decodes it completely first.
        bytes.push(TAG_EXPORT_EXT);
        bytes.extend_from_slice(&small_atom_bytes(b"nested_module"));
        bytes.extend_from_slice(&small_atom_bytes(b"nested_function"));
        bytes.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 3]);
        // Complete creator pid keeps the structural pass side-effect free.
        bytes.push(TAG_PID_EXT);
        bytes.extend_from_slice(&small_atom_bytes(b"unreached_node"));
        bytes.extend_from_slice(&[0; 9]);

        let admitted = std::cell::RefCell::new(Vec::new());
        let staged = std::cell::RefCell::new(Vec::new());
        let error = binary_to_term_used_trusted_with_hooks(
            &bytes,
            &AtomTable::default(),
            DecodeLimits::default(),
            &mut |atom| {
                admitted.borrow_mut().push(atom.as_str().to_owned());
                true
            },
            &mut |module, function, arity| {
                staged.borrow_mut().push((
                    module.as_str().to_owned(),
                    function.as_str().to_owned(),
                    arity,
                ));
            },
        )
        .unwrap_err();

        assert!(matches!(error, EtfError::Decode(_)));
        assert_eq!(
            admitted.into_inner(),
            ["owner", "nested_module", "nested_function"]
        );
        assert_eq!(
            staged.into_inner(),
            [("nested_module".to_owned(), "nested_function".to_owned(), 3)]
        );
    }

    #[test]
    fn export_ext_accepts_small_big_arity_values() {
        let cases = [
            (&[1_u8][..], 1_u32),
            (&[0_u8, 1][..], 256_u32),
            (&[0_u8, 1, 0][..], 256_u32),
            (&[0xff_u8; 4][..], u32::MAX),
            (&[0_u8, 0, 0, 0, 1][..], 0_u32),
            (
                &[0xff_u8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x07][..],
                u32::MAX,
            ),
        ];
        for (digits, expected) in cases {
            let mut bytes = vec![131, TAG_EXPORT_EXT];
            bytes.extend_from_slice(&small_atom_bytes(b"module"));
            bytes.extend_from_slice(&small_atom_bytes(b"function"));
            bytes.extend_from_slice(&[TAG_SMALL_BIG_EXT, digits.len() as u8, 0]);
            bytes.extend_from_slice(digits);

            let term = binary_to_term(&bytes).expect("SMALL_BIG arity is a valid integer child");
            let ReprView::Fun(closure) = term.view() else {
                panic!("expected external fun");
            };
            assert_eq!(closure.arity, expected);
        }

        // LARGE_BIG normalizes through the same integer path.
        let mut large = vec![131, TAG_EXPORT_EXT];
        large.extend_from_slice(&small_atom_bytes(b"module"));
        large.extend_from_slice(&small_atom_bytes(b"function"));
        large.extend_from_slice(&[TAG_LARGE_BIG_EXT, 0, 0, 0, 8, 0]);
        large.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x07]);
        let term = binary_to_term(&large).expect("LARGE_BIG arity normalizes to a small integer");
        let ReprView::Fun(closure) = term.view() else {
            panic!("expected external fun");
        };
        assert_eq!(closure.arity, u32::MAX);

        for (digits, sign) in [
            (&[0_u8, 0, 0, 0, 0, 0, 0, 0x08][..], 0_u8),
            (&[1_u8][..], 1),
        ] {
            let mut rejected = vec![131, TAG_EXPORT_EXT];
            rejected.extend_from_slice(&small_atom_bytes(b"module"));
            rejected.extend_from_slice(&small_atom_bytes(b"function"));
            rejected.extend_from_slice(&[TAG_SMALL_BIG_EXT, digits.len() as u8, sign]);
            rejected.extend_from_slice(digits);
            assert!(binary_to_term(&rejected).is_err());
        }
    }

    #[test]
    fn nif_prefix_sizing_rejects_nested_compression_before_inflation() {
        // The declared inflated size exceeds the configured bound and the
        // stream itself is absent. NIF sizing must reject the tag itself,
        // rather than attempting zlib work and reporting a size/truncation
        // error from inside the compressed payload.
        let bytes = [
            131,
            TAG_SMALL_TUPLE_EXT,
            1,
            TAG_COMPRESSED,
            0xff,
            0xff,
            0xff,
            0xff,
        ];
        assert!(matches!(
            external_term_prefix_len_with_opts(&bytes, DecodeLimits::default()),
            Err(EtfError::UnsupportedTermShape { reason })
                if reason.contains("COMPRESSED_EXT")
        ));
    }

    fn make_atom_table() -> AtomTable {
        AtomTable::default()
    }

    fn compressed_binary(term: &Term) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write as _;

        let bytes = term_to_binary(term).unwrap();
        let raw = &bytes[1..];
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut out = Vec::with_capacity(6 + compressed.len());
        out.push(131);
        out.push(TAG_COMPRESSED);
        out.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        out.extend_from_slice(&compressed);
        out
    }

    /// The encoded form must carry the OTP version magic byte (131).
    #[test]
    fn carries_version_prefix() {
        let bytes = term_to_binary(&Term::from(42i64)).unwrap();
        assert_eq!(bytes[0], 131, "missing ETF version prefix");
    }

    #[test]
    fn round_trip_small_int() {
        let bytes = term_to_binary(&Term::from(7i64)).unwrap();
        assert_eq!(binary_to_term(&bytes).unwrap(), Term::from(7i64));
    }

    /// A sub-byte bitstring serialises to the exact OTP BIT_BINARY_EXT wire
    /// bytes and decodes back to the same value.
    ///
    /// OTP probed (29.0.5): `term_to_binary(<<5:3>>)` =
    /// `<<131,77,0,0,0,1,3,160>>` -- version magic 131, tag 77, Len=1 (u32 BE),
    /// bits_in_last_byte=3, data byte 160 (`0b1010_0000`: bits `101`=5 left-
    /// aligned). The `160` (not `5`) is OTP's MSB-first storage of the tail.
    ///
    /// OTP source: `erts/emulator/beam/external.c` BIT_BINARY_EXT enc/dec.
    #[test]
    fn round_trip_sub_byte_bitstring_wire_bytes() {
        use std::sync::Arc;
        // <<5:3>>: value 5 = 0b101, stored MSB-first as 0xA0 = 160.
        let data: Arc<[u8]> = Arc::from([0b1010_0000u8].as_slice());
        let term = Term::bitstring(data, 0, 3);
        let bytes = term_to_binary(&term).unwrap();
        assert_eq!(
            bytes,
            vec![131, 77, 0, 0, 0, 1, 3, 160],
            "must match OTP term_to_binary(<<5:3>>) byte-for-byte"
        );
        let back = binary_to_term(&bytes).unwrap();
        assert_eq!(back, term, "wire round-trip preserves <<5:3>>");
    }

    #[test]
    fn round_trip_atom() {
        let term = atom("hello");
        let bytes = term_to_binary(&term).unwrap();
        // Decoded atom is identity-equal to the original (canonical Atom).
        assert_eq!(binary_to_term(&bytes).unwrap(), term);
    }

    #[test]
    fn malformed_bytes_error() {
        // Empty buffer: no version byte.
        assert!(binary_to_term(&[]).is_err());
        // Wrong version byte.
        assert!(binary_to_term(&[130, 97, 1]).is_err());
        // Truncated SMALL_INTEGER_EXT (version + tag, missing the byte).
        assert!(binary_to_term(&[131, 97]).is_err());
    }

    /// OTP's binary_to_term/1 ignores trailing bytes after a valid term.
    ///
    /// dets_v9:scan_skip passes sub-binaries that contain padding or subsequent
    /// bucket data after the encoded object; binary_to_term must decode only
    /// the first term and silently discard the rest.
    #[test]
    fn trailing_bytes_are_ignored() {
        // Encode {a, 1} -> 8 ETF bytes after the version prefix.
        let term = Term::tuple(vec![atom("a"), Term::from(1i64)]);
        let mut bytes = term_to_binary(&term).unwrap();
        // Append 20 bytes of zeros (simulating dets bucket padding).
        bytes.extend_from_slice(&[0u8; 20]);
        // Must decode to the same term; trailing zeros must not cause an error.
        assert_eq!(
            binary_to_term(&bytes).unwrap(),
            term,
            "trailing bytes must be silently ignored (OTP parity)"
        );
    }

    #[test]
    fn round_trip_nested() {
        let inner = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);
        let term = Term::cons(atom("a"), Term::cons(inner, Term::nil()));
        let bytes = term_to_binary(&term).unwrap();
        assert_eq!(binary_to_term(&bytes).unwrap(), term);
    }

    /// Port terms round-trip through `term_to_binary` / `binary_to_term`.
    /// Emits V4_PORT_EXT (tag 120) via erly-etf.
    /// OTP source: `erts/emulator/beam/external.c` enc/dec_term port path
    /// (`case PORT_DEF: *ep++ = V4_PORT_EXT; ... enc_atom(sysname); put_int64(number);
    /// put_int32(creation)`).
    ///
    /// The golden byte vector is the OTP-29.0.5 differential. A port
    /// `#Port<0.5>` on `nonode@nohost` (id=5, creation=0) yields exactly:
    /// `[131, 120, 119,13,"nonode@nohost", 0,0,0,0,0,0,0,5(u64 id), 0,0,0,0(u32 creation)]`.
    /// Probed via `mise exec -- erl -noshell` against the pinned OTP:
    /// `term_to_binary(lists:last(erlang:ports()))` after opening a few ports.
    /// V4_PORT_EXT layout: tag(1) + node atom + u64-BE id + u32-BE creation.
    #[test]
    fn round_trip_port() {
        use dreamvm_term::Port as DreamPort;
        use erly_symbols::{Atom as ErlAtom, Port as ErlPort};
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 5u64, 0u32);
        let term = Term::port(DreamPort::external(erl_port));
        let bytes = term_to_binary(&term).unwrap();
        // OTP-29.0.5 golden for #Port<0.5> on nonode@nohost (creation 0).
        // Layout: VERSION_MAGIC(131) | V4_PORT_EXT(120) | node atom
        // (SMALL_ATOM_UTF8_EXT 119, len 13, "nonode@nohost") | u64-BE id |
        // u32-BE creation.
        let mut expected: Vec<u8> = vec![131, 120, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&5u64.to_be_bytes()); // id = 5
        expected.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
        assert_eq!(bytes, expected, "V4_PORT_EXT bytes must match OTP exactly");
        let decoded = binary_to_term(&bytes).unwrap();
        assert_eq!(decoded, term, "Port round-trip via term_to_binary");
    }

    /// Pid terms round-trip through `term_to_binary` / `binary_to_term` and
    /// emit NEW_PID_EXT (tag 88) byte-for-byte as OTP 29.0.5 does.
    ///
    /// OTP source: `erts/emulator/beam/external.c` enc_term PID path
    /// (`case PID_DEF: *ep++ = NEW_PID_EXT; ... enc_atom(sysname);
    /// put_int32(num); put_int32(ser); put_int32(creation)`). The
    /// `DFLAG_V4_NC`/big-creation modern shape is NEW_PID_EXT with a
    /// 4-byte creation; the legacy PID_EXT (103) is decode-only.
    ///
    /// Golden bytes are the OTP-29.0.5 differential. `self()` on
    /// `nonode@nohost` is `<0.10.0>` (id=10, serial=0, creation=0); its
    /// `term_to_binary` is exactly:
    /// `[131, 88, 119,13,"nonode@nohost", 0,0,0,10, 0,0,0,0, 0,0,0,0]`.
    /// Probed via `mise exec -- escript` against the pinned OTP
    /// (`term_to_binary(self())`).
    /// NEW_PID_EXT layout: tag(1) + node atom + u32-BE id + u32-BE serial
    /// + u32-BE creation.
    #[test]
    fn round_trip_pid() {
        use dreamvm_term::Pid as DreamPid;
        use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        // <0.10.0>: id=10, serial=0, creation=0.
        let term = Term::pid(DreamPid::external(ErlPid::new(node, 10, 0, 0)));
        let bytes = term_to_binary(&term).unwrap();
        let mut expected: Vec<u8> = vec![131, 88, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&10u32.to_be_bytes()); // id = 10
        expected.extend_from_slice(&0u32.to_be_bytes()); // serial = 0
        expected.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
        assert_eq!(bytes, expected, "NEW_PID_EXT bytes must match OTP exactly");
        let decoded = binary_to_term(&bytes).unwrap();
        assert_eq!(decoded, term, "Pid round-trip via term_to_binary");
    }

    /// Reference terms round-trip and emit NEWER_REFERENCE_EXT (tag 90)
    /// byte-for-byte as OTP 29.0.5 does.
    ///
    /// OTP source: `erts/emulator/beam/external.c` enc_term REF path
    /// (`*ep++ = NEWER_REFERENCE_EXT; put_int16(ref_no_numbers);
    /// enc_atom(sysname); put_int32(creation); for each: put_int32(num)`).
    /// Modern refs carry 3 id words; legacy NEW_REFERENCE_EXT (114) and
    /// REFERENCE_EXT (101) are decode-only.
    ///
    /// Golden bytes mirror the OTP-29.0.5 differential for a 3-word ref on
    /// `nonode@nohost` (creation=0). `make_ref()` ids are random, so the id
    /// words below are a fixed witness; the *layout* is what OTP fixes:
    /// `[131, 90, 0,3, 119,13,"nonode@nohost", 0,0,0,0(creation),
    ///   <3 * u32-BE id words>]`.
    /// Layout confirmed via `mise exec -- escript`
    /// (`term_to_binary(make_ref())` yields tag 90, len 0,3, the node atom,
    /// a 4-byte creation, then three 4-byte id words).
    /// NEWER_REFERENCE_EXT layout: tag(1) + u16-BE id-word count + node atom
    /// + u32-BE creation + (count * u32-BE id words).
    #[test]
    fn round_trip_reference() {
        use dreamvm_term::Ref as DreamRef;
        use erly_symbols::{Atom as ErlAtom, Ref as ErlRef};
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let ids: [u32; 3] = [0x0000_A20A, 0xCBF0_0007, 0xD45D_70FD];
        let erl_ref = ErlRef::new(node, 0, &ids).unwrap();
        let term = Term::reference(DreamRef::external(erl_ref));
        let bytes = term_to_binary(&term).unwrap();
        let mut expected: Vec<u8> = vec![131, 90, 0, 3, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
        for id in ids {
            expected.extend_from_slice(&id.to_be_bytes());
        }
        assert_eq!(
            bytes, expected,
            "NEWER_REFERENCE_EXT bytes must match OTP exactly"
        );
        let decoded = binary_to_term(&bytes).unwrap();
        assert_eq!(decoded, term, "Reference round-trip via term_to_binary");
    }

    /// The shared DREAM counter uses OTP 29's `erts_set_ref_numbers` bit
    /// shuffle before the ordinary three-word ETF encoding.
    ///
    /// The `2^18` boundary is the first value the old `[low32, high32, 0]`
    /// split represented with an invalid internal word zero. OTP instead emits
    /// `[0, 0x0004_0000, 0]`, retaining all three words on the wire.
    #[test]
    fn counter_reference_keeps_otp_words_and_encoded_length() {
        use dreamvm_term::{Ref as DreamRef, ref_counter_words};
        use erly_symbols::{Atom as ErlAtom, Ref as ErlRef};

        let ids = ref_counter_words(1 << 18);
        assert_eq!(ids, [0, 0x0004_0000, 0]);
        assert!(ids[0] < (1 << 18), "OTP internal ref word zero is 18-bit");

        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let term = Term::reference(DreamRef::external(ErlRef::new(node, 0, &ids).unwrap()));
        let bytes = term_to_binary(&term).unwrap();

        let mut expected: Vec<u8> = vec![131, 90, 0, 3, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&0u32.to_be_bytes());
        for id in ids {
            expected.extend_from_slice(&id.to_be_bytes());
        }
        assert_eq!(bytes, expected);

        let decoded = binary_to_term(&bytes).unwrap();
        let ReprView::Ref(reference) = decoded.view() else {
            panic!("counter reference must decode as a reference");
        };
        assert_eq!(reference.ids(), &ids);
    }

    /// External `fun M:F/A` round-trips through the full codec, emitting
    /// EXPORT_EXT (tag 113).
    ///
    /// The golden byte vector is the OTP-29.0.5 differential:
    /// `term_to_binary(fun erlang:length/1)` produces exactly these bytes (and
    /// OTP decodes DREAM's bytes back to `fun erlang:length/1`). Verified
    /// locally via `mise exec -- erl -noshell` against the pinned OTP.
    #[test]
    fn round_trip_external_fun() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind};
        let module = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"erlang").unwrap(), 0, 0);
        let function = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"length").unwrap(), 0, 0);
        let term = Term::fun(FunClosure {
            module,
            function,
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let bytes = term_to_binary(&term).unwrap();
        // OTP golden: [131, 113, 119,6,"erlang", 119,6,"length", 97, 1].
        let expected: &[u8] = &[
            131, 113, 119, 6, b'e', b'r', b'l', b'a', b'n', b'g', 119, 6, b'l', b'e', b'n', b'g',
            b't', b'h', 97, 1,
        ];
        assert_eq!(bytes, expected, "EXPORT_EXT bytes must match OTP exactly");
        assert_eq!(
            binary_to_term(&bytes).unwrap(),
            term,
            "external fun round-trip"
        );
    }

    /// Local closure round-trips through the full codec, emitting NEW_FUN_EXT
    /// (tag 112). OTP: `term_to_binary(fun() -> ok end)`.
    #[test]
    fn round_trip_local_fun() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid};
        let module = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let term = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: vec![Term::from(7i64)],
            index: 2,
            old_index: -1,
            // Low 32 bits of an OTP-accepted signed/wide small must survive
            // NEW_FUN_EXT re-encoding rather than collapsing to zero.
            old_uniq: u32::MAX,
            new_uniq: Some(Box::new([0x5Au8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });
        let bytes = term_to_binary(&term).unwrap();
        assert_eq!(bytes[0], 131, "missing ETF version prefix");
        assert_eq!(bytes[1], 112, "expected NEW_FUN_EXT tag 112");
        let decoded = binary_to_term(&bytes).unwrap();
        assert_eq!(decoded, term, "local fun round-trip");
        let ReprView::Fun(decoded) = decoded.view() else {
            panic!("expected decoded fun");
        };
        assert_eq!(decoded.index, 2, "chunk index remains distinct");
        assert_eq!(decoded.old_index, -1, "signed OldIndex round-trips");

        // The direct decoder historically accepts a wider SMALL_BIG_EXT in
        // this slot and retains its low signed 32 bits. Preserve that behavior
        // while retaining OldIndex instead of discarding it.
        let old_index_offset = bytes
            .windows(5)
            .position(|window| window == [98, 0xff, 0xff, 0xff, 0xff])
            .expect("encoded -1 OldIndex INTEGER_EXT");
        let mut wide = bytes.clone();
        wide.splice(
            old_index_offset..old_index_offset + 5,
            [110, 5, 0, 5, 0, 0, 0, 1],
        );
        let body_size = u32::from_be_bytes(wide[2..6].try_into().unwrap());
        wide[2..6].copy_from_slice(&(body_size + 3).to_be_bytes());
        let wide_decoded = binary_to_term(&wide).expect("wide accepted OldIndex");
        let ReprView::Fun(wide_closure) = wide_decoded.view() else {
            panic!("expected decoded wide-old-index fun");
        };
        assert_eq!(wide_closure.index, 2);
        assert_eq!(wide_closure.old_index, 5, "low signed 32 bits survive");
        let canonical = term_to_binary(&wide_decoded).expect("re-encode retained OldIndex");
        let canonical = binary_to_term(&canonical).expect("decode canonical OldIndex");
        let ReprView::Fun(canonical) = canonical.view() else {
            panic!("expected canonical decoded fun");
        };
        assert_eq!(canonical.old_index, 5);
    }

    #[test]
    fn new_fun_rejects_more_than_otp_max_arg_free_vars() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid};
        let module = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let term = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 2,
            old_index: 2,
            old_uniq: 11,
            new_uniq: Some(Box::new([0x5Au8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });
        let mut bytes = term_to_binary(&term).unwrap();
        // Version + tag + size + arity + uniq + index precede num_free.
        bytes[27..31].copy_from_slice(&256u32.to_be_bytes());

        assert!(matches!(
            binary_to_term(&bytes),
            Err(EtfError::WireLimitExceeded {
                field: "NEW_FUN_EXT num_free",
                value: 256,
                max: 255,
            })
        ));
    }

    /// Safe-mode rejects a NEW_FUN_EXT whose module atom is not interned, and
    /// admits it once the atom is known -- the prescan must navigate the fun
    /// body and apply the [safe] atom check to the module atom, matching OTP's
    /// `dec_atom(... flags)` for NEW_FUN_EXT (external.c).
    #[test]
    fn safe_checks_fun_module_atom() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid};
        let module = AtomIndex::pack(
            erly_symbols::Atom::from_utf8(b"novel_fun_mod").unwrap(),
            0,
            0,
        );
        let creator = DreamPid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
            0,
        ));
        let term = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: Some(Box::new([0u8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });
        let bytes = term_to_binary(&term).unwrap();

        let at = make_atom_table();
        let rejected = binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default());
        assert!(
            matches!(rejected, Err(EtfError::SafeAtomRejected { .. })),
            "safe must reject a fun whose module atom is novel, got: {rejected:?}"
        );

        // Once the node atom table knows nonode@nohost (pid node) and the
        // module atom, the prescan admits the payload.
        at.intern("novel_fun_mod").unwrap();
        at.intern("nonode@nohost").unwrap();
        let accepted = binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default());
        assert!(
            accepted.is_ok(),
            "safe must accept a fun once its atoms are interned, got: {accepted:?}"
        );
    }

    #[test]
    fn safe_scan_ignores_faulty_new_fun_size_like_otp() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid};
        let module = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"known_mod").unwrap(), 0, 0);
        let creator = DreamPid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let fun = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 2,
            old_index: 2,
            old_uniq: 11,
            new_uniq: Some(Box::new([0x5Au8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });
        let mut bytes = term_to_binary(&Term::tuple(vec![fun, atom("novel_sibling")])).unwrap();
        assert_eq!(bytes[3], TAG_NEW_FUN_EXT);
        // Point the unreliable size at the module field inside the fun. A
        // prescan that trusts this value skips the actual tuple sibling.
        bytes[4..8].copy_from_slice(&25u32.to_be_bytes());
        let at = make_atom_table();
        at.intern("known_mod").unwrap();
        at.intern("nonode@nohost").unwrap();

        assert!(matches!(
            binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default()),
            Err(EtfError::SafeAtomRejected { name }) if name == "novel_sibling"
        ));
    }

    #[test]
    fn safe_scan_supports_native_records() {
        use dreamvm_term::{AtomIndex, NativeRecord};
        let index = |name: &str| {
            AtomIndex::pack(
                erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap(),
                0,
                0,
            )
        };
        let record = Term::native_record(NativeRecord {
            module: index("record_mod"),
            name: index("point"),
            is_exported: true,
            fields: vec![(index("x"), atom("known_value"))],
        });
        let bytes = term_to_binary(&record).unwrap();
        let at = make_atom_table();
        for name in ["record_mod", "point", "x", "known_value"] {
            at.intern(name).unwrap();
        }

        assert_eq!(
            binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default()).unwrap(),
            record
        );
    }

    /// safe=true rejects an ETF payload containing a novel atom (not in the
    /// atom table at call time).
    ///
    /// OTP source: `external.c` `binary_to_term_2` ERTS_DIST_EXT_BTT_SAFE +
    /// `erts_atom_get` (lookup only, not put).
    #[test]
    fn safe_rejects_novel_atom() {
        let at = make_atom_table();
        // Encode an atom that has never been interned in `at`.
        let term = atom("never_interned_xyzzy");
        let bytes = term_to_binary(&term).unwrap();
        let result = binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default());
        assert!(
            matches!(result, Err(EtfError::SafeAtomRejected { .. })),
            "safe must reject novel atom, got: {result:?}"
        );
    }

    /// safe=true accepts an ETF payload whose atom was pre-interned.
    ///
    /// OTP source: same as above -- `erts_atom_get` succeeds for known atoms.
    #[test]
    fn safe_accepts_known_atom() {
        let at = make_atom_table();
        // Pre-intern the atom so it is already in the table.
        at.intern("known_atom").unwrap();
        let term = atom("known_atom");
        let bytes = term_to_binary(&term).unwrap();
        let result = binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default());
        assert!(
            result.is_ok(),
            "safe must accept pre-interned atom, got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // binary_to_term/2 [safe] -- DIFFERENTIAL against OTP 29.0.5
    //
    // The byte vectors below are captured verbatim from the mise.toml-pinned
    // `erl` (29.0.5) via `term_to_binary/1`, and the [safe] accept/reject
    // expectation for each is what that same OTP returns from
    // `binary_to_term(Bin, [safe])`. This pins DREAM's safe-prescan contract to
    // the real C BEAM oracle, not to a DREAM-encode/DREAM-decode round-trip.
    //
    // OTP semantics confirmed empirically (NOT the legacy "funs always badarg"
    // behaviour): under [safe], OTP gates ATOMS only. A fun (NEW_FUN_EXT) or an
    // export (EXPORT_EXT) whose atoms already exist decodes fine; a payload
    // carrying any atom not already in the table raises badarg.
    //
    //   OTP> term_to_binary({ok,[1,2,3]})           -> see PLAIN_OK_LIST
    //   OTP> term_to_binary(some_known_atom_qqq)     -> see ATOM_ONLY
    //   OTP> mymod_safe_test:mk(99) |> term_to_binary -> see COMPILED_FUN
    //        (fun() -> 99 end from a compiled module; atoms: mymod_safe_test,
    //         nonode@nohost; env = [99], a plain integer)
    //   OTP> binary_to_term(<fun bytes>, [safe])     -> #Fun<...>  (NOT badarg)
    //
    // OTP source: `erts/emulator/beam/external.c` `binary_to_term_2`
    // (`ERTS_DIST_EXT_BTT_SAFE`); atom gate at the `dec_atom_common` /
    // `dec_term_atom_common` arms (~3057, ~4514); the NEW_FUN_EXT arm (~5081)
    // has NO unconditional safe-reject -- it only `dec_atom(... flags)`s the
    // module and `dec_term(... flags)`s the env.
    // -----------------------------------------------------------------------

    /// `{ok, [1,2,3]}` -- a plain safe term carrying only the atom `ok`.
    /// OTP 29.0.5: `term_to_binary({ok,[1,2,3]})`.
    const PLAIN_OK_LIST: &[u8] = &[131, 104, 2, 119, 2, 111, 107, 107, 0, 3, 1, 2, 3];

    /// `some_known_atom_qqq` -- a single-atom payload (SMALL_ATOM_UTF8 / ATOM).
    /// OTP 29.0.5: `term_to_binary(some_known_atom_qqq)`.
    const ATOM_ONLY: &[u8] = &[
        131, 119, 19, 115, 111, 109, 101, 95, 107, 110, 111, 119, 110, 95, 97, 116, 111, 109, 95,
        113, 113, 113,
    ];

    /// `fun() -> 99 end` from a compiled module -- NEW_FUN_EXT (tag 112).
    /// Atoms carried: `mymod_safe_test` (module), `nonode@nohost` (creator pid
    /// node). The captured env is `[99]`, a plain integer (no extra atoms).
    /// OTP 29.0.5: `term_to_binary(mymod_safe_test:mk(99))`.
    /// OTP 29.0.5: `binary_to_term(<this>, [safe])` -> `#Fun<...>` (NOT badarg).
    const COMPILED_FUN: &[u8] = &[
        131, 112, 0, 0, 0, 83, 0, 9, 147, 67, 152, 166, 222, 199, 7, 254, 53, 67, 210, 25, 220,
        113, 251, 0, 0, 0, 0, 0, 0, 0, 1, 119, 15, 109, 121, 109, 111, 100, 95, 115, 97, 102, 101,
        95, 116, 101, 115, 116, 97, 0, 98, 0, 76, 154, 28, 88, 119, 13, 110, 111, 110, 111, 100,
        101, 64, 110, 111, 104, 111, 115, 116, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 97, 99,
    ];

    /// `fun erlang:length/1` -- EXPORT_EXT (tag 113). Atoms: `erlang`, `length`.
    /// OTP 29.0.5: `term_to_binary(fun erlang:length/1)`; both atoms always
    /// exist (erlang is the prelude), so OTP `binary_to_term(<this>, [safe])`
    /// decodes fine -- the loaded `erlang:length/1` export is active.
    const EXPORT_KNOWN: &[u8] = &[
        131, 113, 119, 6, b'e', b'r', b'l', b'a', b'n', b'g', 119, 6, b'l', b'e', b'n', b'g', b't',
        b'h', 97, 1,
    ];

    /// A plain safe term (`{ok,[1,2,3]}`) decodes under [safe] once `ok` is
    /// known, and decodes regardless without [safe]. OTP differential.
    #[test]
    fn diff_safe_accepts_plain_term() {
        let at = make_atom_table();
        at.intern("ok").unwrap();
        let safe = binary_to_term_with_opts(PLAIN_OK_LIST, true, &at, DecodeLimits::default());
        assert!(
            safe.is_ok(),
            "[safe] must accept a plain term whose atoms are known, got: {safe:?}"
        );
        // Without [safe], the same OTP bytes always decode.
        assert!(
            binary_to_term(PLAIN_OK_LIST).is_ok(),
            "non-safe decode of a plain OTP term must succeed"
        );
    }

    /// A never-seen atom is rejected under [safe] but decodes without it.
    /// OTP differential: `binary_to_term(<atom>, [safe])` raises badarg when the
    /// atom is not already in the table; `binary_to_term(<atom>)` interns it.
    #[test]
    fn diff_safe_rejects_unknown_atom() {
        let at = make_atom_table();
        // some_known_atom_qqq has NOT been interned in this fresh table.
        let rejected = binary_to_term_with_opts(ATOM_ONLY, true, &at, DecodeLimits::default());
        assert!(
            matches!(rejected, Err(EtfError::SafeAtomRejected { .. })),
            "[safe] must reject a novel atom (OTP badarg), got: {rejected:?}"
        );
        // Without [safe], the same OTP bytes decode (the atom is created).
        assert!(
            binary_to_term(ATOM_ONLY).is_ok(),
            "non-safe decode must accept (and intern) the novel atom"
        );
        // Once interned, [safe] accepts it -- matching OTP's erts_atom_get path.
        at.intern("some_known_atom_qqq").unwrap();
        assert!(
            binary_to_term_with_opts(ATOM_ONLY, true, &at, DecodeLimits::default()).is_ok(),
            "[safe] must accept the atom once it is in the table"
        );
    }

    /// A compiled-module fun (NEW_FUN_EXT) decodes under [safe] once its atoms
    /// are known -- OTP does NOT reject funs per se, it only gates the atoms.
    /// OTP 29.0.5 differential: `binary_to_term(<fun>, [safe])` -> `#Fun<...>`.
    #[test]
    fn diff_safe_accepts_fun_when_atoms_known() {
        let at = make_atom_table();
        // Before interning the fun's atoms, [safe] rejects (matches OTP, which
        // would badarg on the novel module atom under safe).
        let rejected = binary_to_term_with_opts(COMPILED_FUN, true, &at, DecodeLimits::default());
        assert!(
            matches!(rejected, Err(EtfError::SafeAtomRejected { .. })),
            "[safe] must reject a fun whose module atom is novel, got: {rejected:?}"
        );
        // OTP carries the module atom and the creator-pid node atom; intern both.
        at.intern("mymod_safe_test").unwrap();
        at.intern("nonode@nohost").unwrap();
        let accepted = binary_to_term_with_opts(COMPILED_FUN, true, &at, DecodeLimits::default());
        assert!(
            accepted.is_ok(),
            "[safe] must accept the fun once its atoms are known (OTP decodes it), got: {accepted:?}"
        );
        // And the non-safe path always decodes the OTP fun bytes.
        assert!(
            binary_to_term(COMPILED_FUN).is_ok(),
            "non-safe decode of the OTP fun bytes must succeed"
        );
    }

    /// An EXPORT_EXT (`fun erlang:length/1`) decodes under [safe] once its atoms
    /// are known. OTP gates the mod/fun atoms AND requires the MFA be a live
    /// export (`erts_active_export_entry`, external.c ~5011); for `erlang` (the
    /// prelude) that always holds. DREAM's codec tier has no loaded-code table,
    /// so it gates only the atoms -- the active-export liveness check belongs in
    /// the `binary_to_term/2` BIF and NIF adapter (see the EXPORT_EXT arm
    /// comment in `walk_atoms`).
    #[test]
    fn diff_safe_export_gates_atoms() {
        let at = make_atom_table();
        // Novel module/function atoms -> rejected (the atom gate alone).
        let rejected = binary_to_term_with_opts(EXPORT_KNOWN, true, &at, DecodeLimits::default());
        assert!(
            matches!(rejected, Err(EtfError::SafeAtomRejected { .. })),
            "[safe] must reject an export with novel atoms, got: {rejected:?}"
        );
        // With the atoms known, the codec admits the export. (OTP additionally
        // requires the export be loaded-active; here erlang:length/1 is, so the
        // accept matches OTP -- the divergence only surfaces for an export whose
        // atoms exist but whose MFA is not a live export, which the BIF tier
        // must gate.)
        at.intern("erlang").unwrap();
        at.intern("length").unwrap();
        let accepted = binary_to_term_with_opts(EXPORT_KNOWN, true, &at, DecodeLimits::default());
        assert!(
            accepted.is_ok(),
            "[safe] must accept an export once its atoms are known, got: {accepted:?}"
        );
    }

    /// A non-safe decode interns decoded atoms into the node table, so a
    /// subsequent `[safe]` decode of the same novel atom then succeeds.
    ///
    /// This is the safe/non-safe ordering OTP guarantees: `dec_atom` calls
    /// `erts_atom_put` when the safe flag is clear, making the atom a permanent
    /// member of the node table; the next `[safe]` decode's `erts_atom_get`
    /// finds it.
    ///
    /// OTP source: `external.c` `dec_atom` `dec_atom_common` -- `erts_atom_put`
    /// vs `erts_atom_get` branch (~3055-3067).
    #[test]
    fn intern_atoms_populates_node_table_for_safe_followup() {
        let at = make_atom_table();
        let term = atom("novel_via_intern_xyzzy");
        let bytes = term_to_binary(&term).unwrap();
        let payload = &bytes[1..]; // strip the 131 version byte

        // Pre-condition: the atom is NOT in the node table, so a [safe] decode
        // rejects it (this is the bug the fix closes -- without interning, the
        // safe decode below would ALWAYS reject).
        assert!(
            at.by_name("novel_via_intern_xyzzy").is_none(),
            "precondition: atom must be absent before the non-safe decode"
        );
        assert!(
            matches!(
                binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default()),
                Err(EtfError::SafeAtomRejected { .. })
            ),
            "precondition: [safe] must reject the atom before it is interned"
        );

        // Non-safe interning step (what the BIF runs before its decode).
        intern_atoms(payload, &at).unwrap();

        // Now the atom is resolvable in the node table...
        assert!(
            at.by_name("novel_via_intern_xyzzy").is_some(),
            "intern_atoms must populate the node table (OTP erts_atom_put)"
        );
        // ...and a [safe] decode of the same bytes now succeeds.
        assert!(
            binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default()).is_ok(),
            "after non-safe interning, a [safe] decode of the same atom must succeed"
        );
    }

    #[test]
    fn intern_atoms_preserves_atom_cap_error() {
        let at = AtomTable::new(0);
        let bytes = term_to_binary(&atom("cannot_fit")).unwrap();

        assert!(matches!(
            intern_atoms(&bytes[1..], &at),
            Err(EtfError::AtomTableCapExceeded)
        ));
    }

    /// Compressed ETF payloads are inflated before the atom walk, so non-safe
    /// interning and later safe lookup see the same atoms OTP would visit.
    #[test]
    fn intern_atoms_reaches_compressed_payload_atoms() {
        let at = make_atom_table();
        let name = "compressed_novel_via_intern_xyzzy";
        let term = atom(name);
        let bytes = compressed_binary(&term);
        assert_eq!(bytes[1], TAG_COMPRESSED, "test payload must be compressed");
        assert_eq!(binary_to_term(&bytes).unwrap(), term);

        let rejected = binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default());
        assert!(
            matches!(rejected, Err(EtfError::SafeAtomRejected { name: ref rejected }) if rejected == name),
            "safe must reject the novel atom inside compressed bytes, got: {rejected:?}"
        );

        intern_atoms(&bytes[1..], &at).unwrap();
        assert!(
            at.by_name(name).is_some(),
            "intern_atoms must visit atoms inside compressed payloads"
        );
        assert!(
            binary_to_term_with_opts(&bytes, true, &at, DecodeLimits::default()).is_ok(),
            "safe decode must succeed once the compressed atom is interned"
        );
    }

    /// `intern_atoms` reaches atoms nested in containers (tuples, lists, maps),
    /// matching the prescan's coverage -- no atom tag is missed.
    #[test]
    fn intern_atoms_reaches_nested_atoms() {
        let at = make_atom_table();
        // #{key_atom => [val_atom, {tup_atom}]}
        let term = Term::map_from_pairs(vec![(
            atom("key_atom"),
            Term::cons(
                atom("val_atom"),
                Term::cons(Term::tuple(vec![atom("tup_atom")]), Term::nil()),
            ),
        )]);
        let bytes = term_to_binary(&term).unwrap();
        intern_atoms(&bytes[1..], &at).unwrap();
        for name in ["key_atom", "val_atom", "tup_atom"] {
            assert!(
                at.by_name(name).is_some(),
                "nested atom {name} must be interned by intern_atoms"
            );
        }
    }

    /// safe=false (plain decode) does not consult the atom table and always
    /// accepts atoms.
    #[test]
    fn unsafe_accepts_novel_atom() {
        let at = make_atom_table();
        let term = atom("another_novel_atom");
        let bytes = term_to_binary(&term).unwrap();
        // safe=false: no prescan, no rejection.
        let result = binary_to_term_with_opts(&bytes, false, &at, DecodeLimits::default());
        assert!(result.is_ok(), "non-safe must not reject novel atom");
    }

    /// Build a deeply-nested tuple of depth N: {1, {1, {1, ... {1} ...}}}.
    ///
    /// Each level wraps the inner term in a 2-tuple, so depth N means N nested
    /// SMALL_TUPLE_EXT tags. This is what the depth counter actually counts.
    fn nested_tuple(depth: usize) -> Term {
        let mut t = Term::from(1i64);
        for _ in 0..depth {
            t = Term::tuple(vec![Term::from(1i64), t]);
        }
        t
    }

    /// max_term_depth=10 rejects an 11-deep tuple nest.
    ///
    /// OTP analogy: dec_term's C-stack bound; DREAM makes this explicit.
    #[test]
    fn max_depth_rejects_deep_list() {
        let at = make_atom_table();
        let term = nested_tuple(11);
        let bytes = term_to_binary(&term).unwrap();
        let limits = DecodeLimits {
            max_depth: 10,
            max_size_bytes: 32 * 1024 * 1024,
        };
        let result = binary_to_term_with_opts(&bytes, false, &at, limits);
        assert!(
            matches!(result, Err(EtfError::DepthLimitExceeded { .. })),
            "depth=11 must be rejected at max_depth=10, got: {result:?}"
        );
    }

    /// max_term_depth=10 accepts a 10-deep tuple nest (at or within the limit).
    #[test]
    fn max_depth_accepts_within_limit() {
        let at = make_atom_table();
        let term = nested_tuple(10);
        let bytes = term_to_binary(&term).unwrap();
        let limits = DecodeLimits {
            max_depth: 10,
            max_size_bytes: 32 * 1024 * 1024,
        };
        let result = binary_to_term_with_opts(&bytes, false, &at, limits);
        assert!(
            result.is_ok(),
            "depth=10 must be accepted at max_depth=10, got: {result:?}"
        );
    }

    /// max_term_size rejects a payload whose raw byte count exceeds the limit.
    ///
    /// OTP analogy: `dest_len > 32*1024*1024` guard for COMPRESSED_EXT in
    /// `external.c`; DREAM applies the same logic to the uncompressed payload.
    #[test]
    fn max_size_rejects_large_binary() {
        let at = make_atom_table();
        // A 1 MB binary.
        let big: Vec<u8> = vec![0u8; 1024 * 1024];
        let term = Term::binary(big);
        let bytes = term_to_binary(&term).unwrap();
        let limits = DecodeLimits {
            max_depth: 256,
            max_size_bytes: 512, // far smaller than the payload
        };
        let result = binary_to_term_with_opts(&bytes, false, &at, limits);
        assert!(
            matches!(result, Err(EtfError::SizeLimitExceeded { .. })),
            "large binary must be rejected at small max_size_bytes, got: {result:?}"
        );
    }

    #[test]
    fn used_form_enforces_depth_limit() {
        let at = make_atom_table();
        let bytes = term_to_binary(&nested_tuple(11)).unwrap();
        let limits = DecodeLimits {
            max_depth: 10,
            ..DecodeLimits::default()
        };

        assert!(matches!(
            binary_to_term_used_with_opts(&bytes, false, &at, limits),
            Err(EtfError::DepthLimitExceeded { .. })
        ));
    }

    #[test]
    fn used_form_enforces_inflated_size_limit() {
        let at = make_atom_table();
        let bytes = compressed_binary(&Term::binary(vec![b'a'; 4 * 1024]));
        let limits = DecodeLimits {
            max_depth: 256,
            max_size_bytes: 128,
        };
        assert!(
            bytes.len() < limits.max_size_bytes,
            "fixture must fit as compressed input"
        );

        assert!(matches!(
            binary_to_term_used_with_opts(&bytes, false, &at, limits),
            Err(EtfError::SizeLimitExceeded { .. })
        ));
    }

    #[test]
    fn compressed_stream_cannot_expand_past_declared_size() {
        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write as _;

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&vec![0u8; 64 * 1024]).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut bytes = vec![131, TAG_COMPRESSED];
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&compressed);

        assert!(binary_to_term(&bytes).is_err());
    }

    /// Default limits accept normal-sized terms.
    #[test]
    fn default_limits_accept_normal_term() {
        assert_eq!(
            DecodeLimits::default().max_depth,
            DecodeLimits::UNLIMITED_DEPTH
        );
        let at = make_atom_table();
        at.intern("ok").unwrap();
        let term = atom("ok");
        let bytes = term_to_binary(&term).unwrap();
        let result = binary_to_term_with_opts(&bytes, false, &at, DecodeLimits::default());
        assert!(result.is_ok(), "normal term must pass default limits");
    }
}
