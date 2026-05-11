/// Returns `true` if `bytes` look like a `.boot` file: an ETF-encoded
/// `{script, {Name, Vsn}, Instructions}` 3-tuple.
///
/// # Structural check (per ADR 0018)
///
/// All checks are raw byte reads; no ETF decode is performed.
///
/// OTP ETF tag constants (from `erts/emulator/beam/external.h`):
/// - `VERSION_MAGIC`       = 131 (0x83)
/// - `SMALL_TUPLE_EXT`     = 104 (`'h'`)
/// - `ATOM_EXT`            = 100 (`'d'`) -- 2-byte big-endian length prefix
/// - `SMALL_ATOM_EXT`      = 115 (`'s'`) -- 1-byte length prefix
/// - `ATOM_UTF8_EXT`       = 118 (`'v'`) -- 2-byte big-endian length prefix
/// - `SMALL_ATOM_UTF8_EXT` = 119 (`'w'`) -- 1-byte length prefix
///
/// Expected layout:
///
/// ```text
/// bytes[0] = 0x83         -- ETF version
/// bytes[1] = 104          -- SMALL_TUPLE_EXT
/// bytes[2] = 3            -- arity 3
/// bytes[3] = atom_tag     -- ATOM_EXT (100), SMALL_ATOM_EXT (115),
///                            ATOM_UTF8_EXT (118), or SMALL_ATOM_UTF8_EXT (119)
/// bytes[4..] = atom_len + atom_bytes
///                         -- must spell "script" (6 ASCII/UTF-8 bytes)
/// ```
///
/// Both the one-byte and two-byte length prefix forms are handled. A
/// `LARGE_TUPLE_EXT` (tag 105) outer is rejected; `systools_make.erl` never
/// emits arity > 255.
///
/// # Mutual exclusion
///
/// Returns `false` for `rizer-cprof` bytes:
/// - 2-tuple `{AllCallCount, [...]}`: arity is 2, not 3.
/// - 3-tuple `{Mod, ModCallCount, [...]}`: the atom name is the module name,
///   not the 6-byte literal `"script"`.
///
/// Returns `false` for `rizer-msacc` bytes (top-level is `LIST_EXT`/`NIL_EXT`).
///
/// # False positives and negatives
///
/// False positives: any ETF 3-tuple whose first element is the atom `script`
/// will probe `true`, even if the rest of the structure would fail full parse.
///
/// False negatives: a 3-tuple with `LARGE_TUPLE_EXT` (arity encoded in 4
/// bytes) outer is rejected; this encoding is never produced by `systools`.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    // bytes[0]: ETF version byte.
    if bytes.first() != Some(&0x83) {
        return false;
    }
    // bytes[1]: outer term tag -- must be SMALL_TUPLE_EXT (104).
    if bytes.get(1) != Some(&104) {
        return false;
    }
    // bytes[2]: arity -- must be exactly 3.
    if bytes.get(2) != Some(&3) {
        return false;
    }
    // bytes[3]: first element tag -- must be one of the four atom encodings.
    let atom_tag = match bytes.get(3) {
        Some(&t) => t,
        None => return false,
    };
    // Compute the offset of the atom bytes and the expected length (6 for "script").
    // Atom encodings:
    //   ATOM_EXT (100), ATOM_UTF8_EXT (118): 2-byte big-endian length at bytes[4..6]
    //   SMALL_ATOM_EXT (115), SMALL_ATOM_UTF8_EXT (119): 1-byte length at bytes[4]
    let (atom_data_offset, atom_len): (usize, usize) = match atom_tag {
        100 | 118 => {
            // 2-byte big-endian length prefix.
            let hi = match bytes.get(4) {
                Some(&b) => b as usize,
                None => return false,
            };
            let lo = match bytes.get(5) {
                Some(&b) => b as usize,
                None => return false,
            };
            (6, (hi << 8) | lo)
        }
        115 | 119 => {
            // 1-byte length prefix.
            let len = match bytes.get(4) {
                Some(&b) => b as usize,
                None => return false,
            };
            (5, len)
        }
        // First element is not an atom encoding -- not a boot script.
        _ => return false,
    };
    // The atom must be exactly 6 bytes spelling "script".
    if atom_len != 6 {
        return false;
    }
    let atom_end = atom_data_offset + 6;
    match bytes.get(atom_data_offset..atom_end) {
        Some(name) => name == b"script",
        None => false,
    }
}
