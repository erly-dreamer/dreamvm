//! Cipher algorithm core for selected private `crypto.beam` NIF leaves.
//!
//! State here owns only bytes and cipher schedules. The lexical BIF adapter
//! projects arguments, installs results, and holds resources.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::{Arc, Mutex};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use ctr::Ctr128BE;
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude, RegionSetListVisit, TermRef, TermRefListItem,
};
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{
    ErasedResource, LexicalTermClass, RegionSetTermProjectionRejection, ResourceRef,
};
use erly_symbols::Atom;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CipherFailure {
    Badarg,
    Allocation,
    Invariant,
    Api {
        file: &'static str,
        kind: &'static str,
        line: i64,
        argument: i64,
        message: &'static str,
    },
}

pub(crate) fn crypto_api_error(
    kind: &'static str,
    line: i64,
    message: &'static str,
) -> CipherFailure {
    CipherFailure::Api {
        file: "api_ng.c",
        kind,
        line,
        argument: -1,
        message,
    }
}

pub(crate) fn api_badarg(line: i64, argument: i64, message: &'static str) -> CipherFailure {
    CipherFailure::Api {
        file: "api_ng.c",
        kind: "badarg",
        line,
        argument,
        message,
    }
}

pub(crate) fn aead_badarg(line: i64, argument: i64, message: &'static str) -> CipherFailure {
    CipherFailure::Api {
        file: "aead.c",
        kind: "badarg",
        line,
        argument,
        message,
    }
}

pub(crate) fn aead_error(line: i64, message: &'static str) -> CipherFailure {
    CipherFailure::Api {
        file: "aead.c",
        kind: "error",
        line,
        argument: -1,
        message,
    }
}

// AES-CTR type aliases (cipher 0.4 API)
// ---------------------------------------------------------------------------

type Aes128Ctr = Ctr128BE<aes::Aes128>;
type Aes192Ctr = Ctr128BE<aes::Aes192>;
type Aes256Ctr = Ctr128BE<aes::Aes256>;

// ---------------------------------------------------------------------------
// AES block encrypt helper (used by CFB/OFB/CCM)
// ---------------------------------------------------------------------------

/// Pre-expanded AES block cipher schedule (128, 192, or 256 bits).
#[derive(Clone)]
enum AesBlockCipher {
    Aes128(aes::Aes128),
    Aes192(aes::Aes192),
    Aes256(aes::Aes256),
}

impl AesBlockCipher {
    fn new(key: &[u8]) -> Result<Self, ()> {
        match key.len() {
            16 => aes::Aes128::new_from_slice(key)
                .map(Self::Aes128)
                .map_err(|_| ()),
            24 => aes::Aes192::new_from_slice(key)
                .map(Self::Aes192)
                .map_err(|_| ()),
            32 => aes::Aes256::new_from_slice(key)
                .map(Self::Aes256)
                .map_err(|_| ()),
            _ => Err(()),
        }
    }

    fn encrypt_block(&self, block: &mut [u8; 16]) {
        use aes::cipher::generic_array::GenericArray;
        let ga = GenericArray::from_mut_slice(block);
        match self {
            Self::Aes128(c) => c.encrypt_block(ga),
            Self::Aes192(c) => c.encrypt_block(ga),
            Self::Aes256(c) => c.encrypt_block(ga),
        }
    }
}

// ---------------------------------------------------------------------------
// CipherStateInner
// ---------------------------------------------------------------------------

/// CBC state: running IV plus encrypt direction.
#[derive(Clone)]
struct CbcState {
    key: Vec<u8>,
    iv: [u8; 16],
    encrypt: bool,
}

impl CbcState {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        // Whole blocks only; a trailing partial block is dropped (OTP's
        // no-padding EVP semantics: `crypto_one_time(aes_128_cbc, K, IV, D, _)`
        // returns the block-aligned prefix -- `<<>>` for a sub-block input --
        // never `badarg`). Probed live against OTP 29.0.5.
        if self.encrypt {
            cbc_encrypt(&self.key, &mut self.iv, data)
        } else {
            cbc_decrypt(&self.key, &mut self.iv, data)
        }
    }
}

/// CTR streaming state.
#[derive(Clone)]
enum CtrState {
    Aes128(Aes128Ctr),
    Aes192(Aes192Ctr),
    Aes256(Aes256Ctr),
}

impl CtrState {
    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        match self {
            Self::Aes128(c) => c.apply_keystream(&mut out),
            Self::Aes192(c) => c.apply_keystream(&mut out),
            Self::Aes256(c) => c.apply_keystream(&mut out),
        }
        out
    }
}

/// ECB state: key only, encrypt direction. No IV, no chaining -- each block is
/// enciphered independently (OpenSSL EVP_aes_*_ecb, no padding).
#[derive(Clone)]
struct EcbState {
    key: Vec<u8>,
    encrypt: bool,
}

impl EcbState {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        // Whole blocks only; a trailing partial block is dropped (OTP no-padding
        // EVP prefix, `<<>>` for a sub-block input). Probed live vs OTP 29.0.5.
        if self.encrypt {
            ecb_encrypt(&self.key, data)
        } else {
            ecb_decrypt(&self.key, data)
        }
    }
}

/// Standalone ChaCha20 streaming state (OpenSSL `EVP_chacha20` keystream).
///
/// OpenSSL treats the 16-byte IV as a little-endian 64-bit block counter
/// (`iv[0..8]`, wrapping) followed by 8 nonce bytes. The RustCrypto cipher has
/// a 32-bit counter and refuses to run past block `u32::MAX - 1`, so the
/// counter's high word is carried in the nonce's first word: a keystream
/// segment is generated by the wrapper while the low word stays below
/// `u32::MAX`, and the `u32::MAX` block itself is generated one block at a
/// time from the core (whose counter wraps without a check).
///
/// `chacha20::ChaCha20` is not `Clone` (the cipher 0.4 stream core does not
/// implement it), but `CipherStateInner` derives `Clone` for the resource
/// machinery. The state is reconstructible from its key, IV, and the absolute
/// keystream byte position, so `Clone` rebuilds the cipher and seeks. Normal
/// operation mutates the state in place via the `Arc<Mutex<>>` resource and
/// never actually clones, so this is correctness insurance, not a hot path.
struct ChaCha20State {
    key: [u8; 32],
    iv: [u8; 16],
    /// Absolute keystream byte position consumed so far.
    pos: u64,
    /// Positioned at `pos`; `None` until the first segment that needs it, and
    /// again after the `u32::MAX` block moved the counter's high word.
    cipher: Option<chacha20::ChaCha20>,
}

impl ChaCha20State {
    fn new(key: [u8; 32], iv: [u8; 16]) -> Self {
        Self {
            key,
            iv,
            pos: 0,
            cipher: None,
        }
    }

    /// The 64-bit block counter of the block containing byte `pos`.
    fn block_at(iv: &[u8; 16], pos: u64) -> u64 {
        let start = u64::from_le_bytes(iv[..8].try_into().expect("8 bytes"));
        start.wrapping_add(pos / 64)
    }

    /// The 12-byte RustCrypto nonce for a block counter: the counter's high
    /// word replaces the IV's first nonce word.
    fn nonce_for(iv: &[u8; 16], block: u64) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&((block >> 32) as u32).to_le_bytes());
        nonce[4..].copy_from_slice(&iv[8..]);
        nonce
    }

    /// A cipher positioned at byte `pos`. The block must not be the
    /// `u32::MAX` one, which only `update` handles.
    fn build(key: &[u8; 32], iv: &[u8; 16], pos: u64) -> chacha20::ChaCha20 {
        use chacha20::cipher::{KeyIvInit, StreamCipherSeek};
        let block = Self::block_at(iv, pos);
        let nonce = Self::nonce_for(iv, block);
        let mut cipher = chacha20::ChaCha20::new(key.into(), (&nonce).into());
        cipher.seek(u64::from(block as u32) * 64 + pos % 64);
        cipher
    }

    /// XOR `buf` with the keystream block `block`, from byte `offset` on.
    fn xor_last_block(&self, block: u64, offset: usize, buf: &mut [u8]) {
        use chacha20::cipher::{
            KeyIvInit, StreamCipherCore, StreamCipherSeekCore, consts::U10,
            generic_array::GenericArray,
        };
        let nonce = Self::nonce_for(&self.iv, block);
        let mut core = chacha20::ChaChaCore::<U10>::new((&self.key).into(), (&nonce).into());
        core.set_block_pos(block as u32);
        let mut keystream = GenericArray::default();
        core.write_keystream_block(&mut keystream);
        for (byte, ks) in buf.iter_mut().zip(&keystream[offset..]) {
            *byte ^= ks;
        }
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        use chacha20::cipher::StreamCipher;
        let mut out = data.to_vec();
        let mut done = 0;
        while done < out.len() {
            let block = Self::block_at(&self.iv, self.pos);
            let offset = (self.pos % 64) as usize;
            let remaining = out.len() - done;
            let take = if block as u32 == u32::MAX {
                let take = remaining.min(64 - offset);
                self.xor_last_block(block, offset, &mut out[done..done + take]);
                self.cipher = None;
                take
            } else {
                let cipher = self
                    .cipher
                    .get_or_insert_with(|| Self::build(&self.key, &self.iv, self.pos));
                let before_last = u64::from(u32::MAX - block as u32) * 64 - offset as u64;
                let take = (remaining as u64).min(before_last) as usize;
                cipher.apply_keystream(&mut out[done..done + take]);
                take
            };
            done += take;
            self.pos += take as u64;
        }
        out
    }
}

impl Clone for ChaCha20State {
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            iv: self.iv,
            pos: self.pos,
            cipher: None,
        }
    }
}

/// CFB8 state (1-byte segment CFB).
///
/// NIST SP 800-38A Section 6.3: the shift register is 16 bytes; each step
/// encrypts the register, takes the high byte, XORs with 1 plaintext/cipher
/// byte, and shifts the register left by 1 byte (appending the new output).
/// This is the standard AES-CFB8 mode OTP exposes via OpenSSL EVP_aes_*_cfb8.
#[derive(Clone)]
struct Cfb8State {
    cipher: AesBlockCipher,
    /// 16-byte shift register.
    sr: [u8; 16],
    encrypt: bool,
}

impl Cfb8State {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            let mut enc = self.sr;
            self.cipher.encrypt_block(&mut enc);
            let ks_byte = enc[0];
            let out_byte = b ^ ks_byte;
            // Shift register left by 1, append the byte fed back.
            self.sr.rotate_left(1);
            self.sr[15] = if self.encrypt { out_byte } else { b };
            out.push(out_byte);
        }
        Ok(out)
    }
}

/// CFB128 state (128-bit segment CFB).
///
/// NIST SP 800-38A Section 6.3 with s=128. OTP exposes this via OpenSSL
/// EVP_aes_*_cfb128, which treats CFB as a **byte-stream**, not a block mode:
/// any-length input is valid (byte-granular CFB is the normal case), and the
/// keystream/feedback offset carries across `crypto_update/2` calls. So `reg`
/// is the feedback register (init = IV), `ks` the enciphered keystream block,
/// and `num` the offset consumed within it -- a fresh block is enciphered every
/// 16 bytes. For a block-aligned input this coincides with full-block CFB.
/// Probed live vs OTP 29.0.5 (`crypto_one_time(aes_128_cfb128, K, IV, <<"abc">>,
/// true)` returns 3 bytes, not `badarg`).
#[derive(Clone)]
struct Cfb128State {
    cipher: AesBlockCipher,
    reg: [u8; 16],
    ks: [u8; 16],
    num: usize,
    encrypt: bool,
}

impl Cfb128State {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                self.ks = self.reg;
                self.cipher.encrypt_block(&mut self.ks);
            }
            let cb = self.ks[self.num] ^ inb;
            // Feed the ciphertext byte back (encrypt) or the input byte (decrypt).
            self.reg[self.num] = if self.encrypt { cb } else { inb };
            out.push(cb);
            self.num = (self.num + 1) % 16;
        }
        Ok(out)
    }
}

/// OFB state (Output Feedback Mode).
///
/// NIST SP 800-38A Section 6.4: encrypt the register each step to get a
/// keystream block, XOR with plaintext, and the enciphered output (NOT the
/// ciphertext) is fed back. Symmetric: encrypt and decrypt use the same
/// keystream. OTP's EVP_aes_*_ofb is a **byte-stream** (any length, offset
/// carried across calls), so `reg` doubles as feedback and keystream --
/// re-enciphered in place every 16 bytes -- and `num` is the offset within it.
/// Probed live vs OTP 29.0.5 (sub-block input returns that many bytes).
#[derive(Clone)]
struct OfbState {
    cipher: AesBlockCipher,
    reg: [u8; 16],
    num: usize,
}

impl OfbState {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                self.cipher.encrypt_block(&mut self.reg);
            }
            out.push(self.reg[self.num] ^ inb);
            self.num = (self.num + 1) % 16;
        }
        Ok(out)
    }
}

/// RC4 (ARC4) stream-cipher state (Rivest 1987). A no-IV, key-only stream
/// cipher: `crypto_one_time(rc4, Key, Data, _)` (the /4 form) and the streaming
/// API drive it. Keystream is a function of position, so the S-box + (i, j)
/// carry across `crypto_update/2` calls. Encryption and decryption are the same
/// XOR operation, so the encrypt flag is irrelevant.
///
/// Implemented inline (the KSA + PRGA are ~15 lines and unencumbered) rather
/// than pulling an `rc4` crate: it sidesteps the cipher-0.4-vs-0.5 ecosystem
/// split and RC4 has no block/mode/padding machinery to share.
#[derive(Clone)]
struct Rc4State {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4State {
    /// KSA: key-scheduling algorithm. `key` must be non-empty (guarded upstream);
    /// any length is accepted (the classic `key[i % key_len]` schedule, matching
    /// OpenSSL/OTP, which use the full key with no 256-byte cap).
    fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (idx, b) in s.iter_mut().enumerate() {
            *b = idx as u8;
        }
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        Self { s, i: 0, j: 0 }
    }

    /// PRGA: XOR each input byte with the next keystream byte.
    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for &byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.s[self.i as usize].wrapping_add(self.s[self.j as usize]) as usize];
            out.push(byte ^ k);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Legacy block ciphers (single-DES, 3DES-CFB, Blowfish, RC2, SM4)
// ---------------------------------------------------------------------------
//
// OTP 29 exposes these in `crypto:supports(ciphers)`, so they are a genuine
// v0.7-parity residual (a standard OpenSSL-linked build succeeds at them). Each
// mode is hand-rolled over the raw cipher-0.4 block function, the same posture
// as the `des_ede3_cbc` / AES-CFB/OFB paths above: the `cbc`/`cfb`/`ofb`/`ctr`
// mode crates jumped to cipher 0.5, incompatible with this crate's pinned
// cipher-0.4 stack (aes 0.8 / ctr 0.9 / des 0.8 / blowfish 0.9 / sm4 0.5 /
// rc2 0.8).
//
// The CBC/ECB block loops process only whole blocks and drop a trailing partial
// block -- this matches OTP's `crypto_one_time`, which runs OpenSSL EVP with
// padding disabled: a sub-block tail yields the block-aligned prefix (`<<>>` for
// a partial-only input), never an error. Probed live against OTP 29.0.5
// (`crypto:crypto_one_time(des_cbc, K8, IV8, <<"abc">>, true) =:= <<>>`).
//
// CFB is OpenSSL's cfb64 (8-byte block) / cfb128 (SM4, 16-byte block) segment,
// implemented as the byte-stream OpenSSL exposes: an arbitrary-length input is
// accepted, the feedback register fills byte-by-byte, and a fresh keystream
// block is enciphered every `bs` bytes (`num` tracks the offset). For a
// block-aligned input this coincides with full-block CFB. OFB and CTR are the
// analogous byte-streams. Verified against OTP 29.0.5 for sub-block, block, and
// multi-block inputs.

#[derive(Clone, Copy)]
enum LegacyBlockKind {
    Des,
    TripleDes,
    Blowfish,
    Rc2,
    Sm4,
}

impl LegacyBlockKind {
    fn block_size(self) -> usize {
        match self {
            Self::Sm4 => 16,
            _ => 8,
        }
    }

    /// Validate the key length against the block cipher's accepted range,
    /// matching what OpenSSL/OTP accept (construction would otherwise error).
    fn key_len_ok(self, len: usize) -> bool {
        match self {
            Self::Des => len == 8,
            Self::TripleDes => len == 24,
            Self::Sm4 => len == 16,
            Self::Blowfish => (4..=56).contains(&len),
            // RC2 effective key bits = len*8; the `rc2` crate expands into a
            // 128-byte buffer, so cap at 128 bytes (OTP truncates a longer key
            // to the same 128-byte schedule -- a benign >128-byte-key micro-edge
            // documented in the scope doc). Empty key is rejected as in OTP.
            Self::Rc2 => (1..=128).contains(&len),
        }
    }
}

#[derive(Clone)]
enum LegacyMode {
    /// CBC chaining: `iv` carries the previous ciphertext block.
    Cbc { iv: Vec<u8>, encrypt: bool },
    /// ECB: independent blocks, no chaining, no IV.
    Ecb { encrypt: bool },
    /// CFB byte-stream (cfb64/cfb128). `reg` is the feedback register, `ks` the
    /// current keystream block, `num` the offset consumed within it.
    Cfb {
        reg: Vec<u8>,
        ks: Vec<u8>,
        num: usize,
        encrypt: bool,
    },
    /// OFB byte-stream. `reg` doubles as feedback and keystream (encrypted in
    /// place each `bs` bytes); `num` is the offset.
    Ofb { reg: Vec<u8>, num: usize },
    /// CTR byte-stream. `ctr` is the counter block (big-endian increment), `ks`
    /// the current keystream block, `num` the offset.
    Ctr {
        ctr: Vec<u8>,
        ks: Vec<u8>,
        num: usize,
    },
}

