//! Checksum BIFs on the `erlang` module:
//! - `erlang:md5/1` - MD5 digest of iodata.
//! - `erlang:md5_init/0` - start a streaming MD5 context.
//! - `erlang:md5_update/2` - feed data into a streaming MD5 context.
//! - `erlang:md5_final/1` - finalize a streaming MD5 and return the digest.
//! - `erlang:crc32/1` - CRC32 (zlib/ISO 3309) of iodata.
//! - `erlang:crc32/2` - continue CRC32 from a previous value.
//! - `erlang:crc32_combine/3` - combine two CRC32 values.
//! - `erlang:adler32/1` - Adler-32 checksum of iodata.
//! - `erlang:adler32/2` - continue Adler-32 from a previous value.
//! - `erlang:adler32_combine/3` - combine two Adler-32 values.
//!
//! ## MD5 state representation
//!
//! OTP stores the streaming MD5 state as an opaque binary (raw C struct bytes).
//! The streaming MD5 state uses OTP's `erts_md5_state` native-endian binary
//! layout. Its four words, two `size_t` lengths, and 64-byte buffer are
//! observable through `md5_init/0` and `md5_update/2`, even though callers
//! should treat the value as opaque. On a 64-bit host the binary is 96 bytes.
//!
//! ## CRC32 / Adler32
//!
//! These return integers (not binaries). The values match the zlib
//! implementations. DREAM uses `crc32fast` for CRC32 and implements Adler-32
//! directly (matching zlib's algorithm exactly).

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, RegionSetIntegerSignMagnitude};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

// ---------------------------------------------------------------------------
// MD5 context encoding
//
// OTP erl_md5.h: a,b,c,d (native u32), tot_len (native size_t), len
// (native size_t), buf[64]. The byte layout is observable, so the safe codec
// below preserves its field order and native endianness without raw structs.
// ---------------------------------------------------------------------------

const MD5_CTX_LEN: usize = 16 + 2 * std::mem::size_of::<usize>() + 64;

/// A safe representation of OTP's native MD5 state binary.
#[derive(Clone)]
pub(crate) struct Md5Context {
    /// Number of bytes processed so far.
    count: u64,
    /// Current intermediate hash state (4 native-endian u32 words).
    state: [u32; 4],
    /// Partial-block buffer.
    buf: [u8; 64],
    /// Bytes in the buffer.
    buf_len: u32,
}

impl Md5Context {
    /// Initialize a fresh MD5 context (FIPS 180-4 initial values).
    ///
    /// OTP: `erts_md5_init` sets the initial state.
    /// Matches the MD5 spec initial values (RFC 1321 §3.3):
    ///   a=0x67452301, b=0xefcdab89, c=0x98badcfe, d=0x10325476.
    pub(crate) fn new() -> Self {
        Self {
            count: 0,
            state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476],
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MD5_CTX_LEN);
        for &s in &self.state {
            out.extend_from_slice(&s.to_ne_bytes());
        }
        out.extend_from_slice(&(self.count as usize).to_ne_bytes());
        out.extend_from_slice(&(self.buf_len as usize).to_ne_bytes());
        out.extend_from_slice(&self.buf);
        out
    }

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
        // OTP assumes a context produced by its own BIF. Reject a malformed
        // public binary before it can index beyond the safe fixed buffer.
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

    /// Feed data into the MD5 state using our own block processing.
    pub(crate) fn feed(&mut self, data: &[u8]) {
        let mut offset = 0;

        // OTP retains a 64-byte partial buffer when an update fills it
        // exactly. The next nonempty update or finalization hashes it.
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

        // Process full 64-byte blocks from the input.
        while offset + 64 <= data.len() {
            let block: &[u8; 64] = data[offset..offset + 64].try_into().unwrap();
            self.process_block(block);
            self.count = self.count.wrapping_add(64);
            offset += 64;
        }

        // Buffer remaining bytes.
        let remaining = data.len() - offset;
        if remaining > 0 {
            self.buf[..remaining].copy_from_slice(&data[offset..]);
            self.buf_len = remaining as u32;
        }
    }

    /// Finalize the MD5 and return the 16-byte digest.
    pub(crate) fn finalize(&self) -> [u8; 16] {
        // Clone to avoid mutating self (matching OTP semantics: non-destructive).
        let mut ctx = self.clone();

        // Total bit length (before padding).
        let total_bits = ctx.count.wrapping_add(ctx.buf_len as u64).wrapping_mul(8);

        if ctx.buf_len == 64 {
            let block = ctx.buf;
            ctx.process_block(&block);
            ctx.buf = [0u8; 64];
            ctx.buf_len = 0;
        }

        // Append the 0x80 byte.
        let buf_len = ctx.buf_len as usize;
        ctx.buf[buf_len] = 0x80;
        let pad_start = buf_len + 1;

        if buf_len >= 56 {
            // Not enough room for the length field -- process this block and start a new one.
            ctx.buf[pad_start..].fill(0);
            let block = ctx.buf;
            ctx.process_block(&block);
            ctx.buf = [0u8; 64];
        } else {
            ctx.buf[pad_start..56].fill(0);
        }

        // Append 64-bit little-endian bit count (MD5 uses little-endian).
        ctx.buf[56..64].copy_from_slice(&total_bits.to_le_bytes());
        let block = ctx.buf;
        ctx.process_block(&block);

        // Output: 4 x u32 in little-endian.
        let mut out = [0u8; 16];
        for (i, &s) in ctx.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
        }
        out
    }

    // MD5 block processing (RFC 1321).
    fn process_block(&mut self, block: &[u8; 64]) {
        // Break block into 16 x u32 little-endian.
        let mut m = [0u32; 16];
        for (i, chunk) in block.chunks(4).enumerate() {
            m[i] = u32::from_le_bytes(chunk.try_into().unwrap());
        }

        let [mut a, mut b, mut c, mut d] = self.state;

        // MD5 constants K[i] = floor(abs(sin(i+1)) * 2^32), per RFC 1321 §A.3.
        // Shifts S.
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

        // Round 1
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
        // Round 2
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
        // Round 3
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
        // Round 4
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

// ---------------------------------------------------------------------------
// BIF: erlang:md5/1
// ---------------------------------------------------------------------------

/// `erlang:md5(IoData) -> Digest`
///
/// Returns the 16-byte MD5 digest of iodata.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:md5_1`.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "md5",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_md5_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_checksum(
        SelectedChecksum::Md5Digest(Md5Context::new()),
        0,
    ))
}

