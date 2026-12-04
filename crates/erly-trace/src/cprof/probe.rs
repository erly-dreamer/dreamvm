/// Returns `true` if `bytes` look like ETF-encoded `cprof:analyse/0`,
/// `cprof:analyse/1`, or `cprof:analyse/2` output.
///
/// # Structural check
///
/// All checks are raw byte reads; no ETF decode is performed.
///
/// OTP ETF tag constants (from `erts/emulator/beam/external.h`):
/// - `VERSION_MAGIC`       = 131 (0x83)
/// - `SMALL_TUPLE_EXT`     = 104 (`'h'`)
/// - `LARGE_TUPLE_EXT`     = 105 (`'i'`); cprof never produces this, rejected
/// - `SMALL_INTEGER_EXT`   =  97 (`'a'`)
/// - `INTEGER_EXT`         =  98 (`'b'`)
/// - `SMALL_BIG_EXT`       = 110 (`'n'`)
/// - `ATOM_EXT`            = 100 (`'d'`), 2-byte length prefix
/// - `SMALL_ATOM_EXT`      = 115 (`'s'`), 1-byte length prefix
/// - `ATOM_UTF8_EXT`       = 118 (`'v'`), 2-byte length prefix
/// - `SMALL_ATOM_UTF8_EXT` = 119 (`'w'`), 1-byte length prefix
///
/// ## Two-tuple aggregate form
///
/// ```text
/// bytes[0] = 0x83                        // ETF version
/// bytes[1] = 104                         // SMALL_TUPLE_EXT
/// bytes[2] = 2                           // arity 2
/// bytes[3] = one of {97, 98, 110}        // integer tag (AllCallCount)
/// ```
///
/// ## Three-tuple single-module form
///
/// ```text
/// bytes[0] = 0x83                        // ETF version
/// bytes[1] = 104                         // SMALL_TUPLE_EXT
/// bytes[2] = 3                           // arity 3
/// bytes[3] = atom tag                    // first element: module atom
/// bytes[4..]= atom length + content      // variable; skip to second element
/// second_element_tag = one of {97,98,110} // integer tag (ModCallCount)
/// ```
///
/// The three-tuple form is distinguished from `erly-release` boot scripts (which are
/// also a 3-tuple with an atom-first element) by peeking at the **second**
/// element tag: cprof's second element is always an integer; boot-script's
/// second element is `SMALL_TUPLE_EXT` (104, the `{Name, Vsn}` pair).
///
/// # False positives and negatives
///
/// False positives: any 2-tuple `{integer, ...}` or 3-tuple
/// `{atom, integer, ...}` encoded as ETF will probe `true`, even if the
/// nested structure would fail full parse.
///
/// False negatives: `LARGE_TUPLE_EXT` (arity > 255) outer tuples are
/// rejected; these are never emitted by `cprof:analyse`.
///
/// # Mutual exclusion
///
/// Returns `false` for `crate::msacc` bytes (top-level `LIST_EXT`/`NIL_EXT`,
/// not a tuple), for `erly-release` boot-script bytes (3-tuple whose second element
/// is `SMALL_TUPLE_EXT`, not an integer), and for raw ETF bytes that start
/// with non-tuple outer terms.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    // bytes[0]: ETF version byte.
    if bytes.first() != Some(&0x83) {
        return false;
    }
    // bytes[1]: outer term tag. cprof always produces SMALL_TUPLE_EXT (104).
    if bytes.get(1) != Some(&104) {
        return false;
    }
    // bytes[2]: arity byte.
    let arity = match bytes.get(2) {
        Some(&a) => a,
        None => return false,
    };
    match arity {
        2 => {
            // Two-tuple form: {AllCallCount :: integer(), [...]}
            // First element is an integer.
            matches!(bytes.get(3), Some(97 | 98 | 110))
        }
        3 => {
            // Three-tuple form: {Mod :: atom(), ModCallCount :: integer(), [...]}
            // First element is an atom (any atom encoding). We need to skip it
            // to reach the second element and check it is an integer.
            let atom_tag = match bytes.get(3) {
                Some(&t) => t,
                None => return false,
            };
            // Compute the offset of the second element by skipping the atom.
            // Atom encodings (from external.h):
            //   ATOM_EXT (100), ATOM_UTF8_EXT (118): 2-byte big-endian length at bytes[4..6]
            //   SMALL_ATOM_EXT (115), SMALL_ATOM_UTF8_EXT (119): 1-byte length at bytes[4]
            let second_elt_offset = match atom_tag {
                100 | 118 => {
                    // 2-byte big-endian length prefix (ATOM_EXT / ATOM_UTF8_EXT).
                    let hi = match bytes.get(4) {
                        Some(&b) => b as usize,
                        None => return false,
                    };
                    let lo = match bytes.get(5) {
                        Some(&b) => b as usize,
                        None => return false,
                    };
                    let atom_len = (hi << 8) | lo;
                    6 + atom_len
                }
                115 | 119 => {
                    // 1-byte length prefix (SMALL_ATOM_EXT / SMALL_ATOM_UTF8_EXT).
                    let atom_len = match bytes.get(4) {
                        Some(&b) => b as usize,
                        None => return false,
                    };
                    5 + atom_len
                }
                // First element is not an atom at all -- not a cprof 3-tuple.
                _ => return false,
            };
            // Second element tag must be an integer to confirm cprof (not boot-script).
            // boot-script has SMALL_TUPLE_EXT (104) as its second element.
            matches!(bytes.get(second_elt_offset), Some(97 | 98 | 110))
        }
        _ => false,
    }
}