/// A legacy block cipher + mode state. The concrete block cipher is stateless,
/// so it is reconstructed from `key` on each `update` call (the chaining lives
/// entirely in `mode`); this keeps the state cheap to `Clone` for the resource
/// machinery.
#[derive(Clone)]
struct LegacyCipherState {
    block: LegacyBlockKind,
    key: Vec<u8>,
    mode: LegacyMode,
}

impl LegacyCipherState {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let block = self.block;
        match block {
            LegacyBlockKind::Des => {
                let c = des::Des::new_from_slice(&self.key).map_err(|_| legacy_badarg())?;
                self.run_mode(&c, data)
            }
            LegacyBlockKind::TripleDes => {
                let c = des::TdesEde3::new_from_slice(&self.key).map_err(|_| legacy_badarg())?;
                self.run_mode(&c, data)
            }
            LegacyBlockKind::Blowfish => {
                // Big-endian Blowfish (the `Blowfish` default) matches OpenSSL's
                // EVP_bf_* byte order; the type must be named for inference.
                let c: blowfish::Blowfish =
                    blowfish::Blowfish::new_from_slice(&self.key).map_err(|_| legacy_badarg())?;
                self.run_mode(&c, data)
            }
            LegacyBlockKind::Rc2 => {
                // Effective key bits = key length * 8 (OTP sets
                // EVP_CTRL_SET_RC2_KEY_BITS = key.size*8, verified against OTP
                // source lib/crypto/c_src/api_ng.c).
                let c = rc2::Rc2::new_with_eff_key_len(&self.key, self.key.len() * 8);
                self.run_mode(&c, data)
            }
            LegacyBlockKind::Sm4 => {
                let c = sm4::Sm4::new_from_slice(&self.key).map_err(|_| legacy_badarg())?;
                self.run_mode(&c, data)
            }
        }
    }

    fn run_mode<C>(&mut self, cipher: &C, data: &[u8]) -> Result<Vec<u8>, CipherFailure>
    where
        C: des::cipher::BlockEncrypt + des::cipher::BlockDecrypt,
    {
        let bs = self.block.block_size();
        Ok(match &mut self.mode {
            LegacyMode::Cbc { iv, encrypt } => blk_cbc(cipher, bs, iv, data, *encrypt),
            LegacyMode::Ecb { encrypt } => blk_ecb(cipher, bs, data, *encrypt),
            LegacyMode::Cfb {
                reg,
                ks,
                num,
                encrypt,
            } => blk_cfb(cipher, reg, ks, num, data, *encrypt),
            LegacyMode::Ofb { reg, num } => blk_ofb(cipher, reg, num, data),
            LegacyMode::Ctr { ctr, ks, num } => blk_ctr(cipher, ctr, ks, num, data),
        })
    }
}

fn legacy_badarg() -> CipherFailure {
    CipherFailure::Badarg
}

/// CBC over a `bs`-byte block cipher. Whole blocks only; a trailing partial
/// block is dropped (OTP no-padding EVP semantics).
fn blk_cbc<C>(cipher: &C, bs: usize, iv: &mut [u8], data: &[u8], encrypt: bool) -> Vec<u8>
where
    C: des::cipher::BlockEncrypt + des::cipher::BlockDecrypt,
{
    use des::cipher::generic_array::GenericArray;
    let mut out = Vec::with_capacity(data.len() / bs * bs);
    let mut buf = vec![0u8; bs];
    for block in data.chunks_exact(bs) {
        if encrypt {
            for i in 0..bs {
                buf[i] = block[i] ^ iv[i];
            }
            cipher.encrypt_block(GenericArray::from_mut_slice(&mut buf));
            iv.copy_from_slice(&buf);
            out.extend_from_slice(&buf);
        } else {
            buf.copy_from_slice(block);
            cipher.decrypt_block(GenericArray::from_mut_slice(&mut buf));
            for i in 0..bs {
                buf[i] ^= iv[i];
            }
            iv.copy_from_slice(block);
            out.extend_from_slice(&buf);
        }
    }
    out
}

/// ECB over a `bs`-byte block cipher. Whole blocks only (no padding).
fn blk_ecb<C>(cipher: &C, bs: usize, data: &[u8], encrypt: bool) -> Vec<u8>
where
    C: des::cipher::BlockEncrypt + des::cipher::BlockDecrypt,
{
    use des::cipher::generic_array::GenericArray;
    let mut out = Vec::with_capacity(data.len() / bs * bs);
    let mut buf = vec![0u8; bs];
    for block in data.chunks_exact(bs) {
        buf.copy_from_slice(block);
        if encrypt {
            cipher.encrypt_block(GenericArray::from_mut_slice(&mut buf));
        } else {
            cipher.decrypt_block(GenericArray::from_mut_slice(&mut buf));
        }
        out.extend_from_slice(&buf);
    }
    out
}

/// CFB byte-stream (OpenSSL cfb64/cfb128 full-block feedback). Arbitrary length.
fn blk_cfb<C>(
    cipher: &C,
    reg: &mut [u8],
    ks: &mut [u8],
    num: &mut usize,
    data: &[u8],
    encrypt: bool,
) -> Vec<u8>
where
    C: des::cipher::BlockEncrypt,
{
    use des::cipher::generic_array::GenericArray;
    let bs = reg.len();
    let mut out = Vec::with_capacity(data.len());
    for &inb in data {
        if *num == 0 {
            ks.copy_from_slice(reg);
            cipher.encrypt_block(GenericArray::from_mut_slice(ks));
        }
        let cb = ks[*num] ^ inb;
        reg[*num] = if encrypt { cb } else { inb };
        out.push(cb);
        *num = (*num + 1) % bs;
    }
    out
}

/// OFB byte-stream. `reg` is re-enciphered in place each `bs` bytes and doubles
/// as the keystream (symmetric: no direction flag).
fn blk_ofb<C>(cipher: &C, reg: &mut [u8], num: &mut usize, data: &[u8]) -> Vec<u8>
where
    C: des::cipher::BlockEncrypt,
{
    use des::cipher::generic_array::GenericArray;
    let bs = reg.len();
    let mut out = Vec::with_capacity(data.len());
    for &inb in data {
        if *num == 0 {
            cipher.encrypt_block(GenericArray::from_mut_slice(reg));
        }
        out.push(reg[*num] ^ inb);
        *num = (*num + 1) % bs;
    }
    out
}

/// CTR byte-stream (big-endian counter increment over the whole block).
fn blk_ctr<C>(cipher: &C, ctr: &mut [u8], ks: &mut [u8], num: &mut usize, data: &[u8]) -> Vec<u8>
where
    C: des::cipher::BlockEncrypt,
{
    use des::cipher::generic_array::GenericArray;
    let bs = ctr.len();
    let mut out = Vec::with_capacity(data.len());
    for &inb in data {
        if *num == 0 {
            ks.copy_from_slice(ctr);
            cipher.encrypt_block(GenericArray::from_mut_slice(ks));
            // Big-endian +1 over the full counter block (OpenSSL CTR).
            for byte in ctr.iter_mut().rev() {
                *byte = byte.wrapping_add(1);
                if *byte != 0 {
                    break;
                }
            }
        }
        out.push(ks[*num] ^ inb);
        *num = (*num + 1) % bs;
    }
    out
}

// `CtrState` carries the full AES key schedule, so the enum is large. It lives
// behind an `Arc<Mutex<>>` resource and is allocated once per cipher state;
// boxing the variant would add indirection without a real win.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum CipherStateInner {
    Cbc(CbcState),
    Ctr(CtrState),
    Ecb(EcbState),
    ChaCha20(ChaCha20State),
    Cfb8(Cfb8State),
    Cfb128(Cfb128State),
    Ofb(OfbState),
    Rc4(Rc4State),
    Legacy(LegacyCipherState),
}

impl CipherStateInner {
    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        match self {
            Self::Cbc(s) => s.update(data),
            Self::Ctr(s) => Ok(s.update(data)),
            Self::Ecb(s) => s.update(data),
            Self::ChaCha20(s) => Ok(s.update(data)),
            Self::Cfb8(s) => s.update(data),
            Self::Cfb128(s) => s.update(data),
            Self::Ofb(s) => s.update(data),
            Self::Rc4(s) => Ok(s.update(data)),
            Self::Legacy(s) => s.update(data),
        }
    }

    /// Block size for the OpenSSL-style residual buffer, or `None` for stream
    /// modes.
    ///
    /// Block modes (CBC/ECB, incl. 3DES-CBC and the legacy CBC/ECB families)
    /// process only whole blocks; OpenSSL's `EVP_CipherUpdate` buffers a
    /// sub-block remainder on the context and prepends it to the next update
    /// (OTP `ng_crypto_update`, `lib/crypto/c_src/api_ng.c:409-497`). Returning
    /// `Some(bs)` routes those modes through the residual buffer in
    /// `CipherStateResource::update`. Stream modes (CTR/CFB/OFB/ChaCha20/RC4)
    /// carry a byte offset internally and need no cross-update buffering, so
    /// they return `None` and feed straight through.
    fn residual_block_size(&self) -> Option<usize> {
        match self {
            Self::Cbc(_) => Some(16),
            Self::Ecb(_) => Some(16),
            Self::Legacy(s) => match s.mode {
                LegacyMode::Cbc { .. } | LegacyMode::Ecb { .. } => Some(s.block.block_size()),
                LegacyMode::Cfb { .. } | LegacyMode::Ofb { .. } | LegacyMode::Ctr { .. } => None,
            },
            Self::Ctr(_)
            | Self::ChaCha20(_)
            | Self::Cfb8(_)
            | Self::Cfb128(_)
            | Self::Ofb(_)
            | Self::Rc4(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------

// Cipher kind resolution
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CipherKind {
    Aes128Cbc,
    Aes192Cbc,
    Aes256Cbc,
    Aes128Ctr,
    Aes192Ctr,
    Aes256Ctr,
    Aes128Ecb,
    Aes192Ecb,
    Aes256Ecb,
    /// Standalone ChaCha20 stream cipher (RFC 8439 / OpenSSL EVP_chacha20).
    /// 32-byte key, 16-byte IV = `[32-bit counter LE][96-bit nonce]`.
    ChaCha20,
    /// CFB8: 1-byte segment cipher feedback (NIST SP 800-38A, s=8).
    Aes128Cfb8,
    Aes192Cfb8,
    Aes256Cfb8,
    /// CFB128: 16-byte segment (full-block) cipher feedback (NIST SP 800-38A, s=128).
    Aes128Cfb128,
    Aes192Cfb128,
    Aes256Cfb128,
    /// OFB: Output Feedback Mode (NIST SP 800-38A Section 6.4).
    Aes128Ofb,
    Aes192Ofb,
    Aes256Ofb,
    /// RC4 (ARC4) stream cipher. No IV, any non-empty key length. The /4
    /// (no-IV) one-shot form and the streaming API drive it.
    Rc4,
    /// AEAD ciphers (GCM / CCM / ChaCha20-Poly1305). Recognised only so the streaming
    /// (`crypto_init`) and one-shot (`crypto_one_time`) paths can reject them
    /// with `badarg`, matching OTP's `AEAD_CIPHER` guard. AEAD operations run
    /// through the dedicated `crypto_one_time_aead/{6,7}` BIFs.
    Aead,
    /// Legacy block ciphers OTP 29 exposes: single-DES, 3DES, Blowfish, RC2,
    /// SM4. Carries the block cipher + mode; the mode loop is hand-rolled over
    /// the cipher-0.4 block function (see `LegacyCipherState`).
    Legacy(LegacyBlockKind, LegacyModeKind),
}

#[derive(Clone, Copy)]
enum LegacyModeKind {
    Cbc,
    Ecb,
    Cfb,
    Ofb,
    Ctr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyLenRule {
    Exact(usize),
    AesAny,
    Range(usize, usize),
    NonEmpty,
}

impl KeyLenRule {
    fn is_valid(self, len: usize) -> bool {
        match self {
            Self::Exact(n) => len == n,
            Self::AesAny => matches!(len, 16 | 24 | 32),
            Self::Range(min, max) => (min..=max).contains(&len),
            Self::NonEmpty => len > 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AeadAlgorithm {
    AesGcm,
    AesCcm,
    Sm4Gcm,
    Sm4Ccm,
    ChaCha20Poly1305,
}

#[derive(Clone, Copy)]
enum CipherFamily {
    Fixed(CipherKind),
    AesMode {
        k128: CipherKind,
        k192: CipherKind,
        k256: CipherKind,
    },
    Aead(AeadAlgorithm),
}

impl CipherFamily {
    fn resolve(self, key_len: usize) -> Result<CipherKind, CipherFailure> {
        match self {
            Self::Fixed(kind) => Ok(kind),
            Self::AesMode { k128, k192, k256 } => match key_len {
                16 => Ok(k128),
                24 => Ok(k192),
                32 => Ok(k256),
                _ => Err(CipherFailure::Badarg),
            },
            Self::Aead(_) => Ok(CipherKind::Aead),
        }
    }
}

#[derive(Clone, Copy)]
struct CipherDescriptor {
    key_rule: KeyLenRule,
    iv_len: usize,
    family: CipherFamily,
}

fn lookup_cipher_descriptor(name: &str) -> Option<CipherDescriptor> {
    use CipherFamily::*;
    use KeyLenRule::*;
    match name {
        "aes_128_cbc" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Aes128Cbc),
        }),
        "aes_192_cbc" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Fixed(CipherKind::Aes192Cbc),
        }),
        "aes_256_cbc" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::Aes256Cbc),
        }),
        "aes_cbc" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: AesMode {
                k128: CipherKind::Aes128Cbc,
                k192: CipherKind::Aes192Cbc,
                k256: CipherKind::Aes256Cbc,
            },
        }),

        "aes_128_ctr" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Aes128Ctr),
        }),
        "aes_192_ctr" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Fixed(CipherKind::Aes192Ctr),
        }),
        "aes_256_ctr" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::Aes256Ctr),
        }),
        "aes_ctr" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: AesMode {
                k128: CipherKind::Aes128Ctr,
                k192: CipherKind::Aes192Ctr,
                k256: CipherKind::Aes256Ctr,
            },
        }),

        "aes_128_ecb" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 0,
            family: Fixed(CipherKind::Aes128Ecb),
        }),
        "aes_192_ecb" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 0,
            family: Fixed(CipherKind::Aes192Ecb),
        }),
        "aes_256_ecb" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 0,
            family: Fixed(CipherKind::Aes256Ecb),
        }),
        "aes_ecb" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 0,
            family: AesMode {
                k128: CipherKind::Aes128Ecb,
                k192: CipherKind::Aes192Ecb,
                k256: CipherKind::Aes256Ecb,
            },
        }),

        "aes_128_cfb8" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Aes128Cfb8),
        }),
        "aes_192_cfb8" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Fixed(CipherKind::Aes192Cfb8),
        }),
        "aes_256_cfb8" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::Aes256Cfb8),
        }),
        "aes_cfb8" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: AesMode {
                k128: CipherKind::Aes128Cfb8,
                k192: CipherKind::Aes192Cfb8,
                k256: CipherKind::Aes256Cfb8,
            },
        }),

        "aes_128_cfb128" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Aes128Cfb128),
        }),
        "aes_192_cfb128" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Fixed(CipherKind::Aes192Cfb128),
        }),
        "aes_256_cfb128" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::Aes256Cfb128),
        }),
        "aes_cfb128" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: AesMode {
                k128: CipherKind::Aes128Cfb128,
                k192: CipherKind::Aes192Cfb128,
                k256: CipherKind::Aes256Cfb128,
            },
        }),

        "aes_128_ofb" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Aes128Ofb),
        }),
        "aes_192_ofb" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Fixed(CipherKind::Aes192Ofb),
        }),
        "aes_256_ofb" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::Aes256Ofb),
        }),
        "aes_ofb" if crate::extensions::dream_extensions_enabled() => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: AesMode {
                k128: CipherKind::Aes128Ofb,
                k192: CipherKind::Aes192Ofb,
                k256: CipherKind::Aes256Ofb,
            },
        }),
        "aes_ofb" => None,

        "chacha20" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Fixed(CipherKind::ChaCha20),
        }),
        "rc4" => Some(CipherDescriptor {
            key_rule: NonEmpty,
            iv_len: 0,
            family: Fixed(CipherKind::Rc4),
        }),

        "des_ede3_cbc" | "des3_cbc" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::TripleDes,
                LegacyModeKind::Cbc,
            )),
        }),
        "des_ede3_cfb" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::TripleDes,
                LegacyModeKind::Cfb,
            )),
        }),

        "des_cbc" => Some(CipherDescriptor {
            key_rule: Exact(8),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Des,
                LegacyModeKind::Cbc,
            )),
        }),
        "des_ecb" => Some(CipherDescriptor {
            key_rule: Exact(8),
            iv_len: 0,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Des,
                LegacyModeKind::Ecb,
            )),
        }),
        "des_cfb" => Some(CipherDescriptor {
            key_rule: Exact(8),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Des,
                LegacyModeKind::Cfb,
            )),
        }),

        "blowfish_cbc" => Some(CipherDescriptor {
            key_rule: Range(4, 56),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Blowfish,
                LegacyModeKind::Cbc,
            )),
        }),
        "blowfish_ecb" => Some(CipherDescriptor {
            key_rule: Range(4, 56),
            iv_len: 0,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Blowfish,
                LegacyModeKind::Ecb,
            )),
        }),
        "blowfish_cfb64" => Some(CipherDescriptor {
            key_rule: Range(4, 56),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Blowfish,
                LegacyModeKind::Cfb,
            )),
        }),
        "blowfish_ofb64" => Some(CipherDescriptor {
            key_rule: Range(4, 56),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Blowfish,
                LegacyModeKind::Ofb,
            )),
        }),

        "rc2_cbc" => Some(CipherDescriptor {
            key_rule: Range(1, 128),
            iv_len: 8,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Rc2,
                LegacyModeKind::Cbc,
            )),
        }),

        "sm4_cbc" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Sm4,
                LegacyModeKind::Cbc,
            )),
        }),
        "sm4_ecb" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 0,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Sm4,
                LegacyModeKind::Ecb,
            )),
        }),
        "sm4_cfb" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Sm4,
                LegacyModeKind::Cfb,
            )),
        }),
        "sm4_ofb" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Sm4,
                LegacyModeKind::Ofb,
            )),
        }),
        "sm4_ctr" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Fixed(CipherKind::Legacy(
                LegacyBlockKind::Sm4,
                LegacyModeKind::Ctr,
            )),
        }),

        "aes_128_gcm" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesGcm),
        }),
        "aes_192_gcm" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesGcm),
        }),
        "aes_256_gcm" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesGcm),
        }),
        "aes_gcm" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesGcm),
        }),

        "aes_128_ccm" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesCcm),
        }),
        "aes_192_ccm" => Some(CipherDescriptor {
            key_rule: Exact(24),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesCcm),
        }),
        "aes_256_ccm" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesCcm),
        }),
        "aes_ccm" => Some(CipherDescriptor {
            key_rule: AesAny,
            iv_len: 16,
            family: Aead(AeadAlgorithm::AesCcm),
        }),

        "sm4_gcm" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Aead(AeadAlgorithm::Sm4Gcm),
        }),
        "sm4_ccm" => Some(CipherDescriptor {
            key_rule: Exact(16),
            iv_len: 16,
            family: Aead(AeadAlgorithm::Sm4Ccm),
        }),

        "chacha20_poly1305" => Some(CipherDescriptor {
            key_rule: Exact(32),
            iv_len: 16,
            family: Aead(AeadAlgorithm::ChaCha20Poly1305),
        }),

        _ => None,
    }
}

