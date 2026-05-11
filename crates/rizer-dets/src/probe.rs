/// Returns `true` if `bytes` look like a DETS v9 file.
///
/// # Structural check (per ADR 0018)
///
/// The DETS file header layout (per `dets_v9.erl::read_file_header/2`):
///
/// ```text
/// bytes[0..4]  -- FreeList pointer (u32 big-endian)
/// bytes[4..8]  -- Cookie (u32 big-endian): ?MAGIC = 16#0abcdef
/// ```
///
/// The probe checks bytes 4-7 against `?MAGIC` (`0x00ab_cdef`, defined at
/// `dets.hrl:33`). Bytes 0-3 (the freelist pointer) are not checked -- they
/// vary per file and carry no magic value. Minimum probe length: 8 bytes.
///
/// Note: the ADR 0018 note says "bytes 0-3" for the DETS probe, but the
/// actual wire format has the magic at bytes 4-7. The implementation follows
/// the OTP source (`dets_v9.erl:474-476`), not the ADR note.
///
/// # False positives and negatives
///
/// False positives: any 8-byte sequence whose bytes 4-7 happen to equal
/// `[0x00, 0xab, 0xcd, 0xef]`. Extremely unlikely in practice; no other
/// rizer format starts with this pattern.
///
/// False negatives: inputs shorter than 8 bytes probe `false`. This is
/// acceptable per ADR 0018.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    if bytes.len() < 8 {
        return false;
    }
    // ?MAGIC = 16#0abcdef = 0x00ab_cdef, per dets.hrl:33.
    // The magic word sits at byte offset 4 as a big-endian u32.
    let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    cookie == 0x00ab_cdef
}