// ---------------------------------------------------------------------------
// BIF: erlang:md5_init/0
// ---------------------------------------------------------------------------

/// `erlang:md5_init() -> Context`
///
/// Returns an opaque binary holding the initial MD5 context state.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:md5_init_0`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_init", arity = 0, cost = 0)]
pub fn bif_md5_init_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_md5_return_binary(call, args, Md5Context::new().to_bytes())
}

// ---------------------------------------------------------------------------
// BIF: erlang:md5_update/2
// ---------------------------------------------------------------------------

/// `erlang:md5_update(Context, IoData) -> NewContext`
///
/// Feed data into a streaming MD5 context. Returns a new context binary.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:md5_update_2`.
/// Raises `error:badarg` if Context is not the host-sized OTP state binary.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "md5_update",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_md5_update_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let context = match selected_md5_context(args, 0) {
        Ok(context) => context,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("rejected MD5 context leaves the exception terminal available");
        }
    };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_checksum(
        SelectedChecksum::Md5Context(context),
        1,
    ))
}

// ---------------------------------------------------------------------------
// BIF: erlang:md5_final/1
// ---------------------------------------------------------------------------

/// `erlang:md5_final(Context) -> Digest`
///
/// Finalize a streaming MD5 and return the 16-byte digest.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:md5_final_1`.
/// Raises `error:badarg` if Context is not the host-sized OTP state binary.
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_final", arity = 1, cost = 0)]
pub fn bif_md5_final_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let context = match selected_md5_context(args, 0) {
        Ok(context) => context,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("rejected MD5 context leaves the exception terminal available");
        }
    };
    selected_md5_return_binary(call, args, context.finalize().to_vec())
}

fn selected_md5_context(args: BifArgs<'_>, index: usize) -> Result<Md5Context, ExceptionSpec> {
    match args.with_term_ref(index, |value| {
        value.with_binary_bytes(Md5Context::from_bytes)
    }) {
        Ok(Ok(Some(Some(context)))) => Ok(context),
        Ok(Ok(Some(None) | None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => Err(crate::arith::selected_access_exception(rejection)),
    }
}

fn selected_md5_return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let result = builder.binary(bytes)?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected MD5 binary leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// BIF: erlang:crc32/1 and erlang:crc32/2
// ---------------------------------------------------------------------------

/// Maximum flat byte-aligned binary length handled synchronously by
/// `erlang:crc32/1,2` and `erlang:adler32/1,2`.
const FAST_CHECKSUM_BINARY_MAX_BYTES: usize = 32_768;

pub(crate) fn crc32_bytes(initial: u32, bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(initial);
    hasher.update(bytes);
    hasher.finalize()
}

/// Synchronously compute a CRC-32 or Adler-32 checksum when `data_index` is a
/// flat byte-aligned binary within [`FAST_CHECKSUM_BINARY_MAX_BYTES`] and the
/// current reduction budget covers `bytes.len() / CRC32_BYTES_PER_REDUCTION`.
fn try_fast_checksum_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    data_index: usize,
    compute: impl FnOnce(&[u8]) -> u32,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    let Ok(Ok(Some(bit_len))) = args.with_term_ref(data_index, |term| term.bitstring_bit_len())
    else {
        return None;
    };
    if bit_len % 8 != 0 {
        return None;
    }
    let Ok(byte_len) = usize::try_from(bit_len / 8) else {
        return None;
    };
    if byte_len > FAST_CHECKSUM_BINARY_MAX_BYTES {
        return None;
    }
    let reductions = u32::try_from(byte_len / CRC32_BYTES_PER_REDUCTION).unwrap_or(u32::MAX);
    if reductions > 0 && reductions >= call.reductions_remaining() {
        return None;
    }
    let Ok(Ok(Some(checksum))) =
        args.with_term_ref(data_index, |term| term.with_binary_bytes(compute))
    else {
        return None;
    };
    let outcome = call.return_small(args, i64::from(checksum)).ok()?;
    if reductions > 0 {
        call.charge_extra_reductions(reductions);
    }
    Some(outcome)
}

/// `erlang:crc32(IoData) -> integer()`
///
/// CRC32 (zlib/ISO 3309) of iodata, starting from the initial value 0.
/// Returns an integer in the range 0..2^32-1.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:crc32_1`.
/// Backend: `crc32fast` crate (identical algorithm to zlib's CRC32).
/// Selected lexical `erlang:crc32/1` admission.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_crc32_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_checksum_binary(call, args, 0, |bytes| crc32_bytes(0, bytes)) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_crc32(crc32fast::Hasher::new(), 0))
}

/// `erlang:crc32(PrevCRC, IoData) -> integer()`
///
/// Continue CRC32 from a previous value.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:crc32_2`.
/// Raises `error:badarg` if PrevCRC is not a non-negative integer fitting u32.
/// Selected lexical `erlang:crc32/2` admission.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_crc32_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let previous = match selected_u32_argument(args, 0) {
        Ok(previous) => previous,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("invalid prior CRC leaves the exception terminal available");
        }
    };
    if let Some(outcome) =
        try_fast_checksum_binary(call, args, 1, |bytes| crc32_bytes(previous, bytes))
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_crc32(
        crc32fast::Hasher::new_with_initial(previous),
        1,
    ))
}

// OTP erl_bif_chksum.c has no fixed body bump. The authored call owns
// ingress; continuations below report the original byte-based work. Context
// initialization/finalization and checksum combination add no fixed charge.
const CRC32_BYTES_PER_REDUCTION: usize = 10;
/// OTP calibrates each reduction to one MD5 round, four bytes.
const MD5_BYTES_PER_REDUCTION: usize = 4;
const CRC32_REDUCTIONS_PER_SLICE: usize = 4_000;
const CRC32_BYTES_PER_SLICE: usize = CRC32_BYTES_PER_REDUCTION * CRC32_REDUCTIONS_PER_SLICE;
const CRC32_LIST_STAGING_BYTES: usize = 1_024;

fn start_crc32(hasher: crc32fast::Hasher, data_argument: usize) -> YieldingBifStart {
    start_checksum(SelectedChecksum::Crc32(hasher), data_argument)
}

fn start_checksum(checksum: SelectedChecksum, data_argument: usize) -> YieldingBifStart {
    YieldingBifStart::new(ChecksumSeed {
        checksum,
        data_argument,
    })
}