/// Build a legacy block-cipher state. Validates key/IV lengths against what
/// OpenSSL/OTP accept (a bad length is `badarg`, matching OTP).
fn build_legacy_state(
    block: LegacyBlockKind,
    mode: LegacyModeKind,
    key: &[u8],
    iv: &[u8],
    encrypt: bool,
) -> Result<CipherStateInner, CipherFailure> {
    if !block.key_len_ok(key.len()) {
        return Err(legacy_badarg());
    }
    let bs = block.block_size();
    let mode = match mode {
        LegacyModeKind::Ecb => {
            // ECB has no IV; the /4 one-shot and streaming /3 paths pass an empty
            // IV. Reject a non-empty IV defensively (as the AES-ECB path does).
            if !iv.is_empty() {
                return Err(legacy_badarg());
            }
            LegacyMode::Ecb { encrypt }
        }
        LegacyModeKind::Cbc => {
            if iv.len() != bs {
                return Err(legacy_badarg());
            }
            LegacyMode::Cbc {
                iv: iv.to_vec(),
                encrypt,
            }
        }
        LegacyModeKind::Cfb => {
            if iv.len() != bs {
                return Err(legacy_badarg());
            }
            LegacyMode::Cfb {
                reg: iv.to_vec(),
                ks: vec![0u8; bs],
                num: 0,
                encrypt,
            }
        }
        LegacyModeKind::Ofb => {
            if iv.len() != bs {
                return Err(legacy_badarg());
            }
            LegacyMode::Ofb {
                reg: iv.to_vec(),
                num: 0,
            }
        }
        LegacyModeKind::Ctr => {
            if iv.len() != bs {
                return Err(legacy_badarg());
            }
            LegacyMode::Ctr {
                ctr: iv.to_vec(),
                ks: vec![0u8; bs],
                num: 0,
            }
        }
    };
    Ok(CipherStateInner::Legacy(LegacyCipherState {
        block,
        key: key.to_vec(),
        mode,
    }))
}

fn build_cipher_state(
    kind: CipherKind,
    key: &[u8],
    iv: &[u8],
    encrypt: bool,
) -> Result<CipherStateInner, CipherFailure> {
    match kind {
        CipherKind::Aes128Cbc | CipherKind::Aes192Cbc | CipherKind::Aes256Cbc => {
            if iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Cbc(CbcState {
                key: key.to_vec(),
                iv: iv_arr,
                encrypt,
            }))
        }
        CipherKind::Aes128Ctr => {
            if key.len() != 16 || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes128(Aes128Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        CipherKind::Aes192Ctr => {
            if key.len() != 24 || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes192(Aes192Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        CipherKind::Aes256Ctr => {
            if key.len() != 32 || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes256(Aes256Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        // ECB: key only (no IV chaining). OpenSSL accepts an IV argument but
        // ignores it for ECB; OTP's `crypto_one_time(aes_128_ecb, Key, Data,
        // Flag)` is the /4 form (no IV). Reject any non-empty IV defensively --
        // the one-shot /4 and streaming /3 paths pass an empty IV.
        CipherKind::Aes128Ecb | CipherKind::Aes192Ecb | CipherKind::Aes256Ecb => {
            let expected_key = match kind {
                CipherKind::Aes128Ecb => 16,
                CipherKind::Aes192Ecb => 24,
                _ => 32,
            };
            if key.len() != expected_key || !iv.is_empty() {
                return Err(CipherFailure::Badarg);
            }
            Ok(CipherStateInner::Ecb(EcbState {
                key: key.to_vec(),
                encrypt,
            }))
        }
        // ChaCha20: 32-byte key, 16-byte IV = [64-bit counter LE][64-bit nonce]
        // (OpenSSL EVP_chacha20); see `ChaCha20State` for the split.
        CipherKind::ChaCha20 => {
            if key.len() != 32 || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            let mut key_arr = [0u8; 32];
            key_arr.copy_from_slice(key);
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::ChaCha20(ChaCha20State::new(
                key_arr, iv_arr,
            )))
        }
        // RC4: key only (no IV). OpenSSL/OTP accept any key length via the
        // classic `key[i % len]` KSA; an empty key would divide by zero in the
        // schedule (and OpenSSL's empty-key path reads out of bounds -- UB), so
        // DREAM requires a non-empty key. A non-empty IV is rejected (the /4
        // one-shot and streaming /3 paths pass an empty IV). The encrypt flag is
        // irrelevant (stream XOR), so it is not consulted.
        CipherKind::Rc4 => {
            if key.is_empty() || !iv.is_empty() {
                return Err(CipherFailure::Badarg);
            }
            Ok(CipherStateInner::Rc4(Rc4State::new(key)))
        }
        // CFB8: key (16/24/32 bytes), IV = 16 bytes, 1-byte segment.
        CipherKind::Aes128Cfb8 | CipherKind::Aes192Cfb8 | CipherKind::Aes256Cfb8 => {
            let expected_key = match kind {
                CipherKind::Aes128Cfb8 => 16,
                CipherKind::Aes192Cfb8 => 24,
                _ => 32,
            };
            if key.len() != expected_key || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            let cipher = AesBlockCipher::new(key).map_err(|_| CipherFailure::Badarg)?;
            let mut sr = [0u8; 16];
            sr.copy_from_slice(iv);
            Ok(CipherStateInner::Cfb8(Cfb8State {
                cipher,
                sr,
                encrypt,
            }))
        }
        // CFB128: key (16/24/32 bytes), IV = 16 bytes, 16-byte segment.
        CipherKind::Aes128Cfb128 | CipherKind::Aes192Cfb128 | CipherKind::Aes256Cfb128 => {
            let expected_key = match kind {
                CipherKind::Aes128Cfb128 => 16,
                CipherKind::Aes192Cfb128 => 24,
                _ => 32,
            };
            if key.len() != expected_key || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            let cipher = AesBlockCipher::new(key).map_err(|_| CipherFailure::Badarg)?;
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Cfb128(Cfb128State {
                cipher,
                reg: iv_arr,
                ks: [0u8; 16],
                num: 0,
                encrypt,
            }))
        }
        // OFB: key (16/24/32 bytes), IV = 16 bytes. Symmetric (no direction flag needed).
        CipherKind::Aes128Ofb | CipherKind::Aes192Ofb | CipherKind::Aes256Ofb => {
            let expected_key = match kind {
                CipherKind::Aes128Ofb => 16,
                CipherKind::Aes192Ofb => 24,
                _ => 32,
            };
            if key.len() != expected_key || iv.len() != 16 {
                return Err(CipherFailure::Badarg);
            }
            let cipher = AesBlockCipher::new(key).map_err(|_| CipherFailure::Badarg)?;
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Ofb(OfbState {
                cipher,
                reg: iv_arr,
                num: 0,
            }))
        }
        // AEAD ciphers never reach the streaming state machine: `crypto_init`
        // and `crypto_one_time` reject them with `badarg` (OTP's `AEAD_CIPHER`
        // guard) before calling here, and AEAD operations run through
        // `crypto_one_time_aead/{6,7}`. Defensive arm keeps the match total.
        CipherKind::Aead => Err(CipherFailure::Badarg),
        CipherKind::Legacy(block, mode) => build_legacy_state(block, mode, key, iv, encrypt),
    }
}

// ---------------------------------------------------------------------------

// CBC encrypt / decrypt (block-aligned, no padding)
// ---------------------------------------------------------------------------

pub(crate) fn cbc_encrypt(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
) -> Result<Vec<u8>, CipherFailure> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => cbc_enc_with::<aes::Aes128>(key, iv, data, &mut out)?,
        24 => cbc_enc_with::<aes::Aes192>(key, iv, data, &mut out)?,
        32 => cbc_enc_with::<aes::Aes256>(key, iv, data, &mut out)?,
        _ => return Err(CipherFailure::Badarg),
    }
    Ok(out)
}

fn cbc_enc_with<C: BlockEncrypt + KeyInit>(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), CipherFailure> {
    use aes::cipher::generic_array::GenericArray;
    let cipher = C::new_from_slice(key).map_err(|_| CipherFailure::Badarg)?;
    for (block_in, block_out) in data.as_chunks::<16>().0.iter().zip(out.chunks_mut(16)) {
        let mut xored: [u8; 16] = [0u8; 16];
        for i in 0..16 {
            xored[i] = block_in[i] ^ iv[i];
        }
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(&xored);
        cipher.encrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
        iv.copy_from_slice(ga.as_slice());
    }
    Ok(())
}

pub(crate) fn cbc_decrypt(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
) -> Result<Vec<u8>, CipherFailure> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => cbc_dec_with::<aes::Aes128>(key, iv, data, &mut out)?,
        24 => cbc_dec_with::<aes::Aes192>(key, iv, data, &mut out)?,
        32 => cbc_dec_with::<aes::Aes256>(key, iv, data, &mut out)?,
        _ => return Err(CipherFailure::Badarg),
    }
    Ok(out)
}

fn cbc_dec_with<C: BlockDecrypt + KeyInit>(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), CipherFailure> {
    use aes::cipher::generic_array::GenericArray;
    let cipher = C::new_from_slice(key).map_err(|_| CipherFailure::Badarg)?;
    for (block_in, block_out) in data.as_chunks::<16>().0.iter().zip(out.chunks_mut(16)) {
        let next_iv: [u8; 16] = *block_in;
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.decrypt_block(&mut ga);
        for i in 0..16 {
            block_out[i] = ga[i] ^ iv[i];
        }
        *iv = next_iv;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ECB encrypt / decrypt (block-aligned, no padding, no chaining)
// ---------------------------------------------------------------------------

fn ecb_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => ecb_enc_with::<aes::Aes128>(key, data, &mut out)?,
        24 => ecb_enc_with::<aes::Aes192>(key, data, &mut out)?,
        32 => ecb_enc_with::<aes::Aes256>(key, data, &mut out)?,
        _ => return Err(CipherFailure::Badarg),
    }
    Ok(out)
}

fn ecb_enc_with<C: BlockEncrypt + KeyInit>(
    key: &[u8],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), CipherFailure> {
    use aes::cipher::generic_array::GenericArray;
    let cipher = C::new_from_slice(key).map_err(|_| CipherFailure::Badarg)?;
    for (block_in, block_out) in data.as_chunks::<16>().0.iter().zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.encrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}

fn ecb_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => ecb_dec_with::<aes::Aes128>(key, data, &mut out)?,
        24 => ecb_dec_with::<aes::Aes192>(key, data, &mut out)?,
        32 => ecb_dec_with::<aes::Aes256>(key, data, &mut out)?,
        _ => return Err(CipherFailure::Badarg),
    }
    Ok(out)
}

fn ecb_dec_with<C: BlockDecrypt + KeyInit>(
    key: &[u8],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), CipherFailure> {
    use aes::cipher::generic_array::GenericArray;
    let cipher = C::new_from_slice(key).map_err(|_| CipherFailure::Badarg)?;
    for (block_in, block_out) in data.as_chunks::<16>().0.iter().zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.decrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CipherPadding {
    Undefined,
    None,
    Pkcs,
    Zero,
    Random,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CipherOptions {
    pub(crate) encrypt: bool,
    pub(crate) padding: CipherPadding,
}

#[derive(Clone)]
pub(crate) struct StreamState {
    inner: CipherStateInner,
    residual: Vec<u8>,
    rejected_pkcs_plaintext: Vec<u8>,
    options: CipherOptions,
    size: u32,
    padded_size: i64,
    otp_padding_applied: bool,
}

impl StreamState {
    fn new(inner: CipherStateInner, options: CipherOptions) -> Self {
        Self {
            inner,
            residual: Vec::new(),
            rejected_pkcs_plaintext: Vec::new(),
            options,
            size: 0,
            padded_size: -1,
            otp_padding_applied: false,
        }
    }

    pub(crate) fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        self.size = self.size.wrapping_add(data.len() as u32);
        match self.inner.residual_block_size() {
            None => self.inner.update(data),
            Some(block_size) => {
                let hold_last_block =
                    !self.options.encrypt && self.options.padding == CipherPadding::Pkcs;
                if !hold_last_block
                    && self.residual.is_empty()
                    && data.len().is_multiple_of(block_size)
                {
                    return self.inner.update(data);
                }
                let mut combined = std::mem::take(&mut self.residual);
                combined.extend_from_slice(data);
                let whole = combined.len() / block_size * block_size;
                let process_len = if hold_last_block {
                    whole.saturating_sub(block_size)
                } else {
                    whole
                };
                let out = if self.rejected_pkcs_plaintext.is_empty() {
                    self.inner.update(&combined[..process_len])?
                } else {
                    let mut out = std::mem::take(&mut self.rejected_pkcs_plaintext);
                    out.extend(self.inner.update(&combined[..process_len])?);
                    out
                };
                self.residual = combined[process_len..].to_vec();
                Ok(out)
            }
        }
    }

    pub(crate) fn finalize(&mut self) -> Result<Vec<u8>, CipherFailure> {
        let Some(block_size) = self.inner.residual_block_size() else {
            self.padded_size = 0;
            return Ok(Vec::new());
        };
        if self.options.encrypt {
            let remainder = self.size as usize % block_size;
            let padding_size = if remainder == 0 {
                0
            } else {
                block_size - remainder
            };
            self.padded_size = match self.options.padding {
                CipherPadding::Pkcs if padding_size == 0 => block_size as i64,
                _ => padding_size as i64,
            };
        }
        if self.otp_padding_applied {
            return Err(crypto_api_error("error", 612, "Padding failed"));
        }
        match (self.options.encrypt, self.options.padding) {
            (_, CipherPadding::Undefined) => Ok(Vec::new()),
            (true, CipherPadding::None) if !self.residual.is_empty() => Err(crypto_api_error(
                "error",
                608,
                "Padding 'none' but unfilled last block",
            )),
            (false, CipherPadding::None | CipherPadding::Zero | CipherPadding::Random)
                if !self.residual.is_empty() =>
            {
                Err(crypto_api_error("error", 636, "Can't finalize"))
            }
            (_, CipherPadding::None) | (false, CipherPadding::Zero | CipherPadding::Random) => {
                Ok(Vec::new())
            }
            (true, CipherPadding::Zero | CipherPadding::Random) => {
                if self.residual.is_empty() {
                    return Ok(Vec::new());
                }
                let mut block = std::mem::take(&mut self.residual);
                let padding_len = block_size - block.len();
                let start = block.len();
                block.resize(block_size, 0);
                if self.options.padding == CipherPadding::Random {
                    use rand::RngCore;
                    rand::rngs::OsRng.fill_bytes(&mut block[start..start + padding_len]);
                }
                let output = self.inner.update(&block)?;
                self.otp_padding_applied = true;
                Ok(output)
            }
            (true, CipherPadding::Pkcs) => {
                let mut block = std::mem::take(&mut self.residual);
                let padding_len = block_size - block.len();
                block.resize(block_size, padding_len as u8);
                self.inner.update(&block)
            }
            (false, CipherPadding::Pkcs) => {
                if self.residual.len() != block_size {
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                }
                let final_block = std::mem::take(&mut self.residual);
                let mut plaintext = self.inner.update(&final_block)?;
                let Some(&padding_len) = plaintext.last() else {
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                };
                let padding_len = padding_len as usize;
                let mut mismatch = 0u8;
                for (index, byte) in plaintext.iter().rev().take(block_size).enumerate() {
                    let mask = ((index < padding_len) as u8).wrapping_neg();
                    mismatch |= mask & (*byte ^ padding_len as u8);
                }
                if padding_len == 0 || padding_len > block_size || mismatch != 0 {
                    self.rejected_pkcs_plaintext = self.inner.update(&plaintext)?;
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                }
                plaintext.truncate(plaintext.len() - padding_len);
                Ok(plaintext)
            }
        }
    }

    pub(crate) fn data(&self) -> CipherData {
        CipherData {
            size: (self.size as i32) as i64,
            padding_size: self.padded_size,
            padding: self.options.padding,
            encrypt: self.options.encrypt,
        }
    }

    pub(crate) fn reset_direction(&mut self, encrypt: bool) {
        self.options.encrypt = encrypt;
        match &mut self.inner {
            CipherStateInner::Cbc(state) => state.encrypt = encrypt,
            CipherStateInner::Ecb(state) => state.encrypt = encrypt,
            CipherStateInner::Cfb8(state) => state.encrypt = encrypt,
            CipherStateInner::Cfb128(state) => state.encrypt = encrypt,
            CipherStateInner::Legacy(state) => match &mut state.mode {
                LegacyMode::Cbc { encrypt: mode, .. }
                | LegacyMode::Ecb { encrypt: mode }
                | LegacyMode::Cfb { encrypt: mode, .. } => *mode = encrypt,
                LegacyMode::Ofb { .. } | LegacyMode::Ctr { .. } => {}
            },
            CipherStateInner::Ctr(_)
            | CipherStateInner::ChaCha20(_)
            | CipherStateInner::Ofb(_)
            | CipherStateInner::Rc4(_) => {}
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CipherData {
    pub(crate) size: i64,
    pub(crate) padding_size: i64,
    pub(crate) padding: CipherPadding,
    pub(crate) encrypt: bool,
}

/// Opaque streaming state. The private NIFs mutate it in place only after
/// their selected result has installed successfully.
pub(crate) struct CipherStateResource {
    state: Mutex<Option<StreamState>>,
}

impl CipherStateResource {
    fn new(state: StreamState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(state)),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<Self>())
    }
}

impl ErasedResource for CipherStateResource {
    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.is_none())
            .unwrap_or(true)
    }

    fn force_close(&self) {
        if let Ok(mut state) = self.state.lock() {
            let _ = state.take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl From<RegionSetTermProjectionRejection> for CipherFailure {
    fn from(rejection: RegionSetTermProjectionRejection) -> Self {
        match ExceptionSpec::from(rejection) {
            ExceptionSpec::SystemLimit => Self::Allocation,
            _ => Self::Invariant,
        }
    }
}

impl From<BifArgAccessRejection> for CipherFailure {
    fn from(rejection: BifArgAccessRejection) -> Self {
        match ExceptionSpec::from(rejection) {
            ExceptionSpec::SystemLimit => Self::Allocation,
            _ => Self::Invariant,
        }
    }
}

impl From<NativeCallInstallRejection> for CipherFailure {
    fn from(rejection: NativeCallInstallRejection) -> Self {
        match ExceptionSpec::from(rejection) {
            ExceptionSpec::SystemLimit => Self::Allocation,
            _ => Self::Invariant,
        }
    }
}

fn exception(failure: CipherFailure) -> ExceptionSpec {
    match failure {
        CipherFailure::Badarg => ExceptionSpec::Badarg,
        CipherFailure::Allocation => ExceptionSpec::SystemLimit,
        CipherFailure::Invariant => ExceptionSpec::RustPanic,
        CipherFailure::Api {
            file,
            kind,
            line,
            argument,
            message,
        } => ExceptionSpec::CryptoNifError {
            file,
            kind,
            line,
            argument,
            message,
        },
    }
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: CipherFailure) -> NativeOutcome<'call> {
    call.raise(exception(failure))
        .expect("a rejected cipher projection leaves the exception terminal available")
}

fn raise_install<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::from(rejection))
        .expect("a rejected cipher build leaves the exception terminal available")
}

