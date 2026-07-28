//! OTP's Jenkins lookup2 block hash used by `LOCAL_EXT`.

const HCONST: u32 = 0x9e37_79b9;
const BYTES_PER_ITERATION: usize = 12;

#[inline]
#[allow(clippy::many_single_char_names)]
fn mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 13;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 8;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 13;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 12;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 16;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 5;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 3;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 10;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 15;
    (a, b, c)
}

pub(crate) fn block_hash(block: &[u8], seed: u32) -> u32 {
    let mut a = HCONST;
    let mut b = HCONST;
    let mut c = seed;
    let loop_end = block.len() - block.len() % BYTES_PER_ITERATION;

    for chunk in block[..loop_end].chunks_exact(BYTES_PER_ITERATION) {
        a = a.wrapping_add(u32::from_le_bytes(chunk[0..4].try_into().unwrap()));
        b = b.wrapping_add(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        c = c.wrapping_add(u32::from_le_bytes(chunk[8..12].try_into().unwrap()));
        (a, b, c) = mix(a, b, c);
    }

    let tail = &block[loop_end..];
    c = c.wrapping_add(block.len() as u32);
    if tail.len() >= 11 {
        c = c.wrapping_add((tail[10] as u32) << 24);
    }
    if tail.len() >= 10 {
        c = c.wrapping_add((tail[9] as u32) << 16);
    }
    if tail.len() >= 9 {
        c = c.wrapping_add((tail[8] as u32) << 8);
    }
    if tail.len() >= 8 {
        b = b.wrapping_add((tail[7] as u32) << 24);
    }
    if tail.len() >= 7 {
        b = b.wrapping_add((tail[6] as u32) << 16);
    }
    if tail.len() >= 6 {
        b = b.wrapping_add((tail[5] as u32) << 8);
    }
    if tail.len() >= 5 {
        b = b.wrapping_add(tail[4] as u32);
    }
    if tail.len() >= 4 {
        a = a.wrapping_add((tail[3] as u32) << 24);
    }
    if tail.len() >= 3 {
        a = a.wrapping_add((tail[2] as u32) << 16);
    }
    if tail.len() >= 2 {
        a = a.wrapping_add((tail[1] as u32) << 8);
    }
    if !tail.is_empty() {
        a = a.wrapping_add(tail[0] as u32);
    }
    mix(a, b, c).2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otp_lookup2_vectors_are_stable() {
        assert_eq!(block_hash(&[], 0), 3_175_731_469);
        assert_eq!(block_hash(b"ok", 0x1234_5678), 4_055_277_592);
        assert_eq!(
            block_hash(b"twelve bytesplus a tail", 0xa5a5_5a5a),
            2_455_413_061
        );
    }
}