#[derive(Clone)]
enum SelectedChecksum {
    Crc32(crc32fast::Hasher),
    Adler(u32),
    Md5Digest(Md5Context),
    Md5Context(Md5Context),
}

impl SelectedChecksum {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Crc32(hasher) => hasher.update(bytes),
            Self::Adler(value) => *value = adler32_update(*value, bytes),
            Self::Md5Digest(context) | Self::Md5Context(context) => context.feed(bytes),
        }
    }

    fn scalar_result(&self) -> Option<u32> {
        match self {
            Self::Crc32(hasher) => Some(hasher.clone().finalize()),
            Self::Adler(value) => Some(*value),
            Self::Md5Digest(_) | Self::Md5Context(_) => None,
        }
    }

    fn binary_result(&self) -> Option<Vec<u8>> {
        match self {
            Self::Md5Digest(context) => Some(context.finalize().to_vec()),
            Self::Md5Context(context) => Some(context.to_bytes()),
            Self::Crc32(_) | Self::Adler(_) => None,
        }
    }

    fn bytes_per_slice(&self) -> usize {
        match self {
            // OTP admits four bytes per available reduction, rounded to a
            // 64-byte boundary, but BUMP_REDS receives the byte count.
            Self::Md5Digest(_) | Self::Md5Context(_) => {
                MD5_BYTES_PER_REDUCTION * CRC32_REDUCTIONS_PER_SLICE
            }
            Self::Crc32(_) | Self::Adler(_) => CRC32_BYTES_PER_SLICE,
        }
    }

    fn charge_for(&self, bytes: usize) -> u32 {
        let reductions = match self {
            Self::Md5Digest(_) | Self::Md5Context(_) => bytes.div_ceil(MD5_BYTES_PER_REDUCTION),
            Self::Crc32(_) | Self::Adler(_) => bytes / CRC32_BYTES_PER_REDUCTION,
        };
        reductions
            .try_into()
            .expect("one checksum slice is bounded")
    }
}

struct ChecksumSeed {
    checksum: SelectedChecksum,
    data_argument: usize,
}

impl YieldingBifSeed for ChecksumSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(self.data_argument))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [data] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let mut work = Vec::new();
        work.try_reserve_exact(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        work.push(ChecksumWork::Root {
            root: *data,
            nested_head: false,
        });
        Ok(Box::new(ChecksumContinuation {
            checksum: self.checksum,
            work,
            binary: None,
        }))
    }
}

struct ChecksumBinaryCursor {
    root: YieldingRootId,
    len: usize,
    offset: usize,
}

/// The source root's list role matters for MD5's observable state binary.
/// OTP calls its checksum callback at each nested-list boundary, while a flat
/// run of byte heads is passed as one chunk.
enum ChecksumWork {
    Root {
        root: YieldingRootId,
        nested_head: bool,
    },
    Flush,
}

struct ChecksumContinuation {
    checksum: SelectedChecksum,
    work: Vec<ChecksumWork>,
    binary: Option<ChecksumBinaryCursor>,
}

impl ChecksumContinuation {
    fn reductions_for(&self, bytes: usize) -> u32 {
        self.checksum.charge_for(bytes)
    }

    fn flush_staged(&mut self, staged: &[u8; CRC32_LIST_STAGING_BYTES], staged_len: &mut usize) {
        if *staged_len != 0 {
            self.checksum.update(&staged[..*staged_len]);
            *staged_len = 0;
        }
    }

    fn badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        processed: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: self.reductions_for(processed),
        })
    }

    fn complete(
        &self,
        context: &mut YieldingResumeContext<'_>,
        processed: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let scalar = self.checksum.scalar_result().map(i64::from);
        let binary = self.checksum.binary_result();
        context.return_term(&[], |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = if let Some(checksum) = scalar {
                builder.small(checksum)?
            } else {
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(
                    binary.expect("MD5 state has a binary result"),
                ))?
            };
            builder.select_result(value)
        })?;
        Ok(YieldingBifStep::Complete {
            reductions: self.reductions_for(processed),
        })
    }
}

impl YieldingBifContinuation for ChecksumContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut processed = 0usize;
        let mut staged = [0_u8; CRC32_LIST_STAGING_BYTES];
        let mut staged_len = 0usize;
        let slice_bytes = self.checksum.bytes_per_slice();
        loop {
            if self.binary.is_none() && self.work.is_empty() {
                self.flush_staged(&staged, &mut staged_len);
                return self.complete(context, processed);
            }
            if processed == slice_bytes {
                self.flush_staged(&staged, &mut staged_len);
                return Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(processed),
                });
            }

            if let Some(mut cursor) = self.binary.take() {
                self.flush_staged(&staged, &mut staged_len);
                let take = (cursor.len - cursor.offset).min(slice_bytes - processed);
                if context
                    .with_binary_window(cursor.root, cursor.offset, take, |bytes| {
                        self.checksum.update(bytes);
                    })?
                    .is_none()
                {
                    return Err(YieldingResumeFailure::Projection);
                }
                cursor.offset += take;
                processed += take;
                if cursor.offset < cursor.len {
                    self.binary = Some(cursor);
                } else {
                    context.release_root(cursor.root)?;
                }
                continue;
            }

            // The next list cell may expand into its tail, head, and one
            // nested-list boundary. Keep its source root in the stack if
            // scratch allocation fails.
            self.work
                .try_reserve(3)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let (root, nested_head) = match self.work.pop().expect("nonempty checked above") {
                ChecksumWork::Root { root, nested_head } => (root, nested_head),
                ChecksumWork::Flush => {
                    self.flush_staged(&staged, &mut staged_len);
                    continue;
                }
            };
            if let Some(len) = context.binary_len(root)? {
                self.binary = Some(ChecksumBinaryCursor {
                    root,
                    len,
                    offset: 0,
                });
                continue;
            }
            if !nested_head {
                if staged_len == staged.len() {
                    self.flush_staged(&staged, &mut staged_len);
                }
                let cap = (staged.len() - staged_len).min(slice_bytes - processed);
                if cap > 0 {
                    let drained = context
                        .drain_byte_list_prefix(root, &mut staged[staged_len..staged_len + cap])?;
                    if drained > 0 {
                        staged_len += drained;
                        processed += drained;
                        if staged_len == staged.len() {
                            self.flush_staged(&staged, &mut staged_len);
                        }
                        self.work.push(ChecksumWork::Root {
                            root,
                            nested_head: false,
                        });
                        continue;
                    }
                }
            }
            match context.pop_list_root(root)? {
                YieldingListCell::Nil => {
                    if nested_head {
                        self.flush_staged(&staged, &mut staged_len);
                    }
                    context.release_root(root)?;
                }
                YieldingListCell::Cons { head } => {
                    if nested_head {
                        self.flush_staged(&staged, &mut staged_len);
                    }
                    if nested_head {
                        self.work.push(ChecksumWork::Flush);
                    }
                    self.work.push(ChecksumWork::Root {
                        root,
                        nested_head: false,
                    });
                    self.work.push(ChecksumWork::Root {
                        root: head,
                        nested_head: true,
                    });
                }
                YieldingListCell::Improper => {
                    if !nested_head {
                        return self.badarg(context, processed);
                    }
                    let Some(byte) = context.small_integer(root)? else {
                        return self.badarg(context, processed);
                    };
                    if !(0..=255).contains(&byte) {
                        return self.badarg(context, processed);
                    }
                    staged[staged_len] = byte as u8;
                    staged_len += 1;
                    processed += 1;
                    context.release_root(root)?;
                    if staged_len == staged.len() {
                        self.flush_staged(&staged, &mut staged_len);
                    }
                }
            }
        }
    }
}