impl crate::iodata::IodataFailure for CipherFailure {
    fn badarg() -> Self {
        Self::Badarg
    }
    fn allocation() -> Self {
        Self::Allocation
    }
    fn projection(rejection: RegionSetTermProjectionRejection) -> Self {
        rejection.into()
    }
}

fn read_iodata(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, CipherFailure> {
    args.with_term_ref(index, crate::iodata::copy_iodata::<CipherFailure>)?
}

enum CipherInputData {
    DirectBinary { len: usize },
    Owned(Vec<u8>),
}

impl CipherInputData {
    fn len(&self) -> usize {
        match self {
            Self::DirectBinary { len } => *len,
            Self::Owned(bytes) => bytes.len(),
        }
    }
}

enum SmallCipherBytes<const N: usize> {
    Inline { buf: [u8; N], len: usize },
    Owned(Vec<u8>),
}

impl<const N: usize> SmallCipherBytes<N> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Owned(bytes) => bytes.len(),
        }
    }
}

fn read_small_cipher_bytes<const N: usize>(
    args: BifArgs<'_>,
    index: usize,
) -> Result<SmallCipherBytes<N>, CipherFailure> {
    let copied = args.with_term_ref(index, |value| {
        if !matches!(value.class()?, LexicalTermClass::Binary { .. }) {
            return Ok(None);
        }
        value.with_binary_bytes(|bytes| {
            if bytes.len() <= N {
                let mut buf = [0u8; N];
                buf[..bytes.len()].copy_from_slice(bytes);
                SmallCipherBytes::Inline {
                    buf,
                    len: bytes.len(),
                }
            } else {
                SmallCipherBytes::Owned(bytes.to_vec())
            }
        })
    })??;
    match copied {
        Some(bytes) => Ok(bytes),
        None => read_iodata(args, index).map(SmallCipherBytes::Owned),
    }
}

fn read_cipher_data_with_limit(
    args: BifArgs<'_>,
    index: usize,
    direct_max: usize,
) -> Result<CipherInputData, CipherFailure> {
    let binary_len = args.with_term_ref(index, |value| {
        if !matches!(value.class()?, LexicalTermClass::Binary { .. }) {
            return Ok(None);
        }
        value.with_binary_bytes(<[u8]>::len)
    })??;
    match binary_len {
        Some(len) if len <= direct_max => Ok(CipherInputData::DirectBinary { len }),
        _ => read_iodata(args, index).map(CipherInputData::Owned),
    }
}

fn read_cipher_data(args: BifArgs<'_>, index: usize) -> Result<CipherInputData, CipherFailure> {
    read_cipher_data_with_limit(args, index, DIRECT_CIPHER_BYTES_MAX)
}

fn with_cipher_data_result<T>(
    args: BifArgs<'_>,
    index: usize,
    data: &CipherInputData,
    read: impl FnOnce(&[u8]) -> Result<T, CipherFailure>,
    bad_data: impl FnOnce() -> CipherFailure,
) -> Result<T, CipherFailure> {
    match data {
        CipherInputData::Owned(bytes) => read(bytes),
        // Original branded arguments remain immutable through projection and
        // owned state preparation. Re-lend only after those validations.
        CipherInputData::DirectBinary { .. } => {
            match args.with_term_ref(index, |value| value.with_binary_bytes(read))?? {
                Some(result) => result,
                None => Err(bad_data()),
            }
        }
    }
}

#[cfg(test)]
#[allow(dead_code)]
fn with_cipher_data(
    args: BifArgs<'_>,
    index: usize,
    data: &CipherInputData,
    read: impl FnOnce(&[u8]) -> Result<Vec<u8>, CipherFailure>,
    bad_data: impl FnOnce() -> CipherFailure,
) -> Result<Vec<u8>, CipherFailure> {
    with_cipher_data_result(args, index, data, read, bad_data)
}

#[cfg(all(test, feature = "borrow-direct-binary-data"))]
#[test]
fn direct_cipher_data_retains_original_match_context_refusal() {
    crate::direct_data_test_source::with_match_context(|args| {
        assert!(matches!(
            read_iodata(args, 0),
            Err(CipherFailure::Invariant)
        ));
        assert!(matches!(
            read_cipher_data(args, 0),
            Err(CipherFailure::Invariant)
        ));
    });
}

fn read_atom(args: BifArgs<'_>, index: usize) -> Result<Option<Atom>, CipherFailure> {
    Ok(args.with_term_ref(index, |value| value.as_atom())??)
}

fn read_resource(args: BifArgs<'_>, index: usize) -> Result<Option<ResourceRef>, CipherFailure> {
    Ok(args.with_term_ref(index, |value| value.retain_resource())??)
}

fn state_resource(resource: &ResourceRef) -> Result<&CipherStateResource, CipherFailure> {
    if resource.type_name() != std::any::type_name::<CipherStateResource>() {
        return Err(CipherFailure::Badarg);
    }
    resource
        .as_erased_any()
        .downcast_ref::<CipherStateResource>()
        .ok_or(CipherFailure::Invariant)
}

fn option_atom(value: TermRef<'_>, index: usize) -> Result<Option<Atom>, CipherFailure> {
    let element = value
        .with_tuple_element(index, |field| field.as_atom())?
        .ok_or(CipherFailure::Invariant)?;
    Ok(element?)
}

fn read_options(root: TermRef<'_>, option_index: i64) -> Result<CipherOptions, CipherFailure> {
    let mut options = CipherOptions {
        encrypt: true,
        padding: CipherPadding::Undefined,
    };
    if let Some(value) = root.as_atom()? {
        return match value.as_str() {
            "true" => Ok(options),
            "false" | "undefined" => {
                options.encrypt = false;
                Ok(options)
            }
            _ => Err(api_badarg(
                122,
                option_index,
                "Options are not a boolean or a proper list",
            )),
        };
    }
    if root.class()? == LexicalTermClass::Nil {
        return Ok(options);
    }
    // OTP checks the whole spine with enif_get_list_length before examining
    // any option. Preserve that validation order for improper or cyclic lists.
    if !matches!(
        root.visit_list(usize::MAX, |_| true)?,
        RegionSetListVisit::Proper { .. }
    ) {
        return Err(api_badarg(
            122,
            option_index,
            "Options are not a boolean or a proper list",
        ));
    }
    let mut saw_encrypt = false;
    let mut saw_padding = false;
    let mut failure = None;
    let visit = root.visit_list(usize::MAX, |item| {
        let TermRefListItem::Element(value) = item else {
            failure = Some(CipherFailure::Invariant);
            return false;
        };
        let parsed = (|| {
            if value.tuple_arity()? != Some(2) {
                return Err(api_badarg(
                    141,
                    option_index,
                    "Options must be a property list!",
                ));
            }
            let key = option_atom(value, 0)?;
            let Some(key) = key else {
                return Err(api_badarg(176, option_index, "Bad tag in option!"));
            };
            match key.as_str() {
                "encrypt" => {
                    if saw_encrypt {
                        return Err(api_badarg(
                            146,
                            option_index,
                            "'encrypt' option is present more than once!",
                        ));
                    }
                    saw_encrypt = true;
                    options.encrypt = match option_atom(value, 1)?.as_ref().map(Atom::as_str) {
                        Some("true") => true,
                        Some("false" | "undefined") => false,
                        _ => {
                            return Err(api_badarg(
                                154,
                                option_index,
                                "The 'encrypt' option must be a boolean!",
                            ));
                        }
                    };
                }
                "padding" => {
                    if saw_padding {
                        return Err(api_badarg(
                            159,
                            option_index,
                            "The 'padding' option is present more than once!",
                        ));
                    }
                    saw_padding = true;
                    options.padding = match option_atom(value, 1)?.as_ref().map(Atom::as_str) {
                        Some("undefined") => CipherPadding::Undefined,
                        Some("none") => CipherPadding::None,
                        Some("pkcs_padding") => CipherPadding::Pkcs,
                        Some("zero") => CipherPadding::Zero,
                        Some("random") => CipherPadding::Random,
                        _ => {
                            return Err(api_badarg(
                                170,
                                option_index,
                                "Bad 'padding' option value",
                            ));
                        }
                    };
                }
                _ => return Err(api_badarg(176, option_index, "Bad tag in option!")),
            }
            Ok(())
        })();
        if let Err(error) = parsed {
            failure = Some(error);
            false
        } else {
            true
        }
    });
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit? {
        RegionSetListVisit::Proper { .. } => Ok(options),
        _ => Err(CipherFailure::Invariant),
    }
}

fn options_at(args: BifArgs<'_>, index: usize) -> Result<CipherOptions, CipherFailure> {
    args.with_term_ref(index, |root| read_options(root, index as i64))?
}

fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) => raise_install(call, rejection),
    }
}

const DIRECT_CIPHER_BYTES_MAX: usize = 20_000;

fn init_stream_state_from_args(
    args: BifArgs<'_>,
    cipher: Option<Atom>,
    option_index: usize,
) -> Result<StreamState, CipherFailure> {
    let options = options_at(args, option_index)?;
    let key = match read_small_cipher_bytes::<64>(args, 1) {
        Ok(key) => key,
        Err(CipherFailure::Badarg) => return Err(api_badarg(230, 1, "Bad key")),
        Err(failure) => return Err(failure),
    };
    let cipher = match cipher {
        Some(cipher) => cipher,
        None => {
            read_atom(args, 0)?.ok_or_else(|| api_badarg(237, 0, "Cipher id is not an atom"))?
        }
    };
    let name = cipher.as_str();
    let desc = match lookup_cipher_descriptor(name) {
        Some(desc) => desc,
        None => return Err(api_badarg(244, 0, "Unknown cipher")),
    };
    if !desc.key_rule.is_valid(key.len()) {
        return Err(api_badarg(246, 1, "Bad key size"));
    }
    let kind = desc.family.resolve(key.len())?;
    if matches!(kind, CipherKind::Aead) {
        return Err(api_badarg(252, 0, "Missing arguments for this cipher"));
    }
    let iv_atom = read_atom(args, 2)?;
    if matches!(iv_atom, Some(value) if value.as_str() == "undefined") {
        return Err(CipherFailure::Api {
            file: "api_ng.c",
            kind: "notsup",
            line: 295,
            argument: -1,
            message: "Dynamic IV is not supported since OTP 27.0",
        });
    }
    let expected_iv_len = desc.iv_len;
    let iv = if expected_iv_len == 0 {
        SmallCipherBytes::Owned(Vec::new())
    } else {
        match read_small_cipher_bytes::<64>(args, 2) {
            Ok(iv) if iv.len() == expected_iv_len => iv,
            Ok(_) => return Err(api_badarg(309, 2, "Bad iv size")),
            Err(CipherFailure::Badarg) => return Err(api_badarg(303, 2, "Bad iv type")),
            Err(failure) => return Err(failure),
        }
    };
    let inner = match build_cipher_state(kind, key.as_slice(), iv.as_slice(), options.encrypt) {
        Ok(inner) => inner,
        Err(_) => {
            return Err(crypto_api_error(
                "error",
                356,
                "Can't initialize context, step 1",
            ));
        }
    };
    Ok(StreamState::new(inner, options))
}

pub(crate) fn init_stream_state_raw(
    cipher_name: &str,
    key: &[u8],
    iv_bytes: Option<&[u8]>,
    iv_is_undefined: bool,
    options: CipherOptions,
) -> Result<StreamState, CipherFailure> {
    let desc = match lookup_cipher_descriptor(cipher_name) {
        Some(desc) => desc,
        None => return Err(api_badarg(244, 0, "Unknown cipher")),
    };
    if !desc.key_rule.is_valid(key.len()) {
        return Err(api_badarg(246, 1, "Bad key size"));
    }
    let kind = desc.family.resolve(key.len())?;
    if matches!(kind, CipherKind::Aead) {
        return Err(api_badarg(252, 0, "Missing arguments for this cipher"));
    }
    if iv_is_undefined {
        return Err(CipherFailure::Api {
            file: "api_ng.c",
            kind: "notsup",
            line: 295,
            argument: -1,
            message: "Dynamic IV is not supported since OTP 27.0",
        });
    }
    let expected_iv_len = desc.iv_len;
    let iv_slice: &[u8] = if expected_iv_len == 0 {
        &[]
    } else {
        match iv_bytes {
            Some(iv) if iv.len() == expected_iv_len => iv,
            Some(_) => return Err(api_badarg(309, 2, "Bad iv size")),
            None => return Err(api_badarg(303, 2, "Bad iv type")),
        }
    };
    let inner = match build_cipher_state(kind, key, iv_slice, options.encrypt) {
        Ok(inner) => inner,
        Err(_) => {
            return Err(crypto_api_error(
                "error",
                356,
                "Can't initialize context, step 1",
            ));
        }
    };
    Ok(StreamState::new(inner, options))
}

pub(crate) fn run_one_time_cipher(
    mut state: StreamState,
    data: &[u8],
) -> Result<Vec<u8>, CipherFailure> {
    let mut output = state.update(data)?;
    let final_output = state.finalize()?;
    output
        .try_reserve(final_output.len())
        .map_err(|_| CipherFailure::Allocation)?;
    output.extend(final_output);
    Ok(output)
}

fn installed_resource<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    state: Arc<CipherStateResource>,
) -> NativeOutcome<'call> {
    let resource = state.into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let result = builder.resource_magic_reference(resource)?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise_install(call, rejection),
    }
}

/// OTP's private `crypto:ng_crypto_init_nif/4` constructor and direction reset.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ng_crypto_init_nif",
    arity = 4,
    cost = 20,
    visibility = "private_nif"
)]
pub fn bif_ng_crypto_init_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let cipher = match read_atom(args, 0) {
        Ok(cipher) => cipher,
        Err(failure) => return raise(call, failure),
    };
    if cipher.is_none() {
        let resource = match read_resource(args, 0) {
            Ok(Some(resource)) => resource,
            Ok(None) => return raise(call, api_badarg(707, 0, "Expected cipher name atom")),
            Err(failure) => return raise(call, failure),
        };
        let state = match state_resource(&resource) {
            Ok(state) => state,
            Err(_) => return raise(call, api_badarg(707, 0, "Expected cipher name atom")),
        };
        let flag = match read_atom(args, 3) {
            Ok(Some(flag)) => flag,
            Ok(None) => return raise(call, api_badarg(695, 3, "Expected true or false")),
            Err(failure) => return raise(call, failure),
        };
        let encrypt = match flag.as_str() {
            "true" => true,
            "false" => false,
            _ => return raise(call, api_badarg(695, 3, "Expected true or false")),
        };
        let mut guard = state
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(current) = guard.as_ref() else {
            return raise(call, api_badarg(707, 0, "Expected cipher name atom"));
        };
        let mut next = current.clone();
        next.reset_direction(encrypt);
        return match call.return_argument(args, 0) {
            Ok(outcome) => {
                *guard = Some(next);
                outcome
            }
            Err(rejection) => raise_install(call, rejection),
        };
    }
    let cipher = cipher.expect("the resource branch handled a missing cipher atom");
    let state = match init_stream_state_from_args(args, Some(cipher), 3) {
        Ok(state) => state,
        Err(failure) => return raise(call, failure),
    };
    installed_resource(call, args, CipherStateResource::new(state))
}

