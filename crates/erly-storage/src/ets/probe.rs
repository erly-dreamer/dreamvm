/// Returns `true` if `bytes` look like an OTP `ets:tab2file/2,3` snapshot file.
///
/// # Structural check
///
/// ETS snapshots are `disk_log` halt-logs: the outer framing is identical
/// to a `disk_log` segment file. The probe checks the first four bytes for
/// the `disk_log` segment magic (`?LOGMAGIC = <<1,2,3,4>>` from
/// `disk_log.hrl`). Minimum probe length: 4 bytes.
///
/// The `disk_log` magic is sufficient for this probe. The ETS-specific
/// header shape (the first `disk_log` entry is a tuple of `{Key, Value}`
/// pairs, starting with `{name, ...}`) is parse territory, not probe
/// territory. Both `crate::disk_log::probe` and this function return
/// `true` for the same bytes; `crate::disk_log::probe` also returns
/// `true` for ETS snapshot bytes.
///
/// # False positives and negatives
///
/// False positives: any raw `disk_log` halt-log or wrap-log segment file
/// also probes `true`. This is by design; disambiguation is parse
/// territory.
///
/// False negatives: inputs shorter than 4 bytes probe `false`.
pub fn probe(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // ?LOGMAGIC = <<1,2,3,4>> per disk_log.hrl:47.
    // ETS snapshots are disk_log halt-logs; the magic is identical.
    bytes[0] == 0x01 && bytes[1] == 0x02 && bytes[2] == 0x03 && bytes[3] == 0x04
}
