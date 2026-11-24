//! Cheap byte-level check for Gleam `.cache` framing.

/// Longest module or package name [`probe`] treats as plausible, in bytes.
pub const MAX_PROBE_NAME_LEN: u64 = 4096;

/// Minimum bytes occupied by the remaining 13 fields of `ModuleInterface`
/// after `name`, `origin`, and `package`.
///
/// Even an empty module carries: four map lengths (4 bytes), `line_numbers`
/// (`line_starts` length + `length: u32` + `mapping` length = 6 bytes),
/// `src_path` length (1 byte), `is_internal` (1 byte), `warnings` length
/// (1 byte), `minimum_required_version` (`"0.0.0"` = 6 bytes),
/// `type_aliases` length (1 byte), `documentation` length (1 byte),
/// `contains_echo` (1 byte), and `references` (6 collection lengths =
/// 6 bytes) -- at least 28 bytes in total.
const MIN_TRAILING_INTERFACE_BYTES: usize = 16;

/// Returns `true` if `bytes` look like a Gleam `.cache` file.
///
/// # Structural check
///
/// A cache is a `bitcode::serialize` encoding of a single `ModuleInterface`,
/// whose first three fields are emitted in declaration order:
///
/// ```text
/// name:    String  // 1-element LengthEncoder + UTF-8 module path
/// origin:  Origin  // 1-element VariantEncoder: single byte 0..=2
/// package: String  // 1-element LengthEncoder + UTF-8 package name
/// ```
///
/// Because `ModuleInterface` is the root value (`length = 1`), `bitcode`
/// skips multi-element byte packing on each of those three scalar headers:
///
/// - A single-element `LengthEncoder` writes `[len as u8]` for `len < 255`,
///   or `255` followed by `IntEncoder<usize>` (`[6, 255]` for `255`, or
///   `[4, lo, hi]` for `256..=65535`).
/// - A single-element `VariantEncoder` writes one byte `0..=2` (`Src`,
///   `Test`, `Dev`).
/// - `U8CharEncoder` writes the raw UTF-8 bytes with no further packing.
///
/// The probe checks:
///
/// 1. `name` has length `1..=MAX_PROBE_NAME_LEN` and is a valid Gleam
///    module path: `/`-separated non-empty segments matching
///    `[a-z][a-z0-9_]*`.
/// 2. `origin` is `0`, `1`, or `2`.
/// 3. `package` has length `1..=MAX_PROBE_NAME_LEN` and is a valid non-empty
///    Gleam package name matching `[a-z][a-z0-9_]*`.
/// 4. Enough bytes remain after `package` to hold the minimal framing of
///    the remaining `ModuleInterface` fields.
///
/// No allocation, no decoding past the third field.
///
/// # False positives and negatives
///
/// False positives: a file that happens to begin with a `bitcode` string
/// length, a lowercase Gleam module path, a `0..=2` byte, a second `bitcode`
/// string length, a lowercase Gleam package name, and at least 16 trailing
/// bytes. Those constraints exclude BEAM/IFF, ETF (`0x83`), `.abstr`, gzip,
/// crash dumps, DETS, disk_log, ASCII config/source text, and pre-1.19
/// Cap'n Proto and `bincode` caches (where `bincode`'s 8-byte little-endian
/// length leaves NUL bytes immediately after the first length byte). The
/// probe is a router, not a validator -- [`crate::gleam_cache::parse`] is what decides.
///
/// False negatives: none for caches Gleam writes whose module and package
/// names do not exceed [`MAX_PROBE_NAME_LEN`] bytes.
///
/// # Never panics
#[must_use]
pub fn probe(bytes: &[u8]) -> bool {
    let Some((name_len, name_start)) = read_single_length(bytes, 0) else {
        return false;
    };
    let Some(name_end) = name_start.checked_add(name_len) else {
        return false;
    };
    let Some(name) = bytes.get(name_start..name_end) else {
        return false;
    };
    if !is_gleam_module_path(name) {
        return false;
    }

    let Some(&origin) = bytes.get(name_end) else {
        return false;
    };
    if origin > 2 {
        return false;
    }

    let Some((package_len, package_start)) = read_single_length(bytes, name_end + 1) else {
        return false;
    };
    let Some(package_end) = package_start.checked_add(package_len) else {
        return false;
    };
    let Some(package) = bytes.get(package_start..package_end) else {
        return false;
    };
    if !is_gleam_ident_segment(package) {
        return false;
    }

    let Some(remaining) = bytes.len().checked_sub(package_end) else {
        return false;
    };
    remaining >= MIN_TRAILING_INTERFACE_BYTES
}

/// Read a single-element `bitcode` `LengthEncoder` output in
/// `1..=MAX_PROBE_NAME_LEN` at `offset`, returning `(length, next_offset)`.
fn read_single_length(bytes: &[u8], offset: usize) -> Option<(usize, usize)> {
    let &small = bytes.get(offset)?;
    if small == 0 {
        return None;
    }
    if small < 255 {
        return Some((usize::from(small), offset.checked_add(1)?));
    }

    // `small == 255`: followed by `IntEncoder<usize>` (`u64` wire type) for
    // 1 element. `Packing::_8` writes tag `6` + 1 byte (only `255` is valid
    // here); `Packing::_16` writes tag `4` + 2 little-endian bytes.
    let &packing = bytes.get(offset.checked_add(1)?)?;
    match packing {
        6 => {
            let &val = bytes.get(offset.checked_add(2)?)?;
            if val != 255 {
                return None;
            }
            Some((255, offset.checked_add(3)?))
        }
        4 => {
            let lo = *bytes.get(offset.checked_add(2)?)?;
            let hi = *bytes.get(offset.checked_add(3)?)?;
            let val = u16::from_le_bytes([lo, hi]);
            if val < 256 || u64::from(val) > MAX_PROBE_NAME_LEN {
                return None;
            }
            Some((usize::from(val), offset.checked_add(4)?))
        }
        _ => None,
    }
}

/// True when `bytes` is one or more `/`-separated Gleam identifier segments
/// (`[a-z][a-z0-9_]*`).
fn is_gleam_module_path(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.split(|&b| b == b'/').all(is_gleam_ident_segment)
}

/// True when `segment` matches `[a-z][a-z0-9_]*`.
fn is_gleam_ident_segment(segment: &[u8]) -> bool {
    let Some((&first, rest)) = segment.split_first() else {
        return false;
    };
    first.is_ascii_lowercase()
        && rest
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}