/// OTP's private stateful cipher update. The iodata checks precede the state
/// lookup, as in `api_ng.c::ng_crypto_update_nif`.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ng_crypto_update_nif",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ng_crypto_update_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let data = match read_cipher_data_with_limit(args, 1, i32::MAX as usize) {
        Ok(data) if data.len() <= i32::MAX as usize => data,
        Ok(_) => return raise(call, api_badarg(745, 1, "too long data")),
        Err(CipherFailure::Badarg) => return raise(call, api_badarg(745, 1, "expected binary")),
        Err(failure) => return raise(call, failure),
    };
    let resource = match read_resource(args, 0) {
        Ok(Some(resource)) => resource,
        Ok(None) => return raise(call, api_badarg(729, 0, "Bad State")),
        Err(failure) => return raise(call, failure),
    };
    let state = match state_resource(&resource) {
        Ok(state) => state,
        Err(_) => return raise(call, api_badarg(729, 0, "Bad State")),
    };
    let mut guard = state
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(current) = guard.as_ref() else {
        return raise(call, api_badarg(729, 0, "Bad State"));
    };
    let mut next = current.clone();
    let output = match with_cipher_data_result(
        args,
        1,
        &data,
        |bytes| next.update(bytes),
        || api_badarg(745, 1, "expected binary"),
    ) {
        Ok(output) => output,
        Err(failure) => return raise(call, failure),
    };
    match call.return_binary(args, output) {
        Ok(outcome) => {
            *guard = Some(next);
            outcome
        }
        Err(rejection) => raise_install(call, rejection),
    }
}

/// OTP's private stateful finalization. Finalization does not close the state;
/// repeated calls retain the same observable padding and error behavior.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ng_crypto_final_nif",
    arity = 1,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_ng_crypto_final_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match read_resource(args, 0) {
        Ok(Some(resource)) => resource,
        Ok(None) => return raise(call, api_badarg(771, 0, "Bad State")),
        Err(failure) => return raise(call, failure),
    };
    let state = match state_resource(&resource) {
        Ok(state) => state,
        Err(_) => return raise(call, api_badarg(771, 0, "Bad State")),
    };
    let mut guard = state
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(current) = guard.as_ref() else {
        return raise(call, api_badarg(771, 0, "Bad State"));
    };
    let mut next = current.clone();
    let output = match next.finalize() {
        Ok(output) => output,
        Err(failure) => return raise(call, failure),
    };
    match call.return_binary(args, output) {
        Ok(outcome) => {
            *guard = Some(next);
            outcome
        }
        Err(rejection) => raise_install(call, rejection),
    }
}

/// OTP's private cipher-state metadata query.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ng_crypto_get_data_nif",
    arity = 1,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ng_crypto_get_data_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match read_resource(args, 0) {
        Ok(Some(resource)) => resource,
        Ok(None) => return raise(call, api_badarg(882, 0, "Bad State")),
        Err(failure) => return raise(call, failure),
    };
    let state = match state_resource(&resource) {
        Ok(state) => state,
        Err(_) => return raise(call, api_badarg(882, 0, "Bad State")),
    };
    let data = {
        let guard = state
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(state) => state.data(),
            None => return raise(call, api_badarg(882, 0, "Bad State")),
        }
    };
    let result = call.return_built(args, &[], move |builder| {
        let size = builder.signed_integer(data.size)?;
        let padding_size = builder.signed_integer(data.padding_size)?;
        let padding_type = builder.atom(Atom::known(match data.padding {
            CipherPadding::Undefined => "undefined",
            CipherPadding::None => "none",
            CipherPadding::Pkcs => "pkcs_padding",
            CipherPadding::Zero => "zero",
            CipherPadding::Random => "random",
        }))?;
        let encrypt = builder.atom(Atom::known(if data.encrypt { "true" } else { "false" }))?;
        let map = builder.ordered_atom_map(&[
            (Atom::known("encrypt"), encrypt),
            (Atom::known("padding_size"), padding_size),
            (Atom::known("padding_type"), padding_type),
            (Atom::known("size"), size),
        ])?;
        builder.select(map)
    });
    match result {
        Ok(outcome) => outcome,
        Err(rejection) => raise_install(call, rejection),
    }
}

/// OTP's private one-shot block or stream cipher leaf. The public
/// `crypto_one_time/4,5` wrappers own alias normalization and error remapping.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ng_crypto_one_time_nif",
    arity = 5,
    cost = 20,
    visibility = "private_nif"
)]
pub fn bif_ng_crypto_one_time_nif_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // The NIF's small-input path inspects Data before get_init_args reads
    // options, key, cipher, or IV. Large input uses OTP's dirty CPU route.
    let data = match read_cipher_data(args, 3) {
        Ok(data) if data.len() <= i32::MAX as usize => data,
        Ok(_) => return raise(call, api_badarg(854, 3, "too long data")),
        Err(CipherFailure::Badarg) => {
            return raise(call, api_badarg(851, 3, "expected binary as data"));
        }
        Err(failure) => return raise(call, failure),
    };
    let state = match init_stream_state_from_args(args, None, 4) {
        Ok(state) => state,
        Err(failure) => return raise(call, failure),
    };
    if data.len() > DIRECT_CIPHER_BYTES_MAX {
        let CipherInputData::Owned(data) = data else {
            unreachable!("direct binary is bounded by the direct threshold")
        };
        let work = move |cancel: dreamvm_resources::CancelToken| {
            if cancel.is_cancelled() {
                return Err(CipherFailure::Invariant);
            }
            let result = run_one_time_cipher(state, &data);
            if cancel.is_cancelled() {
                Err(CipherFailure::Invariant)
            } else {
                result
            }
        };
        return match trap_blocking_resume_future_with(
            work,
            |result| crate::trap_resume::binary_worker_resume_recipe(result.map_err(exception)),
            || {
                crate::trap_resume::binary_worker_resume_recipe(Err(exception(
                    CipherFailure::Invariant,
                )))
            },
        ) {
            Ok(future) => NativeOutcome::TrapFuture(future),
            Err(_) => raise(call, CipherFailure::Allocation),
        };
    }
    let output = match with_cipher_data_result(
        args,
        3,
        &data,
        |bytes| run_one_time_cipher(state, bytes),
        || api_badarg(851, 3, "expected binary as data"),
    ) {
        Ok(output) => output,
        Err(failure) => return raise(call, failure),
    };
    return_binary(call, args, output)
}

pub(crate) enum AeadTag<'a> {
    Length(usize),
    Bytes(&'a [u8]),
}

pub(crate) enum AeadOutput {
    Encrypted { ciphertext: Vec<u8>, tag: Vec<u8> },
    Plain(Vec<u8>),
    AuthenticationFailed,
}

fn gcm_inc32(block: &mut [u8; 16]) {
    let counter = u32::from_be_bytes([block[12], block[13], block[14], block[15]]);
    block[12..16].copy_from_slice(&counter.wrapping_add(1).to_be_bytes());
}

/// Encrypt one GCTR pass under a single backend selection. Parallel counter
/// blocks let the cipher pipeline independent AES rounds without unsafe casts.
fn gcm_ctr_cipher<C>(cipher: &C, counter: [u8; 16], input: &[u8]) -> Result<Vec<u8>, CipherFailure>
where
    C: aes::cipher::BlockEncrypt<BlockSize = aes::cipher::consts::U16>,
{
    use aes::cipher::{Block, BlockBackend, BlockClosure, BlockSizeUser, ParBlocks};
    use aes::cipher::{consts::U16, generic_array::typenum::Unsigned};

    struct Gctr<'a> {
        counter: [u8; 16],
        output: &'a mut [u8],
    }
    impl BlockSizeUser for Gctr<'_> {
        type BlockSize = U16;
    }
    impl BlockClosure for Gctr<'_> {
        #[inline]
        fn call<B: BlockBackend<BlockSize = U16>>(mut self, backend: &mut B) {
            let mut chunks = self.output.chunks_exact_mut(B::ParBlocksSize::USIZE * 16);
            let mut blocks = ParBlocks::<B>::default();
            for chunk in &mut chunks {
                for block in &mut blocks {
                    block.copy_from_slice(&self.counter);
                    gcm_inc32(&mut self.counter);
                }
                backend.proc_par_blocks_inplace(&mut blocks);
                for (output, key) in chunk.as_chunks_mut::<16>().0.iter_mut().zip(&blocks) {
                    let word = u128::from_ne_bytes(*output);
                    let key = u128::from_ne_bytes(key.as_slice().try_into().expect("full block"));
                    output.copy_from_slice(&(word ^ key).to_ne_bytes());
                }
            }
            for output in chunks.into_remainder().chunks_mut(16) {
                let mut block = Block::<B>::clone_from_slice(&self.counter);
                gcm_inc32(&mut self.counter);
                backend.proc_block_inplace(&mut block);
                if output.len() == 16 {
                    let word = u128::from_ne_bytes(output.try_into().expect("full block"));
                    let key = u128::from_ne_bytes(block.into());
                    output.copy_from_slice(&(word ^ key).to_ne_bytes());
                } else {
                    for (byte, key) in output.iter_mut().zip(block) {
                        *byte ^= key;
                    }
                }
            }
        }
    }

    let mut output = Vec::new();
    output
        .try_reserve_exact(input.len())
        .map_err(|_| CipherFailure::Allocation)?;
    output.extend_from_slice(input);
    cipher.encrypt_with_backend(Gctr {
        counter,
        output: &mut output,
    });
    Ok(output)
}

/// GCM construction shared by AES and SM4, including non-96-bit IVs and
/// truncated authentication tags. All entry points use the same counter pass.
fn gcm_op_cipher<C>(
    cipher: &C,
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure>
where
    C: aes::cipher::BlockEncrypt<BlockSize = aes::cipher::consts::U16>,
{
    use aes::cipher::generic_array::GenericArray;
    use ghash::GHash;
    use ghash::universal_hash::{KeyInit, UniversalHash};

    if iv.is_empty() {
        return Err(aead_badarg(281, 2, "Bad IV length"));
    }
    let mut hash_key = ghash::Key::default();
    cipher.encrypt_block(&mut hash_key);
    let hash_key = &hash_key;
    let j0 = if iv.len() == 12 {
        let mut initial = [0u8; 16];
        initial[..12].copy_from_slice(iv);
        initial[15] = 1;
        initial
    } else {
        let mut hash = GHash::new(hash_key);
        hash.update_padded(iv);
        let mut lengths = [0u8; 16];
        lengths[8..].copy_from_slice(&((iv.len() as u64) * 8).to_be_bytes());
        hash.update(std::slice::from_ref(GenericArray::from_slice(&lengths)));
        let mut initial = [0u8; 16];
        initial.copy_from_slice(hash.finalize().as_slice());
        initial
    };
    let mut first_counter = j0;
    gcm_inc32(&mut first_counter);
    let authenticate = |ciphertext: &[u8]| -> [u8; 16] {
        let mut hash = GHash::new(hash_key);
        hash.update_padded(aad);
        // universal-hash 0.5 feeds the entire full-block slice in one update.
        // Polyval 0.6 currently advertises U1 even on its CLMUL backend.
        hash.update_padded(ciphertext);
        let mut lengths = [0u8; 16];
        lengths[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lengths[8..].copy_from_slice(&((ciphertext.len() as u64) * 8).to_be_bytes());
        hash.update(std::slice::from_ref(GenericArray::from_slice(&lengths)));
        let mut result = [0u8; 16];
        result.copy_from_slice(hash.finalize().as_slice());
        result
    };
    let compute_tag = |auth: &[u8; 16], length: usize| -> Vec<u8> {
        let mut mask = GenericArray::clone_from_slice(&j0);
        cipher.encrypt_block(&mut mask);
        auth.iter()
            .zip(mask.iter())
            .take(length.min(16))
            .map(|(byte, mask)| byte ^ mask)
            .collect()
    };
    match tag {
        AeadTag::Length(length) => {
            if !(1..=16).contains(length) {
                return Err(aead_error(332, "Can't get Tag"));
            }
            let ciphertext = gcm_ctr_cipher(cipher, first_counter, data)?;
            let auth = authenticate(&ciphertext);
            let tag = compute_tag(&auth, *length);
            Ok(AeadOutput::Encrypted { ciphertext, tag })
        }
        AeadTag::Bytes(expected) => {
            if expected.is_empty() || expected.len() > 16 {
                return Ok(AeadOutput::AuthenticationFailed);
            }
            let auth = authenticate(data);
            let actual = compute_tag(&auth, expected.len());
            let mismatch = expected
                .iter()
                .zip(actual.iter())
                .fold(0u8, |diff, (left, right)| diff | (left ^ right));
            if mismatch != 0 {
                Ok(AeadOutput::AuthenticationFailed)
            } else {
                Ok(AeadOutput::Plain(gcm_ctr_cipher(
                    cipher,
                    first_counter,
                    data,
                )?))
            }
        }
    }
}

fn gcm_op<C>(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure>
where
    C: aes::cipher::BlockEncrypt<BlockSize = aes::cipher::consts::U16> + aes::cipher::KeyInit,
{
    let cipher = C::new_from_slice(key)
        .map_err(|_| aead_badarg(218, 0, "Unknown cipher or invalid key size"))?;
    gcm_op_cipher(&cipher, iv, data, aad, tag)
}

#[cfg(feature = "chacha-full-tag-decrypt")]
fn chacha_full_tag_message_domain(data_len: usize) -> bool {
    // RustCrypto 0.10.1 checks floor(len/64) < u32::MAX before authentication;
    // its inner ChaCha stream also needs ceil(len/64) <= u32::MAX - 1 after
    // seeking to block 1. Exclude that last partial-block tail too. Its other
    // fallible length conversions are usize -> u64; supported targets fit them.
    // Keep legacy behavior outside this complete non-authentication domain.
    const {
        assert!(usize::BITS <= u64::BITS);
    }
    data_len.div_ceil(64) < u32::MAX as usize
}

fn chacha20_poly1305_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure> {
    use chacha20::cipher::{KeyIvInit as _, StreamCipher as _, StreamCipherSeek as _};
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};

    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| aead_badarg(218, 0, "Unknown cipher or invalid key size"))?;
    if iv.len() != 12 {
        return Err(aead_badarg(281, 2, "Bad IV length"));
    }
    let nonce = Nonce::from_slice(iv);
    match tag {
        AeadTag::Length(length) => {
            if !(1..=16).contains(length) {
                return Err(aead_error(332, "Can't get Tag"));
            }
            let mut output = cipher
                .encrypt(nonce, Payload { msg: data, aad })
                .map_err(|_| aead_error(326, "Encrypt error"))?;
            let full_tag = output.split_off(output.len() - 16);
            let tag = full_tag[..*length].to_vec();
            Ok(AeadOutput::Encrypted {
                ciphertext: output,
                tag,
            })
        }
        AeadTag::Bytes(tag) => {
            if tag.is_empty() || tag.len() > 16 {
                return Ok(AeadOutput::AuthenticationFailed);
            }
            #[cfg(feature = "chacha-full-tag-decrypt")]
            if tag.len() == 16 && chacha_full_tag_message_domain(data.len()) {
                use chacha20poly1305::aead::AeadInPlace;
                let mut plaintext = data.to_vec();
                return match cipher.decrypt_in_place_detached(
                    nonce,
                    aad,
                    &mut plaintext,
                    chacha20poly1305::Tag::from_slice(tag),
                ) {
                    Ok(()) => Ok(AeadOutput::Plain(plaintext)),
                    // Exact key, nonce, tag and counter/length qualification
                    // above excludes the primitive's non-authentication errors.
                    Err(_) => Ok(AeadOutput::AuthenticationFailed),
                };
            }
            // ChaCha20-Poly1305 starts payload encryption at counter block 1.
            // Recover the plaintext, then use the complete AEAD tag to verify
            // the caller's prefix, as OpenSSL does for short tags.
            let mut plaintext = data.to_vec();
            let mut stream = chacha20::ChaCha20::new_from_slices(key, iv)
                .map_err(|_| aead_badarg(218, 0, "Unknown cipher or invalid key size"))?;
            stream.seek(64);
            stream.apply_keystream(&mut plaintext);
            let mut sealed = cipher
                .encrypt(
                    nonce,
                    Payload {
                        msg: &plaintext,
                        aad,
                    },
                )
                .map_err(|_| aead_error(326, "Encrypt error"))?;
            let full_tag = sealed.split_off(sealed.len() - 16);
            let mismatch = tag
                .iter()
                .zip(full_tag.iter())
                .fold(0u8, |diff, (left, right)| diff | (left ^ right));
            if mismatch != 0 || sealed != data {
                Ok(AeadOutput::AuthenticationFailed)
            } else {
                Ok(AeadOutput::Plain(plaintext))
            }
        }
    }
}

fn ccm_op<C>(
    key: &[u8],
    nonce: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure>
where
    C: aes::cipher::BlockEncrypt + aes::cipher::KeyInit + Clone,
{
    use aes::cipher::generic_array::GenericArray;

    let encrypt = matches!(tag, AeadTag::Length(_));

    // OTP supports nonce lengths 7..=13 (L in 2..=8).
    let n_len = nonce.len();
    if !(7..=13).contains(&n_len) {
        return Err(aead_badarg(281, 2, "Bad IV length"));
    }
    let l: usize = 15 - n_len; // length field size in bytes

    let (tag_len, tag_input) = match tag {
        AeadTag::Length(length) => (*length, None),
        AeadTag::Bytes(bytes) => (bytes.len(), Some(*bytes)),
    };

    // Validate tag_len: CCM requires even values 4, 6, 8, 10, 12, 14, 16.
    if !(4..=16).contains(&tag_len) || tag_len % 2 != 0 {
        return Err(aead_badarg(286, 5, "Can't set tag"));
    }

    let msg_len = data.len();
    let max_msg_len = if l >= std::mem::size_of::<usize>() {
        usize::MAX
    } else {
        (1usize << (l * 8)) - 1
    };
    if msg_len > max_msg_len {
        return Err(aead_badarg(315, 3, "Can't set in-text"));
    }

    // -----------------------------------------------------------------------
    // Step 1: Build the initial CBC-MAC block B_0 (flags || nonce || Q).
    //
    // Flags byte (Adata flag | (t-2)/2 << 3 | (L-1)):
    //   bit 6: 1 if AAD present
    //   bits 5:3: (tag_len - 2) / 2  (M encoded)
    //   bits 2:0: L - 1              (q field)
    // -----------------------------------------------------------------------
    let q = l; // length-of-length field
    let has_aad = !aad.is_empty();
    let flags_b0: u8 = ((has_aad as u8) << 6) | (((tag_len as u8 - 2) / 2) << 3) | ((q as u8) - 1);

    let mut b0 = [0u8; 16];
    b0[0] = flags_b0;
    // Copy nonce into b0[1..1+n_len]
    b0[1..1 + n_len].copy_from_slice(nonce);
    // Encode message length in the remaining L bytes (big-endian).
    let mut q_len = msg_len;
    for i in (1 + n_len..16).rev() {
        b0[i] = (q_len & 0xff) as u8;
        q_len >>= 8;
    }

    // -----------------------------------------------------------------------
    // Step 2: CBC-MAC over B_0 || [AAD encoding] || [plaintext, zero-padded].
    // -----------------------------------------------------------------------
    let cipher = C::new_from_slice(key)
        .map_err(|_| aead_badarg(218, 0, "Unknown cipher or invalid key size"))?;

    let mut mac = [0u8; 16];

    // Process B_0.
    for i in 0..16 {
        mac[i] ^= b0[i];
    }
    let mut ga = GenericArray::clone_from_slice(&mac);
    cipher.encrypt_block(&mut ga);
    mac.copy_from_slice(ga.as_slice());

    // Process AAD (if present).
    if has_aad {
        // Encode the AAD length using the three formats from NIST SP 800-38C.
        let aad_len = aad.len();
        let mut aad_buf: Vec<u8> = Vec::with_capacity(10 + aad_len + 15);
        if aad_len < 0xff00 {
            aad_buf.extend_from_slice(&(aad_len as u16).to_be_bytes());
        } else if let Ok(aad_len) = u32::try_from(aad_len) {
            aad_buf.extend_from_slice(&[0xff, 0xfe]);
            aad_buf.extend_from_slice(&aad_len.to_be_bytes());
        } else {
            aad_buf.extend_from_slice(&[0xff, 0xff]);
            aad_buf.extend_from_slice(&(aad_len as u64).to_be_bytes());
        }
        aad_buf.extend_from_slice(aad);
        // Pad to 16-byte boundary.
        let rem = aad_buf.len() % 16;
        if rem != 0 {
            aad_buf.resize(aad_buf.len() + (16 - rem), 0);
        }
        for block in aad_buf.chunks(16) {
            for i in 0..16 {
                mac[i] ^= block[i];
            }
            let mut ga2 = GenericArray::clone_from_slice(&mac);
            cipher.encrypt_block(&mut ga2);
            mac.copy_from_slice(ga2.as_slice());
        }
    }

    // The plaintext for the CBC-MAC is the raw plaintext (for encrypt) or
    // the decrypted plaintext. But we compute CBC-MAC on the *plaintext* for
    // both directions -- for decrypt we need the plaintext first, so we'll
    // do CTR decrypt first and then verify the MAC.
    //
    // For encrypt: CBC-MAC then CTR. For decrypt: CTR then CBC-MAC verify.

    // -----------------------------------------------------------------------
    // Build the A_0 counter block (for tag encryption/decryption).
    // Flags_A = (L-1). Counter field = 0.
    // -----------------------------------------------------------------------
    let flags_a: u8 = (q as u8) - 1;
    let mut a0 = [0u8; 16];
    a0[0] = flags_a;
    a0[1..1 + n_len].copy_from_slice(nonce);
    // Counter bytes [1+n_len..16] are already 0 (A_0 counter = 0).

    // Helper: increment the CTR counter portion of a counter block.
    let incr_ctr = |a: &mut [u8; 16]| {
        // The counter occupies the last L bytes of the block.
        for i in (16 - l..16).rev() {
            a[i] = a[i].wrapping_add(1);
            if a[i] != 0 {
                break;
            }
        }
    };

    // -----------------------------------------------------------------------
    // CTR encryption of plaintext / decryption of ciphertext.
    //
    // The keystream starts at A_1 (counter = 1).
    // -----------------------------------------------------------------------
    let mut a_n = a0;
    incr_ctr(&mut a_n); // A_1

    let mut ctr_out = Vec::with_capacity(msg_len);
    for block in data.chunks(16) {
        let mut ks_block = a_n;
        let mut ga3 = GenericArray::clone_from_slice(&ks_block);
        cipher.encrypt_block(&mut ga3);
        ks_block.copy_from_slice(ga3.as_slice());
        for (d, k) in block.iter().zip(ks_block.iter()) {
            ctr_out.push(d ^ k);
        }
        incr_ctr(&mut a_n);
    }

    // For decrypt: ctr_out is the recovered plaintext. Compute CBC-MAC on it.
    // For encrypt: ctr_out is the ciphertext. Compute CBC-MAC on data (plaintext).
    let pt_for_mac = if encrypt { data } else { &ctr_out };

    // -----------------------------------------------------------------------
    // CBC-MAC over the plaintext (padded to 16-byte boundary).
    // -----------------------------------------------------------------------
    let mut pt_padded = pt_for_mac.to_vec();
    let rem2 = pt_padded.len() % 16;
    if rem2 != 0 {
        pt_padded.resize(pt_padded.len() + (16 - rem2), 0);
    }
    for block in pt_padded.chunks(16) {
        for i in 0..16 {
            mac[i] ^= block[i];
        }
        let mut ga4 = GenericArray::clone_from_slice(&mac);
        cipher.encrypt_block(&mut ga4);
        mac.copy_from_slice(ga4.as_slice());
    }
    // mac now holds T (the raw CBC-MAC).

    // -----------------------------------------------------------------------
    // Encrypt T with A_0 to produce the authentication tag.
    // -----------------------------------------------------------------------
    let mut a0_ks = a0;
    let mut ga5 = GenericArray::clone_from_slice(&a0_ks);
    cipher.encrypt_block(&mut ga5);
    a0_ks.copy_from_slice(ga5.as_slice());

    let computed_tag: Vec<u8> = mac
        .iter()
        .zip(a0_ks.iter())
        .map(|(m, k)| m ^ k)
        .take(tag_len)
        .collect();

    if encrypt {
        Ok(AeadOutput::Encrypted {
            ciphertext: ctr_out,
            tag: computed_tag,
        })
    } else {
        let expected_tag = tag_input.expect("decrypt has a tag");
        let mismatch = expected_tag
            .iter()
            .zip(computed_tag.iter())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right));
        if expected_tag.len() != computed_tag.len() || mismatch != 0 {
            Ok(AeadOutput::AuthenticationFailed)
        } else {
            Ok(AeadOutput::Plain(ctr_out))
        }
    }
}

