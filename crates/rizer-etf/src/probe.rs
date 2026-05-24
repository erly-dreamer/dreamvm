/// Returns `true` if `bytes` look like a valid ETF term with the version prefix.
///
/// This is the **loosest** probe in the ETF family: it returns `true` for
/// any bytes starting with the ETF version byte (`0x83`, 131 decimal,
/// `VERSION_MAGIC` in `erts/emulator/beam/external.h:line 84`) followed by
/// a byte that falls in the known ETF tag range.
///
/// Because this probe does not inspect the outermost-term shape it cannot
/// distinguish raw ETF from `rizer-cprof`, `rizer-msacc`, or
/// `rizer-boot-script` bytes -- all four families share the `0x83` prefix.
/// Use the more specific per-crate probes when the format family is known.
/// This probe is only useful when the caller wants to answer "is this any
/// ETF blob at all?" after ruling out every more-specific format.
///
/// # False positives and negatives
///
/// False positives (returns `true` for bytes that would fail full parse):
/// any two-byte prefix `0x83 T` where `T` is a valid tag byte but the rest
/// of the payload is truncated or corrupt.
///
/// False negatives: none for well-formed ETF inputs produced by the
/// `mise.toml`-pinned OTP toolchain (currently OTP 28). A `term_to_binary/1`
/// output from a newer OTP that introduces a tag outside the 70..=121 range
/// (e.g. OTP 29's `RECORD_EXT` at tag 67) will probe `false`; the range
/// widens when the pin moves and the tag table is updated.
///
/// # Never panics
///
/// `bytes` may be empty, all-zero, or arbitrarily large.
pub fn probe(bytes: &[u8]) -> bool {
    // ETF version byte: 131 decimal = 0x83.
    // Per erts/emulator/beam/external.h: #define VERSION_MAGIC 131
    if bytes.first() != Some(&0x83) {
        return false;
    }

    // Check that byte[1] looks like a plausible ETF tag.
    // We accept any tag the OTP-28 spec defines that we know about.
    // The full set from external.h (decimal values):
    //   70  NEW_FLOAT_EXT        77  BIT_BINARY_EXT      80  COMPRESSED
    //   82  ATOM_CACHE_REF       88  NEW_PID_EXT         89  NEW_PORT_EXT
    //   90  NEWER_REFERENCE_EXT  97  SMALL_INTEGER_EXT   98  INTEGER_EXT
    //   99  FLOAT_EXT           100  ATOM_EXT           101  REFERENCE_EXT
    //  103  PID_EXT             104  SMALL_TUPLE_EXT    105  LARGE_TUPLE_EXT
    //  106  NIL_EXT             107  STRING_EXT         108  LIST_EXT
    //  109  BINARY_EXT          110  SMALL_BIG_EXT      111  LARGE_BIG_EXT
    //  112  NEW_FUN_EXT         113  EXPORT_EXT         114  NEW_REFERENCE_EXT
    //  115  SMALL_ATOM_EXT      116  MAP_EXT            117  FUN_EXT
    //  118  ATOM_UTF8_EXT       119  SMALL_ATOM_UTF8_EXT 120 V4_PORT_EXT
    //  121  LOCAL_EXT
    //
    // Rather than enumerate all tags, we accept any byte in the range
    // spanned by the tag set (70..=121). The range check is deliberately
    // loose: within the ETF family, the more-specific probes provide
    // mutual exclusion; here we only need "is this plausibly ETF?".
    matches!(bytes.get(1), Some(70..=121))
}
