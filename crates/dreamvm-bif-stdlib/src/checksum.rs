//! Pure MD5, CRC32, and Adler-32 checksum helpers matching OTP `erl_bif_chksum.c`.

const MD5_CTX_LEN: usize = 16 + 2 * std::mem::size_of::<usize>() + 64;

/// A safe representation of OTP's native `erts_md5_state` binary.
///
/// The serialized form (`to_bytes` / `from_bytes`) uses four native-endian
/// `u32` state words, the processed byte count and buffered byte length as
/// native-endian `usize`, then the 64 pending buffer bytes. On 64-bit hosts
/// (`size_of::<usize>() == 8`) those field widths match OTP's `uint64_t` count
/// and `size_t` buffered length (whose BIFs copy the host struct wholesale);
/// on 32-bit hosts DREAM's `usize` count is narrower than OTP's `uint64_t`.
/// Contexts are opaque, host-shaped bytes and are only meaningful when field
/// widths, byte order, and layout match the producer's. The 16-byte digest
/// returned by [`Self::finalize`] is separate and portable (little-endian words).
#[derive(Clone)]
pub(crate) struct Md5Context {
    count: u64,
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: u32,
}

impl Md5Context {
    pub(crate) fn new() -> Self {
        Self {
            count: 0,
            state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476],
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    /// Serialize to OTP's native host-layout context bytes (see the type docs).
    pub(crate) fn to_bytes(&self) -> [u8; MD5_CTX_LEN] {
        let mut out = [0u8; MD5_CTX_LEN];
        let mut off = 0;
        for &s in &self.state {
            out[off..off + 4].copy_from_slice(&s.to_ne_bytes());
            off += 4;
        }
        let word = std::mem::size_of::<usize>();
        out[off..off + word].copy_from_slice(&(self.count as usize).to_ne_bytes());
        off += word;
        out[off..off + word].copy_from_slice(&(self.buf_len as usize).to_ne_bytes());
        off += word;
        out[off..].copy_from_slice(&self.buf);
        out
    }

    /// Parse OTP's native host-layout context bytes; `None` on a wrong extent
    /// or a buffered length over 64.
    pub(crate) fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != MD5_CTX_LEN {
            return None;
        }
        let state = [
            u32::from_ne_bytes(b[0..4].try_into().ok()?),
            u32::from_ne_bytes(b[4..8].try_into().ok()?),
            u32::from_ne_bytes(b[8..12].try_into().ok()?),
            u32::from_ne_bytes(b[12..16].try_into().ok()?),
        ];
        let word = std::mem::size_of::<usize>();
        let count = usize::from_ne_bytes(b[16..16 + word].try_into().ok()?) as u64;
        let buf_len = usize::from_ne_bytes(b[16 + word..16 + 2 * word].try_into().ok()?);
        if buf_len > 64 {
            return None;
        }
        let mut buf = [0u8; 64];
        buf.copy_from_slice(&b[16 + 2 * word..]);
        Some(Self {
            count,
            state,
            buf,
            buf_len: buf_len as u32,
        })
    }

    pub(crate) fn feed(&mut self, data: &[u8]) {
        let mut offset = 0;
        if self.buf_len > 0 {
            let space = 64 - self.buf_len as usize;
            if data.len() <= space {
                self.buf[self.buf_len as usize..self.buf_len as usize + data.len()]
                    .copy_from_slice(data);
                self.buf_len += data.len() as u32;
                return;
            }
            self.buf[self.buf_len as usize..].copy_from_slice(&data[..space]);
            let block = self.buf;
            self.process_block(&block);
            self.count = self.count.wrapping_add(64);
            self.buf_len = 0;
            offset = space;
        }

        while offset + 64 <= data.len() {
            let block: &[u8; 64] = data[offset..offset + 64].try_into().unwrap();
            self.process_block(block);
            self.count = self.count.wrapping_add(64);
            offset += 64;
        }

        let remaining = data.len() - offset;
        if remaining > 0 {
            self.buf[..remaining].copy_from_slice(&data[offset..]);
            self.buf_len = remaining as u32;
        }
    }