/// `erlang:crc32_combine(CRC1, CRC2, Len2) -> integer()`
///
/// Combine two CRC32 values. `CRC1` is CRC over sequence A, `CRC2` is CRC
/// over sequence B of length `Len2` bytes. Returns CRC over A || B.
///
/// All three arguments go through `term_to_Uint` plus a
/// `((u >> 16) >> 16) != 0` rejection, so each must fit in 32 unsigned bits;
/// `erlang:crc32_combine(100, 200, 4294967296)` is `badarg` on the pinned OTP
/// 29.0.5.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c` `crc32_combine_3` calls
/// zlib's `crc32_combine`. DREAM transcribes that zlib GF(2) algorithm in
/// [`crc32_combine`] (below) rather than using `crc32fast::Hasher::combine`,
/// whose zero-length semantics diverge from zlib (it returns CRC1 unchanged
/// where zlib returns `CRC1 ^ CRC2`; OTP 29.0.5 gives `172` for
/// `crc32_combine(100, 200, 0)`, which is `100 bxor 200`).
fn selected_u32_argument(args: BifArgs<'_>, index: usize) -> Result<u32, ExceptionSpec> {
    let value = match args.with_term_ref(index, |value| value.integer_sign_magnitude()) {
        Ok(Ok(value)) => value,
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    match value {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => {
            u32::try_from(value).map_err(|_| ExceptionSpec::Badarg)
        }
        RegionSetIntegerSignMagnitude::Negative(_)
        | RegionSetIntegerSignMagnitude::PositiveOverflow
        | RegionSetIntegerSignMagnitude::NegativeOverflow
        | RegionSetIntegerSignMagnitude::Float
        | RegionSetIntegerSignMagnitude::NotInteger => Err(ExceptionSpec::Badarg),
    }
}

/// Selected `erlang:crc32_combine/3` shares zlib's zero-length GF(2) rule.
#[dreamvm_bif_macro::bif(module = "erlang", name = "crc32_combine", arity = 3, cost = 0)]
pub fn bif_crc32_combine_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let inputs = (|| {
        Ok::<_, ExceptionSpec>((
            selected_u32_argument(args, 0)?,
            selected_u32_argument(args, 1)?,
            selected_u32_argument(args, 2)?,
        ))
    })();
    let (crc1, crc2, len2) = match inputs {
        Ok(inputs) => inputs,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("invalid CRC32 combine arguments leave the terminal available");
        }
    };
    let result = i64::from(crc32_combine(crc1, crc2, u64::from(len2)));
    match call.return_built(args, &[], move |builder| {
        let value = builder.small(result)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected CRC32 combine build leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// CRC-32 combine (zlib GF(2) polynomial arithmetic)
// ---------------------------------------------------------------------------
//
// `crc32fast::Hasher::combine` treats a zero-length right operand as a no-op
// and returns the left CRC unchanged. zlib (and therefore OTP's
// `erlang:crc32_combine/3`) instead define `crc32_combine(c1, c2, 0)` as
// `c1 ^ c2` -- the GF(2) operator for shifting c1 left by `8 * len2` bits is
// the identity matrix when `len2 == 0`. To match OTP for every `len2` we
// transcribe zlib's modern `crc32.c` combine path directly:
//   op = x2nmodp(len2, 3); crc32_combine_op(c1, c2, op) = multmodp(op, c1) ^ c2
// (`erts/emulator/zlib/crc32.c::crc32_combine64` / `crc32_combine_op`).

/// CRC-32 reflected polynomial with the implied `x^32` term (zlib `POLY`).
const CRC32_POLY: u32 = 0xedb88320;

/// Multiply two polynomials modulo `p(x)` in GF(2) (zlib `multmodp`).
fn crc32_multmodp(a: u32, b: u32) -> u32 {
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

/// `x^(2^n) mod p(x)` table, built once (zlib `make_crc_table`):
/// `x2n_table[0] = x^1`, then each entry is the square of the previous.
fn crc32_x2n_table() -> &'static [u32; 32] {
    static TABLE: std::sync::OnceLock<[u32; 32]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 32];
        let mut p: u32 = 1 << 30; // x^1, reflected
        t[0] = p;
        for entry in t.iter_mut().skip(1) {
            p = crc32_multmodp(p, p);
            *entry = p;
        }
        t
    })
}

