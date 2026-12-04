use crate::disk_log::segment::LOGMAGIC;

/// Returns `true` if `bytes` look like a `disk_log` internal-format segment
/// file (halt-log or wrap-log segment).
///
/// # Structural check
///
/// The segment file header (`disk_log.hrl`):
///
/// ```text
/// bytes[0..4]  -- ?LOGMAGIC = <<1,2,3,4>> = 0x0102_0304
/// bytes[4..8]  -- Status: ?CLOSED (0x6358_4d0b) or ?OPENED (0x0607_0809)
/// ```
///
/// The probe checks bytes 0-3 against `?LOGMAGIC`. Minimum probe length:
/// 4 bytes.
///
/// Note: ETS snapshot files (`crate::ets`, feature-gated) are also
/// disk_log segment files (the snapshot format wraps disk_log for its
/// outer framing). Both `crate::disk_log::probe` and `crate::ets::probe`
/// return `true` for ETS snapshot bytes. The disk_log magic is
/// sufficient for the probe; distinguishing between raw disk_log and
/// ETS snapshot is parse territory (the ETS header is the first
/// disk_log entry).
///
/// # False positives and negatives
///
/// False positives: any 4-byte sequence `[0x01, 0x02, 0x03, 0x04]` at the
/// start of a file. In practice no other erly format uses this prefix.
///
/// False negatives: inputs shorter than 4 bytes probe `false`.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // ?LOGMAGIC = <<1,2,3,4>> per disk_log.hrl:47; the byte spelling
    // is owned by the segment parser.
    bytes[0..LOGMAGIC.len()] == LOGMAGIC
}