    pub(crate) fn finalize(&self) -> [u8; 16] {
        let mut ctx = self.clone();
        let total_bits = ctx.count.wrapping_add(ctx.buf_len as u64).wrapping_mul(8);

        if ctx.buf_len == 64 {
            let block = ctx.buf;
            ctx.process_block(&block);
            ctx.buf = [0u8; 64];
            ctx.buf_len = 0;
        }

        let buf_len = ctx.buf_len as usize;
        ctx.buf[buf_len] = 0x80;
        let pad_start = buf_len + 1;

        if buf_len >= 56 {
            ctx.buf[pad_start..].fill(0);
            let block = ctx.buf;
            ctx.process_block(&block);
            ctx.buf = [0u8; 64];
        } else {
            ctx.buf[pad_start..56].fill(0);
        }

        ctx.buf[56..64].copy_from_slice(&total_bits.to_le_bytes());
        let block = ctx.buf;
        ctx.process_block(&block);

        let mut out = [0u8; 16];
        for (i, &s) in ctx.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
        }
        out
    }

    fn process_block(&mut self, block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for (i, chunk) in block.chunks(4).enumerate() {
            m[i] = u32::from_le_bytes(chunk.try_into().unwrap());
        }

        let [mut a, mut b, mut c, mut d] = self.state;

        macro_rules! ff {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $b.wrapping_add(
                    ($a.wrapping_add(($b & $c) | ((!$b) & $d))
                        .wrapping_add(m[$k])
                        .wrapping_add($t))
                    .rotate_left($s),
                );
            };
        }
        macro_rules! gg {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $b.wrapping_add(
                    ($a.wrapping_add(($d & $b) | ((!$d) & $c))
                        .wrapping_add(m[$k])
                        .wrapping_add($t))
                    .rotate_left($s),
                );
            };
        }
        macro_rules! hh {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $b.wrapping_add(
                    ($a.wrapping_add($b ^ $c ^ $d)
                        .wrapping_add(m[$k])
                        .wrapping_add($t))
                    .rotate_left($s),
                );
            };
        }
        macro_rules! ii {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $b.wrapping_add(
                    ($a.wrapping_add($c ^ ($b | (!$d)))
                        .wrapping_add(m[$k])
                        .wrapping_add($t))
                    .rotate_left($s),
                );
            };
        }

        ff!(a, b, c, d, 0, 7, 0xd76aa478);
        ff!(d, a, b, c, 1, 12, 0xe8c7b756);
        ff!(c, d, a, b, 2, 17, 0x242070db);
        ff!(b, c, d, a, 3, 22, 0xc1bdceee);
        ff!(a, b, c, d, 4, 7, 0xf57c0faf);
        ff!(d, a, b, c, 5, 12, 0x4787c62a);
        ff!(c, d, a, b, 6, 17, 0xa8304613);
        ff!(b, c, d, a, 7, 22, 0xfd469501);
        ff!(a, b, c, d, 8, 7, 0x698098d8);
        ff!(d, a, b, c, 9, 12, 0x8b44f7af);
        ff!(c, d, a, b, 10, 17, 0xffff5bb1);
        ff!(b, c, d, a, 11, 22, 0x895cd7be);
        ff!(a, b, c, d, 12, 7, 0x6b901122);
        ff!(d, a, b, c, 13, 12, 0xfd987193);
        ff!(c, d, a, b, 14, 17, 0xa679438e);
        ff!(b, c, d, a, 15, 22, 0x49b40821);

        gg!(a, b, c, d, 1, 5, 0xf61e2562);
        gg!(d, a, b, c, 6, 9, 0xc040b340);
        gg!(c, d, a, b, 11, 14, 0x265e5a51);
        gg!(b, c, d, a, 0, 20, 0xe9b6c7aa);
        gg!(a, b, c, d, 5, 5, 0xd62f105d);
        gg!(d, a, b, c, 10, 9, 0x02441453);
        gg!(c, d, a, b, 15, 14, 0xd8a1e681);
        gg!(b, c, d, a, 4, 20, 0xe7d3fbc8);
        gg!(a, b, c, d, 9, 5, 0x21e1cde6);
        gg!(d, a, b, c, 14, 9, 0xc33707d6);
        gg!(c, d, a, b, 3, 14, 0xf4d50d87);
        gg!(b, c, d, a, 8, 20, 0x455a14ed);
        gg!(a, b, c, d, 13, 5, 0xa9e3e905);
        gg!(d, a, b, c, 2, 9, 0xfcefa3f8);
        gg!(c, d, a, b, 7, 14, 0x676f02d9);
        gg!(b, c, d, a, 12, 20, 0x8d2a4c8a);

        hh!(a, b, c, d, 5, 4, 0xfffa3942);
        hh!(d, a, b, c, 8, 11, 0x8771f681);
        hh!(c, d, a, b, 11, 16, 0x6d9d6122);
        hh!(b, c, d, a, 14, 23, 0xfde5380c);
        hh!(a, b, c, d, 1, 4, 0xa4beea44);
        hh!(d, a, b, c, 4, 11, 0x4bdecfa9);
        hh!(c, d, a, b, 7, 16, 0xf6bb4b60);
        hh!(b, c, d, a, 10, 23, 0xbebfbc70);
        hh!(a, b, c, d, 13, 4, 0x289b7ec6);
        hh!(d, a, b, c, 0, 11, 0xeaa127fa);
        hh!(c, d, a, b, 3, 16, 0xd4ef3085);
        hh!(b, c, d, a, 6, 23, 0x04881d05);
        hh!(a, b, c, d, 9, 4, 0xd9d4d039);
        hh!(d, a, b, c, 12, 11, 0xe6db99e5);
        hh!(c, d, a, b, 15, 16, 0x1fa27cf8);
        hh!(b, c, d, a, 2, 23, 0xc4ac5665);

        ii!(a, b, c, d, 0, 6, 0xf4292244);
        ii!(d, a, b, c, 7, 10, 0x432aff97);
        ii!(c, d, a, b, 14, 15, 0xab9423a7);
        ii!(b, c, d, a, 5, 21, 0xfc93a039);
        ii!(a, b, c, d, 12, 6, 0x655b59c3);
        ii!(d, a, b, c, 3, 10, 0x8f0ccc92);
        ii!(c, d, a, b, 10, 15, 0xffeff47d);
        ii!(b, c, d, a, 1, 21, 0x85845dd1);
        ii!(a, b, c, d, 8, 6, 0x6fa87e4f);
        ii!(d, a, b, c, 15, 10, 0xfe2ce6e0);
        ii!(c, d, a, b, 6, 15, 0xa3014314);
        ii!(b, c, d, a, 13, 21, 0x4e0811a1);
        ii!(a, b, c, d, 4, 6, 0xf7537e82);
        ii!(d, a, b, c, 11, 10, 0xbd3af235);
        ii!(c, d, a, b, 2, 15, 0x2ad7d2bb);
        ii!(b, c, d, a, 9, 21, 0xeb86d391);

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

