/// Returns `true` if `bytes` look like a `disk_log` internal-format segment
/// file (halt-log or wrap-log segment).
///
/// # Structural check (per ADR 0018)
///
/// The segment file header (`disk_log.hrl:47`):
///
/// ```text
/// bytes[0..4]  -- ?LOGMAGIC = <<1,2,3,4>> = 0x0102_0304
/// bytes[4..8]  -- Status: ?CLOSED (0x6358_4d0b) or ?OPENED (0x0607_0809)
/// ```
///
/// The probe checks bytes 0-3 against `?LOGMAGIC`. Minimum probe length:
/// 4 bytes.
///
/// Note: `rizer-ets-snapshot` files are also disk_log segment files (the ETS
/// snapshot format wraps disk_log for its outer framing). Both
/// `rizer-disk-log::probe` and `rizer-ets-snapshot::probe` return `true` for
/// ETS snapshot bytes. Per ADR 0018, the disk_log magic is sufficient for the
/// probe; distinguishing between raw disk_log and ETS snapshot is parse
/// territory (the ETS header is the first disk_log entry).
///
/// # False positives and negatives
///
/// False positives: any 4-byte sequence `[0x01, 0x02, 0x03, 0x04]` at the
/// start of a file. In practice no other rizer format uses this prefix.
///
/// False negatives: inputs shorter than 4 bytes probe `false`.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // ?LOGMAGIC = <<1,2,3,4>> per disk_log.hrl:47.
    bytes[0] == 0x01 && bytes[1] == 0x02 && bytes[2] == 0x03 && bytes[3] == 0x04
}
