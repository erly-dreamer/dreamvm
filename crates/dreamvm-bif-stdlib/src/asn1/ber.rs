//! Pure BER tag and length encoding helpers for `asn1rt_nif:encode_ber_tlv/1`.

/// Total encoded size for one already-sized TLV.
pub(crate) fn encoded_tlv_len(tag: u32, content_len: usize) -> Result<usize, ()> {
    encoded_tag_len(tag)
        .checked_add(encoded_length_len(content_len))
        .and_then(|header_len| header_len.checked_add(content_len))
        .ok_or(())
}

fn encoded_tag_len(tag: u32) -> usize {
    let tag_num = tag & 0xFFFF;
    if tag_num <= 30 {
        1
    } else {
        2 + (u32::BITS - tag_num.leading_zeros() - 1) as usize / 7
    }
}

fn encoded_length_len(len: usize) -> usize {
    if len < 128 {
        1
    } else {
        1 + (usize::BITS - len.leading_zeros()).div_ceil(8) as usize
    }
}

/// Encode a BER tag without a temporary segment vector.
pub(crate) fn encode_tag(tag_uint: u32, form: u8, out: &mut Vec<u8>) {
    let class_bits = ((tag_uint & 0x3_0000) >> 10) as u8;
    let tag_num = tag_uint & 0xFFFF;
    let head_byte = form | class_bits;

    if tag_num <= 30 {
        out.push(head_byte | (tag_num as u8));
    } else {
        out.push(head_byte | 0x1F);
        let mut shift = (u32::BITS - tag_num.leading_zeros() - 1) / 7 * 7;
        while shift > 0 {
            out.push((((tag_num >> shift) & 0x7F) as u8) | 0x80);
            shift -= 7;
        }
        out.push((tag_num & 0x7F) as u8);
    }
}

/// Encode a BER length field without a temporary byte vector.
pub(crate) fn encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else {
        let byte_count = (usize::BITS - len.leading_zeros()).div_ceil(8);
        out.push(byte_count as u8 | 0x80);
        for index in (0..byte_count).rev() {
            out.push((len >> (index * 8)) as u8);
        }
    }
}