pub(crate) fn crc32_bytes(initial: u32, bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(initial);
    hasher.update(bytes);
    hasher.finalize()
}

const CRC32_POLY: u32 = 0xedb8_8320;

/// Carryless multiply modulo the reflected CRC32 polynomial (zlib's
/// `crc32_multmodp`). `a` must be nonzero: the loop scans down from its top
/// set coefficient and only exits after consuming it, and every caller passes
/// either the identity or a power of the polynomial variable grown from a
/// nonzero seed.
fn crc32_multmodp(a: u32, b: u32) -> u32 {
    debug_assert!(a != 0, "crc32_multmodp requires a nonzero first operand");
    let mut m: u32 = 1 << 31;
    let mut p: u32 = 0;
    let mut b = b;
    loop {
        if a & m != 0 {
            p ^= b;
            if a & (m - 1) == 0 {
                break;
            }
        }
        m >>= 1;
        b = if b & 1 != 0 {
            (b >> 1) ^ CRC32_POLY
        } else {
            b >> 1
        };
    }
    p
}

fn crc32_x2n_table() -> &'static [u32; 32] {
    static TABLE: std::sync::OnceLock<[u32; 32]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 32];
        let mut p: u32 = 1 << 30;
        t[0] = p;
        for entry in t.iter_mut().skip(1) {
            p = crc32_multmodp(p, p);
            *entry = p;
        }
        t
    })
}

