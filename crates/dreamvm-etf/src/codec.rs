//! The `term_to_binary` / `binary_to_term` external-format codec.
//!
//! These produce and consume the 131-version-prefixed external term format
//! used by OTP's `erlang:term_to_binary/1,2` and
//! `erlang:binary_to_term/1,2`. Encoding and decoding walk DREAM terms
//! directly; [`crate::conv`] remains available to callers that need an
//! `erly_etf::Term` tree.
//!
//! No `AtomTable` is threaded through: an `AtomIndex` carries its canonical
//! `erly_symbols::Atom` (ADR 0004), so encoding reads the atom name straight
//! from the term and decoding rebuilds atoms from their canonical identity
//! (`AtomIndex::pack(a, 0, 0)`). Atom equality, ordering, and MFA dispatch all
//! key off the canonical `Atom`, so a decoded atom behaves identically to a
//! table-interned one. This is what lets the codec run inside the plain
//! `BifFn` shim (which has no atom table in scope).
//!
//! OTP source: `erts/emulator/beam/external.c` `term_to_binary_1` /
//! `binary_to_term_1`. The leading `131` byte is `VERSION_MAGIC`
//! (`erts/emulator/beam/external.h`).

use std::io::Read as _;

use dreamvm_atom_table::AtomTable;
use dreamvm_term::Term;
use erly_etf::MinorVersion;
use erly_symbols::Atom;

use crate::error::EtfError;

/// Limits applied during `binary_to_term` decoding.
///
/// The size limit covers both the complete input slice (including the version
/// byte and any trailing bytes) and a compressed term's declared inflated
/// size. The depth limit is a DREAM extension; OTP's decoder has no equivalent
/// user option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum nesting depth (tuples, lists, maps count as one level each).
    ///
    /// Defaults to 256.
    pub max_depth: u32,
    /// Maximum input or declared inflated size in bytes. Defaults to 32 MiB.
    pub max_size_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_depth: 256,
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
// Temporary ceiling for the legacy recursive structural-width helper. The
// prerequisite iterative ETF traversal program removes Rust-stack recursion
// rather than treating this implementation bound as OTP semantics.
const STRUCTURAL_WIDTH_DEPTH_CAP: u32 = 1024;
const TAG_SMALL_ATOM_EXT: u8 = 115;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;

