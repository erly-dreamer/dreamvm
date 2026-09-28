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

use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, TermIntegerSignMagnitude};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::extra_reductions::charge_extra_reductions;
use dreamvm_error::{Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprOwned;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Atom caches
// ---------------------------------------------------------------------------

fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

// ---------------------------------------------------------------------------
// iodata flattening (same logic as bif-crypto; copied here to avoid dep)
// ---------------------------------------------------------------------------

fn flatten_iodata(term: &Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    append_iodata(term, &mut out)?;
    Ok(out)
}

fn append_iodata(term: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match term.view() {
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(term, out),
        _ => Err(badarg()),
    }
}

fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            ReprView::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Ok(())
        }
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(elem, out),
        _ => Err(badarg()),
    }
}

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
struct Md5Context {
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
    fn new() -> Self {
        Self {
            count: 0,
            state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476],
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MD5_CTX_LEN);
        for &s in &self.state {
            out.extend_from_slice(&s.to_ne_bytes());
        }
        out.extend_from_slice(&(self.count as usize).to_ne_bytes());
        out.extend_from_slice(&(self.buf_len as usize).to_ne_bytes());
        out.extend_from_slice(&self.buf);
        out
    }

    fn from_bytes(b: &[u8]) -> Option<Self> {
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

    /// Update the context with new data.
    fn update(&self, data: &[u8]) -> Self {
        let mut ctx = self.clone();
        ctx.feed(data);
        ctx
    }

    /// Feed data into the MD5 state using our own block processing.
    fn feed(&mut self, data: &[u8]) {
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
            let block: [u8; 64] = data[offset..offset + 64].try_into().unwrap();
            self.process_block(&block);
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
    fn finalize(&self) -> [u8; 16] {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5", arity = 1, cost = 10)]
pub fn bif_md5_1(data: Term) -> Result<Term, Exception> {
    let bytes = flatten_iodata(&data)?;
    let ctx = Md5Context::new();
    let ctx = ctx.update(&bytes);
    let digest = ctx.finalize();
    Ok(Term::binary(digest.to_vec()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "md5",
    arity = 1,
    cost = 10,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_init", arity = 0, cost = 3)]
pub fn bif_md5_init_0() -> Result<Term, Exception> {
    let ctx = Md5Context::new();
    Ok(Term::binary(ctx.to_bytes()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_init", arity = 0, cost = 3)]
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
/// Raises `error:badarg` if Context is not the expected 96-byte binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_update", arity = 2, cost = 10)]
pub fn bif_md5_update_2(context: Term, data: Term) -> Result<Term, Exception> {
    let ctx_bytes: &[u8] = match context.view() {
        ReprView::Binary(b) => b,
        _ => return Err(badarg()),
    };
    let ctx = Md5Context::from_bytes(ctx_bytes).ok_or_else(badarg)?;
    let data_bytes = flatten_iodata(&data)?;
    let new_ctx = ctx.update(&data_bytes);
    Ok(Term::binary(new_ctx.to_bytes()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "md5_update",
    arity = 2,
    cost = 10,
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
/// Raises `error:badarg` if Context is not the expected 96-byte binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_final", arity = 1, cost = 8)]
pub fn bif_md5_final_1(context: Term) -> Result<Term, Exception> {
    let ctx_bytes: &[u8] = match context.view() {
        ReprView::Binary(b) => b,
        _ => return Err(badarg()),
    };
    let ctx = Md5Context::from_bytes(ctx_bytes).ok_or_else(badarg)?;
    let digest = ctx.finalize();
    Ok(Term::binary(digest.to_vec()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "md5_final", arity = 1, cost = 8)]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `erlang:crc32(IoData) -> integer()`
///
/// CRC32 (zlib/ISO 3309) of iodata, starting from the initial value 0.
/// Returns an integer in the range 0..2^32-1.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:crc32_1`.
/// Backend: `crc32fast` crate (identical algorithm to zlib's CRC32).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_crc32_1(data: Term) -> Result<NativeOutcome, Exception> {
    Ok(start_crc32(crc32fast::Hasher::new(), data, 0))
}

/// Selected lexical `erlang:crc32/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_crc32_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_crc32(crc32fast::Hasher::new(), 0))
}

/// `erlang:crc32(PrevCRC, IoData) -> integer()`
///
/// Continue CRC32 from a previous value.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:crc32_2`.
/// Raises `error:badarg` if PrevCRC is not a non-negative integer fitting u32.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_crc32_2(prev_crc: Term, data: Term) -> Result<NativeOutcome, Exception> {
    let prev = term_to_u32(&prev_crc)?;
    Ok(start_crc32(
        crc32fast::Hasher::new_with_initial(prev),
        data,
        1,
    ))
}

/// Selected lexical `erlang:crc32/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "crc32",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_crc32_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let previous = match args.with_term_ref(0, |value| value.as_small()) {
        Ok(Some(previous)) => match u32::try_from(previous) {
            Ok(previous) => previous,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid prior CRC leaves the exception terminal available");
            }
        },
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-integer prior CRC leaves the exception terminal available");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected prior-CRC projection leaves the exception terminal available");
        }
    };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_crc32(
        crc32fast::Hasher::new_with_initial(previous),
        1,
    ))
}

const CRC32_BYTES_PER_REDUCTION: usize = 10;
const CRC32_REDUCTIONS_PER_SLICE: usize = 4_000;
const CRC32_BYTES_PER_SLICE: usize = CRC32_BYTES_PER_REDUCTION * CRC32_REDUCTIONS_PER_SLICE;
const CRC32_LIST_STAGING_BYTES: usize = 1_024;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_crc32(hasher: crc32fast::Hasher, data: Term, _data_argument: usize) -> NativeOutcome {
    let mut continuation = Box::new(Crc32Continuation {
        hasher,
        work: vec![data],
        binary: None,
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct Crc32BinaryCursor {
    term: Term,
    offset: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct Crc32Continuation {
    hasher: crc32fast::Hasher,
    work: Vec<Term>,
    binary: Option<Crc32BinaryCursor>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Crc32Continuation {
    fn reductions_for(bytes: usize) -> u32 {
        (bytes / CRC32_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one CRC32 slice is bounded to 4,000 reductions")
    }

    fn complete(&self, processed: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Ok(Term::int(self.hasher.clone().finalize() as i64)),
            reductions: Self::reductions_for(processed),
        }
    }

    fn badarg(processed: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Err(Exception::badarg_no_interner()),
            reductions: Self::reductions_for(processed),
        }
    }

    fn flush_staged(&mut self, staged: &[u8; CRC32_LIST_STAGING_BYTES], staged_len: &mut usize) {
        if *staged_len != 0 {
            self.hasher.update(&staged[..*staged_len]);
            *staged_len = 0;
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for Crc32Continuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut processed = 0usize;
        let mut staged = [0u8; CRC32_LIST_STAGING_BYTES];
        let mut staged_len = 0usize;
        loop {
            if self.binary.is_none() && self.work.is_empty() {
                self.flush_staged(&staged, &mut staged_len);
                return self.complete(processed);
            }
            if processed == CRC32_BYTES_PER_SLICE {
                self.flush_staged(&staged, &mut staged_len);
                return YieldingBifStep::Yielded {
                    reductions: Self::reductions_for(processed),
                };
            }

            if let Some(mut cursor) = self.binary.take() {
                // A list byte run must reach the hasher before the following
                // binary segment. Keeping the staging buffer local means every
                // yield also leaves a fully committed CRC state.
                self.flush_staged(&staged, &mut staged_len);
                let ReprView::Binary(bytes) = cursor.term.view() else {
                    return Self::badarg(processed);
                };
                let available = bytes.len().saturating_sub(cursor.offset);
                let take = available.min(CRC32_BYTES_PER_SLICE - processed);
                self.hasher
                    .update(&bytes[cursor.offset..cursor.offset + take]);
                cursor.offset += take;
                processed += take;
                if cursor.offset < bytes.len() {
                    self.binary = Some(cursor);
                }
                continue;
            }

            let term = self.work.pop().expect("nonempty checked above");
            if matches!(term.view(), ReprView::Binary(_)) {
                self.binary = Some(Crc32BinaryCursor { term, offset: 0 });
                continue;
            }
            match term.into_repr_owned() {
                ReprOwned::Nil => {}
                ReprOwned::Cons(head, tail) => {
                    self.work.push(tail);
                    self.work.push(head);
                }
                ReprOwned::Int(byte) if (0..=255).contains(&byte) => {
                    staged[staged_len] = byte as u8;
                    staged_len += 1;
                    processed += 1;
                    if staged_len == staged.len() {
                        self.flush_staged(&staged, &mut staged_len);
                    }
                }
                _ => return Self::badarg(processed),
            }
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(
            self.binary
                .iter_mut()
                .map(|cursor| &mut cursor.term)
                .chain(self.work.iter_mut()),
        )
    }

    fn term_root_count(&self) -> usize {
        usize::from(self.binary.is_some()) + self.work.len()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_crc32(hasher: crc32fast::Hasher, data_argument: usize) -> YieldingBifStart {
    start_checksum(SelectedChecksum::Crc32(hasher), data_argument)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_checksum(checksum: SelectedChecksum, data_argument: usize) -> YieldingBifStart {
    YieldingBifStart::new(ChecksumSeed {
        checksum,
        data_argument,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum SelectedChecksum {
    Crc32(crc32fast::Hasher),
    Adler(u32),
    Md5Digest(Md5Context),
    Md5Context(Md5Context),
}

#[cfg(feature = "term-heap-kernel-migration")]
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
            Self::Md5Digest(_) | Self::Md5Context(_) => 4 * CRC32_REDUCTIONS_PER_SLICE,
            Self::Crc32(_) | Self::Adler(_) => CRC32_BYTES_PER_SLICE,
        }
    }

    fn charge_for(&self, bytes: usize) -> u32 {
        let reductions = match self {
            Self::Md5Digest(_) | Self::Md5Context(_) => bytes,
            Self::Crc32(_) | Self::Adler(_) => bytes / CRC32_BYTES_PER_REDUCTION,
        };
        reductions
            .try_into()
            .expect("one checksum slice is bounded")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ChecksumSeed {
    checksum: SelectedChecksum,
    data_argument: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        work.push(*data);
        Ok(Box::new(ChecksumContinuation {
            checksum: self.checksum,
            work,
            binary: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ChecksumBinaryCursor {
    root: YieldingRootId,
    len: usize,
    offset: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ChecksumContinuation {
    checksum: SelectedChecksum,
    work: Vec<YieldingRootId>,
    binary: Option<ChecksumBinaryCursor>,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

            let root = self.work.pop().expect("nonempty checked above");
            if let Some(len) = context.binary_len(root)? {
                self.binary = Some(ChecksumBinaryCursor {
                    root,
                    len,
                    offset: 0,
                });
                continue;
            }
            match context.pop_list_root(root)? {
                YieldingListCell::Nil => context.release_root(root)?,
                YieldingListCell::Cons { head } => {
                    self.work
                        .try_reserve(2)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.work.push(root);
                    self.work.push(head);
                }
                YieldingListCell::Improper => {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "crc32_combine", arity = 3, cost = 5)]
pub fn bif_crc32_combine_3(crc1: Term, crc2: Term, len2: Term) -> Result<Term, Exception> {
    let c1 = term_to_u32(&crc1)?;
    let c2 = term_to_u32(&crc2)?;
    let len = term_to_u32(&len2)?;
    Ok(Term::int(crc32_combine(c1, c2, len as u64) as i64))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_u32_argument(args: BifArgs<'_>, index: usize) -> Result<u32, ExceptionSpec> {
    let value = match args.with_term_ref(index, |value| value.integer_sign_magnitude()) {
        Ok(Ok(value)) => value,
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    match value {
        TermIntegerSignMagnitude::Nonnegative(value) => {
            u32::try_from(value).map_err(|_| ExceptionSpec::Badarg)
        }
        TermIntegerSignMagnitude::Negative(_)
        | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow
        | TermIntegerSignMagnitude::Float
        | TermIntegerSignMagnitude::NotInteger => Err(ExceptionSpec::Badarg),
    }
}

/// Selected `erlang:crc32_combine/3` shares zlib's zero-length GF(2) rule.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "crc32_combine", arity = 3, cost = 5)]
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
fn crc32_combine(crc1: u32, crc2: u32, len2: u64) -> u32 {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "adler32", arity = 1, cost = 10)]
pub fn bif_adler32_1(data: Term) -> Result<Term, Exception> {
    let bytes = flatten_iodata(&data)?;
    let result = adler32_update(1u32, &bytes);
    Ok(Term::int(result as i64))
}

/// `erlang:adler32(PrevAdler, IoData) -> integer()`
///
/// Continue Adler-32 from a previous value.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c:adler32_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "adler32", arity = 2, cost = 10)]
pub fn bif_adler32_2(prev_adler: Term, data: Term) -> Result<Term, Exception> {
    let prev = term_to_u32(&prev_adler)?;
    let bytes = flatten_iodata(&data)?;
    let result = adler32_update(prev, &bytes);
    Ok(Term::int(result as i64))
}

/// Selected Adler-32 admission uses the same rooted, reduction-bounded
/// iodata traversal as CRC32. OTP's `do_chksum` drives both BIF families.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "adler32",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_adler32_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_checksum(
        SelectedChecksum::Adler(1),
        0,
    ))
}

/// Selected continuation form validates OTP's unsigned 32-bit seed before
/// retaining the iodata root.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "adler32",
    arity = 2,
    cost = 10,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "adler32_combine", arity = 3, cost = 5)]
pub fn bif_adler32_combine_3(adler1: Term, adler2: Term, len2: Term) -> Result<Term, Exception> {
    let a1 = term_to_u32(&adler1)?;
    let a2 = term_to_u32(&adler2)?;
    let len = term_to_u32(&len2)?;
    if len == 0 {
        return Ok(Term::int(a1 as i64));
    }
    let result = adler32_combine(a1, a2, len as u64);
    Ok(Term::int(result as i64))
}

/// Selected `erlang:adler32_combine/3` preserves OTP's zero-length shortcut.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "adler32_combine", arity = 3, cost = 5)]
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

/// Update an Adler-32 accumulator with new data.
///
/// Matches the zlib `adler32` algorithm exactly:
/// s1 = low 16 bits, s2 = high 16 bits of the accumulator.
fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = (adler & 0xffff) as u64;
    let mut s2 = ((adler >> 16) & 0xffff) as u64;

    for &b in data {
        s1 = (s1 + b as u64) % ADLER32_BASE;
        s2 = (s2 + s1) % ADLER32_BASE;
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
fn adler32_combine(adler1: u32, adler2: u32, len2: u64) -> u32 {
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

/// Every `crc32*` / `adler32*` integer argument -- both checksums and the
/// `Len2` of the `*_combine/3` pair -- is read as an unsigned value that must
/// fit in 32 bits.
///
/// OTP source: `erts/emulator/beam/erl_bif_chksum.c`, which spells the bound
/// `if (!term_to_Uint(BIF_ARG_N, &u) || ((u >> 16) >> 16) != 0)
/// BIF_ERROR(BIF_P, BADARG);` at every one of those argument positions.
fn term_to_u32(t: &Term) -> Result<u32, Exception> {
    match t.view() {
        ReprView::Int(n) if n >= 0 && n <= u32::MAX as i64 => Ok(n as u32),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Sanity check: verify DREAM's MD5 matches md-5 crate
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprOwned;
    use dreamvm_term::Term;

    fn returned(outcome: NativeOutcome) -> Term {
        match outcome {
            NativeOutcome::Return(term) => term,
            NativeOutcome::Except(exception) => panic!("unexpected exception: {exception:?}"),
            NativeOutcome::Yielding(_) => panic!("small checksum unexpectedly yielded"),
            _ => panic!("unexpected non-CPU checksum outcome"),
        }
    }

    #[test]
    fn md5_abc_matches_rfc1321_testvector() {
        // RFC 1321 test vector: MD5("abc") = 900150983cd24fb0d6963f7d28e17f72
        let data = Term::binary(b"abc".to_vec());
        let result = bif_md5_1_inner(data).expect("md5(abc)");
        let ReprOwned::Binary(bytes) = result.into_repr_owned() else {
            panic!("expected binary");
        };
        assert_eq!(
            *bytes,
            vec![
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn streaming_md5_equals_oneshot() {
        let data = b"hello world";
        let oneshot = bif_md5_1_inner(Term::binary(data.to_vec())).unwrap();

        let ctx = bif_md5_init_0_inner().unwrap();
        let ctx = bif_md5_update_2_inner(ctx, Term::binary(data.to_vec())).unwrap();
        let final_digest = bif_md5_final_1_inner(ctx).unwrap();

        let ReprOwned::Binary(os) = oneshot.into_repr_owned() else {
            panic!("expected binary")
        };
        let ReprOwned::Binary(fd) = final_digest.into_repr_owned() else {
            panic!("expected binary")
        };
        assert_eq!(os, fd);
    }

    #[test]
    fn crc32_abc_known_value() {
        // OTP: erlang:crc32(<<"abc">>) = 891568578
        let data = Term::binary(b"abc".to_vec());
        let result = returned(bif_crc32_1_inner(data).unwrap());
        let _ = dreamvm_error::extra_reductions::take_extra_reductions();
        match result.into_repr_owned() {
            ReprOwned::Int(n) => assert_eq!(n, 891568578),
            other => panic!("expected Int, got {other:?}"),
        }
    }

    #[test]
    fn adler32_abc_known_value() {
        // OTP: erlang:adler32(<<"abc">>) = 38600999
        let data = Term::binary(b"abc".to_vec());
        let result = bif_adler32_1_inner(data).unwrap();
        match result.into_repr_owned() {
            ReprOwned::Int(n) => assert_eq!(n, 38600999),
            other => panic!("expected Int, got {other:?}"),
        }
    }

    #[test]
    fn streaming_md5_multi_update() {
        // Split "hello world" across two updates; should equal oneshot.
        let oneshot = bif_md5_1_inner(Term::binary(b"hello world".to_vec())).unwrap();

        let ctx = bif_md5_init_0_inner().unwrap();
        let ctx = bif_md5_update_2_inner(ctx, Term::binary(b"hello ".to_vec())).unwrap();
        let ctx = bif_md5_update_2_inner(ctx, Term::binary(b"world".to_vec())).unwrap();
        let final_digest = bif_md5_final_1_inner(ctx).unwrap();

        let ReprOwned::Binary(os) = oneshot.into_repr_owned() else {
            panic!("expected binary")
        };
        let ReprOwned::Binary(fd) = final_digest.into_repr_owned() else {
            panic!("expected binary")
        };
        assert_eq!(os, fd);
    }

    // -- crc32_combine: matches zlib/OTP for every len2, including 0 ----------

    #[test]
    fn crc32_combine_zero_len_is_xor() {
        // OTP (29.0.5): crc32_combine(crc1, crc2, 0) == crc1 ^ crc2.
        // crc32("hello")=907060870, crc32("world")=980881731, combine(_,_,0)=208123845.
        let c1 = 907060870u32;
        let c2 = 980881731u32;
        assert_eq!(crc32_combine(c1, c2, 0), 208123845);
        assert_eq!(crc32_combine(c1, c2, 0), c1 ^ c2);
    }

    #[test]
    fn crc32_combine_matches_concatenation() {
        // OTP golden: A="The quick brown fox", B=" jumps over the lazy dog".
        // crc32(A)=3074782430, crc32_combine(crc32(A),crc32(B),len B)=1095738169.
        let crc_a = 3074782430u32;
        let crc_b = returned(
            bif_crc32_1_inner(Term::binary(b" jumps over the lazy dog".to_vec())).unwrap(),
        )
        .into_repr_owned();
        let _ = dreamvm_error::extra_reductions::take_extra_reductions();
        let ReprOwned::Int(crc_b) = crc_b else {
            panic!("expected Int")
        };
        assert_eq!(crc32_combine(crc_a, crc_b as u32, 24), 1095738169);
    }

    #[test]
    fn crc32_combine_large_len_exercises_full_table() {
        // OTP golden: len2=70000 (> any single zlib batch, multiple x2nmodp bits).
        // crc32(A)=3074782430, crc32(70000 'x')=3311487016, combine=3727335414.
        assert_eq!(crc32_combine(3074782430, 3311487016, 70000), 3727335414);
    }

    // -- adler32_combine: faithful zlib transcription ------------------------

    #[test]
    fn adler32_combine_matches_concatenation() {
        // OTP golden: adler32(<<"abc">>)=38600999, adler32(<<"def">>)=39780656,
        // adler32_combine(...,3)=136184406=adler32("abcdef").
        let a1 = 38600999u32;
        let a2 = bif_adler32_1_inner(Term::binary(b"def".to_vec()))
            .unwrap()
            .into_repr_owned();
        let ReprOwned::Int(a2) = a2 else {
            panic!("expected Int")
        };
        assert_eq!(adler32_combine(a1, a2 as u32, 3), 136184406);
    }

    #[test]
    fn adler32_combine_large_len_exercises_rem_reduction() {
        // OTP golden: len2=70000 (> ADLER32_BASE 65521, exercises the rem mod).
        // adler32(A)=1160644372, adler32(70000 'x')=740832257, combine=1040661268.
        assert_eq!(adler32_combine(1160644372, 740832257, 70000), 1040661268);
    }

    fn crc_continuation(bytes: usize) -> Crc32Continuation {
        Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![Term::binary(vec![b'x'; bytes])],
            binary: None,
        }
    }

    #[test]
    fn crc32_slice_boundary_matches_otp_bytes_per_turn() {
        for (bytes, expected_reductions) in [(39_999, 3_999), (40_000, 4_000)] {
            let mut continuation = crc_continuation(bytes);
            let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
                panic!("{bytes} bytes must complete in one OTP-sized slice");
            };
            assert_eq!(reductions, expected_reductions);
            assert_eq!(
                result.unwrap(),
                Term::int(crc32fast::hash(&vec![b'x'; bytes]) as i64)
            );
        }

        let mut continuation = crc_continuation(40_001);
        assert!(matches!(
            continuation.resume(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
            panic!("the final byte must complete on the second slice");
        };
        assert_eq!(reductions, 0, "OTP floors bytes/10 within each slice");
        assert_eq!(
            result.unwrap(),
            Term::int(crc32fast::hash(&vec![b'x'; 40_001]) as i64)
        );
    }

    #[test]
    fn crc32_retains_every_term_root_across_a_slice() {
        let tail = Term::cons(Term::int(7), Term::nil());
        let data = Term::cons(Term::binary(vec![b'x'; 40_001]), tail);
        let mut continuation = Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![data],
            binary: None,
        };

        assert!(matches!(
            continuation.resume(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(continuation.term_root_count(), 2);
        assert_eq!(
            continuation.term_roots_mut().count(),
            continuation.term_root_count()
        );
    }

    #[test]
    fn crc32_binary_cursor_retains_the_original_binary_allocation() {
        let binary = Term::binary(vec![b'x'; 40_001]);
        let original = binary.as_binary().expect("test input is binary").as_ptr();
        let mut continuation = Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![binary],
            binary: None,
        };

        assert!(matches!(
            continuation.resume(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        let retained = continuation
            .binary
            .as_ref()
            .expect("partial binary remains in the cursor")
            .term
            .as_binary()
            .expect("cursor retains a binary")
            .as_ptr();
        assert_eq!(
            retained, original,
            "a bounded slice must retain the input binary rather than copy it"
        );
    }

    #[test]
    fn crc32_resume_consumes_rewritten_cursor_and_pending_work_roots() {
        let pending = Term::cons(Term::int(7), Term::nil());
        let data = Term::cons(Term::binary(vec![b'x'; 40_001]), pending);
        let mut continuation = Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![data],
            binary: None,
        };

        assert!(matches!(
            continuation.resume(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(continuation.term_root_count(), 2);

        // Model the generic copying-GC contract: it rewrites every exposed
        // slot in place. Change both dynamic root classes so the resumed
        // checksum proves it reads the rewritten cursor and pending work,
        // rather than stale copies retained elsewhere.
        let mut rewritten_cursor = vec![b'x'; 40_000];
        rewritten_cursor.push(b'a');
        let replacements = [
            Term::binary(rewritten_cursor),
            Term::binary(vec![b'b', b'c']),
        ];
        for (root, replacement) in continuation.term_roots_mut().zip(replacements) {
            *root = replacement;
        }

        let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
            panic!("rewritten final cursor and pending binary must complete");
        };
        assert_eq!(reductions, 0);
        let mut expected = vec![b'x'; 40_000];
        expected.extend_from_slice(b"abc");
        assert_eq!(
            result.unwrap(),
            Term::int(crc32fast::hash(&expected) as i64)
        );
    }

    #[test]
    fn crc32_reports_malformed_remainder_only_when_its_slice_reaches_it() {
        let invalid_tail = Term::cons(
            Term::atom(Atom::from_utf8(b"bad").expect("test atom")),
            Term::nil(),
        );
        let data = Term::cons(Term::binary(vec![b'x'; 40_000]), invalid_tail);
        let mut continuation = Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![data],
            binary: None,
        };

        assert!(matches!(
            continuation.resume(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
            panic!("malformed tail must fail in the next slice");
        };
        assert_eq!(reductions, 0);
        assert!(result.is_err());
    }

    #[test]
    fn crc32_preserves_mixed_list_and_binary_order_while_staging_bytes() {
        let elements = [
            Term::int(1),
            Term::int(2),
            Term::binary(vec![3, 4]),
            Term::int(5),
        ];
        let data = elements
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail));
        let mut continuation = Crc32Continuation {
            hasher: crc32fast::Hasher::new(),
            work: vec![data],
            binary: None,
        };

        let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
            panic!("small mixed iodata must complete without yielding");
        };
        assert_eq!(reductions, 0);
        assert_eq!(
            result.unwrap(),
            Term::int(crc32fast::hash(&[1, 2, 3, 4, 5]) as i64)
        );
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_crc32_tests {
    use core::num::NonZeroU64;

    use super::{
        CRC32_BYTES_PER_SLICE, ChecksumBinaryCursor, ChecksumContinuation, SelectedChecksum,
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
            work: vec![root()],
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
            work: vec![root()],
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

        let updated = super::Md5Context::from_bytes(&initial)
            .unwrap()
            .update(b"abc");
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
        let context = super::Md5Context::new().update(&[0; 63]).update(&[0]);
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
        let expected = super::Md5Context::new().update(&bytes).to_bytes();
        let mut destination = Destination {
            bytes,
            released: false,
            returned: false,
            visits: 0,
        };
        let mut continuation = ChecksumContinuation {
            checksum: SelectedChecksum::Md5Context(super::Md5Context::new()),
            work: vec![root()],
            binary: None,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions: 16_000 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 0 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.checksum.binary_result().unwrap(), expected);
        assert!(destination.released);
        assert!(destination.returned);
        assert_eq!(destination.visits, 2);
    }
}
