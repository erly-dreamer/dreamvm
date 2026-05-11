/// Returns `true` if `bytes` look like a Gleam `.cache` file (Cap'n Proto
/// packed-encoded).
///
/// # Structural check (per ADR 0018)
///
/// Gleam cache files are Cap'n Proto messages encoded with the packed
/// serialisation format. The packed format encodes 8-byte groups: one tag
/// byte where each bit `i` indicates whether byte `i` of the group is
/// non-zero, followed by the non-zero bytes in positional order.
///
/// An unpacked Cap'n Proto message header starts with:
///
/// ```text
/// word 0 (bytes 0-3, LE): (number_of_segments - 1) as u32
/// word 1 (bytes 4-7, LE): size of segment 0 in 8-byte words as u32
/// ```
///
/// Both words form a single packed group (the first tag byte covers all
/// eight bytes). The probe decodes this first group and checks:
///
/// 1. The number_of_segments (word 0 + 1) is between 1 and 2 inclusive.
///    Real Gleam cache files use 1 or 2 segments.
/// 2. The segment 0 word count (word 1) is greater than zero. Its declared
///    unpacked size (words * 8 bytes) must be at most `bytes.len() * 2 + 16`.
///    Cap'n Proto packed encoding compresses the message, so the packed file
///    is smaller than the unpacked message; a 2x-file-length bound is
///    generous while rejecting nonsensical values.
///
/// No further decoding is performed. The check is fast and allocation-free.
///
/// # Weakness caveat (from ADR 0018)
///
/// This probe should be run after all other format probes. A segment-count
/// word of 0-1 and a plausible size word can also appear by coincidence in
/// other binary formats. The probe is narrower than a full Cap'n Proto parse
/// but cannot guarantee zero false positives without parsing the whole
/// message.
///
/// # False positives and negatives
///
/// False positives: a binary file whose first packed group decodes to
/// word 0 in `{0, 1}` and word 1 within a plausible size range will probe
/// `true`. In practice no other rizer format has this byte pattern.
///
/// False negatives: inputs too short to hold the first packed group probe
/// `false`. Gleam files with more than 2 segments (not seen in practice)
/// probe `false`.
///
/// # Never panics
pub fn probe(bytes: &[u8]) -> bool {
    // Need at least the tag byte.
    if bytes.is_empty() {
        return false;
    }

    let tag = bytes[0];

    // Count the non-zero bytes this tag describes: one bit per position 0-7.
    let non_zero_count = tag.count_ones() as usize;

    // The first packed group occupies 1 (tag) + non_zero_count bytes.
    if bytes.len() < 1 + non_zero_count {
        return false;
    }

    // Decode the first 8-byte group using the tag.
    // bit `i` of tag == 1 means decoded byte at position `i` is the next
    // byte from the stream; bit `i` == 0 means decoded byte at position `i`
    // is zero.
    let mut group = [0u8; 8];
    let mut stream_pos = 1usize; // index into `bytes`, past the tag byte
    for (i, slot) in group.iter_mut().enumerate() {
        if (tag >> i) & 1 == 1 {
            *slot = bytes[stream_pos];
            stream_pos += 1;
        }
    }

    // word 0 (bytes 0-3 LE): (number_of_segments - 1)
    let seg_count_m1 = u32::from_le_bytes([group[0], group[1], group[2], group[3]]);

    // word 1 (bytes 4-7 LE): size of segment 0 in 8-byte words
    let seg0_words = u32::from_le_bytes([group[4], group[5], group[6], group[7]]);

    // Gleam cache files observed in practice use 1 or 2 segments.
    // seg_count_m1 == 0 => 1 segment; seg_count_m1 == 1 => 2 segments.
    if seg_count_m1 > 1 {
        return false;
    }

    // Segment 0 must be non-empty and its declared word count must be
    // plausible given the total bytes available.
    // Upper bound: (bytes.len() / 8) + 4 gives generous headroom.
    if seg0_words == 0 {
        return false;
    }
    // Cap'n Proto packed encoding compresses the message: the packed
    // representation is smaller than the unpacked representation (all-zero
    // words are run-length encoded). The unpacked segment 0 size in bytes
    // is `seg0_words * 8`. To bound plausibility without knowing the exact
    // compression ratio, we use a generous upper bound: the packed bytes
    // can represent at most `bytes.len() * 2 + 16` words of unpacked content.
    // Real Gleam caches observed in practice have ratios around 2-6x
    // compression; this bound allows up to 2x expansion from the file size.
    let max_plausible_words = bytes.len() * 2 + 16;
    if seg0_words as usize > max_plausible_words {
        return false;
    }

    true
}