/// `x^(n << k) mod p(x)` (zlib `x2nmodp`). For `n == 0` returns `x^0 == 1<<31`.
fn crc32_x2nmodp(n: u64, k: u32) -> u32 {
    let table = crc32_x2n_table();
    let mut p: u32 = 1 << 31; // x^0 == 1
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

/// Combine two CRC-32 checksums: given `crc1 = crc32(A)` and
/// `crc2 = crc32(B)` where `B` is `len2` bytes long, return `crc32(A || B)`.
///
/// Faithful to zlib `crc32_combine64` (`erts/emulator/zlib/crc32.c`):
/// `len2 < 0` is impossible here (`u64`); `op == 0` cannot occur because
/// `x2nmodp` always returns a non-zero polynomial. The `len2 == 0` case
/// degenerates to `crc1 ^ crc2`, matching OTP.
pub(crate) fn crc32_combine(crc1: u32, crc2: u32, len2: u64) -> u32 {
    let op = crc32_x2nmodp(len2, 3);
    // `op` is never 0 (x2nmodp seeds p = 1<<31 and only ever XORs/shifts it),
    // so the zlib `if (op == 0) return 0;` guard cannot fire.
    crc32_multmodp(op, crc1) ^ crc2
}

// ---------------------------------------------------------------------------
// BIF: erlang:adler32/1 and erlang:adler32/2
// ---------------------------------------------------------------------------

/// `erlang:adler32(IoData) -> integer()`
///
/// Adler-32 checksum (zlib compatible), starting from the initial value 1.
/// Returns an integer in the range 1..2^32-1.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:adler32_1`.
/// Initial value from zlib: `adler32(0, NULL, 0)` returns 1.
/// Selected Adler-32 admission uses the same rooted, reduction-bounded
/// iodata traversal as CRC32. OTP's `do_chksum` drives both BIF families.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "adler32",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_adler32_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_checksum_binary(call, args, 0, |bytes| adler32_update(1, bytes))
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_checksum(
        SelectedChecksum::Adler(1),
        0,
    ))
}

/// Selected continuation form validates OTP's unsigned 32-bit seed before
/// retaining the iodata root.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "adler32",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_adler32_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let previous = match selected_u32_argument(args, 0) {
        Ok(previous) => previous,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("invalid prior Adler-32 leaves the exception terminal available");
        }
    };
    if let Some(outcome) =
        try_fast_checksum_binary(call, args, 1, |bytes| adler32_update(previous, bytes))
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_checksum(
        SelectedChecksum::Adler(previous),
        1,
    ))
}