fn crc32_x2nmodp(n: u64, k: u32) -> u32 {
    let table = crc32_x2n_table();
    let mut p: u32 = 1 << 31;
    let mut n = n;
    let mut k = k;
    while n != 0 {
        if n & 1 != 0 {
            p = crc32_multmodp(table[(k & 31) as usize], p);
        }
        n >>= 1;
        k += 1;
    }
    p
}

pub(crate) fn crc32_combine(crc1: u32, crc2: u32, len2: u64) -> u32 {
    let op = crc32_x2nmodp(len2, 3);
    crc32_multmodp(op, crc1) ^ crc2
}

const ADLER32_BASE: u64 = 65521;
const ADLER32_NMAX: usize = 5552;

pub(crate) fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = (adler & 0xffff) as u64;
    let mut s2 = ((adler >> 16) & 0xffff) as u64;

    if data.is_empty() {
        // Match bundled zlib's `len < 16` branch (`adler32.c`): even on zero
        // bytes, both 16-bit halves are reduced modulo `ADLER32_BASE` (`65521`).
        s1 %= ADLER32_BASE;
        s2 %= ADLER32_BASE;
        return ((s2 << 16) | s1) as u32;
    }

    if let [b] = *data {
        // Match bundled zlib's single-byte branch (`adler32.c`): conditional
        // single subtraction keeps both halves consistent across the full
        // admitted 32-bit seed domain.
        s1 += b as u64;
        if s1 >= ADLER32_BASE {
            s1 -= ADLER32_BASE;
        }
        s2 += s1;
        if s2 >= ADLER32_BASE {
            s2 -= ADLER32_BASE;
        }
        return ((s2 << 16) | s1) as u32;
    }

    for chunk in data.chunks(ADLER32_NMAX) {
        for &b in chunk {
            s1 += b as u64;
            s2 += s1;
        }
        s1 %= ADLER32_BASE;
        s2 %= ADLER32_BASE;
    }

    ((s2 << 16) | s1) as u32
}