// Other tags we need to skip over their fixed or length-prefixed bodies
// so the prescan can navigate the byte stream correctly.
const TAG_COMPRESSED: u8 = 80;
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
    walk_atoms(payload, limits, &mut |name: String| {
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
pub fn intern_atoms(payload: &[u8], atom_table: &AtomTable) -> Result<(), EtfError> {
    walk_atoms(payload, DecodeLimits::default(), &mut |name: String| {
        atom_table.intern(&name).map(|_| ()).map_err(|error| {
            use dreamvm_atom_table::AtomTableError;

            match error {
                AtomTableError::CapExceeded { .. }
                | AtomTableError::ProcessCapacityExceeded { .. } => EtfError::AtomTableCapExceeded,
                AtomTableError::NameTooLong { .. } => {
                    EtfError::Decode(erly_etf::DecodeError::InvalidAtom)
                }
            }
        })
    })
}

/// Shared single-pass byte-walk over a raw ETF payload that visits every atom
/// name introduced by the term.  `on_atom` is invoked once per decoded atom
/// (in tuples, lists, maps, references, pids/ports, and `NEW_FUN_EXT`
/// module/free-var positions); container navigation is identical across the
/// safe-prescan and node-intern callers so it lives here once.
///
/// The walk uses a stack-based work queue rather than recursion, so it is safe
/// for deeply-nested inputs.  Skipped terms follow the same width rules as the
/// `erly_etf` decoder.
fn walk_atoms(
    payload: &[u8],
    limits: DecodeLimits,
    on_atom: &mut dyn FnMut(String) -> Result<(), EtfError>,
) -> Result<(), EtfError> {
    // `term_byte_width_with_limits` recursively skips container children.
    // Bound that recursion before walking even when this helper is called
    // directly rather than through `binary_to_term_with_opts`.
    check_depth(payload, limits)?;

    // Work queue: indices into `payload` that need to be decoded.
    // We push the child-term offsets of containers as we encounter them.
    let mut stack: Vec<usize> = vec![0];

    while let Some(pos) = stack.pop() {
        if pos >= payload.len() {
            return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
        }
        let tag = payload[pos];
        let rest = pos + 1;

        match tag {
            // Atom tags: hand the decoded name to the visitor.
            TAG_ATOM_EXT => {
                // 2-byte big-endian length + Latin-1 bytes.
                let len = read_u16(payload, rest)? as usize;
                let name_bytes = read_bytes(payload, rest + 2, len)?;
                on_atom(latin1_to_utf8(name_bytes))?;
                // No children to push.
            }
            TAG_SMALL_ATOM_EXT => {
                // 1-byte length + Latin-1 bytes.
                let len = read_u8(payload, rest)? as usize;
                let name_bytes = read_bytes(payload, rest + 1, len)?;
                on_atom(latin1_to_utf8(name_bytes))?;
            }
            TAG_ATOM_UTF8_EXT => {
                // 2-byte big-endian length + UTF-8 bytes.
                let len = read_u16(payload, rest)? as usize;
                let name_bytes = read_bytes(payload, rest + 2, len)?;
                let name = String::from_utf8(name_bytes.to_vec())
                    .map_err(|_| EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                on_atom(name)?;
            }
            TAG_SMALL_ATOM_UTF8_EXT => {
                // 1-byte length + UTF-8 bytes.
                let len = read_u8(payload, rest)? as usize;
                let name_bytes = read_bytes(payload, rest + 1, len)?;
                let name = String::from_utf8(name_bytes.to_vec())
                    .map_err(|_| EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                on_atom(name)?;
            }

            // Container types: push child-term offsets onto the stack.
            TAG_SMALL_TUPLE_EXT => {
                let arity = read_u8(payload, rest)? as usize;
                push_sequential(&mut stack, rest + 1, arity, payload, limits)?;
            }
            TAG_LARGE_TUPLE_EXT => {
                let arity = read_u32(payload, rest)? as usize;
                push_sequential(&mut stack, rest + 4, arity, payload, limits)?;
            }
            TAG_MAP_EXT => {
                // Pairs: 2 * arity children.
                let arity = read_u32(payload, rest)? as usize;
                push_sequential(&mut stack, rest + 4, arity * 2, payload, limits)?;
            }
            TAG_RECORD_EXT => {
                // field_count, flags, module, record name, field-name atoms,
                // then one value term per field.
                let field_count = read_u32(payload, rest)? as usize;
                let child_count = field_count
                    .checked_mul(2)
                    .and_then(|count| count.checked_add(2))
                    .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
                push_sequential(&mut stack, rest + 5, child_count, payload, limits)?;
            }
            TAG_LIST_EXT => {
                // `len` elements + tail term.
                let len = read_u32(payload, rest)? as usize;
                push_sequential(&mut stack, rest + 4, len + 1, payload, limits)?;
            }
            TAG_STRING_EXT => {
                // Inline Latin-1 char list -- no atom children.
                // 2-byte length, then characters -- nothing to push.
                // (No atoms inside STRING_EXT.)
                let _len = read_u16(payload, rest)?;
            }

            // Scalar / leaf types with no child terms.
            TAG_NIL_EXT => { /* no body */ }
            TAG_SMALL_INTEGER_EXT => { /* 1 byte body */ }
            TAG_INTEGER_EXT => { /* 4 bytes body */ }
            TAG_FLOAT_EXT => { /* 31 bytes */ }
            TAG_NEW_FLOAT_EXT => { /* 8 bytes */ }
            TAG_BINARY_EXT => { /* 4-byte len + data */ }
            TAG_BIT_BINARY_EXT => { /* 4-byte len + bits byte + data */ }
            TAG_SMALL_BIG_EXT => { /* 1-byte n + sign + n digits */ }
            TAG_LARGE_BIG_EXT => { /* 4-byte n + sign + n digits */ }
            TAG_ATOM_CACHE_REF => { /* 1 byte */ }

            // Reference types -- node atom child in raw bytes.
            TAG_REFERENCE_EXT => {
                // OTP node atom + 2-byte id + 1-byte creation.
                // Node is the first child term.
                stack.push(rest);
            }
            TAG_NEW_REFERENCE_EXT => {
                // 2-byte len + node atom + 1-byte creation + len*4 ids.
                stack.push(rest + 2);
            }
            TAG_NEWER_REFERENCE_EXT => {
                // 2-byte len + node atom + 4-byte creation + len*4 ids.
                stack.push(rest + 2);
            }
            TAG_PID_EXT => {
                // node atom + 4-byte id + 4-byte serial + 1-byte creation.
                stack.push(rest);
            }
            TAG_NEW_PID_EXT => {
                // node atom + 4-byte id + 4-byte serial + 4-byte creation.
                stack.push(rest);
            }
            TAG_PORT_EXT => {
                // node atom + 4-byte id + 1-byte creation.
                stack.push(rest);
            }
            TAG_NEW_PORT_EXT => {
                // node atom + 4-byte id + 4-byte creation.
                stack.push(rest);
            }
            TAG_V4_PORT_EXT => {
                // node atom + 8-byte id + 4-byte creation.
                stack.push(rest);
            }
            TAG_EXPORT_EXT => {
                // Module atom + function atom + arity (SMALL_INTEGER_EXT).
                // Three children -- the safe atom check applies to the module
                // and function atoms (OTP `dec_atom(... flags)`, external.c
                // EXPORT_EXT arm ~4993-4997).
                //
                // OTP's safe flag does more than gate the atoms here. After
                // decoding mod/name/arity it
                // runs `if (!erts_active_export_entry(mod, name, arity)) goto
                // error;` (external.c ~5011). That active-entry check needs VM
                // code-index state, which is intentionally outside this format
                // walk. The BIF and NIF adapters apply it after decoding through
                // their per-VM `ExportLookup`; this tier only checks atoms.
                push_sequential(&mut stack, rest, 3, payload, limits)?;
            }
            TAG_FUN_EXT => {
                // Legacy FUN_EXT (tag 117). DREAM's decoder (erly-etf) does not
                // produce this shape from a modern OTP encoder and the conversion
                // path rejects it, so there is nothing for the safe prescan to
                // admit. Reject it here too rather than skip past unscanned bytes.
                return Err(EtfError::UnsupportedTermShape {
                    reason: "binary_to_term [safe]: legacy FUN_EXT not supported in safe prescan",
                });
            }
            TAG_NEW_FUN_EXT => {
                // NEW_FUN_EXT body: size(4) arity(1) uniq(16) index(4)
                // num_free(4) module(atom) old_index(int) old_uniq(int)
                // pid free_vars*.  The module atom and the free-variable terms
                // can introduce new atoms, so they must pass the [safe] check
                // exactly as OTP's `dec_atom(... flags)` does for the same fields
                // (external.c NEW_FUN_EXT arm).  Navigate to the module atom,
                // then step past old_index / old_uniq / pid to reach the free
                // vars and push each onto the work stack.
                let num_free = read_u32(payload, rest + 4 + 1 + 16 + 4)? as usize;
                let module_at = rest + 4 + 1 + 16 + 4 + 4;
                stack.push(module_at);
                // old_index, old_uniq, then the creator pid (whose node atom is
                // checked under [safe] too), then num_free free-var terms.
                let mut p = term_byte_width_with_limits(payload, module_at, limits)?; // past module atom
                p = term_byte_width_with_limits(payload, p, limits)?; // past old_index
                p = term_byte_width_with_limits(payload, p, limits)?; // past old_uniq
                stack.push(p); // creator pid -- node atom must pass [safe]
                p = term_byte_width_with_limits(payload, p, limits)?; // past pid
                push_sequential(&mut stack, p, num_free, payload, limits)?;
            }
            TAG_LOCAL_EXT => { /* extension; no known child terms */ }
            TAG_COMPRESSED => {
                let (inflated, _end) = inflate_compressed_payload(payload, rest, limits)?;
                walk_atoms(&inflated, limits, on_atom)?;
            }
            _other => {
                // Unknown tag: treat as a decode error.
                return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
            }
        }
    }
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
    buf.get(pos..pos + len)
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

/// Push `count` sequential child-term positions onto `stack`, skipping
/// over the raw ETF bytes for each completed term.
///
/// This is the prescan equivalent of the full decoder's child-list expansion.
/// We need accurate byte-width for each completed term so we can locate the
/// next sibling.  Rather than implement a full width-calculator here, we push
/// the first child at `start` and note that `count - 1` follow-on children
/// will be pushed during the processing of each predecessor.
///
/// For the prescan's purpose it is sufficient to push the *start* of the first
/// child and then push the *start of the next sibling* for each subsequent
/// child as we process them in the main loop.  But computing exact widths
/// requires a second pass.
///
/// Simpler and correct alternative: push `count` entries, all pointing to the
/// *same* starting byte, and handle the byte advancement inside the match arm.
/// This doesn't work for sequential children either.
///
/// The cleanest correct approach is: push the first child offset and let the
/// main loop discover children recursively. For containers we push `count`
/// *separate* positions by computing the byte-width of each term.
///
/// We use a simple byte-width function for this.
fn push_sequential(
    stack: &mut Vec<usize>,
    start: usize,
    count: usize,
    payload: &[u8],
    limits: DecodeLimits,
) -> Result<(), EtfError> {
    if count == 0 {
        return Ok(());
    }
    let mut pos = start;
    for _ in 0..count {
        if pos >= payload.len() {
            return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
        }
        stack.push(pos);
        pos = term_byte_width_with_limits(payload, pos, limits)?;
    }
    Ok(())
}

/// Return the position of the byte immediately following the term that starts
/// at `pos` in `payload`.
///
/// This is a byte-level width calculator for ETF terms.  It does not validate
/// the contents deeply -- just enough to know how many bytes to skip.
fn term_byte_width_with_limits(
    payload: &[u8],
    pos: usize,
    limits: DecodeLimits,
) -> Result<usize, EtfError> {
    term_byte_width_with_policy(payload, pos, limits, false)
}

/// Width one term while optionally applying `enif_binary_to_term`'s stricter
/// compressed-term rule. The ordinary Erlang decoder accepts compressed ETF;
/// the NIF API rejects `COMPRESSED_EXT` at every nested position.
fn term_byte_width_with_policy(
    payload: &[u8],
    pos: usize,
    limits: DecodeLimits,
    reject_compressed: bool,
) -> Result<usize, EtfError> {
    term_byte_width_with_depth(
        payload,
        pos,
        limits,
        reject_compressed,
        limits.max_depth.saturating_add(1),
    )
}

/// Width one term with an explicit recursion budget.
///
/// The iterative depth validator calls this while skipping typed fields, so
/// those otherwise-semantic children cannot hide an unbounded recursive width
/// walk. `remaining_depth` includes the current term; container children spend
/// one unit, matching the direct decoder's `read_term(depth - 1)` convention.
fn term_byte_width_with_depth(
    payload: &[u8],
    pos: usize,
    limits: DecodeLimits,
    reject_compressed: bool,
    remaining_depth: u32,
) -> Result<usize, EtfError> {
    term_byte_width_with_budgets(
        payload,
        pos,
        limits,
        reject_compressed,
        remaining_depth,
        STRUCTURAL_WIDTH_DEPTH_CAP,
    )
}

fn term_byte_width_with_budgets(
    payload: &[u8],
    pos: usize,
    limits: DecodeLimits,
    reject_compressed: bool,
    remaining_depth: u32,
    structural_calls_left: u32,
) -> Result<usize, EtfError> {
    if structural_calls_left == 0 {
        return Err(EtfError::DepthLimitExceeded {
            depth: STRUCTURAL_WIDTH_DEPTH_CAP.saturating_add(1),
            max: STRUCTURAL_WIDTH_DEPTH_CAP,
        });
    }
    if remaining_depth == 0 {
        return Err(EtfError::DepthLimitExceeded {
            depth: limits.max_depth.saturating_add(1),
            max: limits.max_depth,
        });
    }
    if pos >= payload.len() {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    let tag = payload[pos];
    let rest = pos + 1;
    let child_depth = remaining_depth - 1;
    let child_structural_calls = structural_calls_left - 1;
    match tag {
        TAG_NIL_EXT => Ok(rest),
        TAG_ATOM_CACHE_REF => Ok(rest + 1),
        TAG_SMALL_INTEGER_EXT => Ok(rest + 1),
        TAG_INTEGER_EXT => Ok(rest + 4),
        TAG_FLOAT_EXT => Ok(rest + 31),
        TAG_NEW_FLOAT_EXT => Ok(rest + 8),
        TAG_BIT_BINARY_EXT => {
            let len = read_u32(payload, rest)? as usize;
            Ok(rest + 4 + 1 + len) // 4-byte len + bits + data
        }
        TAG_SMALL_BIG_EXT => {
            let n = read_u8(payload, rest)? as usize;
            Ok(rest + 1 + 1 + n) // n + sign + n digits
        }
        TAG_LARGE_BIG_EXT => {
            let n = read_u32(payload, rest)? as usize;
            Ok(rest + 4 + 1 + n) // n + sign + n digits
        }
        TAG_ATOM_EXT => {
            let len = read_u16(payload, rest)? as usize;
            Ok(rest + 2 + len)
        }
        TAG_SMALL_ATOM_EXT => {
            let len = read_u8(payload, rest)? as usize;
            Ok(rest + 1 + len)
        }
        TAG_ATOM_UTF8_EXT => {
            let len = read_u16(payload, rest)? as usize;
            Ok(rest + 2 + len)
        }
        TAG_SMALL_ATOM_UTF8_EXT => {
            let len = read_u8(payload, rest)? as usize;
            Ok(rest + 1 + len)
        }
        TAG_BINARY_EXT => {
            let len = read_u32(payload, rest)? as usize;
            Ok(rest + 4 + len)
        }
        TAG_STRING_EXT => {
            let len = read_u16(payload, rest)? as usize;
            Ok(rest + 2 + len)
        }
        TAG_SMALL_TUPLE_EXT => {
            let arity = read_u8(payload, rest)? as usize;
            let mut p = rest + 1;
            for _ in 0..arity {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_LARGE_TUPLE_EXT => {
            let arity = read_u32(payload, rest)? as usize;
            let mut p = rest + 4;
            for _ in 0..arity {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_LIST_EXT => {
            let len = read_u32(payload, rest)? as usize;
            let mut p = rest + 4;
            for _ in 0..len + 1 {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_MAP_EXT => {
            let arity = read_u32(payload, rest)? as usize;
            let mut p = rest + 4;
            for _ in 0..arity * 2 {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_RECORD_EXT => {
            let field_count = read_u32(payload, rest)? as usize;
            let typed_count = field_count
                .checked_add(2)
                .ok_or(EtfError::Decode(erly_etf::DecodeError::Truncated))?;
            let mut p = rest + 5;
            // Module, record name, and field names are atom-typed fields read
            // at the record's semantic depth. Structural recursion still
            // spends budget because sizing deliberately remains generic.
            for _ in 0..typed_count {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    remaining_depth,
                    child_structural_calls,
                )?;
            }
            for _ in 0..field_count {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_PID_EXT => {
            // node atom + 4-byte id + 4-byte serial + 1-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 4 + 4 + 1)
        }
        TAG_NEW_PID_EXT => {
            // node atom + 4-byte id + 4-byte serial + 4-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 4 + 4 + 4)
        }
        TAG_PORT_EXT => {
            // node atom + 4-byte id + 1-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 4 + 1)
        }
        TAG_NEW_PORT_EXT => {
            // node atom + 4-byte id + 4-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 4 + 4)
        }
        TAG_V4_PORT_EXT => {
            // node atom + 8-byte id + 4-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 8 + 4)
        }
        TAG_REFERENCE_EXT => {
            // node atom + 2-byte id + 1-byte creation
            let node_end = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 2 + 1)
        }
        TAG_NEW_REFERENCE_EXT => {
            let id_len = read_u16(payload, rest)? as usize;
            // 2-byte len + node atom + 1-byte creation + id_len*4 ids
            let node_end = term_byte_width_with_budgets(
                payload,
                rest + 2,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 1 + id_len * 4)
        }
        TAG_NEWER_REFERENCE_EXT => {
            let id_len = read_u16(payload, rest)? as usize;
            // 2-byte len + node atom + 4-byte creation + id_len*4 ids
            let node_end = term_byte_width_with_budgets(
                payload,
                rest + 2,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(node_end + 4 + id_len * 4)
        }
        TAG_EXPORT_EXT => {
            // module atom + function atom + arity (SMALL_INTEGER_EXT = 2 bytes)
            let p1 = term_byte_width_with_budgets(
                payload,
                rest,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            let p2 = term_byte_width_with_budgets(
                payload,
                p1,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            let p3 = term_byte_width_with_budgets(
                payload,
                p2,
                limits,
                reject_compressed,
                child_depth,
                child_structural_calls,
            )?;
            Ok(p3)
        }
        TAG_FUN_EXT => {
            // Complex variable-length; not deeply scanned (also rejected by
            // etf_to_dream_unindexed). Return an error to signal unscannable.
            Err(EtfError::UnsupportedTermShape {
                reason: "FUN_EXT width not scannable in safe prescan",
            })
        }
        TAG_NEW_FUN_EXT => {
            // OTP ignores the size field because releases since OTP 23 have
            // sometimes encoded it too large. Walk the self-describing body so
            // safe-mode sibling navigation agrees with the real decoder.
            let num_free = read_u32(payload, rest + 4 + 1 + 16 + 4)? as usize;
            if num_free > 255 {
                return Err(EtfError::WireLimitExceeded {
                    field: "NEW_FUN_EXT num_free",
                    value: num_free as u64,
                    max: 255,
                });
            }
            let mut p = rest + 4 + 1 + 16 + 4 + 4;
            // Module is an atom-typed field at the fun's semantic depth.
            p = term_byte_width_with_budgets(
                payload,
                p,
                limits,
                reject_compressed,
                remaining_depth,
                child_structural_calls,
            )?;
            // old_index, old_uniq, creator pid, and free variables are decoded
            // through the enclosing fun's child depth.
            for _ in 0..num_free + 3 {
                p = term_byte_width_with_budgets(
                    payload,
                    p,
                    limits,
                    reject_compressed,
                    child_depth,
                    child_structural_calls,
                )?;
            }
            Ok(p)
        }
        TAG_LOCAL_EXT => Err(EtfError::UnsupportedTermShape {
            reason: "unscannable tag in safe prescan",
        }),
        TAG_COMPRESSED => {
            if reject_compressed {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "COMPRESSED_EXT is not accepted by enif_binary_to_term",
                });
            }
            let (inflated, end) = inflate_compressed_payload(payload, rest, limits)?;
            // Sizing is a no-side-effect structural pass. Validate that the
            // inflated bytes contain a complete first term before a caller can
            // enter the stateful decoder (which may report EXPORT_EXT hooks).
            term_byte_width_with_budgets(
                &inflated,
                0,
                limits,
                false,
                remaining_depth,
                child_structural_calls,
            )?;
            Ok(end)
        }
        _other => Err(EtfError::Decode(erly_etf::DecodeError::Truncated)),
    }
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
pub fn term_to_binary_opts(term: &Term, minor_version: MinorVersion) -> Result<Vec<u8>, EtfError> {
    crate::encode::term_to_binary(term, minor_version)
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
/// OTP's `binary_to_term/1` semantics.  A missing version prefix or truncated
/// term is still a hard error (`badarg`).
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1` ->
/// `dec_term`; OTP ignores the remaining bytes after a successful decode.
pub fn binary_to_term(bytes: &[u8]) -> Result<Term, EtfError> {
    decode_one_term_from_prefix(bytes)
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
pub fn binary_to_term_used_with_opts(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<(Term, usize), EtfError> {
    validate_decode_options(bytes, safe, atom_table, limits)?;
    decode_one_term_used_from_prefix(bytes)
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
    validate_decode_options(bytes, false, atom_table, limits)?;
    crate::decode::binary_to_term_used_trusted_with_hooks(bytes, atom_hook, hook)
}

/// Run the trusted ordered-hook decoder after the caller has already validated
/// and sliced one complete structural prefix with
/// [`external_term_prefix_len_with_opts`].
#[doc(hidden)]
pub fn binary_to_term_used_structurally_validated_trusted_with_hooks(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&Atom) -> bool,
    hook: &mut dyn FnMut(Atom, Atom, u32),
) -> Result<(Term, usize), EtfError> {
    crate::decode::binary_to_term_used_trusted_with_hooks(bytes, atom_hook, hook)
}

/// Return the exact byte length of the first version-prefixed ETF term while
/// applying DREAM's defensive decode limits to that term alone.
///
/// Trailing bytes are deliberately outside the size bound. This is the sizing
/// contract used by `enif_binary_to_term`: ERTS validates and decodes one term,
/// reports its consumed prefix, and ignores the rest of the input binary.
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
    // NIF decoding rejects compressed tags before zlib work. The subsequent
    // policy-aware width pass also checks tag-bearing subfields that the
    // iterative container-depth traversal skips over.
    check_depth_with_policy(payload, limits, true)?;
    let payload_end = term_byte_width_with_policy(payload, 0, limits, true)?;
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
/// - `limits`: depth and size caps. Enforced before the full decode; a payload
///   whose raw byte size exceeds `limits.max_size_bytes` is rejected without
///   decode. The depth cap is enforced by the direct decoder's legacy
///   1024-level ceiling together with DREAM's configured depth check.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_2`;
/// `ERTS_DIST_EXT_BTT_SAFE` guard; `dest_len > 32*1024*1024` compressed-size
/// guard.
pub fn binary_to_term_with_opts(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<Term, EtfError> {
    validate_decode_options(bytes, safe, atom_table, limits)?;
    decode_one_term_from_prefix(bytes)
}

fn validate_decode_options(
    bytes: &[u8],
    safe: bool,
    atom_table: &AtomTable,
    limits: DecodeLimits,
) -> Result<(), EtfError> {
    // Minimum valid payload: 1 version byte + 1 tag byte.
    if bytes.is_empty() {
        return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
    }
    // Size cap: apply to the raw payload (including the version byte) before
    // any work.  OTP applies the analogous 32 MB cap to compressed payloads;
    // we generalise it to the full raw payload to bound allocations early.
    let payload_size = bytes.len();
    if payload_size > limits.max_size_bytes {
        return Err(EtfError::SizeLimitExceeded {
            size: payload_size,
            max: limits.max_size_bytes,
        });
    }

    // This pass also validates a compressed term's declared inflated size.
    // The direct decoder retains its separate hard cap of 1024 levels, so a
    // configured value above that does not weaken its stack-safety bound.
    let payload = if bytes.len() > 1 { &bytes[1..] } else { &[] };
    check_depth(payload, limits)?;

    // Safe-mode atom prescan: must run BEFORE the full decode so that no new
    // atoms are interned. The direct decoder interns canonical symbols while
    // decoding, which cannot be undone afterward. The prescan catches all atom
    // tags and rejects if any name is absent from `atom_table`.
    //
    // OTP source: `external.c` `binary_to_term_2` atom tag handling with
    // `ERTS_DIST_EXT_BTT_SAFE` set.
    if safe {
        prescan_atoms_safe_with_limits(payload, atom_table, limits)?;
    }

    Ok(())
}

/// Count container nesting without constructing a term.
fn check_depth(payload: &[u8], limits: DecodeLimits) -> Result<(), EtfError> {
    check_depth_with_policy(payload, limits, false)
}

fn check_depth_with_policy(
    payload: &[u8],
    limits: DecodeLimits,
    reject_compressed: bool,
) -> Result<(), EtfError> {
    // Stack of (remaining_children_at_this_level).
    // We push when entering a container, pop when a container is exhausted.
    let mut depth_stack: Vec<usize> = Vec::new();
    let mut pos = 0;

    // Tracks the children remaining at the current depth level.
    let mut remaining: usize = 1; // the outermost term

    while remaining > 0 || !depth_stack.is_empty() {
        if remaining == 0 {
            // Pop the parent level.
            remaining = depth_stack.pop().unwrap_or(0);
            continue;
        }
        if pos >= payload.len() {
            return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
        }

        let tag = payload[pos];
        let rest = pos + 1;
        remaining -= 1;

        match tag {
            TAG_SMALL_TUPLE_EXT => {
                let arity = read_u8(payload, rest)? as usize;
                pos = rest + 1;
                if arity > 0 {
                    let new_depth = depth_stack.len() as u32 + 1;
                    if new_depth > limits.max_depth {
                        return Err(EtfError::DepthLimitExceeded {
                            depth: new_depth,
                            max: limits.max_depth,
                        });
                    }
                    depth_stack.push(remaining);
                    remaining = arity;
                }
                continue;
            }
            TAG_LARGE_TUPLE_EXT => {
                let arity = read_u32(payload, rest)? as usize;
                pos = rest + 4;
                if arity > 0 {
                    let new_depth = depth_stack.len() as u32 + 1;
                    if new_depth > limits.max_depth {
                        return Err(EtfError::DepthLimitExceeded {
                            depth: new_depth,
                            max: limits.max_depth,
                        });
                    }
                    depth_stack.push(remaining);
                    remaining = arity;
                }
                continue;
            }
            TAG_LIST_EXT => {
                let len = read_u32(payload, rest)? as usize;
                pos = rest + 4;
                if len > 0 {
                    let new_depth = depth_stack.len() as u32 + 1;
                    if new_depth > limits.max_depth {
                        return Err(EtfError::DepthLimitExceeded {
                            depth: new_depth,
                            max: limits.max_depth,
                        });
                    }
                    depth_stack.push(remaining);
                    remaining = len + 1; // + 1 for the tail term
                }
                continue;
            }
            TAG_MAP_EXT => {
                let arity = read_u32(payload, rest)? as usize;
                pos = rest + 4;
                if arity > 0 {
                    let new_depth = depth_stack.len() as u32 + 1;
                    if new_depth > limits.max_depth {
                        return Err(EtfError::DepthLimitExceeded {
                            depth: new_depth,
                            max: limits.max_depth,
                        });
                    }
                    depth_stack.push(remaining);
                    remaining = arity * 2;
                }
                continue;
            }
            TAG_RECORD_EXT => {
                let field_count = read_u32(payload, rest)? as usize;
                let mut values_at = rest + 5;
                // Module, record name, and field names are atoms read outside
                // the recursive value decoder.
                for _ in 0..field_count.saturating_add(2) {
                    values_at = term_byte_width_with_depth(
                        payload,
                        values_at,
                        limits,
                        reject_compressed,
                        limits
                            .max_depth
                            .saturating_sub(depth_stack.len() as u32)
                            .saturating_add(1),
                    )?;
                }
                pos = values_at;
                if field_count > 0 {
                    let new_depth = depth_stack.len() as u32 + 1;
                    if new_depth > limits.max_depth {
                        return Err(EtfError::DepthLimitExceeded {
                            depth: new_depth,
                            max: limits.max_depth,
                        });
                    }
                    depth_stack.push(remaining);
                    remaining = field_count;
                }
                continue;
            }
            TAG_NEW_FUN_EXT => {
                let num_free = read_u32(payload, rest + 4 + 1 + 16 + 4)? as usize;
                if num_free > 255 {
                    return Err(EtfError::WireLimitExceeded {
                        field: "NEW_FUN_EXT num_free",
                        value: num_free as u64,
                        max: 255,
                    });
                }
                let mut nested_at = rest + 4 + 1 + 16 + 4 + 4;
                let new_depth = depth_stack.len() as u32 + 1;
                if new_depth > limits.max_depth {
                    return Err(EtfError::DepthLimitExceeded {
                        depth: new_depth,
                        max: limits.max_depth,
                    });
                }
                // Module is read directly at the fun's depth. OldIndex and
                // OldUniq now use generic `dec_term`-equivalent decoding at
                // the same child depth as creator pid and free variables.
                nested_at = term_byte_width_with_depth(
                    payload,
                    nested_at,
                    limits,
                    reject_compressed,
                    limits
                        .max_depth
                        .saturating_sub(depth_stack.len() as u32)
                        .saturating_add(1),
                )?;
                for _ in 0..2 {
                    nested_at = term_byte_width_with_depth(
                        payload,
                        nested_at,
                        limits,
                        reject_compressed,
                        limits.max_depth.saturating_sub(new_depth).saturating_add(1),
                    )?;
                }
                pos = nested_at;
                let child_count = num_free + 1;
                depth_stack.push(remaining);
                remaining = child_count;
                continue;
            }
            TAG_COMPRESSED => {
                if reject_compressed {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "COMPRESSED_EXT is not accepted by enif_binary_to_term",
                    });
                }
                let (inflated, end) = inflate_compressed_payload(payload, rest, limits)?;
                term_byte_width_with_depth(
                    &inflated,
                    0,
                    limits,
                    false,
                    limits
                        .max_depth
                        .saturating_sub(depth_stack.len() as u32)
                        .saturating_add(1),
                )?;
                pos = end;
                continue;
            }
            _ => {}
        }

        // Leaf or complex term: advance position by byte width.
        pos = term_byte_width_with_depth(
            payload,
            pos,
            limits,
            reject_compressed,
            limits
                .max_depth
                .saturating_sub(depth_stack.len() as u32)
                .saturating_add(1),
        )?;
        if pos > payload.len() {
            return Err(EtfError::Decode(erly_etf::DecodeError::Truncated));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprView, Term};

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn small_atom_bytes(name: &[u8]) -> Vec<u8> {
        let mut bytes = vec![TAG_SMALL_ATOM_UTF8_EXT, name.len() as u8];
        bytes.extend_from_slice(name);
        bytes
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
    /// OTP probed (29.0.1): `term_to_binary(<<5:3>>)` =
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
    /// The golden byte vector is the OTP-29.0.1 differential. A port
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
        let term = Term::port(DreamPort::new(erl_port));
        let bytes = term_to_binary(&term).unwrap();
        // OTP-29.0.1 golden for #Port<0.5> on nonode@nohost (creation 0).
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
    /// emit NEW_PID_EXT (tag 88) byte-for-byte as OTP 29.0.1 does.
    ///
    /// OTP source: `erts/emulator/beam/external.c` enc_term PID path
    /// (`case PID_DEF: *ep++ = NEW_PID_EXT; ... enc_atom(sysname);
    /// put_int32(num); put_int32(ser); put_int32(creation)`). The
    /// `DFLAG_V4_NC`/big-creation modern shape is NEW_PID_EXT with a
    /// 4-byte creation; the legacy PID_EXT (103) is decode-only.
    ///
    /// Golden bytes are the OTP-29.0.1 differential. `self()` on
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
        let term = Term::pid(DreamPid::new(ErlPid::new(node, 10, 0, 0)));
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
    /// byte-for-byte as OTP 29.0.1 does.
    ///
    /// OTP source: `erts/emulator/beam/external.c` enc_term REF path
    /// (`*ep++ = NEWER_REFERENCE_EXT; put_int16(ref_no_numbers);
    /// enc_atom(sysname); put_int32(creation); for each: put_int32(num)`).
    /// Modern refs carry 3 id words; legacy NEW_REFERENCE_EXT (114) and
    /// REFERENCE_EXT (101) are decode-only.
    ///
    /// Golden bytes mirror the OTP-29.0.1 differential for a 3-word ref on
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
        let term = Term::reference(DreamRef::new(erl_ref));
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

    /// External `fun M:F/A` round-trips through the full codec, emitting
    /// EXPORT_EXT (tag 113).
    ///
    /// The golden byte vector is the OTP-29.0.1 differential:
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
        let creator = DreamPid::new(erly_symbols::Pid::new(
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
        assert_eq!(
            binary_to_term(&bytes).unwrap(),
            term,
            "local fun round-trip"
        );
    }

    #[test]
    fn new_fun_rejects_more_than_otp_max_arg_free_vars() {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid};
        let module = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::new(erly_symbols::Pid::new(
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
        let creator = DreamPid::new(erly_symbols::Pid::new(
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
        let creator = DreamPid::new(erly_symbols::Pid::new(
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
    // binary_to_term/2 [safe] -- DIFFERENTIAL against OTP 29.0.1
    //
    // The byte vectors below are captured verbatim from the mise.toml-pinned
    // `erl` (29.0.1) via `term_to_binary/1`, and the [safe] accept/reject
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
    /// OTP 29.0.1: `term_to_binary({ok,[1,2,3]})`.
    const PLAIN_OK_LIST: &[u8] = &[131, 104, 2, 119, 2, 111, 107, 107, 0, 3, 1, 2, 3];

    /// `some_known_atom_qqq` -- a single-atom payload (SMALL_ATOM_UTF8 / ATOM).
    /// OTP 29.0.1: `term_to_binary(some_known_atom_qqq)`.
    const ATOM_ONLY: &[u8] = &[
        131, 119, 19, 115, 111, 109, 101, 95, 107, 110, 111, 119, 110, 95, 97, 116, 111, 109, 95,
        113, 113, 113,
    ];

    /// `fun() -> 99 end` from a compiled module -- NEW_FUN_EXT (tag 112).
    /// Atoms carried: `mymod_safe_test` (module), `nonode@nohost` (creator pid
    /// node). The captured env is `[99]`, a plain integer (no extra atoms).
    /// OTP 29.0.1: `term_to_binary(mymod_safe_test:mk(99))`.
    /// OTP 29.0.1: `binary_to_term(<this>, [safe])` -> `#Fun<...>` (NOT badarg).
    const COMPILED_FUN: &[u8] = &[
        131, 112, 0, 0, 0, 83, 0, 9, 147, 67, 152, 166, 222, 199, 7, 254, 53, 67, 210, 25, 220,
        113, 251, 0, 0, 0, 0, 0, 0, 0, 1, 119, 15, 109, 121, 109, 111, 100, 95, 115, 97, 102, 101,
        95, 116, 101, 115, 116, 97, 0, 98, 0, 76, 154, 28, 88, 119, 13, 110, 111, 110, 111, 100,
        101, 64, 110, 111, 104, 111, 115, 116, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 97, 99,
    ];

    /// `fun erlang:length/1` -- EXPORT_EXT (tag 113). Atoms: `erlang`, `length`.
    /// OTP 29.0.1: `term_to_binary(fun erlang:length/1)`; both atoms always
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
    /// OTP 29.0.1 differential: `binary_to_term(<fun>, [safe])` -> `#Fun<...>`.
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
        let at = make_atom_table();
        at.intern("ok").unwrap();
        let term = atom("ok");
        let bytes = term_to_binary(&term).unwrap();
        let result = binary_to_term_with_opts(&bytes, false, &at, DecodeLimits::default());
        assert!(result.is_ok(), "normal term must pass default limits");
    }
}