/// `erlang:adler32_combine(Adler1, Adler2, Len2) -> integer()`
///
/// Combine two Adler-32 values.
///
/// `Len2` is validated the same way the two checksums are -- `term_to_Uint`
/// followed by `((u >> 16) >> 16) != 0`, i.e. it must fit in 32 unsigned bits.
///
/// `Len2 = 0` takes an explicit shortcut. zlib's `adler32_combine_` folds
/// `(adler2 & 0xffff) - 1` into the accumulator unconditionally, so combining
/// with a zero-length sequence returns a value that is not `Adler1`; OTP works
/// around it in C:
///
/// ```c
/// if (length == 0) { /* Workaround for unexpected behaviour in zlib. */
///     res = (Uint32) chksum1;
/// } else {
///     res = (Uint32) adler32_combine(chksum1, chksum2, length);
/// }
/// ```
///
/// Without it `erlang:adler32_combine(100, 200, 0)` is 299 rather than 100 --
/// a silently wrong checksum, not an error. Probed on the pinned OTP 29.0.5:
/// `adler32_combine(100, 200, 0)` is `100`,
/// `adler32_combine(100, 200, 4294967295)` is `1453326635`, and
/// `adler32_combine(100, 200, 4294967296)` is `badarg`.
///
/// `crc32_combine/3` needs no such shortcut: zlib's `crc32_combine` is correct
/// at zero length. It shares the 32-bit `Len2` bound.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c` `adler32_combine_3`.
/// Formula from zlib `adler32.c` `adler32_combine_`.
/// Selected `erlang:adler32_combine/3` preserves OTP's zero-length shortcut.
#[dreamvm_bif_macro::bif(module = "erlang", name = "adler32_combine", arity = 3, cost = 0)]
pub fn bif_adler32_combine_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let inputs = (|| {
        Ok::<_, ExceptionSpec>((
            selected_u32_argument(args, 0)?,
            selected_u32_argument(args, 1)?,
            selected_u32_argument(args, 2)?,
        ))
    })();
    let (adler1, adler2, len2) = match inputs {
        Ok(inputs) => inputs,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("invalid Adler-32 combine arguments leave the terminal available");
        }
    };
    let result = if len2 == 0 {
        adler1
    } else {
        adler32_combine(adler1, adler2, u64::from(len2))
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.small(i64::from(result))?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected Adler-32 combine build leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// Adler-32 algorithm (zlib-compatible)
// ---------------------------------------------------------------------------

/// Adler-32 base value.
const ADLER32_BASE: u64 = 65521;
/// Maximum bytes accumulated before modulo reduction is required.
const ADLER32_NMAX: usize = 5552;

/// Update an Adler-32 accumulator with new data.
///
/// Matches the zlib `adler32` algorithm exactly:
/// s1 = low 16 bits, s2 = high 16 bits of the accumulator.
pub(crate) fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = (adler & 0xffff) as u64;
    let mut s2 = ((adler >> 16) & 0xffff) as u64;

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

/// Combine two Adler-32 values.
///
/// Given:
///   adler1 = adler32 of bytes A
///   adler2 = adler32 of bytes B (of length len2)
/// Returns adler32 of A || B.
///
/// Faithful transcription of zlib's `adler32.c::adler32_combine_`
/// (OTP bundles this verbatim at `erts/emulator/zlib/adler32.c:133`):
///
/// ```c
/// MOD63(len2);                 // len2 mod BASE
/// rem = (unsigned)len2;
/// sum1 = adler1 & 0xffff;
/// sum2 = rem * sum1; MOD(sum2);
/// sum1 += (adler2 & 0xffff) + BASE - 1;
/// sum2 += ((adler1 >> 16) & 0xffff) + ((adler2 >> 16) & 0xffff) + BASE - rem;
/// if (sum1 >= BASE) sum1 -= BASE;
/// if (sum1 >= BASE) sum1 -= BASE;
/// if (sum2 >= (BASE << 1)) sum2 -= (BASE << 1);
/// if (sum2 >= BASE) sum2 -= BASE;
/// return sum1 | (sum2 << 16);
/// ```
///
/// We use `u64` throughout so the intermediate `rem * sum1` (up to
/// 65520 * 65520 ~= 4.29e9) cannot overflow, matching zlib's `unsigned long`.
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

// ---------------------------------------------------------------------------
// Argument parsing helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Sanity check: verify DREAM's MD5 matches md-5 crate
// ---------------------------------------------------------------------------

#[cfg(test)]
mod selected_checksum_tests {
    use core::num::NonZeroU64;

    use super::{
        CRC32_BYTES_PER_SLICE, ChecksumBinaryCursor, ChecksumContinuation, ChecksumWork,
        SelectedChecksum,
    };
    use dreamvm_error::{
        YieldingBifContinuation, YieldingBifStep, YieldingBinaryWindowVisitor, YieldingBuildTarget,
        YieldingEquality, YieldingListCell, YieldingMapSnapshotId, YieldingMapSnapshotStep,
        YieldingResumeContext, YieldingResumeDestination, YieldingResumeFailure,
        YieldingResumeTerminal, YieldingRootId,
    };

    fn root() -> YieldingRootId {
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, 0, NonZeroU64::MIN)
    }

    struct Destination {
        bytes: Vec<u8>,
        released: bool,
        returned: bool,
        visits: usize,
    }

    impl YieldingResumeDestination for Destination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, candidate: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            assert_eq!(candidate, root());
            assert!(!self.released);
            self.released = true;
            Ok(())
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            assert_eq!(candidate, root());
            Ok(Some(self.bytes.len()))
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("selected CRC must use the scoped binary visitor")
        }

        fn visit_binary_window(
            &mut self,
            candidate: YieldingRootId,
            start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            assert_eq!(candidate, root());
            let end = start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::Projection)?;
            let Some(bytes) = self.bytes.get(start..end) else {
                return Ok(false);
            };
            self.visits += 1;
            visitor.visit(bytes);
            Ok(true)
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(local_roots.is_empty());
            assert_eq!(target, YieldingBuildTarget::Return);
            assert!(!self.returned);
            self.returned = true;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    #[test]
    fn scoped_crc32_hashes_otp_slice_boundary_without_copying() {
        let bytes = vec![b'x'; CRC32_BYTES_PER_SLICE + 1];
        let expected = crc32fast::hash(&bytes);
        let mut destination = Destination {
            bytes,
            released: false,
            returned: false,
            visits: 0,
        };
        let mut continuation = ChecksumContinuation {
            checksum: SelectedChecksum::Crc32(crc32fast::Hasher::new()),
            work: vec![ChecksumWork::Root {
                root: root(),
                nested_head: false,
            }],
            binary: None,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(
            continuation.checksum.scalar_result().unwrap(),
            crc32fast::hash(&vec![b'x'; 40_000])
        );
        assert!(matches!(
            continuation.binary.as_ref(),
            Some(ChecksumBinaryCursor {
                offset: 40_000,
                len: 40_001,
                ..
            })
        ));

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 0 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.checksum.scalar_result().unwrap(), expected);
        assert!(destination.released);
        assert!(destination.returned);
        assert_eq!(destination.visits, 2);
    }

    #[test]
    fn scoped_adler32_continues_across_the_otp_slice_boundary() {
        let bytes = vec![b'x'; CRC32_BYTES_PER_SLICE + 1];
        let expected = super::adler32_update(1, &bytes);
        let mut destination = Destination {
            bytes,
            released: false,
            returned: false,
            visits: 0,
        };
        let mut continuation = ChecksumContinuation {
            checksum: SelectedChecksum::Adler(1),
            work: vec![ChecksumWork::Root {
                root: root(),
                nested_head: false,
            }],
            binary: None,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(
            continuation.checksum.scalar_result().unwrap(),
            super::adler32_update(1, &vec![b'x'; CRC32_BYTES_PER_SLICE])
        );

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 0 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.checksum.scalar_result().unwrap(), expected);
        assert!(destination.released);
        assert!(destination.returned);
        assert_eq!(destination.visits, 2);
    }

    #[test]
    fn md5_state_binary_matches_pinned_otp_layout() {
        let initial = super::Md5Context::new().to_bytes();
        assert_eq!(initial.len(), super::MD5_CTX_LEN);
        #[cfg(all(target_pointer_width = "64", target_endian = "little"))]
        assert_eq!(
            &initial[..32],
            &[
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
                0x32, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
        );

        let mut updated = super::Md5Context::from_bytes(&initial).unwrap();
        updated.feed(b"abc");
        let bytes = updated.to_bytes();
        assert_eq!(
            super::Md5Context::from_bytes(&bytes).unwrap().finalize(),
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(&bytes[32..35], b"abc");
    }

    #[test]
    fn md5_state_retains_exactly_filled_buffer_until_next_update() {
        let mut context = super::Md5Context::new();
        context.feed(&[0; 63]);
        context.feed(&[0]);
        assert_eq!(context.count, 0);
        assert_eq!(context.buf_len, 64);
        assert_eq!(
            context.finalize(),
            [
                0x3b, 0x5d, 0x3c, 0x7d, 0x20, 0x7e, 0x37, 0xdc, 0xee, 0xed, 0xd3, 0x01, 0xe3, 0x5e,
                0x2e, 0x58
            ]
        );
    }

    #[test]
    fn scoped_md5_update_resumes_from_the_retained_binary() {
        let bytes = vec![b'x'; 16_001];
        let mut expected = super::Md5Context::new();
        expected.feed(&bytes);
        let expected = expected.to_bytes();
        let mut destination = Destination {
            bytes,
            released: false,
            returned: false,
            visits: 0,
        };
        let mut continuation = ChecksumContinuation {
            checksum: SelectedChecksum::Md5Context(super::Md5Context::new()),
            work: vec![ChecksumWork::Root {
                root: root(),
                nested_head: false,
            }],
            binary: None,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 1 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.checksum.binary_result().unwrap(), expected);
        assert!(destination.released);
        assert!(destination.returned);
        assert_eq!(destination.visits, 2);
    }

    #[test]
    fn scoped_crc32_drains_long_byte_list_in_chunks_across_slices() {
        struct ByteListDestination {
            bytes: Vec<u8>,
            offset: usize,
            drain_calls: usize,
            pop_calls: usize,
            released: bool,
            returned: bool,
        }

        impl YieldingResumeDestination for ByteListDestination {
            fn drain_byte_list_prefix(
                &mut self,
                candidate: YieldingRootId,
                buf: &mut [u8],
            ) -> Result<usize, YieldingResumeFailure> {
                assert_eq!(candidate, root());
                self.drain_calls += 1;
                let available = self.bytes.len() - self.offset;
                let take = available.min(buf.len());
                buf[..take].copy_from_slice(&self.bytes[self.offset..self.offset + take]);
                self.offset += take;
                Ok(take)
            }

            fn pop_list_root(
                &mut self,
                candidate: YieldingRootId,
            ) -> Result<YieldingListCell, YieldingResumeFailure> {
                assert_eq!(candidate, root());
                self.pop_calls += 1;
                assert_eq!(self.offset, self.bytes.len());
                Ok(YieldingListCell::Nil)
            }

            fn tuple_arity(
                &mut self,
                _tuple: YieldingRootId,
            ) -> Result<Option<usize>, YieldingResumeFailure> {
                unreachable!()
            }

            fn retain_tuple_element(
                &mut self,
                _tuple: YieldingRootId,
                _index: usize,
            ) -> Result<YieldingRootId, YieldingResumeFailure> {
                unreachable!()
            }

            fn retain_root(
                &mut self,
                _source: YieldingRootId,
            ) -> Result<YieldingRootId, YieldingResumeFailure> {
                unreachable!()
            }

            fn release_root(
                &mut self,
                candidate: YieldingRootId,
            ) -> Result<(), YieldingResumeFailure> {
                assert_eq!(candidate, root());
                self.released = true;
                Ok(())
            }

            fn roots_equal(
                &mut self,
                _left: YieldingRootId,
                _right: YieldingRootId,
                _relation: YieldingEquality,
            ) -> Result<bool, YieldingResumeFailure> {
                unreachable!()
            }

            fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
                unreachable!()
            }

            fn binary_len(
                &mut self,
                candidate: YieldingRootId,
            ) -> Result<Option<usize>, YieldingResumeFailure> {
                assert_eq!(candidate, root());
                Ok(None)
            }

            fn copy_binary_window(
                &mut self,
                _root: YieldingRootId,
                _start: usize,
                _destination: &mut [u8],
            ) -> Result<bool, YieldingResumeFailure> {
                unreachable!()
            }

            fn visit_binary_window(
                &mut self,
                _root: YieldingRootId,
                _start: usize,
                _len: usize,
                _visitor: &mut dyn YieldingBinaryWindowVisitor,
            ) -> Result<bool, YieldingResumeFailure> {
                unreachable!()
            }

            fn small_integer(
                &mut self,
                _root: YieldingRootId,
            ) -> Result<Option<i64>, YieldingResumeFailure> {
                unreachable!()
            }

            fn install_map_snapshot_step(
                &mut self,
                _snapshot: YieldingMapSnapshotId,
                _accumulator: YieldingRootId,
            ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
                unreachable!()
            }

            fn install_term_plan(
                &mut self,
                _plan: dreamvm_term::PreparedTermBuildPlan,
                _local_roots: &[YieldingRootId],
                target: YieldingBuildTarget,
            ) -> Result<(), YieldingResumeFailure> {
                assert_eq!(target, YieldingBuildTarget::Return);
                self.returned = true;
                Ok(())
            }

            fn install_return_root(
                &mut self,
                _root: YieldingRootId,
            ) -> Result<(), YieldingResumeFailure> {
                unreachable!()
            }

            fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
                unreachable!()
            }

            fn install_length_badarg(
                &mut self,
                _original: YieldingRootId,
            ) -> Result<(), YieldingResumeFailure> {
                unreachable!()
            }
        }

        let bytes: Vec<u8> = (0..(CRC32_BYTES_PER_SLICE + 137))
            .map(|i| (i % 256) as u8)
            .collect();
        let expected = crc32fast::hash(&bytes);
        let mut destination = ByteListDestination {
            bytes,
            offset: 0,
            drain_calls: 0,
            pop_calls: 0,
            released: false,
            returned: false,
        };
        let mut continuation = ChecksumContinuation {
            checksum: SelectedChecksum::Crc32(crc32fast::Hasher::new()),
            work: vec![ChecksumWork::Root {
                root: root(),
                nested_head: false,
            }],
            binary: None,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { .. }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { .. }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.checksum.scalar_result(), Some(expected));
        assert_eq!(destination.pop_calls, 1);
        assert!(
            destination.drain_calls < 64,
            "expected bulk drains, got {}",
            destination.drain_calls
        );
        assert!(destination.released);
        assert!(destination.returned);
    }

    #[test]
    fn fast_checksum_binary_handles_sync_and_fallback_boundaries() {
        use super::{
            CRC32_BYTES_PER_REDUCTION, bif_adler32_1_selected_inner, bif_adler32_2_selected_inner,
            bif_crc32_1_selected_inner, bif_crc32_2_selected_inner,
        };
        use dreamvm_bif_traits::{
            BifArgs, ExceptionSpec, NativeCall, NativeCallBackend, NativeCallBackendRejection,
            NativeCallBrand, NativeOutcome, RegionTermRefPairVisitor, RegionTermRefVisitor,
            TermScope, TermScopeBackend,
        };
        use dreamvm_term::{
            BuiltTerm, ExecutionWord, OwnedBinaryBytes, OwnedBitstringBytes, PreparedTermBuildPlan,
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, RegionSetPinnedTerm,
            RegionSetTermBuildRejection, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
            VmIdentityRuntimeOwner, atom_registry,
        };

        struct ResidentArgs {
            _runtime: VmIdentityRuntimeOwner,
            owner: RegionSetOwner,
            lease: SchedulerTermLease,
            words: Vec<ExecutionWord>,
        }

        impl ResidentArgs {
            fn new() -> Self {
                let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
                let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
                let owner = RegionSetOwner::new_empty(&lease).unwrap();
                Self {
                    _runtime: runtime,
                    owner,
                    lease,
                    words: Vec::new(),
                }
            }

            fn with_arg(
                mut self,
                build: impl for<'b> FnOnce(
                    &mut dreamvm_term::TermBuilder<'b>,
                )
                    -> Result<BuiltTerm<'b>, RegionSetTermBuildRejection>,
            ) -> Self {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = build(builder)?;
                    builder.select_result(value)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                let word = self
                    .owner
                    .install_prepared_term_build(
                        &self.lease,
                        Box::new([]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap()
                    .exported_root;
                self.words.push(word);
                self
            }
        }

        impl TermScopeBackend for ResidentArgs {
            fn argument_count(&self) -> usize {
                self.words.len()
            }

            fn with_argument(
                &self,
                index: usize,
                visitor: &mut dyn RegionTermRefVisitor,
            ) -> Result<(), dreamvm_bif_traits::BifArgAccessRejection> {
                let Some(&word) = self.words.get(index) else {
                    return Err(dreamvm_bif_traits::BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.words.len(),
                    });
                };
                self.owner
                    .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                    .map_err(dreamvm_bif_traits::BifArgAccessRejection::Resident)
            }

            fn with_argument_pair(
                &self,
                _left: usize,
                _right: usize,
                _visitor: &mut dyn RegionTermRefPairVisitor,
            ) -> Result<(), dreamvm_bif_traits::BifArgAccessRejection> {
                Err(dreamvm_bif_traits::BifArgAccessRejection::BackendInvariant)
            }

            fn argument_structural_len(
                &self,
                _index: usize,
            ) -> Result<u32, dreamvm_bif_traits::BifArgAccessRejection> {
                Ok(1)
            }
        }

        struct CallBackend {
            reductions_remaining: u32,
            small: Option<i64>,
            exception: Option<ExceptionSpec>,
        }

        impl NativeCallBackend for CallBackend {
            fn retain_pin(
                &mut self,
                _value: RegionSetPinnedTerm,
            ) -> Result<usize, NativeCallBackendRejection> {
                Err(NativeCallBackendRejection::Invariant)
            }

            fn install_return_argument(&mut self, _index: usize) -> bool {
                false
            }

            fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
                false
            }

            fn install_return_small(&mut self, value: i64) -> bool {
                self.small = Some(value);
                true
            }

            fn install_return_build(
                &mut self,
                _arguments: &[usize],
                _pins: Vec<usize>,
                _plan: PreparedTermBuildPlan,
            ) -> Result<(), NativeCallBackendRejection> {
                Err(NativeCallBackendRejection::Invariant)
            }

            fn install_exception(
                &mut self,
                exception: ExceptionSpec,
                _value: Option<RegionSetPinnedTerm>,
            ) -> bool {
                self.exception = Some(exception);
                true
            }

            fn reductions_remaining(&self) -> u32 {
                self.reductions_remaining
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        enum OutcomeKind {
            Small { value: i64, extra_reds: u32 },
            Yielding,
            Exception(ExceptionSpec),
        }

        fn invoke(
            args_holder: &ResidentArgs,
            reductions_remaining: u32,
            bif: for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>,
        ) -> OutcomeKind {
            let brand = NativeCallBrand::new();
            let scope = TermScope::from_backend(&brand, args_holder);
            let args = BifArgs::from_scope(scope);
            let mut backend = CallBackend {
                reductions_remaining,
                small: None,
                exception: None,
            };
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            let outcome = bif(&mut call, args);
            let extra_reds = call.take_extra_reductions();
            match outcome {
                NativeOutcome::Return(_) => OutcomeKind::Small {
                    value: backend.small.expect("small return installed"),
                    extra_reds,
                },
                NativeOutcome::YieldingBifStart(_) => {
                    assert_eq!(extra_reds, 0);
                    OutcomeKind::Yielding
                }
                NativeOutcome::Except(_) => {
                    assert_eq!(extra_reds, 0);
                    OutcomeKind::Exception(backend.exception.expect("exception installed"))
                }
                _ => panic!("unexpected NativeOutcome"),
            }
        }

        for len in [0_usize, 3, 9, 10, 255, 32_768] {
            let payload: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
                .collect();
            let expected_crc = super::crc32_bytes(0, &payload);
            let expected_adler = super::adler32_update(1, &payload);
            let expected_reds = (len / CRC32_BYTES_PER_REDUCTION) as u32;

            let p1 = payload.clone();
            let args1 = ResidentArgs::new().with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(p1)));
            assert_eq!(
                invoke(&args1, 4_000, bif_crc32_1_selected_inner),
                OutcomeKind::Small {
                    value: i64::from(expected_crc),
                    extra_reds: expected_reds,
                }
            );
            assert_eq!(
                invoke(&args1, 4_000, bif_adler32_1_selected_inner),
                OutcomeKind::Small {
                    value: i64::from(expected_adler),
                    extra_reds: expected_reds,
                }
            );

            let seed = 0x1234_5678_u32;
            let p2 = payload.clone();
            let args2 = ResidentArgs::new()
                .with_arg(|b| b.small(i64::from(seed)))
                .with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(p2)));
            assert_eq!(
                invoke(&args2, 4_000, bif_crc32_2_selected_inner),
                OutcomeKind::Small {
                    value: i64::from(super::crc32_bytes(seed, &payload)),
                    extra_reds: expected_reds,
                }
            );
            assert_eq!(
                invoke(&args2, 4_000, bif_adler32_2_selected_inner),
                OutcomeKind::Small {
                    value: i64::from(super::adler32_update(seed, &payload)),
                    extra_reds: expected_reds,
                }
            );
        }

        // Fallback: binary above 32_768 bytes.
        let large = ResidentArgs::new()
            .with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(vec![0xaa; 32_769])));
        assert_eq!(
            invoke(&large, 4_000, bif_crc32_1_selected_inner),
            OutcomeKind::Yielding
        );
        assert_eq!(
            invoke(&large, 4_000, bif_adler32_1_selected_inner),
            OutcomeKind::Yielding
        );

        // Fallback: insufficient reduction budget.
        let medium =
            ResidentArgs::new().with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(vec![1_u8; 200])));
        assert_eq!(
            invoke(&medium, 20, bif_crc32_1_selected_inner),
            OutcomeKind::Yielding
        );
        assert_eq!(
            invoke(&medium, 20, bif_adler32_1_selected_inner),
            OutcomeKind::Yielding
        );

        // Fallback: sub-byte bitstring.
        let bitstring = ResidentArgs::new().with_arg(|b| {
            b.bitstring(OwnedBitstringBytes::try_from_vec(vec![0b1010_1010], 7).unwrap())
        });
        assert_eq!(
            invoke(&bitstring, 4_000, bif_crc32_1_selected_inner),
            OutcomeKind::Yielding
        );

        // Fallback: iolist (non-binary root).
        let iolist = ResidentArgs::new().with_arg(|b| {
            let bin = b.binary(OwnedBinaryBytes::from_vec(b"abc".to_vec()))?;
            let nil = b.nil()?;
            b.cons(bin, nil)
        });
        assert_eq!(
            invoke(&iolist, 4_000, bif_adler32_1_selected_inner),
            OutcomeKind::Yielding
        );

        // Badarg on out-of-range prior seed for /2.
        let bad_seed = ResidentArgs::new()
            .with_arg(|b| b.small(-1))
            .with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(b"abc".to_vec())));
        assert_eq!(
            invoke(&bad_seed, 4_000, bif_crc32_2_selected_inner),
            OutcomeKind::Exception(ExceptionSpec::Badarg)
        );
        assert_eq!(
            invoke(&bad_seed, 4_000, bif_adler32_2_selected_inner),
            OutcomeKind::Exception(ExceptionSpec::Badarg)
        );
    }
}