// One stateless expanded key per scheduler thread, with bounded secret retention.
struct CachedAesGcmKey {
    key_len: u8,
    key_bytes: [u8; 32],
    key: ring::aead::LessSafeKey,
}

impl Drop for CachedAesGcmKey {
    fn drop(&mut self) {
        use p256::elliptic_curve::zeroize::Zeroize;
        self.key_bytes.zeroize();
    }
}

thread_local! {
    static AES_GCM_KEY: std::cell::RefCell<Option<CachedAesGcmKey>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Fused AES-GCM for the standard nonce and full tag. Other wire shapes
/// retain the generic GCM construction, including its length/error contract.
fn aes_gcm_ring_fast(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<Option<AeadOutput>, CipherFailure> {
    use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
    let algorithm = match key.len() {
        16 => &aead::AES_128_GCM,
        32 => &aead::AES_256_GCM,
        _ => return Ok(None),
    };
    if !matches!(tag, AeadTag::Length(16))
        && !matches!(tag, AeadTag::Bytes(expected) if expected.len() == 16)
    {
        return Ok(None);
    }
    let Ok(nonce) = Nonce::try_assume_unique_for_key(iv) else {
        return Ok(None);
    };
    // ring's gcm::Context::new also rejects unrepresentable AAD bit lengths.
    // Outside its complete input domain, Unspecified is not an auth verdict.
    if (aad.len() as u64) > u64::MAX / 8
        || (matches!(tag, AeadTag::Bytes(_)) && (data.len() as u64) > (1u64 << 36) - 64)
    {
        return Ok(None);
    }
    AES_GCM_KEY.with(|slot| {
        let mut slot = slot.borrow_mut();
        if !slot.as_ref().is_some_and(|cached| {
            usize::from(cached.key_len) == key.len() && cached.key_bytes[..key.len()] == *key
        }) {
            let Ok(expanded) = UnboundKey::new(algorithm, key) else {
                return Ok(None);
            };
            let mut key_bytes = [0; 32];
            key_bytes[..key.len()].copy_from_slice(key);
            *slot = Some(CachedAesGcmKey {
                key_len: key.len() as u8,
                key_bytes,
                key: LessSafeKey::new(expanded),
            });
        }
        let key = &slot
            .as_ref()
            .expect("the admitted key occupies the cache")
            .key;
        match tag {
            AeadTag::Length(_) => {
                let mut ciphertext = Vec::new();
                ciphertext
                    .try_reserve_exact(data.len())
                    .map_err(|_| CipherFailure::Allocation)?;
                ciphertext.extend_from_slice(data);
                let Ok(tag) =
                    key.seal_in_place_separate_tag(nonce, Aad::from(aad), &mut ciphertext)
                else {
                    return Ok(None);
                };
                Ok(Some(AeadOutput::Encrypted {
                    ciphertext,
                    tag: tag.as_ref().to_vec(),
                }))
            }
            AeadTag::Bytes(expected) => {
                let mut buf = Vec::new();
                buf.try_reserve_exact(data.len())
                    .map_err(|_| CipherFailure::Allocation)?;
                buf.extend_from_slice(data);
                let expected = aead::Tag::try_from(*expected)
                    .expect("the fast path admits only complete tags");
                if key
                    .open_in_place_separate_tag(nonce, Aad::from(aad), expected, &mut buf, 0..)
                    .is_err()
                {
                    return Ok(Some(AeadOutput::AuthenticationFailed));
                }
                Ok(Some(AeadOutput::Plain(buf)))
            }
        }
    })
}

#[cfg(test)]
fn aead_run(
    name: &str,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure> {
    let algo = aead_cipher_valid(name, key.len(), false)?;
    aead_run_resolved(algo, key, iv, data, aad, tag)
}

pub(crate) fn aead_run_resolved(
    algo: AeadAlgorithm,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: &AeadTag<'_>,
) -> Result<AeadOutput, CipherFailure> {
    let invalid = || aead_badarg(218, 0, "Unknown cipher or invalid key size");
    if matches!(algo, AeadAlgorithm::AesGcm)
        && let Some(output) = aes_gcm_ring_fast(key, iv, data, aad, tag)?
    {
        return Ok(output);
    }
    match algo {
        AeadAlgorithm::AesGcm => match key.len() {
            16 => gcm_op::<aes::Aes128>(key, iv, data, aad, tag),
            24 => gcm_op::<aes::Aes192>(key, iv, data, aad, tag),
            32 => gcm_op::<aes::Aes256>(key, iv, data, aad, tag),
            _ => Err(invalid()),
        },
        AeadAlgorithm::AesCcm => match key.len() {
            16 => ccm_op::<aes::Aes128>(key, iv, data, aad, tag),
            24 => ccm_op::<aes::Aes192>(key, iv, data, aad, tag),
            32 => ccm_op::<aes::Aes256>(key, iv, data, aad, tag),
            _ => Err(invalid()),
        },
        AeadAlgorithm::Sm4Gcm => gcm_op::<sm4::Sm4>(key, iv, data, aad, tag),
        AeadAlgorithm::Sm4Ccm => ccm_op::<sm4::Sm4>(key, iv, data, aad, tag),
        AeadAlgorithm::ChaCha20Poly1305 => chacha20_poly1305_op(key, iv, data, aad, tag),
    }
}

pub(crate) fn aead_cipher_valid(
    name: &str,
    key_len: usize,
    init: bool,
) -> Result<AeadAlgorithm, CipherFailure> {
    let unknown_line = if init { 116 } else { 218 };
    let non_aead_line = if init { 120 } else { 222 };
    let desc = lookup_cipher_descriptor(name)
        .ok_or_else(|| aead_badarg(unknown_line, 0, "Unknown cipher or invalid key size"))?;
    if !desc.key_rule.is_valid(key_len) {
        return Err(aead_badarg(
            unknown_line,
            0,
            "Unknown cipher or invalid key size",
        ));
    }
    match desc.family {
        CipherFamily::Aead(algo) => Ok(algo),
        _ => Err(aead_badarg(non_aead_line, 0, "Not aead cipher")),
    }
}

fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Option<Vec<u8>>, CipherFailure> {
    Ok(args.with_term_ref(index, |value| value.as_binary_bytes())??)
}

fn read_unsigned(args: BifArgs<'_>, index: usize) -> Result<Option<u32>, CipherFailure> {
    match args.with_term_ref(index, |value| value.integer_sign_magnitude())?? {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => Ok(u32::try_from(value).ok()),
        _ => Ok(None),
    }
}

fn return_aead<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    output: AeadOutput,
    append_tag: bool,
) -> NativeOutcome<'call> {
    match output {
        AeadOutput::Encrypted {
            mut ciphertext,
            tag,
        } if append_tag => {
            if ciphertext.try_reserve(tag.len()).is_err() {
                return raise(call, CipherFailure::Allocation);
            }
            ciphertext.extend(tag);
            return_binary(call, args, ciphertext)
        }
        AeadOutput::Encrypted { ciphertext, tag } => {
            match call.return_binary_pair(args, ciphertext, tag) {
                Ok(outcome) => outcome,
                Err(rejection) => raise_install(call, rejection),
            }
        }
        AeadOutput::Plain(bytes) => return_binary(call, args, bytes),
        AeadOutput::AuthenticationFailed => match call.return_atom(args, Atom::known("error")) {
            Ok(outcome) => outcome,
            Err(rejection) => raise_install(call, rejection),
        },
    }
}

pub(crate) enum AeadAppendedOutput {
    Bytes(Vec<u8>),
    AuthenticationFailed,
}

pub(crate) struct AeadState {
    pub(crate) algo: AeadAlgorithm,
    key: Vec<u8>,
    ring_key: Option<ring::aead::LessSafeKey>,
    pub(crate) tag_len: usize,
    pub(crate) encrypt: bool,
}

impl AeadState {
    pub(crate) fn new(algo: AeadAlgorithm, key: Vec<u8>, tag_len: usize, encrypt: bool) -> Self {
        let ring_key = if tag_len == 16 {
            let ring_algo = match (algo, key.len()) {
                (AeadAlgorithm::AesGcm, 16) => Some(&ring::aead::AES_128_GCM),
                (AeadAlgorithm::AesGcm, 32) => Some(&ring::aead::AES_256_GCM),
                (AeadAlgorithm::ChaCha20Poly1305, 32) => Some(&ring::aead::CHACHA20_POLY1305),
                _ => None,
            };
            ring_algo
                .and_then(|algorithm| ring::aead::UnboundKey::new(algorithm, &key).ok())
                .map(ring::aead::LessSafeKey::new)
        } else {
            None
        };
        Self {
            algo,
            key,
            ring_key,
            tag_len,
            encrypt,
        }
    }

    #[inline]
    fn ring_domain_ok(&self, payload_len: usize) -> bool {
        match self.algo {
            AeadAlgorithm::AesGcm => (payload_len as u64) <= (1u64 << 36) - 64,
            AeadAlgorithm::ChaCha20Poly1305 => {
                const {
                    assert!(usize::BITS <= u64::BITS);
                }
                payload_len.div_ceil(64) < u32::MAX as usize
            }
            _ => false,
        }
    }

    pub(crate) fn run_appended(
        &self,
        iv: &[u8],
        data_bytes: &[u8],
        aad: &[u8],
        split: Option<usize>,
    ) -> Result<AeadAppendedOutput, CipherFailure> {
        if let Some(ring_key) = self.ring_key.as_ref()
            && let Ok(nonce) = ring::aead::Nonce::try_assume_unique_for_key(iv)
            && (aad.len() as u64) <= u64::MAX / 8
        {
            match split {
                None if self.ring_domain_ok(data_bytes.len()) => {
                    let total = data_bytes
                        .len()
                        .checked_add(16)
                        .ok_or(CipherFailure::Allocation)?;
                    let mut out = Vec::new();
                    out.try_reserve_exact(total)
                        .map_err(|_| CipherFailure::Allocation)?;
                    out.extend_from_slice(data_bytes);
                    if ring_key
                        .seal_in_place_append_tag(nonce, ring::aead::Aad::from(aad), &mut out)
                        .is_ok()
                    {
                        return Ok(AeadAppendedOutput::Bytes(out));
                    }
                }
                Some(split) if self.ring_domain_ok(split) => {
                    let (ciphertext, tag_bytes) = data_bytes.split_at(split);
                    let mut plain = Vec::new();
                    plain
                        .try_reserve_exact(ciphertext.len())
                        .map_err(|_| CipherFailure::Allocation)?;
                    plain.extend_from_slice(ciphertext);
                    let expected = ring::aead::Tag::try_from(tag_bytes)
                        .expect("stateful ring fast path admits only 16-byte tags");
                    return if ring_key
                        .open_in_place_separate_tag(
                            nonce,
                            ring::aead::Aad::from(aad),
                            expected,
                            &mut plain,
                            0..,
                        )
                        .is_ok()
                    {
                        Ok(AeadAppendedOutput::Bytes(plain))
                    } else {
                        Ok(AeadAppendedOutput::AuthenticationFailed)
                    };
                }
                _ => {}
            }
        }
        let (payload, tag) = match split {
            None => (data_bytes, AeadTag::Length(self.tag_len)),
            Some(split) => (&data_bytes[..split], AeadTag::Bytes(&data_bytes[split..])),
        };
        match aead_run_resolved(self.algo, &self.key, iv, payload, aad, &tag)? {
            AeadOutput::Encrypted {
                mut ciphertext,
                tag,
            } => {
                ciphertext
                    .try_reserve(tag.len())
                    .map_err(|_| CipherFailure::Allocation)?;
                ciphertext.extend(tag);
                Ok(AeadAppendedOutput::Bytes(ciphertext))
            }
            AeadOutput::Plain(bytes) => Ok(AeadAppendedOutput::Bytes(bytes)),
            AeadOutput::AuthenticationFailed => Ok(AeadAppendedOutput::AuthenticationFailed),
        }
    }
}

impl Drop for AeadState {
    fn drop(&mut self) {
        use p256::elliptic_curve::zeroize::Zeroize;
        self.key.zeroize();
    }
}

struct AeadStateResource {
    state: Mutex<Option<AeadState>>,
}

impl AeadStateResource {
    fn new(state: AeadState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(state)),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<Self>())
    }
}

