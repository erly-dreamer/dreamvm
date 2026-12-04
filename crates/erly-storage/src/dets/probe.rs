use crate::dets::header::MAGIC;

/// Returns `true` if `bytes` look like a DETS v9 file.
///
/// The DETS file header opens with a 4-byte freelist pointer
/// followed by a 4-byte magic cookie. The probe checks `bytes[4..8]`
/// against the DETS magic value `0x00ab_cdef`. Bytes 0-3 (the
/// freelist pointer) are not checked: they vary per file and carry
/// no magic value. Minimum probe length: 8 bytes.
///
/// # False positives and negatives
///
/// False positives: any 8-byte sequence whose bytes 4-7 happen to
/// equal `[0x00, 0xab, 0xcd, 0xef]`. Extremely unlikely in practice;
/// no other erly format starts with this pattern.
///
/// False negatives: inputs shorter than 8 bytes probe `false`.
///
/// # Panics
///
/// Never panics. `bytes` may be empty, all-zero, or arbitrarily
/// large.
pub fn probe(bytes: &[u8]) -> bool {
    if bytes.len() < 8 {
        return false;
    }
    // The DETS magic value sits at byte offset 4 as a big-endian u32
    // (see dets.hrl and dets_v9:read_file_header/2); the constant is
    // owned by the header parser.
    let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    cookie == MAGIC
}
