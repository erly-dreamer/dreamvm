//! Cheap byte-level check for Gleam `.cache` framing.

/// Longest module or package name [`probe`] treats as plausible, in bytes.
pub const MAX_PROBE_NAME_LEN: u64 = 4096;

/// Returns `true` if `bytes` look like a Gleam `.cache` file.
///
/// # Structural check
///
/// A cache is a `bincode` `legacy()` encoding of a module interface, whose
/// first three fields are:
///
/// ```text
/// name:    String  // u64 little-endian length, then that many UTF-8 bytes
/// origin:  enum    // u32 little-endian variant index, 0..=2
/// package: String  // u64 little-endian length, then bytes
/// ```
///
/// The probe reads exactly that much:
///
/// 1. The name length is between 1 and [`MAX_PROBE_NAME_LEN`] and the input
///    is long enough to hold the name plus the origin word plus a package
///    length word.
/// 2. The name is valid UTF-8 over the Gleam module-path alphabet:
///    lowercase ASCII letters, digits, `_`, and `/`.
/// 3. The origin discriminant is 0, 1, or 2 (`Src`, `Test`, `Dev`).
/// 4. The package length is between 1 and [`MAX_PROBE_NAME_LEN`] and fits
///    in what remains of the input.
///
/// No allocation, no decoding past the third field.
///
/// # False positives and negatives
///
/// False positives: a file that happens to begin with a small
/// little-endian length, a run of module-path characters, a zero word, and
/// another small length. The four constraints together make that unlikely
/// among the formats erly handles, but the probe is a router, not a
/// validator -- [`crate::parse`] is what decides.
///
/// False negatives: none for caches Gleam writes. Gleam module names are
/// restricted to the alphabet above by the parser, so a real cache always
/// passes. A cache for a module whose name exceeds
/// [`MAX_PROBE_NAME_LEN`] bytes would be rejected; Gleam module names come
/// from file paths and do not approach that.
///
/// # Never panics
#[must_use]
pub fn probe(bytes: &[u8]) -> bool {
    let Some(name_len) = read_u64(bytes, 0) else {
        return false;
    };
    if name_len == 0 || name_len > MAX_PROBE_NAME_LEN {
        return false;
    }
    let name_len = name_len as usize;

    let Some(name) = bytes.get(8..8 + name_len) else {
        return false;
    };
    if !name.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'/'
    }) {
        return false;
    }

    let origin_offset = 8 + name_len;
    let Some(origin) = bytes
        .get(origin_offset..origin_offset + 4)
        .and_then(|word| <[u8; 4]>::try_from(word).ok())
        .map(u32::from_le_bytes)
    else {
        return false;
    };
    if origin > 2 {
        return false;
    }

    let Some(package_len) = read_u64(bytes, origin_offset + 4) else {
        return false;
    };
    if package_len == 0 || package_len > MAX_PROBE_NAME_LEN {
        return false;
    }
    let Some(remaining) = bytes.len().checked_sub(origin_offset + 12) else {
        return false;
    };
    package_len <= remaining as u64
}

/// Read a little-endian `u64` at `offset`, or `None` if it does not fit.
fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let word = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(<[u8; 8]>::try_from(word).ok()?))
}