impl ErasedResource for AeadStateResource {
    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.is_none())
            .unwrap_or(true)
    }

    fn force_close(&self) {
        if let Ok(mut state) = self.state.lock() {
            let _ = state.take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn aead_state_resource(resource: &ResourceRef) -> Option<&AeadStateResource> {
    if resource.type_name() != std::any::type_name::<AeadStateResource>() {
        return None;
    }
    resource.as_erased_any().downcast_ref::<AeadStateResource>()
}

/// OTP's private seven-argument AEAD NIF. The type and byte projections follow
/// `aead.c::aead_cipher_nif` in the order in which its C arguments are read.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "aead_cipher_nif",
    arity = 7,
    cost = 25,
    visibility = "private_nif"
)]
pub fn bif_aead_cipher_nif_7_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let encrypt = match read_atom(args, 6) {
        Ok(Some(flag)) => match flag.as_str() {
            "true" | "undefined" => true,
            "false" => false,
            _ => return raise(call, aead_badarg(180, 6, "Bad enc flag")),
        },
        Ok(None) => return raise(call, aead_badarg(180, 6, "Bad enc flag")),
        Err(failure) => return raise(call, failure),
    };
    let cipher = match read_atom(args, 0) {
        Ok(Some(cipher)) => cipher,
        Ok(None) => return raise(call, aead_badarg(187, 0, "non-atom cipher type")),
        Err(failure) => return raise(call, failure),
    };
    let key = match read_small_cipher_bytes::<64>(args, 1) {
        Ok(key) => key,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(189, 1, "non-binary key")),
        Err(failure) => return raise(call, failure),
    };
    let iv = match read_small_cipher_bytes::<64>(args, 2) {
        Ok(iv) => iv,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(191, 2, "non-binary iv")),
        Err(failure) => return raise(call, failure),
    };
    let data = match read_cipher_data_with_limit(args, 3, i32::MAX as usize) {
        Ok(data) => data,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(193, 3, "non-binary text")),
        Err(failure) => return raise(call, failure),
    };
    let aad = match read_small_cipher_bytes::<64>(args, 4) {
        Ok(aad) => aad,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(197, 4, "non-binary AAD")),
        Err(failure) => return raise(call, failure),
    };
    let tag_storage: Option<SmallCipherBytes<64>>;
    let tag_length: Option<usize>;
    if encrypt {
        match read_unsigned(args, 5) {
            Ok(Some(length)) => {
                tag_length = Some(length as usize);
                tag_storage = None;
            }
            Ok(None) => return raise(call, aead_badarg(201, 5, "Bad Tag length")),
            Err(failure) => return raise(call, failure),
        }
    } else {
        match read_small_cipher_bytes::<64>(args, 5) {
            Ok(tag) => {
                tag_length = None;
                tag_storage = Some(tag);
            }
            Err(CipherFailure::Badarg) => {
                return raise(call, aead_badarg(205, 5, "non-binary Tag"));
            }
            Err(failure) => return raise(call, failure),
        }
    }
    let tag = match (&tag_length, &tag_storage) {
        (Some(length), None) => AeadTag::Length(*length),
        (None, Some(bytes)) => AeadTag::Bytes(bytes.as_slice()),
        _ => unreachable!(),
    };
    let tag_len = match &tag {
        AeadTag::Length(length) => *length,
        AeadTag::Bytes(bytes) => bytes.len(),
    };
    if [tag_len, key.len(), iv.len(), data.len(), aad.len()]
        .into_iter()
        .any(|length| length > i32::MAX as usize)
    {
        return raise(call, aead_badarg(215, 5, "binary too long"));
    }
    let algo = match aead_cipher_valid(cipher.as_str(), key.len(), false) {
        Ok(algo) => algo,
        Err(failure) => return raise(call, failure),
    };
    match with_cipher_data_result(
        args,
        3,
        &data,
        |data_bytes| {
            aead_run_resolved(
                algo,
                key.as_slice(),
                iv.as_slice(),
                data_bytes,
                aad.as_slice(),
                &tag,
            )
        },
        || aead_badarg(193, 3, "non-binary text"),
    ) {
        Ok(output) => return_aead(call, args, output, false),
        Err(failure) => raise(call, failure),
    }
}

/// OTP's private AEAD state constructor. The key is a binary here because the
/// public BEAM wrapper converts iodata before entering the NIF.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "aead_cipher_init_nif",
    arity = 4,
    cost = 20,
    visibility = "private_nif"
)]
pub fn bif_aead_cipher_init_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let encrypt = match read_atom(args, 3) {
        Ok(Some(flag)) if flag.as_str() == "true" => true,
        Ok(Some(flag)) if flag.as_str() == "false" => false,
        Ok(_) => return raise(call, aead_badarg(95, 3, "Bad enc flag")),
        Err(failure) => return raise(call, failure),
    };
    let cipher = match read_atom(args, 0) {
        Ok(Some(cipher)) => cipher,
        Ok(None) => return raise(call, aead_badarg(102, 0, "non-atom cipher type")),
        Err(failure) => return raise(call, failure),
    };
    let key = match read_binary(args, 1) {
        Ok(Some(key)) => key,
        Ok(None) => return raise(call, aead_badarg(105, 1, "non-binary key")),
        Err(failure) => return raise(call, failure),
    };
    let tag_len = match read_unsigned(args, 2) {
        Ok(Some(length)) => length as usize,
        Ok(None) => return raise(call, aead_badarg(109, 2, "Bad Tag length")),
        Err(failure) => return raise(call, failure),
    };
    if tag_len > i32::MAX as usize || key.len() > i32::MAX as usize {
        return raise(call, aead_badarg(113, 1, "key or tag too long"));
    }
    let algo = match aead_cipher_valid(cipher.as_str(), key.len(), true) {
        Ok(algo) => algo,
        Err(failure) => return raise(call, failure),
    };
    let resource =
        AeadStateResource::new(AeadState::new(algo, key, tag_len, encrypt)).into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let result = builder.resource_magic_reference(resource)?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise_install(call, rejection),
    }
}

/// OTP's private AEAD resource operation. Encryption appends the tag to its
/// binary; decryption removes and checks that trailing tag.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "aead_cipher_nif",
    arity = 4,
    cost = 25,
    visibility = "private_nif"
)]
pub fn bif_aead_cipher_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match read_resource(args, 0) {
        Ok(Some(resource)) => resource,
        Ok(None) => return raise(call, aead_badarg(244, 0, "Bad State")),
        Err(failure) => return raise(call, failure),
    };
    let Some(state) = aead_state_resource(&resource) else {
        return raise(call, aead_badarg(244, 0, "Bad State"));
    };
    let guard = state
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(state) = guard.as_ref() else {
        return raise(call, aead_badarg(244, 0, "Bad State"));
    };
    let iv = match read_small_cipher_bytes::<64>(args, 1) {
        Ok(iv) => iv,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(249, 1, "non-binary iv")),
        Err(failure) => return raise(call, failure),
    };
    let data = match read_cipher_data_with_limit(args, 2, i32::MAX as usize) {
        Ok(data) => data,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(251, 2, "non-binary text")),
        Err(failure) => return raise(call, failure),
    };
    let aad = match read_small_cipher_bytes::<64>(args, 3) {
        Ok(aad) => aad,
        Err(CipherFailure::Badarg) => return raise(call, aead_badarg(256, 3, "non-binary AAD")),
        Err(failure) => return raise(call, failure),
    };
    let split = if state.encrypt {
        None
    } else {
        let Some(split) = data.len().checked_sub(state.tag_len) else {
            return raise(call, aead_error(270, "Bad in data"));
        };
        Some(split)
    };
    let result = with_cipher_data_result(
        args,
        2,
        &data,
        |data_bytes| state.run_appended(iv.as_slice(), data_bytes, aad.as_slice(), split),
        || aead_badarg(251, 2, "non-binary text"),
    );
    drop(guard);
    match result {
        Ok(AeadAppendedOutput::Bytes(bytes)) => return_binary(call, args, bytes),
        Ok(AeadAppendedOutput::AuthenticationFailed) => {
            match call.return_atom(args, Atom::known("error")) {
                Ok(outcome) => outcome,
                Err(rejection) => raise_install(call, rejection),
            }
        }
        Err(failure) => raise(call, failure),
    }
}

#[cfg(test)]
mod chacha_decrypt_tests {
    use super::*;

    fn hex(value: &str) -> Vec<u8> {
        value
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn plain(output: AeadOutput, expected: &[u8]) {
        match output {
            AeadOutput::Plain(actual) => assert_eq!(actual, expected),
            _ => panic!("authenticated ciphertext must return its exact plaintext"),
        }
    }

    #[test]
    fn rfc8439_full_and_truncated_tags_authenticate_original_ciphertext() {
        // Independent RFC 8439 section 2.8.2 vector, also used by the pinned
        // RustCrypto crate. This is not ciphertext generated by this adapter.
        let key = (0x80..=0x9f).collect::<Vec<u8>>();
        let iv = hex("070000004041424344454647");
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let ciphertext = hex(concat!(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6",
            "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36",
            "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3",
            "ff4def08e4b7a9de576d26586cec64b6116",
        ));
        let tag = hex("1ae10b594f09e26a7e902ecbd0600691");
        let expected = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        for length in 1..=16 {
            plain(
                chacha20_poly1305_op(
                    &key,
                    &iv,
                    &ciphertext,
                    &aad,
                    &AeadTag::Bytes(&tag[..length]),
                )
                .unwrap(),
                expected,
            );
            let mut bad_tag = tag[..length].to_vec();
            bad_tag[length - 1] ^= 1;
            assert!(matches!(
                chacha20_poly1305_op(&key, &iv, &ciphertext, &aad, &AeadTag::Bytes(&bad_tag))
                    .unwrap(),
                AeadOutput::AuthenticationFailed
            ));
        }
        // Every full-tag coordinate participates in authentication.
        for index in 0..16 {
            let mut bad_tag = tag.clone();
            bad_tag[index] ^= 1;
            assert!(matches!(
                chacha20_poly1305_op(&key, &iv, &ciphertext, &aad, &AeadTag::Bytes(&bad_tag))
                    .unwrap(),
                AeadOutput::AuthenticationFailed
            ));
        }
        let mut bad_ciphertext = ciphertext.clone();
        bad_ciphertext[0] ^= 1;
        assert!(matches!(
            chacha20_poly1305_op(&key, &iv, &bad_ciphertext, &aad, &AeadTag::Bytes(&tag)).unwrap(),
            AeadOutput::AuthenticationFailed
        ));
        let mut bad_aad = aad.clone();
        bad_aad[0] ^= 1;
        assert!(matches!(
            chacha20_poly1305_op(&key, &iv, &ciphertext, &bad_aad, &AeadTag::Bytes(&tag)).unwrap(),
            AeadOutput::AuthenticationFailed
        ));
    }

    #[test]
    fn chacha_empty_payload_and_original_validation_precedence() {
        let key = [0; 32];
        let iv = [0; 12];
        let AeadOutput::Encrypted { ciphertext, tag } =
            chacha20_poly1305_op(&key, &iv, &[], &[], &AeadTag::Length(16)).unwrap()
        else {
            panic!("encryption returns ciphertext and tag")
        };
        assert!(ciphertext.is_empty());
        plain(
            chacha20_poly1305_op(&key, &iv, &ciphertext, &[], &AeadTag::Bytes(&tag)).unwrap(),
            &[],
        );
        for length in [0, 17] {
            let tag_bytes = vec![0; length];
            let tag = AeadTag::Bytes(&tag_bytes);
            assert!(matches!(
                chacha20_poly1305_op(&key, &iv, &[], &[], &tag).unwrap(),
                AeadOutput::AuthenticationFailed
            ));
            assert!(matches!(
                chacha20_poly1305_op(&key[..31], &iv[..11], &[], &[], &tag),
                Err(CipherFailure::Api {
                    line: 218,
                    argument: 0,
                    ..
                })
            ));
            assert!(matches!(
                chacha20_poly1305_op(&key, &iv[..11], &[], &[], &tag),
                Err(CipherFailure::Api {
                    line: 281,
                    argument: 2,
                    ..
                })
            ));
        }
        for length in [0, 17] {
            assert!(matches!(
                chacha20_poly1305_op(&key, &iv, &[], &[], &AeadTag::Length(length)),
                Err(CipherFailure::Api { line: 332, .. })
            ));
        }
    }

    #[cfg(feature = "chacha-full-tag-decrypt")]
    #[test]
    fn full_tag_domain_excludes_counter_failure_without_allocating_giant_buffers() {
        assert!(chacha_full_tag_message_domain(0));
        assert!(chacha_full_tag_message_domain(i32::MAX as usize));
        if let Some(last_accepted) = (u32::MAX as usize - 1).checked_mul(64) {
            assert!(chacha_full_tag_message_domain(last_accepted));
            assert!(!chacha_full_tag_message_domain(last_accepted + 1));
            assert!(!chacha_full_tag_message_domain(last_accepted + 63));
            assert!(!chacha_full_tag_message_domain(last_accepted + 64));
            assert!(!chacha_full_tag_message_domain(usize::MAX));
        } else {
            assert!(chacha_full_tag_message_domain(usize::MAX));
        }
    }
}

#[cfg(test)]
mod chacha20_counter_carry_tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn state(iv: [u8; 16]) -> ChaCha20State {
        ChaCha20State::new(KEY, iv)
    }

    fn iv(counter_lo: u32, nonce_word0: u32) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..4].copy_from_slice(&counter_lo.to_le_bytes());
        iv[4..8].copy_from_slice(&nonce_word0.to_le_bytes());
        iv
    }

    #[test]
    fn block_counter_carries_into_the_first_nonce_word_like_openssl() {
        let wrapped = state(iv(u32::MAX, 0)).update(&[0; 192]);
        let last = state(iv(u32::MAX, 0)).update(&[0; 64]);
        let carried = state(iv(0, 1)).update(&[0; 128]);
        assert_eq!(&wrapped[..64], &last[..]);
        assert_eq!(&wrapped[64..], &carried[..]);
    }

    #[test]
    fn matches_the_pinned_otp_keystream_across_the_wrap() {
        // crypto:crypto_one_time(chacha20, <<0:256>>, <<255,255,255,255,0:96>>,
        //                        <<0:1024>>, true), bytes 64..72.
        let mut zero_key = ChaCha20State::new([0; 32], iv(u32::MAX, 0));
        let out = zero_key.update(&[0; 128]);
        assert_eq!(&out[64..72], &[61, 180, 29, 58, 160, 211, 41, 40]);
    }

    #[test]
    fn carry_survives_chunked_updates_across_the_wrap() {
        let whole = state(iv(u32::MAX - 1, 0)).update(&[0; 300]);
        let mut chunked_state = state(iv(u32::MAX - 1, 0));
        let mut chunked = Vec::new();
        for len in [1usize, 63, 64, 1, 100, 71] {
            chunked.extend(chunked_state.update(&vec![0; len]));
        }
        assert_eq!(chunked, whole);
    }

    #[test]
    fn counter_pair_wraps_at_64_bits_without_touching_the_rest_of_the_nonce() {
        let wrapped = state(iv(u32::MAX, u32::MAX)).update(&[0; 128]);
        let zero = state(iv(0, 0)).update(&[0; 64]);
        assert_eq!(&wrapped[64..], &zero[..]);
    }

    #[test]
    fn clone_reseeks_to_the_same_position_after_a_carry() {
        let mut original = state(iv(u32::MAX, 0));
        original.update(&[0; 100]);
        let mut cloned = original.clone();
        assert_eq!(cloned.update(&[0; 90]), original.update(&[0; 90]));
    }
}

#[cfg(test)]
mod des3_cbc_tests {
    use super::*;

