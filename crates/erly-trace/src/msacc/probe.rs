/// Returns `true` if `bytes` look like ETF-encoded `msacc:stats/0` or
/// `msacc:stats/2` output serialised via `term_to_binary/1`. The check
/// is a broad list-prefix probe and intentionally allows values that
/// fail the full parser; raw `erlang:statistics(microstate_accounting)`
/// maps (no `'$type'` marker) may pass this probe without decoding.
///
/// # Structural check
///
/// All checks are raw byte reads; no ETF decode is performed.
///
/// OTP ETF tag constants (from `erts/emulator/beam/external.h`):
/// - `VERSION_MAGIC` = 131 (0x83)
/// - `LIST_EXT`      = 108 (`'l'`)
/// - `NIL_EXT`       = 106 (`'j'`)
/// - `MAP_EXT`       = 116 (`'t'`)
///
/// The msacc top-level term is always a **proper list** of thread maps:
///
/// ```text
/// bytes[0] = 0x83   // ETF version
/// bytes[1] = 108    // LIST_EXT (non-empty list)
/// bytes[2..6]       // 4-byte big-endian list length (element count)
/// bytes[6] = 116    // MAP_EXT tag (first element is a map)
/// ```
///
/// or, for an empty msacc capture:
///
/// ```text
/// bytes[0] = 0x83   // ETF version
/// bytes[1] = 106    // NIL_EXT (empty list)
/// ```
///
/// The `LIST_EXT` path additionally checks that the first element tag
/// is `MAP_EXT` (116), confirming the "list of thread maps" shape. A
/// bare list of non-maps could otherwise produce a false positive.
///
/// # Mutual exclusion
///
/// Returns `false` for `cprof` bytes (top-level
/// `SMALL_TUPLE_EXT`), for `erly-release` boot-script bytes (top-level
/// `SMALL_TUPLE_EXT`), and for any other ETF that does not start with
/// a list outer term.
///
/// # False positives and negatives
///
/// False positives: any ETF list of maps will probe `true`, even if
/// the map contents would fail full parse.
///
/// False negatives: a zero-length-but-non-nil list encoded via
/// `LIST_EXT` decodes to its tail term, so with an empty-list tail it
/// is a valid `[]` that parses as an empty Data report -- but this
/// probe reads the tail tag where a first element would be and
/// returns `false`.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    // bytes[0]: ETF version byte.
    if bytes.first() != Some(&0x83) {
        return false;
    }
    match bytes.get(1) {
        // NIL_EXT: empty list, valid msacc capture with no threads.
        Some(&106) => true,
        // LIST_EXT: non-empty list. Check that the first element is MAP_EXT.
        // Layout: bytes[1]=108, bytes[2..6]=4-byte BE element count,
        // bytes[6]=tag of first element.
        Some(&108) => matches!(bytes.get(6), Some(&116)),
        _ => false,
    }
}