pub(crate) fn adler32_combine(adler1: u32, adler2: u32, len2: u64) -> u32 {
    let rem = len2 % ADLER32_BASE;
    let mut sum1 = (adler1 & 0xffff) as u64;
    let mut sum2 = rem * sum1;
    sum2 %= ADLER32_BASE;

    sum1 += (adler2 as u64 & 0xffff) + ADLER32_BASE - 1;
    sum2 +=
        ((adler1 >> 16) & 0xffff) as u64 + ((adler2 >> 16) & 0xffff) as u64 + ADLER32_BASE - rem;

    if sum1 >= ADLER32_BASE {
        sum1 -= ADLER32_BASE;
    }
    if sum1 >= ADLER32_BASE {
        sum1 -= ADLER32_BASE;
    }
    if sum2 >= ADLER32_BASE << 1 {
        sum2 -= ADLER32_BASE << 1;
    }
    if sum2 >= ADLER32_BASE {
        sum2 -= ADLER32_BASE;
    }

    (sum1 | (sum2 << 16)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_and_state_roundtrip() {
        let mut ctx = Md5Context::new();
        ctx.feed(b"message ");
        let restored = Md5Context::from_bytes(&ctx.to_bytes()).expect("valid MD5 state");
        let mut ctx2 = restored;
        ctx2.feed(b"digest");
        assert_eq!(
            ctx2.finalize(),
            [
                0xf9, 0x6b, 0x69, 0x7d, 0x7c, 0xb7, 0x93, 0x8d, 0x52, 0x5a, 0x2f, 0x31, 0xaa, 0xf1,
                0x61, 0xd0
            ]
        );
    }

    #[test]
    fn md5_state_roundtrip_survives_processed_blocks() {
        // 130 bytes leave two processed 64-byte blocks in `count` plus two
        // pending bytes in `buf`, so the restored context continues from a
        // nonzero processed count. Expected digest captured from pinned OTP:
        // `erlang:md5(<<(binary:copy(<<"a">>, 130))/binary, "de">>)`.
        let mut ctx = Md5Context::new();
        ctx.feed(&[b'a'; 130]);
        let restored = Md5Context::from_bytes(&ctx.to_bytes()).expect("valid MD5 state");
        let mut ctx2 = restored;
        ctx2.feed(b"de");

        let mut one_shot = Md5Context::new();
        one_shot.feed(&[b'a'; 130]);
        one_shot.feed(b"de");
        assert_eq!(ctx2.finalize(), one_shot.finalize());
        assert_eq!(
            ctx2.finalize(),
            [
                160, 126, 176, 141, 133, 121, 225, 25, 39, 7, 164, 111, 156, 250, 198, 75
            ]
        );
    }

    #[test]
    fn md5_context_bytes_follow_the_documented_layout() {
        // Hand-built context bytes at the documented offsets, independent of
        // both codecs: four native u32 state words, native usize processed
        // count, native usize buffered length, then the 64-byte pending buffer.
        let word = std::mem::size_of::<usize>();
        let mut bytes = [0u8; MD5_CTX_LEN];
        let state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        for (i, s) in state.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&s.to_ne_bytes());
        }
        bytes[16..16 + word].copy_from_slice(&128usize.to_ne_bytes());
        bytes[16 + word..16 + 2 * word].copy_from_slice(&2usize.to_ne_bytes());
        bytes[16 + 2 * word..18 + 2 * word].copy_from_slice(b"ab");

        let ctx = Md5Context::from_bytes(&bytes).expect("hand-built MD5 state");
        assert_eq!(ctx.state, state);
        assert_eq!(ctx.count, 128);
        assert_eq!(ctx.buf_len, 2);
        assert_eq!(&ctx.buf[..2], b"ab");
        assert!(ctx.buf[2..].iter().all(|&b| b == 0));

        let mut expected_buf = [0u8; 64];
        expected_buf[..2].copy_from_slice(b"ab");
        let manual = Md5Context {
            count: 128,
            state,
            buf: expected_buf,
            buf_len: 2,
        };
        assert_eq!(manual.to_bytes(), bytes);

        // A buffered length over 64 is rejected at the documented offset.
        let mut bad = bytes;
        bad[16 + word..16 + 2 * word].copy_from_slice(&65usize.to_ne_bytes());
        assert!(Md5Context::from_bytes(&bad).is_none());
    }

    #[test]
    fn crc32_and_adler32_combine_match_concatenation() {
        let left = b"hello ";
        let right = b"world!";
        let both = b"hello world!";
        assert_eq!(
            crc32_combine(
                crc32_bytes(0, left),
                crc32_bytes(0, right),
                right.len() as u64
            ),
            crc32_bytes(0, both)
        );
        assert_eq!(crc32_combine(123, 456, 0), 123 ^ 456);
        assert_eq!(
            adler32_combine(
                adler32_update(1, left),
                adler32_update(1, right),
                right.len() as u64
            ),
            adler32_update(1, both)
        );
    }

    #[test]
    fn adler32_single_byte_noncanonical_seed_matches_otp() {
        // Verified against pinned OTP 29: `erlang:adler32(Seed, Data)` matches
        // bundled zlib across empty, single-byte, and multi-byte inputs.
        assert_eq!(adler32_update(0, &[]), 0);
        assert_eq!(adler32_update(0xffff_ffff, &[]), 917_518);
        assert_eq!(adler32_update(0xffff_0000, &[]), 917_504);
        assert_eq!(adler32_update(0x0000_ffff, &[]), 14);
        assert_eq!(adler32_update(65_521, &[]), 0);
        assert_eq!(adler32_update(0xffff_fff0, &[]), 983_024);

        assert_eq!(adler32_update(0xffff_ffff, &[255]), 18_546_957);
        assert_eq!(adler32_update(0xffff_0000, &[255]), 17_629_439);
        assert_eq!(adler32_update(0x0000_ffff, &[255]), 17_629_453);
        assert_eq!(adler32_update(0xffff_fff0, &[0]), 4_294_901_744);
        assert_eq!(adler32_update(0xffff_fff0, &[1]), 917_504);
        assert_eq!(adler32_update(0xffff_ffef, &[1]), 4_294_901_744);
        assert_eq!(adler32_update(0xffff_ffef, &[1, 2]), 917_505);
        assert_eq!(adler32_update(0xffff_fff0, &[0, 0]), 851_952);
        assert_eq!(adler32_update(0xffff_ffff, &[1]), 1_900_559);
        assert_eq!(adler32_update(0xffff_ffff, b"abc"), 42_074_420);
    }
}