    const KEY: [u8; 24] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
    ];
    const IV: [u8; 8] = [10, 20, 30, 40, 50, 60, 70, 80];

    #[test]
    fn multi_block_round_trip() {
        let plaintext = b"0123456789abcdef0123456789abcdef"; // 32 bytes = 4 blocks
        let enc_inner = build_cipher_state(
            CipherKind::Legacy(LegacyBlockKind::TripleDes, LegacyModeKind::Cbc),
            &KEY,
            &IV,
            true,
        )
        .expect("build enc state");
        let mut enc_state = StreamState::new(
            enc_inner,
            CipherOptions {
                encrypt: true,
                padding: CipherPadding::None,
            },
        );
        let ciphertext = enc_state.update(plaintext).expect("encrypt update");
        assert_eq!(ciphertext.len(), 32);

        let dec_inner = build_cipher_state(
            CipherKind::Legacy(LegacyBlockKind::TripleDes, LegacyModeKind::Cbc),
            &KEY,
            &IV,
            false,
        )
        .expect("build dec state");
        let mut dec_state = StreamState::new(
            dec_inner,
            CipherOptions {
                encrypt: false,
                padding: CipherPadding::None,
            },
        );
        let recovered = dec_state.update(&ciphertext).expect("decrypt update");
        assert_eq!(recovered, plaintext);
    }

    #[test]
    fn sub_block_buffering_and_residual() {
        let enc_inner = build_cipher_state(
            CipherKind::Legacy(LegacyBlockKind::TripleDes, LegacyModeKind::Cbc),
            &KEY,
            &IV,
            true,
        )
        .expect("build enc state");
        let mut enc_state = StreamState::new(
            enc_inner,
            CipherOptions {
                encrypt: true,
                padding: CipherPadding::None,
            },
        );
        // Feed 5 bytes: sub-block should return empty
        let out1 = enc_state.update(b"hello").expect("update 5 bytes");
        assert!(out1.is_empty());
        // Feed 11 bytes: 5 + 11 = 16 bytes (2 blocks), residual 0
        let out2 = enc_state.update(b"world123456").expect("update 11 bytes");
        assert_eq!(out2.len(), 16);
    }

    #[test]
    fn reset_direction_direction_flip_with_running_iv() {
        let plaintext = b"12345678"; // 1 block
        let enc_inner = build_cipher_state(
            CipherKind::Legacy(LegacyBlockKind::TripleDes, LegacyModeKind::Cbc),
            &KEY,
            &IV,
            true,
        )
        .expect("build enc state");
        let mut state = StreamState::new(
            enc_inner,
            CipherOptions {
                encrypt: true,
                padding: CipherPadding::None,
            },
        );
        let ciphertext = state.update(plaintext).expect("encrypt 1 block");
        assert_eq!(ciphertext.len(), 8);

        // Direction flip to decrypt: running IV is now the ciphertext of the first block
        state.reset_direction(false);
        // Encrypt another block with a separate state to produce ciphertext2
        let enc_inner2 = build_cipher_state(
            CipherKind::Legacy(LegacyBlockKind::TripleDes, LegacyModeKind::Cbc),
            &KEY,
            &ciphertext,
            true,
        )
        .expect("build enc state 2");
        let mut state2 = StreamState::new(
            enc_inner2,
            CipherOptions {
                encrypt: true,
                padding: CipherPadding::None,
            },
        );
        let plaintext2 = b"abcdefgh";
        let ciphertext2 = state2.update(plaintext2).expect("encrypt block 2");

        // Now decrypt ciphertext2 with original state which has running IV == ciphertext
        let decrypted = state.update(&ciphertext2).expect("decrypt block 2");
        assert_eq!(decrypted, plaintext2);
    }
}

#[cfg(test)]
mod gcm_pipeline_tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit};

    const SIZES: [usize; 11] = [0, 1, 15, 16, 17, 127, 128, 129, 255, 256, 1025];

    #[cfg(unix)]
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02X}")).collect()
    }

    #[test]
    fn ring_key_cache_replaces_same_width_keys_and_bounds_retention() {
        for (len, byte) in [(16, 1), (16, 2), (32, 3), (32, 4), (16, 1)] {
            let key = vec![byte; len];
            let iv = [0x19; 12];
            let data = [0x37; 129];
            let Some(AeadOutput::Encrypted { ciphertext, tag }) =
                aes_gcm_ring_fast(&key, &iv, &data, &[], &AeadTag::Length(16)).unwrap()
            else {
                panic!("admitted encryption");
            };
            let reference = if len == 16 {
                gcm_op::<aes::Aes128>(&key, &iv, &data, &[], &AeadTag::Length(16))
            } else {
                gcm_op::<aes::Aes256>(&key, &iv, &data, &[], &AeadTag::Length(16))
            }
            .unwrap();
            let AeadOutput::Encrypted {
                ciphertext: expected,
                tag: expected_tag,
            } = reference
            else {
                panic!("generic encryption");
            };
            assert_eq!(ciphertext, expected);
            assert_eq!(tag, expected_tag);
            AES_GCM_KEY.with(|slot| {
                let slot = slot.borrow();
                let cached = slot.as_ref().unwrap();
                assert_eq!(usize::from(cached.key_len), len);
                assert_eq!(&cached.key_bytes[..len], &key);
                assert!(cached.key_bytes[len..].iter().all(|&byte| byte == 0));
            });
        }
    }

    #[cfg(unix)]
    #[test]
    fn aes_gcm_parallel_boundaries_match_pinned_otp() {
        use dreamvm_test_toolchain::OtpInstallation;
        use std::process::Command;

        let otp = OtpInstallation::discover().expect("pinned OTP installation");
        otp.require_pinned_version().unwrap();
        // OTP's api_ng.c / aead.c own the public AES-GCM contract. Generate
        // independent ciphertext and tags in one bounded stock-BEAM child.
        let eval = r#"
            jit = erlang:system_info(emu_flavor),
            lists:foreach(fun(KL) ->
                K = list_to_binary(lists:seq(0, KL-1)),
                lists:foreach(fun(IL) ->
                    IV = <<0:((IL-4)*8), 16#fffffffe:32>>,
                    lists:foreach(fun(N) ->
                        D = list_to_binary([I rem 251 || I <- lists:seq(0, N-1)]),
                        lists:foreach(fun(A) ->
                            {C,T} = crypto:crypto_one_time_aead(aes_gcm,K,IV,D,A,16,true),
                            io:format("GCM:~s:~s~n",[binary:encode_hex(C),binary:encode_hex(T)])
                        end, [<<>>, <<0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18>>])
                    end, [0,1,15,16,17,127,128,129,255,256,1025])
                end, [12,8,16,20])
            end, [16,24,32]), halt().
        "#;
        let output = Command::new("timeout")
            .args(["--signal=TERM", "--kill-after=5s", "25s"])
            .arg(otp.executable("erl").unwrap())
            .args([
                "+S",
                "2:2",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                eval,
            ])
            .output()
            .expect("bounded stock OTP GCM oracle");
        assert!(
            output.status.success(),
            "OTP: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut rows = stdout.lines().filter_map(|row| row.strip_prefix("GCM:"));
        for key_len in [16, 24, 32] {
            let key = (0..key_len as u8).collect::<Vec<_>>();
            for iv_len in [12, 8, 16, 20] {
                let mut iv = vec![0; iv_len];
                iv[iv_len - 4..].copy_from_slice(&0xffff_fffeu32.to_be_bytes());
                for size in SIZES {
                    let data = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
                    for aad in [vec![], (0..19).collect()] {
                        let AeadOutput::Encrypted { ciphertext, tag } =
                            aead_run("aes_gcm", &key, &iv, &data, &aad, &AeadTag::Length(16))
                                .unwrap()
                        else {
                            panic!("encryption result")
                        };
                        assert_eq!(
                            rows.next().unwrap(),
                            format!("{}:{}", hex(&ciphertext), hex(&tag)),
                            "key={key_len}, IV={iv_len}, input={size}, AAD={}",
                            aad.len()
                        );
                        for tag_len in 1..=16 {
                            let AeadOutput::Encrypted {
                                ciphertext: truncated_ciphertext,
                                tag: truncated_tag,
                            } = aead_run(
                                "aes_gcm",
                                &key,
                                &iv,
                                &data,
                                &aad,
                                &AeadTag::Length(tag_len),
                            )
                            .unwrap()
                            else {
                                panic!("truncated encryption result")
                            };
                            assert_eq!(truncated_ciphertext, ciphertext);
                            assert_eq!(truncated_tag, tag[..tag_len]);
                            let AeadOutput::Plain(plain) = aead_run(
                                "aes_gcm",
                                &key,
                                &iv,
                                &ciphertext,
                                &aad,
                                &AeadTag::Bytes(&tag[..tag_len]),
                            )
                            .unwrap() else {
                                panic!("valid truncated tag")
                            };
                            assert_eq!(plain, data);
                        }
                        // Authentication checks the last byte as well as the first.
                        for index in [0, 15] {
                            let mut bad_tag = tag.clone();
                            bad_tag[index] ^= 1;
                            assert!(matches!(
                                aead_run(
                                    "aes_gcm",
                                    &key,
                                    &iv,
                                    &ciphertext,
                                    &aad,
                                    &AeadTag::Bytes(&bad_tag)
                                )
                                .unwrap(),
                                AeadOutput::AuthenticationFailed
                            ));
                        }
                    }
                }
            }
            assert!(aead_run("aes_gcm", &key, &[], &[], &[], &AeadTag::Length(16)).is_err());
            for tag_len in [0, 17] {
                assert!(
                    aead_run(
                        "aes_gcm",
                        &key,
                        &[0; 12],
                        &[],
                        &[],
                        &AeadTag::Length(tag_len)
                    )
                    .is_err()
                );
                assert!(matches!(
                    aead_run(
                        "aes_gcm",
                        &key,
                        &[0; 12],
                        &[],
                        &[],
                        &AeadTag::Bytes(&vec![0; tag_len])
                    )
                    .unwrap(),
                    AeadOutput::AuthenticationFailed
                ));
            }
        }
        assert!(
            rows.next().is_none(),
            "consume every independent oracle row"
        );
    }

    #[test]
    fn ring_gcm_matches_generic_bytes_and_authentication() {
        for key_len in [16, 32] {
            let key = vec![0x37; key_len];
            let iv = [0x19; 12];
            for size in [0, 1, 15, 16, 17, 127, 1025, 8193] {
                let data: Vec<_> = (0..size).map(|n| n as u8).collect();
                for aad in [&[][..], &b"authenticated metadata"[..]] {
                    let tag = AeadTag::Length(16);
                    let reference = if key_len == 16 {
                        gcm_op::<aes::Aes128>(&key, &iv, &data, aad, &tag)
                    } else {
                        gcm_op::<aes::Aes256>(&key, &iv, &data, aad, &tag)
                    }
                    .unwrap();
                    let AeadOutput::Encrypted {
                        ciphertext: expected,
                        tag: expected_tag,
                    } = reference
                    else {
                        panic!("encrypt");
                    };
                    let AeadOutput::Encrypted { ciphertext, tag } =
                        aes_gcm_ring_fast(&key, &iv, &data, aad, &tag)
                            .unwrap()
                            .unwrap()
                    else {
                        panic!("fast encrypt");
                    };
                    assert_eq!(ciphertext, expected);
                    assert_eq!(tag, expected_tag);
                    let AeadOutput::Plain(plain) =
                        aes_gcm_ring_fast(&key, &iv, &ciphertext, aad, &AeadTag::Bytes(&tag))
                            .unwrap()
                            .unwrap()
                    else {
                        panic!("fast decrypt");
                    };
                    assert_eq!(plain, data);
                    assert_eq!(plain.capacity(), data.len());
                    let mut bad_tag = tag.clone();
                    bad_tag[0] ^= 1;
                    let bad_aad = [aad, &[1]].concat();
                    let mut bad_ciphertext = ciphertext.clone();
                    if let Some(byte) = bad_ciphertext.first_mut() {
                        *byte ^= 1;
                    }
                    for (data, aad, tag) in [
                        (&ciphertext[..], aad, &bad_tag[..]),
                        (&ciphertext[..], &bad_aad[..], &tag[..]),
                        (&bad_ciphertext[..], aad, &tag[..]),
                    ]
                    .into_iter()
                    .take(if size == 0 { 2 } else { 3 })
                    {
                        assert!(matches!(
                            aes_gcm_ring_fast(&key, &iv, data, aad, &AeadTag::Bytes(tag)).unwrap(),
                            Some(AeadOutput::AuthenticationFailed)
                        ));
                        let reference = if key_len == 16 {
                            gcm_op::<aes::Aes128>(&key, &iv, data, aad, &AeadTag::Bytes(tag))
                        } else {
                            gcm_op::<aes::Aes256>(&key, &iv, data, aad, &AeadTag::Bytes(tag))
                        }
                        .unwrap();
                        assert!(matches!(reference, AeadOutput::AuthenticationFailed));
                    }
                }
            }
        }
        for key_len in [16, 24, 32] {
            let key = vec![0; key_len];
            for iv_len in [0, 8, 12, 16] {
                for tag_len in [1, 12, 15, 16, 17] {
                    if key_len != 24 && iv_len == 12 && tag_len == 16 {
                        continue;
                    }
                    let iv = vec![0; iv_len];
                    let tag = vec![0; tag_len];
                    assert!(
                        aes_gcm_ring_fast(&key, &iv, &[], &[], &AeadTag::Length(tag_len))
                            .unwrap()
                            .is_none()
                    );
                    assert!(
                        aes_gcm_ring_fast(&key, &iv, &[], &[], &AeadTag::Bytes(&tag))
                            .unwrap()
                            .is_none()
                    );
                }
            }
        }
    }

    fn counter_wrap<C: BlockEncrypt<BlockSize = aes::cipher::consts::U16> + KeyInit>(key: &[u8]) {
        let cipher = C::new_from_slice(key).unwrap();
        let mut counter = [0xa5; 16];
        counter[12..].copy_from_slice(&0xffff_fffeu32.to_be_bytes());
        // A nonce suffix alone cannot force J0's low word. Exercise the GCTR
        // pass directly, crossing wrap both inside a parallel group and a tail.
        for size in SIZES {
            let input = vec![0x69; size];
            let actual = gcm_ctr_cipher(&cipher, counter, &input).unwrap();
            let mut expected = input;
            for (index, chunk) in expected.chunks_mut(16).enumerate() {
                let mut block = aes::cipher::Block::<C>::default();
                block[..12].fill(0xa5);
                block[12..]
                    .copy_from_slice(&0xffff_fffeu32.wrapping_add(index as u32).to_be_bytes());
                cipher.encrypt_block(&mut block);
                for (byte, key) in chunk.iter_mut().zip(block) {
                    *byte ^= key;
                }
            }
            assert_eq!(actual, expected);
        }
        gcm_inc32(&mut counter);
        assert_eq!(&counter[12..], &u32::MAX.to_be_bytes());
        gcm_inc32(&mut counter);
        assert_eq!(counter, [vec![0xa5; 12], vec![0; 4]].concat().as_slice());
    }

    #[test]
    fn gctr_wraps_only_low_big_endian_word_for_every_aes_key_size() {
        counter_wrap::<aes::Aes192>(&[0; 24]);
        counter_wrap::<aes::Aes128>(&[0; 16]);
        counter_wrap::<aes::Aes256>(&[0; 32]);
    }

    #[test]
    fn preexpanded_aead_state_matches_one_shot_across_alternating_keys_and_ciphers() {
        let aad = b"\x17\x03\x03\x00\x50";
        let iv = [0x11_u8; 12];
        let plain = b"tls-1.3-record-payload-without-cache-thrash-or-tag-realloc";

        let aes128_enc = AeadState::new(AeadAlgorithm::AesGcm, vec![0x21; 16], 16, true);
        let aes128_dec = AeadState::new(AeadAlgorithm::AesGcm, vec![0x21; 16], 16, false);
        let aes256_enc = AeadState::new(AeadAlgorithm::AesGcm, vec![0x42; 32], 16, true);
        let aes256_dec = AeadState::new(AeadAlgorithm::AesGcm, vec![0x42; 32], 16, false);
        let chacha_enc = AeadState::new(AeadAlgorithm::ChaCha20Poly1305, vec![0x73; 32], 16, true);
        let chacha_dec = AeadState::new(AeadAlgorithm::ChaCha20Poly1305, vec![0x73; 32], 16, false);
        assert!(aes128_enc.ring_key.is_some());
        assert!(aes256_enc.ring_key.is_some());
        assert!(chacha_enc.ring_key.is_some());

        for (name, key, enc, dec) in [
            ("aes_128_gcm", &[0x21_u8; 16][..], &aes128_enc, &aes128_dec),
            ("aes_256_gcm", &[0x42_u8; 32][..], &aes256_enc, &aes256_dec),
            (
                "chacha20_poly1305",
                &[0x73_u8; 32][..],
                &chacha_enc,
                &chacha_dec,
            ),
        ] {
            let AeadAppendedOutput::Bytes(sealed) =
                enc.run_appended(&iv, plain, aad, None).unwrap()
            else {
                panic!("encrypt failed for {name}");
            };
            assert_eq!(sealed.len(), plain.len() + 16);
            assert_eq!(sealed.capacity(), plain.len() + 16);

            let AeadOutput::Encrypted {
                mut ciphertext,
                tag,
            } = aead_run(name, key, &iv, plain, aad, &AeadTag::Length(16)).unwrap()
            else {
                panic!("one-shot encrypt failed for {name}");
            };
            ciphertext.extend_from_slice(&tag);
            assert_eq!(sealed, ciphertext);

            let split = sealed.len() - 16;
            let AeadAppendedOutput::Bytes(opened) =
                dec.run_appended(&iv, &sealed, aad, Some(split)).unwrap()
            else {
                panic!("decrypt failed for {name}");
            };
            assert_eq!(opened, plain);

            let mut tampered = sealed;
            *tampered.last_mut().unwrap() ^= 0x80;
            assert!(matches!(
                dec.run_appended(&iv, &tampered, aad, Some(split)).unwrap(),
                AeadAppendedOutput::AuthenticationFailed
            ));
        }

        // Non-12-byte GCM IV falls back cleanly to generic GHASH construction.
        let long_iv = [0x55_u8; 16];
        let AeadAppendedOutput::Bytes(long_sealed) =
            aes256_enc.run_appended(&long_iv, plain, aad, None).unwrap()
        else {
            panic!("16-byte IV encrypt failed");
        };
        let split = long_sealed.len() - 16;
        let AeadAppendedOutput::Bytes(long_opened) = aes256_dec
            .run_appended(&long_iv, &long_sealed, aad, Some(split))
            .unwrap()
        else {
            panic!("16-byte IV decrypt failed");
        };
        assert_eq!(long_opened, plain);
    }
}
