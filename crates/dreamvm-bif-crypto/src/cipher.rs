//! Streaming cipher API: `crypto:crypto_init/{3,4}`, `crypto:crypto_update/2`,
//! `crypto:crypto_final/1`, and one-shot cipher APIs.
//!
//! ## OTP API summary (OTP 22+)
//!
//! ```erlang
//! %% Streaming (non-AEAD):
//! State = crypto:crypto_init(aes_128_cbc, Key, IV, true),
//! Chunk = crypto:crypto_update(State, Data),
//! Last  = crypto:crypto_final(State),
//!
//! %% One-shot:
//! CT = crypto:crypto_one_time(aes_128_ctr, Key, IV, PT, true),
//!
//! %% One-shot AEAD:
//! {CT, Tag} = crypto:crypto_one_time_aead(aes_128_gcm, Key, IV, PT, AAD, true),
//! PT        = crypto:crypto_one_time_aead(aes_128_gcm, Key, IV, CT, AAD, Tag, false),
//! ```
//!
//! ## AEAD is one-shot only
//!
//! OTP's `crypto_init/{3,4}` explicitly rejects AEAD ciphers (OTP source:
//! `lib/crypto/c_src/api_ng.c`, `AEAD_CIPHER` flag check). DREAM matches: the
//! streaming `crypto_init` / `crypto_one_time` paths recognise AEAD cipher
//! atoms only to reject them with `badarg`. AEAD encryption/decryption runs
//! through the dedicated `crypto_one_time_aead/{6,7}` BIFs.
//!
//! OTP source: `lib/crypto/src/crypto.erl:crypto_init/3,4`, `crypto_update/2`,
//!             `crypto_final/1`, `crypto_one_time/4,5`,
//!             `crypto_one_time_aead/6,7`.
//!
//! ## Implemented ciphers
//!
//! | OTP atom            | Mode     | Path                          |
//! |---------------------|----------|-------------------------------|
//! | `aes_128_cbc`       | CBC      | streaming + one-shot          |
//! | `aes_192_cbc`       | CBC      | streaming + one-shot          |
//! | `aes_256_cbc`       | CBC      | streaming + one-shot          |
//! | `aes_128_ctr`       | CTR      | streaming + one-shot          |
//! | `aes_192_ctr`       | CTR      | streaming + one-shot          |
//! | `aes_256_ctr`       | CTR      | streaming + one-shot          |
//! | `aes_128_ecb`       | ECB      | streaming + one-shot (no IV)  |
//! | `aes_192_ecb`       | ECB      | streaming + one-shot (no IV)  |
//! | `aes_256_ecb`       | ECB      | streaming + one-shot (no IV)  |
//! | `chacha20`          | stream   | streaming + one-shot          |
//! | `aes_128_gcm`       | GCM AEAD | `crypto_one_time_aead` only   |
//! | `aes_192_gcm`       | GCM AEAD | `crypto_one_time_aead` only   |
//! | `aes_256_gcm`       | GCM AEAD | `crypto_one_time_aead` only   |
//! | `sm4_gcm`           | GCM AEAD | `crypto_one_time_aead` only   |
//! | `sm4_ccm`           | CCM AEAD | `crypto_one_time_aead` only   |
//! | `chacha20_poly1305` | AEAD     | `crypto_one_time_aead` only   |
//!
//! Generic aliases `aes_cbc`, `aes_ctr`, `aes_ecb`, `aes_gcm` are resolved by
//! key length, matching OTP `alias/2` semantics.
//!
//! `chacha20` uses a 16-byte IV laid out as OpenSSL's EVP_chacha20 expects:
//! the first 4 bytes are the initial block counter (little-endian) and the
//! remaining 12 bytes are the nonce.
//!
//! ## Streaming state mutation
//!
//! Unlike `HashStateResource` (copy-on-update), `CipherStateResource` is
//! mutated in-place by `crypto_update/2`, matching OTP's destructive NIF
//! resource update semantics.
//!
//! ## Padding
//!
//! Block modes support OTP's `none`, `pkcs_padding`, `zero`, and `random`
//! finalization modes. An omitted padding option silently discards an
//! incomplete final block, while explicit `none` rejects it. PKCS padding is
//! added and removed; zero and random padding are added during encryption and
//! deliberately retained during decryption. Stream modes accept the options,
//! but have no partial block to finalize.

use std::any::Any;
use std::sync::{Arc, Mutex};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use std::borrow::Cow;

use ctr::Ctr128BE;
use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};

use crate::hash::{atom_badarg, atom_notsup, flatten_iodata};

// ---------------------------------------------------------------------------
// AES-CTR type aliases (cipher 0.4 API)
// ---------------------------------------------------------------------------

type Aes128Ctr = Ctr128BE<aes::Aes128>;
type Aes192Ctr = Ctr128BE<aes::Aes192>;
type Aes256Ctr = Ctr128BE<aes::Aes256>;

// ---------------------------------------------------------------------------
// AES block encrypt helper (used by CFB/OFB/CCM)
// ---------------------------------------------------------------------------

/// Encrypt a single 16-byte AES block in-place using the given key.
fn aes_ecb_encrypt_block(key: &[u8], block: &mut [u8; 16]) -> Result<(), ()> {
    use aes::cipher::generic_array::GenericArray;
    match key.len() {
        16 => {
            use aes::cipher::KeyInit;
            let c = aes::Aes128::new_from_slice(key).map_err(|_| ())?;
            let mut ga = GenericArray::clone_from_slice(block.as_slice());
            c.encrypt_block(&mut ga);
            block.copy_from_slice(ga.as_slice());
        }
        24 => {
            use aes::cipher::KeyInit;
            let c = aes::Aes192::new_from_slice(key).map_err(|_| ())?;
            let mut ga = GenericArray::clone_from_slice(block.as_slice());
            c.encrypt_block(&mut ga);
            block.copy_from_slice(ga.as_slice());
        }
        32 => {
            use aes::cipher::KeyInit;
            let c = aes::Aes256::new_from_slice(key).map_err(|_| ())?;
            let mut ga = GenericArray::clone_from_slice(block.as_slice());
            c.encrypt_block(&mut ga);
            block.copy_from_slice(ga.as_slice());
        }
        _ => return Err(()),
    }
    Ok(())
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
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

/// 3-key Triple-DES CBC state (8-byte block, 24-byte key, 8-byte IV).
///
/// Backs `crypto:crypto_one_time(des_ede3_cbc, ...)` -- the only non-AES block
/// cipher DREAM wires, present because `beam_lib` encrypts/decrypts `debug_info`
/// with it (`lib/stdlib/src/beam_lib.erl` `decrypt_chunk/5`, the compiler's
/// `encrypt_debug_info/3`). Triple-DES has an 8-byte block, so the CBC chaining
/// is a dedicated 8-byte loop mirroring the 16-byte AES-CBC path below.
#[derive(Clone)]
struct Des3CbcState {
    key: [u8; 24],
    iv: [u8; 8],
    encrypt: bool,
}

impl Des3CbcState {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        // Hand-rolled 8-byte CBC over the cipher-0.4 `des::TdesEde3` block
        // cipher, mirroring the AES-CBC loop below (the `cbc` mode crate is on
        // cipher 0.5, incompatible with the 0.4 ecosystem aes/ctr/des use).
        use des::cipher::generic_array::GenericArray;
        use des::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
        // Whole blocks only; a trailing partial block is dropped (OTP no-padding
        // EVP: a sub-block input yields the block-aligned prefix, `<<>>` when
        // shorter than a block). Probed live against OTP 29.0.5.
        let badarg = || Exception::error(Term::atom(atom_badarg().clone()));
        let cipher = des::TdesEde3::new_from_slice(&self.key).map_err(|_| badarg())?;
        let mut out = vec![0u8; data.len() / 8 * 8];
        if self.encrypt {
            for (block_in, block_out) in data.chunks_exact(8).zip(out.chunks_mut(8)) {
                let mut xored = [0u8; 8];
                for i in 0..8 {
                    xored[i] = block_in[i] ^ self.iv[i];
                }
                let mut ga = GenericArray::clone_from_slice(&xored);
                cipher.encrypt_block(&mut ga);
                block_out.copy_from_slice(ga.as_slice());
                self.iv.copy_from_slice(ga.as_slice());
            }
        } else {
            for (block_in, block_out) in data.chunks_exact(8).zip(out.chunks_mut(8)) {
                let next_iv: [u8; 8] = block_in.try_into().expect("8-byte chunk");
                let mut ga = GenericArray::clone_from_slice(block_in);
                cipher.decrypt_block(&mut ga);
                for i in 0..8 {
                    block_out[i] = ga[i] ^ self.iv[i];
                }
                self.iv = next_iv;
            }
        }
        Ok(out)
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        // Whole blocks only; a trailing partial block is dropped (OTP no-padding
        // EVP prefix, `<<>>` for a sub-block input). Probed live vs OTP 29.0.5.
        if self.encrypt {
            ecb_encrypt(&self.key, data)
        } else {
            ecb_decrypt(&self.key, data)
        }
    }
}

/// Standalone ChaCha20 streaming state (RFC 8439 keystream).
///
/// `chacha20::ChaCha20` is not `Clone` (the cipher 0.4 stream core does not
/// implement it), but `CipherStateInner` derives `Clone` for the resource
/// machinery. The state is reconstructible from its key, nonce, and initial
/// block counter plus the absolute keystream byte position, so `Clone` rebuilds
/// the cipher and seeks. Normal operation mutates the state in place via the
/// `Arc<Mutex<>>` resource and never actually clones, so this is correctness
/// insurance, not a hot path.
struct ChaCha20State {
    key: [u8; 32],
    nonce: [u8; 12],
    /// Initial block counter from the IV's first 4 bytes.
    init_counter: u32,
    /// Absolute keystream byte position consumed so far.
    pos: u64,
    cipher: chacha20::ChaCha20,
}

impl ChaCha20State {
    fn new(key: [u8; 32], nonce: [u8; 12], init_counter: u32) -> Self {
        let cipher = Self::build(&key, &nonce, init_counter, 0);
        Self {
            key,
            nonce,
            init_counter,
            pos: 0,
            cipher,
        }
    }

    fn build(key: &[u8; 32], nonce: &[u8; 12], init_counter: u32, pos: u64) -> chacha20::ChaCha20 {
        use chacha20::cipher::{KeyIvInit, StreamCipherSeek};
        let mut cipher = chacha20::ChaCha20::new(key.into(), nonce.into());
        // The block counter starts at `init_counter`; ChaCha20 blocks are 64
        // bytes, so the keystream origin is `init_counter * 64`.
        cipher.seek((init_counter as u64) * 64 + pos);
        cipher
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        use chacha20::cipher::StreamCipher;
        let mut out = data.to_vec();
        self.cipher.apply_keystream(&mut out);
        self.pos += data.len() as u64;
        out
    }
}

impl Clone for ChaCha20State {
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            nonce: self.nonce,
            init_counter: self.init_counter,
            pos: self.pos,
            cipher: Self::build(&self.key, &self.nonce, self.init_counter, self.pos),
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
    key: Vec<u8>,
    /// 16-byte shift register.
    sr: [u8; 16],
    encrypt: bool,
}

impl Cfb8State {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            let mut enc = self.sr;
            aes_ecb_encrypt_block(&self.key, &mut enc)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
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
    key: Vec<u8>,
    reg: [u8; 16],
    ks: [u8; 16],
    num: usize,
    encrypt: bool,
}

impl Cfb128State {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                self.ks = self.reg;
                aes_ecb_encrypt_block(&self.key, &mut self.ks)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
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
    key: Vec<u8>,
    reg: [u8; 16],
    num: usize,
}

impl OfbState {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                aes_ecb_encrypt_block(&self.key, &mut self.reg)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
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
/// entirely in `mode`); this mirrors `Des3CbcState` and keeps the state cheap
/// to `Clone` for the resource machinery.
#[derive(Clone)]
struct LegacyCipherState {
    block: LegacyBlockKind,
    key: Vec<u8>,
    mode: LegacyMode,
}

impl LegacyCipherState {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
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

    fn run_mode<C>(&mut self, cipher: &C, data: &[u8]) -> Result<Vec<u8>, Exception>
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

fn legacy_badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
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
    Des3Cbc(Des3CbcState),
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        match self {
            Self::Cbc(s) => s.update(data),
            Self::Des3Cbc(s) => s.update(data),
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
            Self::Des3Cbc(_) => Some(8),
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
// CipherStateResource
// ---------------------------------------------------------------------------

/// Streaming cipher state plus the OpenSSL-style residual buffer.
///
/// `residual` holds the sub-block remainder carried across `crypto_update/2`
/// calls for the block modes (CBC/ECB); it is always empty for stream modes,
/// which buffer nothing. Kept in one struct under the resource mutex so a
/// single lock covers both the cipher state and its pending bytes.
struct StreamState {
    inner: CipherStateInner,
    residual: Vec<u8>,
    // EVP mutates the held PKCS block before it reports bad padding. The failed
    // final call does not return the post-error bytes, but the next update does.
    // Keep that buffer separate from ciphertext residuals.
    rejected_pkcs_plaintext: Vec<u8>,
    options: CipherOptions,
    // OTP's `evp_cipher_ctx.size` is an `unsigned int`. Its `+= size_t`
    // update therefore wraps at 32 bits when the accumulated input crosses
    // `UINT_MAX`.
    size: u32,
    padded_size: i64,
    otp_padding_applied: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CipherPadding {
    Undefined,
    None,
    Pkcs,
    Zero,
    Random,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CipherOptions {
    encrypt: bool,
    padding: CipherPadding,
}

/// Streaming cipher state stored as an opaque `Repr::Resource` term.
///
/// Mutated in-place by `crypto_update/2` (OTP semantics).
pub(crate) struct CipherStateResource {
    state: Mutex<Option<StreamState>>,
}

impl CipherStateResource {
    fn new(inner: CipherStateInner, options: CipherOptions) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(StreamState {
                inner,
                residual: Vec::new(),
                rejected_pkcs_plaintext: Vec::new(),
                options,
                size: 0,
                padded_size: -1,
                otp_padding_applied: false,
            })),
        })
    }

    fn update(&self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        // The state is consumed only by `force_close` (resource cleanup); normal
        // finalization leaves it intact, matching OTP. A stale handle raises
        // `badarg`, never a VM crash.
        let st = guard
            .as_mut()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        st.size = st.size.wrapping_add(data.len() as u32);

        match st.inner.residual_block_size() {
            // Stream modes carry a byte offset internally; feed straight through.
            None => st.inner.update(data),
            // Block modes: prepend the buffered remainder, process the whole
            // blocks, and re-buffer the new sub-block tail -- byte-for-byte with
            // OpenSSL's `EVP_CipherUpdate`, which emits only completed blocks and
            // holds the partial block on the context for the next call.
            Some(bs) => {
                let hold_last_block =
                    !st.options.encrypt && matches!(st.options.padding, CipherPadding::Pkcs);
                // Aligned input with nothing buffered: the common streaming case,
                // handled with no copy (the block loop consumes it whole).
                if !hold_last_block && st.residual.is_empty() && data.len().is_multiple_of(bs) {
                    return st.inner.update(data);
                }
                let mut combined = std::mem::take(&mut st.residual);
                combined.extend_from_slice(data);
                let whole = combined.len() / bs * bs;
                // PKCS decryption cannot release the last ciphertext block
                // until finalization has authenticated its padding bytes.
                let process_len = if hold_last_block {
                    whole.saturating_sub(bs)
                } else {
                    whole
                };
                let mut out = std::mem::take(&mut st.rejected_pkcs_plaintext);
                out.extend(st.inner.update(&combined[..process_len])?);
                st.residual = combined[process_len..].to_vec();
                Ok(out)
            }
        }
    }

    /// Finalize the cipher state.
    ///
    /// Only non-AEAD ciphers reach the streaming API. Stream modes and aligned
    /// no-padding block modes return `<<>>`. Block modes otherwise apply the
    /// selected OTP finalization contract from `api_ng.c:get_final_args`.
    /// A stale handle (after `force_close`) raises `badarg`.
    fn finalize_term(&self) -> Result<Term, Exception> {
        self.finalize_bytes().map(Term::binary)
    }

    fn finalize_bytes(&self) -> Result<Vec<u8>, Exception> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = guard
            .as_mut()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        let Some(block_size) = st.inner.residual_block_size() else {
            st.padded_size = 0;
            return Ok(Vec::new());
        };

        if st.options.encrypt {
            let remainder = st.size as usize % block_size;
            let padding_size = if remainder == 0 {
                0
            } else {
                block_size - remainder
            };
            st.padded_size = match st.options.padding {
                CipherPadding::Pkcs if padding_size == 0 => block_size as i64,
                _ => padding_size as i64,
            };
        }

        if st.otp_padding_applied {
            return Err(crypto_api_error("error", 612, "Padding failed"));
        }

        match (st.options.encrypt, st.options.padding) {
            // OTP's default is deliberately distinct from explicit `none`:
            // get_final_args returns no bytes and leaves an incomplete block
            // buffered rather than asking EVP to validate it.
            (_, CipherPadding::Undefined) => Ok(Vec::new()),
            (true, CipherPadding::None) if !st.residual.is_empty() => Err(crypto_api_error(
                "error",
                608,
                "Padding 'none' but unfilled last block",
            )),
            (false, CipherPadding::None | CipherPadding::Zero | CipherPadding::Random)
                if !st.residual.is_empty() =>
            {
                Err(crypto_api_error("error", 636, "Can't finalize"))
            }
            (_, CipherPadding::None) | (false, CipherPadding::Zero | CipherPadding::Random) => {
                Ok(Vec::new())
            }
            (true, CipherPadding::Zero | CipherPadding::Random) => {
                if st.residual.is_empty() {
                    return Ok(Vec::new());
                }
                let mut block = std::mem::take(&mut st.residual);
                let padding_len = block_size - block.len();
                let start = block.len();
                block.resize(block_size, 0);
                if matches!(st.options.padding, CipherPadding::Random) {
                    use rand::RngCore;
                    rand::rngs::OsRng.fill_bytes(&mut block[start..start + padding_len]);
                }
                let output = st.inner.update(&block)?;
                st.otp_padding_applied = true;
                Ok(output)
            }
            (true, CipherPadding::Pkcs) => {
                let mut block = std::mem::take(&mut st.residual);
                let padding_len = block_size - block.len();
                block.resize(block_size, padding_len as u8);
                st.inner.update(&block)
            }
            (false, CipherPadding::Pkcs) => {
                if st.residual.len() != block_size {
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                }
                let final_block = std::mem::take(&mut st.residual);
                let mut plaintext = st.inner.update(&final_block)?;
                let Some(&padding_len) = plaintext.last() else {
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                };
                let padding_len = padding_len as usize;
                // Inspect a full block without an early content-dependent exit.
                // The range check remains part of the final decision, while
                // bytes outside the claimed padding suffix are masked out.
                let mut mismatch = 0u8;
                for (index, byte) in plaintext.iter().rev().take(block_size).enumerate() {
                    let mask = ((index < padding_len) as u8).wrapping_neg();
                    mismatch |= mask & (*byte ^ padding_len as u8);
                }
                if padding_len == 0 || padding_len > block_size || mismatch != 0 {
                    // OpenSSL leaves the failed final block in its cipher
                    // context after processing it in place. The following
                    // update exposes that post-error buffer and continues from
                    // the resulting chaining state. Reprocess the rejected
                    // plaintext to preserve both observable effects.
                    st.rejected_pkcs_plaintext = st.inner.update(&plaintext)?;
                    return Err(crypto_api_error("error", 636, "Can't finalize"));
                }
                plaintext.truncate(plaintext.len() - padding_len);
                Ok(plaintext)
            }
        }
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<CipherStateResource>())
    }

    fn data(&self) -> Result<Term, Exception> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = guard
            .as_ref()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        let padding_type = match st.options.padding {
            CipherPadding::Undefined => "undefined",
            CipherPadding::None => "none",
            CipherPadding::Pkcs => "pkcs_padding",
            CipherPadding::Zero => "zero",
            CipherPadding::Random => "random",
        };
        Ok(Term::map_from_pairs(vec![
            // `ng_crypto_get_data_nif` passes the unsigned field to
            // `enif_make_int`, whose argument is a signed C `int`.
            (crypto_atom("size"), Term::int((st.size as i32) as i64)),
            (crypto_atom("padding_size"), Term::int(st.padded_size)),
            (crypto_atom("padding_type"), crypto_atom(padding_type)),
            (
                crypto_atom("encrypt"),
                crypto_atom(if st.options.encrypt { "true" } else { "false" }),
            ),
        ]))
    }
}

impl ErasedResource for CipherStateResource {
    fn is_closed(&self) -> bool {
        self.state.lock().map(|g| g.is_none()).unwrap_or(true)
    }

    fn force_close(&self) {
        if let Ok(mut g) = self.state.lock() {
            let _ = g.take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn downcast_cipher_resource(rr: &ResourceRef) -> Result<&CipherStateResource, Exception> {
    if rr.type_name() != std::any::type_name::<CipherStateResource>() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    rr.as_erased_any()
        .downcast_ref::<CipherStateResource>()
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))
}

// ---------------------------------------------------------------------------
// FlagOrOptions parsing
// ---------------------------------------------------------------------------

fn parse_cipher_options(flag: &Term) -> Result<CipherOptions, Exception> {
    let defaults = CipherOptions {
        encrypt: true,
        padding: CipherPadding::Undefined,
    };
    match flag.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(defaults),
            "false" | "undefined" => Ok(CipherOptions {
                encrypt: false,
                ..defaults
            }),
            _ => Err(crypto_api_error(
                "badarg",
                122,
                "Options are not a boolean or a proper list",
            )),
        },
        ReprView::Nil => Ok(defaults),
        ReprView::Cons(_, _) => {
            // `enif_get_list_length` rejects an improper list before examining
            // any element, so validate the spine before applying options.
            let mut cursor = flag;
            loop {
                match cursor.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(_, tail) => cursor = tail,
                    _ => {
                        return Err(crypto_api_error(
                            "badarg",
                            122,
                            "Options are not a boolean or a proper list",
                        ));
                    }
                }
            }

            let mut options = defaults;
            let mut saw_encrypt = false;
            let mut saw_padding = false;
            let mut cursor = flag;
            while let ReprView::Cons(head, tail) = cursor.view() {
                let ReprView::Tuple(pair) = head.view() else {
                    return Err(crypto_api_error(
                        "badarg",
                        141,
                        "Options must be a property list!",
                    ));
                };
                if pair.len() != 2 {
                    return Err(crypto_api_error(
                        "badarg",
                        141,
                        "Options must be a property list!",
                    ));
                }
                let ReprView::Atom(key) = pair[0].view() else {
                    return Err(crypto_api_error(
                        "badarg",
                        176,
                        &format!("Bad tag in option: {}", pair[0]),
                    ));
                };
                match key.atom().as_str() {
                    "encrypt" => {
                        if saw_encrypt {
                            return Err(crypto_api_error(
                                "badarg",
                                146,
                                "'encrypt' option is present more than once!",
                            ));
                        }
                        saw_encrypt = true;
                        options.encrypt = match pair[1].view() {
                            ReprView::Atom(value) => match value.atom().as_str() {
                                "true" => true,
                                "false" | "undefined" => false,
                                _ => {
                                    return Err(crypto_api_error(
                                        "badarg",
                                        154,
                                        "The 'encrypt' option must be a boolean!",
                                    ));
                                }
                            },
                            _ => {
                                return Err(crypto_api_error(
                                    "badarg",
                                    154,
                                    "The 'encrypt' option must be a boolean!",
                                ));
                            }
                        };
                    }
                    "padding" => {
                        if saw_padding {
                            return Err(crypto_api_error(
                                "badarg",
                                159,
                                "The 'padding' option is present more than once!",
                            ));
                        }
                        saw_padding = true;
                        options.padding = match pair[1].view() {
                            ReprView::Atom(value) => match value.atom().as_str() {
                                "undefined" => CipherPadding::Undefined,
                                "none" => CipherPadding::None,
                                "pkcs_padding" => CipherPadding::Pkcs,
                                "zero" => CipherPadding::Zero,
                                "random" => CipherPadding::Random,
                                _ => {
                                    return Err(crypto_api_error(
                                        "badarg",
                                        170,
                                        "Bad 'padding' option value",
                                    ));
                                }
                            },
                            _ => {
                                return Err(crypto_api_error(
                                    "badarg",
                                    170,
                                    "Bad 'padding' option value",
                                ));
                            }
                        };
                    }
                    _ => {
                        return Err(crypto_api_error(
                            "badarg",
                            176,
                            &format!("Bad tag in option: {}", pair[0]),
                        ));
                    }
                }
                cursor = tail;
            }
            Ok(options)
        }
        _ => Err(crypto_api_error(
            "badarg",
            122,
            "Options are not a boolean or a proper list",
        )),
    }
}

fn crypto_api_error(id: &str, line: i64, message: &str) -> Exception {
    crypto_nif_error("api_ng.c", id, line, message)
}

fn aead_nif_error(id: &str, line: i64, message: &str) -> Exception {
    crypto_nif_error("aead.c", id, line, message)
}

pub(crate) fn crypto_atom(name: &str) -> Term {
    Term::atom(
        name.parse::<erly_symbols::Atom>()
            .expect("crypto atoms are valid"),
    )
}

pub(crate) fn proper_list(items: impl IntoIterator<Item = Term>) -> Term {
    let items: Vec<_> = items.into_iter().collect();
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// Reproduce the public `crypto.erl` wrapper's EEP-54 re-raise around a NIF
/// error. `erl_arg_num` is already remapped from the C NIF argument position
/// to the public Erlang function's argument position.
pub(crate) fn with_crypto_error_context(
    error: Exception,
    reported_args: impl IntoIterator<Item = Term>,
    erl_arg_num: Option<i64>,
) -> Exception {
    let error_info = Term::map_from_pairs(vec![(
        crypto_atom("erl_function_arg_num"),
        erl_arg_num.map_or_else(|| crypto_atom("undefined"), Term::int),
    )]);
    Exception::error_3(error.value, proper_list(reported_args), error_info)
}

pub(crate) fn crypto_nif_error(file: &str, id: &str, line: i64, message: &str) -> Exception {
    let charlist = |value: &str| {
        value.bytes().rev().fold(Term::nil(), |tail, byte| {
            Term::cons(Term::int(byte as i64), tail)
        })
    };
    Exception::error(Term::tuple(vec![
        crypto_atom(id),
        Term::tuple(vec![charlist(file), Term::int(line)]),
        charlist(message),
    ]))
}

fn parse_bool_atom(flag: &Term) -> Result<bool, Exception> {
    match flag.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

// ---------------------------------------------------------------------------
// Cipher kind resolution
// ---------------------------------------------------------------------------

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
    /// 3-key Triple-DES CBC (8-byte block, 24-byte key, 8-byte IV). Wired
    /// because `beam_lib` encrypts/decrypts `debug_info` with it.
    DesEde3Cbc,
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
    /// Legacy block ciphers OTP 29 exposes: single-DES, 3DES-CFB, Blowfish, RC2,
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

fn resolve_cipher(name: &str, key_len: usize) -> Result<CipherKind, Exception> {
    match name {
        "aes_128_cbc" => Ok(CipherKind::Aes128Cbc),
        "aes_192_cbc" => Ok(CipherKind::Aes192Cbc),
        "aes_256_cbc" => Ok(CipherKind::Aes256Cbc),
        "aes_cbc" => match key_len {
            16 => Ok(CipherKind::Aes128Cbc),
            24 => Ok(CipherKind::Aes192Cbc),
            32 => Ok(CipherKind::Aes256Cbc),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "aes_128_ctr" => Ok(CipherKind::Aes128Ctr),
        "aes_192_ctr" => Ok(CipherKind::Aes192Ctr),
        "aes_256_ctr" => Ok(CipherKind::Aes256Ctr),
        "aes_ctr" => match key_len {
            16 => Ok(CipherKind::Aes128Ctr),
            24 => Ok(CipherKind::Aes192Ctr),
            32 => Ok(CipherKind::Aes256Ctr),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "aes_128_ecb" => Ok(CipherKind::Aes128Ecb),
        "aes_192_ecb" => Ok(CipherKind::Aes192Ecb),
        "aes_256_ecb" => Ok(CipherKind::Aes256Ecb),
        "aes_ecb" => match key_len {
            16 => Ok(CipherKind::Aes128Ecb),
            24 => Ok(CipherKind::Aes192Ecb),
            32 => Ok(CipherKind::Aes256Ecb),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "chacha20" => Ok(CipherKind::ChaCha20),
        // RC4 (ARC4): no-IV stream cipher, any non-empty key length.
        "rc4" => Ok(CipherKind::Rc4),
        // 3-key Triple-DES CBC. The `des3_cbc` alias is OTP's `alias/2`
        // shorthand (`lib/crypto/src/crypto.erl`); both resolve to the same
        // 24-byte-key 3DES-CBC primitive `beam_lib` uses.
        "des_ede3_cbc" | "des3_cbc" => Ok(CipherKind::DesEde3Cbc),
        // CFB8: 1-byte segment cipher feedback.
        "aes_128_cfb8" => Ok(CipherKind::Aes128Cfb8),
        "aes_192_cfb8" => Ok(CipherKind::Aes192Cfb8),
        "aes_256_cfb8" => Ok(CipherKind::Aes256Cfb8),
        "aes_cfb8" => match key_len {
            16 => Ok(CipherKind::Aes128Cfb8),
            24 => Ok(CipherKind::Aes192Cfb8),
            32 => Ok(CipherKind::Aes256Cfb8),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        // CFB128: 16-byte segment (full-block) cipher feedback.
        "aes_128_cfb128" => Ok(CipherKind::Aes128Cfb128),
        "aes_192_cfb128" => Ok(CipherKind::Aes192Cfb128),
        "aes_256_cfb128" => Ok(CipherKind::Aes256Cfb128),
        "aes_cfb128" => match key_len {
            16 => Ok(CipherKind::Aes128Cfb128),
            24 => Ok(CipherKind::Aes192Cfb128),
            32 => Ok(CipherKind::Aes256Cfb128),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        // OFB: Output Feedback Mode.
        "aes_128_ofb" => Ok(CipherKind::Aes128Ofb),
        "aes_192_ofb" => Ok(CipherKind::Aes192Ofb),
        "aes_256_ofb" => Ok(CipherKind::Aes256Ofb),
        // Generic `aes_ofb` length-alias: a DREAM extension (ADR 0037). OTP
        // 29.0.5 has no such provider, so a default VM rejects it exactly as OTP
        // does -- `{badarg,{"api_ng.c",244},"Unknown cipher"}` (the
        // `one_time_impl` path propagates this directly; the `crypto_init` path
        // remaps any resolve error to the same tuple). Enabled -> resolve by key
        // length as a convenience. Keyed `aes_{128,192,256}_ofb` above are
        // OTP-supported and stay unconditional.
        "aes_ofb" if crate::extensions::dream_extensions_enabled() => match key_len {
            16 => Ok(CipherKind::Aes128Ofb),
            24 => Ok(CipherKind::Aes192Ofb),
            32 => Ok(CipherKind::Aes256Ofb),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "aes_ofb" => Err(crypto_api_error("badarg", 244, "Unknown cipher")),
        // AEAD ciphers (GCM + CCM + ChaCha20-Poly1305). The streaming paths
        // (`crypto_init` / `crypto_one_time`) reject these with `badarg`
        // (OTP's `AEAD_CIPHER` guard). AEAD runs through `crypto_one_time_aead`.
        "aes_128_gcm" | "aes_192_gcm" | "aes_256_gcm" | "aes_gcm" | "aes_128_ccm"
        | "aes_192_ccm" | "aes_256_ccm" | "aes_ccm" | "sm4_gcm" | "sm4_ccm"
        | "chacha20_poly1305" => Ok(CipherKind::Aead),
        // Legacy block ciphers (OTP 29 crypto:supports(ciphers)). Hand-rolled
        // modes over the cipher-0.4 block function.
        "des_cbc" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Des,
            LegacyModeKind::Cbc,
        )),
        "des_ecb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Des,
            LegacyModeKind::Ecb,
        )),
        "des_cfb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Des,
            LegacyModeKind::Cfb,
        )),
        "des_ede3_cfb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::TripleDes,
            LegacyModeKind::Cfb,
        )),
        "blowfish_cbc" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Blowfish,
            LegacyModeKind::Cbc,
        )),
        "blowfish_ecb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Blowfish,
            LegacyModeKind::Ecb,
        )),
        "blowfish_cfb64" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Blowfish,
            LegacyModeKind::Cfb,
        )),
        "blowfish_ofb64" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Blowfish,
            LegacyModeKind::Ofb,
        )),
        "rc2_cbc" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Rc2,
            LegacyModeKind::Cbc,
        )),
        "sm4_cbc" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Sm4,
            LegacyModeKind::Cbc,
        )),
        "sm4_ecb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Sm4,
            LegacyModeKind::Ecb,
        )),
        "sm4_cfb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Sm4,
            LegacyModeKind::Cfb,
        )),
        "sm4_ofb" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Sm4,
            LegacyModeKind::Ofb,
        )),
        "sm4_ctr" => Ok(CipherKind::Legacy(
            LegacyBlockKind::Sm4,
            LegacyModeKind::Ctr,
        )),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

/// Return the key-length contract for a cipher name, or `None` when OTP does
/// not know the name. This mirrors the provider lookup performed before IV
/// validation by `api_ng.c:get_init_args`.
fn cipher_key_len_is_valid(name: &str, key_len: usize) -> Option<bool> {
    let valid = match name {
        "aes_128_cbc" | "aes_128_ctr" | "aes_128_ecb" | "aes_128_cfb8" | "aes_128_cfb128"
        | "aes_128_ofb" | "aes_128_gcm" | "aes_128_ccm" => key_len == 16,
        "aes_192_cbc" | "aes_192_ctr" | "aes_192_ecb" | "aes_192_cfb8" | "aes_192_cfb128"
        | "aes_192_ofb" | "aes_192_gcm" | "aes_192_ccm" => key_len == 24,
        "aes_256_cbc" | "aes_256_ctr" | "aes_256_ecb" | "aes_256_cfb8" | "aes_256_cfb128"
        | "aes_256_ofb" | "aes_256_gcm" | "aes_256_ccm" => key_len == 32,
        "aes_cbc" | "aes_ctr" | "aes_ecb" | "aes_cfb8" | "aes_cfb128" | "aes_gcm" | "aes_ccm" => {
            matches!(key_len, 16 | 24 | 32)
        }
        // `aes_ofb` is the one generic AES length-alias OTP 29.0.5 does NOT
        // provide (it exposes only keyed `aes_{128,192,256}_ofb`). It is a DREAM
        // extension (ADR 0037): off by default, so the provider lookup returns
        // `None` and the caller raises `{badarg,{"api_ng.c",244},"Unknown
        // cipher"}` byte-identically to OTP. Enabled -> resolve by key length.
        "aes_ofb" if crate::extensions::dream_extensions_enabled() => {
            matches!(key_len, 16 | 24 | 32)
        }
        "aes_ofb" => return None,
        "chacha20" | "chacha20_poly1305" => key_len == 32,
        "des_ede3_cbc" | "des3_cbc" | "des_ede3_cfb" => key_len == 24,
        "des_cbc" | "des_ecb" | "des_cfb" => key_len == 8,
        "sm4_cbc" | "sm4_ecb" | "sm4_cfb" | "sm4_ofb" | "sm4_ctr" | "sm4_gcm" | "sm4_ccm" => {
            key_len == 16
        }
        "blowfish_cbc" | "blowfish_ecb" | "blowfish_cfb64" | "blowfish_ofb64" => {
            (4..=56).contains(&key_len)
        }
        "rc2_cbc" => (1..=128).contains(&key_len),
        "rc4" => key_len > 0,
        _ => return None,
    };
    Some(valid)
}

fn cipher_iv_len(name: &str) -> usize {
    match name {
        "aes_128_ecb" | "aes_192_ecb" | "aes_256_ecb" | "aes_ecb" | "des_ecb" | "blowfish_ecb"
        | "sm4_ecb" | "rc4" => 0,
        "des_cbc" | "des_cfb" | "des_ede3_cbc" | "des3_cbc" | "des_ede3_cfb" | "blowfish_cbc"
        | "blowfish_cfb64" | "blowfish_ofb64" | "rc2_cbc" => 8,
        _ => 16,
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
) -> Result<CipherStateInner, Exception> {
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
) -> Result<CipherStateInner, Exception> {
    match kind {
        CipherKind::Aes128Cbc | CipherKind::Aes192Cbc | CipherKind::Aes256Cbc => {
            if iv.len() != 16 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes128(Aes128Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        CipherKind::Aes192Ctr => {
            if key.len() != 24 || iv.len() != 16 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes192(Aes192Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        CipherKind::Aes256Ctr => {
            if key.len() != 32 || iv.len() != 16 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            Ok(CipherStateInner::Ctr(CtrState::Aes256(Aes256Ctr::new(
                key.into(),
                iv.into(),
            ))))
        }
        // 3-key Triple-DES CBC: 24-byte key, 8-byte IV, 8-byte block. OTP
        // rejects any other key/IV length with badarg.
        CipherKind::DesEde3Cbc => {
            if key.len() != 24 || iv.len() != 8 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let mut key_arr = [0u8; 24];
            key_arr.copy_from_slice(key);
            let mut iv_arr = [0u8; 8];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Des3Cbc(Des3CbcState {
                key: key_arr,
                iv: iv_arr,
                encrypt,
            }))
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            Ok(CipherStateInner::Ecb(EcbState {
                key: key.to_vec(),
                encrypt,
            }))
        }
        // ChaCha20: 32-byte key, 16-byte IV = [32-bit counter LE][96-bit nonce]
        // (OpenSSL EVP_chacha20). The RustCrypto `chacha20` crate takes a 12-byte
        // nonce and a settable 32-bit block counter, so split the OTP IV here.
        CipherKind::ChaCha20 => {
            if key.len() != 32 || iv.len() != 16 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let init_counter = u32::from_le_bytes([iv[0], iv[1], iv[2], iv[3]]);
            let mut key_arr = [0u8; 32];
            key_arr.copy_from_slice(key);
            let mut nonce = [0u8; 12];
            nonce.copy_from_slice(&iv[4..16]);
            Ok(CipherStateInner::ChaCha20(ChaCha20State::new(
                key_arr,
                nonce,
                init_counter,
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let mut sr = [0u8; 16];
            sr.copy_from_slice(iv);
            Ok(CipherStateInner::Cfb8(Cfb8State {
                key: key.to_vec(),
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Cfb128(Cfb128State {
                key: key.to_vec(),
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
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let mut iv_arr = [0u8; 16];
            iv_arr.copy_from_slice(iv);
            Ok(CipherStateInner::Ofb(OfbState {
                key: key.to_vec(),
                reg: iv_arr,
                num: 0,
            }))
        }
        // AEAD ciphers never reach the streaming state machine: `crypto_init`
        // and `crypto_one_time` reject them with `badarg` (OTP's `AEAD_CIPHER`
        // guard) before calling here, and AEAD operations run through
        // `crypto_one_time_aead/{6,7}`. Defensive arm keeps the match total.
        CipherKind::Aead => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        CipherKind::Legacy(block, mode) => build_legacy_state(block, mode, key, iv, encrypt),
    }
}

// ---------------------------------------------------------------------------
// BIF: crypto_init/3 (no IV -- cipher_no_iv path)
// ---------------------------------------------------------------------------

/// `crypto:crypto_init(Cipher, Key, FlagOrOptions) -> State`
///
/// Initializes a streaming cipher without IV.
/// OTP: `ng_crypto_init_nif(alias(Cipher,Key), Key, <<>>, FlagOrOptions)`.
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_init/3`
///
/// # Errors
///
/// Raises `error:badarg`, carrying OTP's `{badarg, {"api_ng.c", Line}, Text}`
/// context, when the cipher name is not an atom, names no cipher DREAM carries,
/// or is an AEAD cipher this arity cannot initialise; when the key is not
/// `iodata()` or is the wrong length for the cipher; and when `FlagOrOptions` is
/// neither a boolean nor a well-formed option list.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_init", arity = 3, cost = 10)]
pub fn bif_crypto_init_3(cipher: Term, key: Term, flag_or_opts: Term) -> Result<Term, Exception> {
    let iv = Term::binary(Vec::new());
    crypto_init_impl(cipher, key, iv, flag_or_opts, None, 3)
}

// ---------------------------------------------------------------------------
// BIF: crypto_init/4
// ---------------------------------------------------------------------------

/// `crypto:crypto_init(Cipher, Key, IV, FlagOrOptions) -> State`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_init/4`
///
/// # Errors
///
/// Raises `error:badarg`, carrying OTP's `{badarg, {"api_ng.c", Line}, Text}`
/// context, when the cipher name is not an atom, names no cipher DREAM carries,
/// or is an AEAD cipher this arity cannot initialise; when the key is not
/// `iodata()` or is the wrong length for the cipher; and when `FlagOrOptions` is
/// neither a boolean nor a well-formed option list.
/// The IV is checked the same way as the key: not `iodata()`, or the wrong
/// length for the cipher, is `badarg`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_init", arity = 4, cost = 10)]
pub fn bif_crypto_init_4(
    cipher: Term,
    key: Term,
    iv: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    crypto_init_impl(cipher, key, iv, flag_or_opts, Some(3), 4)
}

fn crypto_init_impl(
    cipher: Term,
    key: Term,
    iv: Term,
    flag_or_opts: Term,
    iv_erl_arg_num: Option<i64>,
    options_erl_arg_num: i64,
) -> Result<Term, Exception> {
    // OTP's crypto_init/3 stack frame reports the four native call arguments,
    // including the synthetic empty IV. Its ArgMap changes only
    // `erl_function_arg_num`, not this reported argument list.
    let reported_args = [
        cipher.clone(),
        key.clone(),
        iv.clone(),
        flag_or_opts.clone(),
    ];
    let name = match cipher.view() {
        ReprView::Atom(value) => value.atom().as_str().to_string(),
        _ => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 707, "Expected cipher name atom"),
                reported_args,
                Some(1),
            ));
        }
    };
    // For an atom-valued cipher name, OTP validates options before key,
    // provider lookup, and IV in get_init_args.
    let options = parse_cipher_options(&flag_or_opts).map_err(|error| {
        with_crypto_error_context(error, reported_args.clone(), Some(options_erl_arg_num))
    })?;
    let key_bytes = flatten_iodata(&key).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 230, "Bad key"),
            reported_args.clone(),
            Some(2),
        )
    })?;

    match cipher_key_len_is_valid(&name, key_bytes.len()) {
        None => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 244, "Unknown cipher"),
                reported_args,
                Some(1),
            ));
        }
        Some(false) => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 246, "Bad key size"),
                reported_args,
                Some(2),
            ));
        }
        Some(true) => {}
    }

    let kind = resolve_cipher(&name, key_bytes.len()).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 244, "Unknown cipher"),
            reported_args.clone(),
            Some(1),
        )
    })?;
    // OTP rejects AEAD ciphers in the streaming init path: `ng_crypto_init_nif`
    // raises `badarg` via the `AEAD_CIPHER` guard
    // (lib/crypto/c_src/api_ng.c:240-251). Accepting AEAD here would NOT be an
    // additive extension -- it changes the observable result of a pure-BEAM
    // `crypto_init(aes_128_gcm, ...)` call from `badarg` to success, which
    // violates BEAM-compat. AEAD is reached only through the dedicated
    // `crypto_one_time_aead/{6,7}` MFAs (which OTP also uses).
    if matches!(kind, CipherKind::Aead) {
        return Err(with_crypto_error_context(
            crypto_api_error("badarg", 252, "Missing arguments for this cipher"),
            reported_args,
            Some(1),
        ));
    }
    let expected_iv_len = cipher_iv_len(&name);
    let iv_bytes = if expected_iv_len == 0 {
        Cow::Borrowed(&[][..])
    } else {
        let bytes = flatten_iodata(&iv).map_err(|_| {
            with_crypto_error_context(
                crypto_api_error("badarg", 303, "Bad iv type"),
                reported_args.clone(),
                iv_erl_arg_num,
            )
        })?;
        if bytes.len() != expected_iv_len {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 309, "Bad iv size"),
                reported_args,
                iv_erl_arg_num,
            ));
        }
        bytes
    };
    let inner = build_cipher_state(kind, &key_bytes, &iv_bytes, options.encrypt).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("error", 356, "Can't initialize context, step 1"),
            reported_args,
            None,
        )
    })?;
    let arc = CipherStateResource::new(inner, options);
    Ok(Term::resource(arc.into_resource_ref()))
}

// ---------------------------------------------------------------------------
// BIF: crypto_update/2
// ---------------------------------------------------------------------------

/// `crypto:crypto_update(State, Data) -> Bytes`
///
/// Feed `Data` into the streaming cipher. Mutates state in-place (OTP semantics).
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_update/2`
///
/// # Errors
///
/// Raises `error:badarg` when `State` is not a live cipher state minted by
/// `crypto_init/3,4` (OTP's "Bad State"), or when `Data` is not `iodata()`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_update", arity = 2, cost = 15)]
pub fn bif_crypto_update_2(state: Term, data: Term) -> Result<Term, Exception> {
    let reported_args = [state.clone(), data.clone()];
    // The scheduling wrapper validates Data before the worker validates State.
    let data_bytes = flatten_iodata(&data).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 745, "expected binary"),
            reported_args.clone(),
            Some(2),
        )
    })?;
    let rr = match state.view() {
        ReprView::Resource(r) => r,
        _ => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 729, "Bad State"),
                reported_args,
                Some(1),
            ));
        }
    };
    let cs = downcast_cipher_resource(rr).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 729, "Bad State"),
            reported_args.clone(),
            Some(1),
        )
    })?;
    let out = cs
        .update(&data_bytes)
        .map_err(|error| with_crypto_error_context(error, reported_args.clone(), None))?;
    Ok(Term::binary(out))
}

// ---------------------------------------------------------------------------
// BIF: crypto_final/1
// ---------------------------------------------------------------------------

/// `crypto:crypto_final(State) -> Bytes | {CipherText, Tag}`
///
/// Finalize the cipher state.
///
/// Non-AEAD: returns an empty binary (no-padding path).
/// AEAD encrypt: returns `{CipherText, Tag}` (16-byte tag).
/// AEAD decrypt: returns `PlainText`, or the atom `error` on tag mismatch.
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_final/1`
///
/// # Errors
///
/// Raises `error:badarg` when `State` is not a live cipher state. An AEAD tag
/// that does not verify is the atom `error` in the return value, not an
/// exception -- the same split OTP's `ng_crypto_final_nif` makes.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_final", arity = 1, cost = 8)]
pub fn bif_crypto_final_1(state: Term) -> Result<Term, Exception> {
    let reported_args = [state.clone()];
    let rr = match state.view() {
        ReprView::Resource(r) => r,
        _ => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 771, "Bad State"),
                reported_args,
                Some(1),
            ));
        }
    };
    let cs = downcast_cipher_resource(rr).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 771, "Bad State"),
            reported_args.clone(),
            Some(1),
        )
    })?;
    cs.finalize_term()
        .map_err(|error| with_crypto_error_context(error, reported_args, None))
}

// ---------------------------------------------------------------------------
// BIF: crypto_get_data/1
// ---------------------------------------------------------------------------

/// `crypto:crypto_get_data(State) -> map()`
///
/// Returns the input byte count, the most recently calculated padding size,
/// the configured padding type, and the operation direction. OTP initializes
/// `padding_size` to `-1` and updates it during `crypto_final/1`.
///
/// OTP source: `lib/crypto/c_src/api_ng.c:ng_crypto_get_data_nif`
///
/// # Errors
///
/// Raises `error:badarg` when `State` is not a live cipher state.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_get_data", arity = 1, cost = 3)]
pub fn bif_crypto_get_data_1(state: Term) -> Result<Term, Exception> {
    let reported_args = [state.clone()];
    let rr = match state.view() {
        ReprView::Resource(resource) => resource,
        _ => {
            return Err(with_crypto_error_context(
                crypto_api_error("badarg", 882, "Bad State"),
                reported_args,
                Some(1),
            ));
        }
    };
    let state = downcast_cipher_resource(rr).map_err(|_| {
        with_crypto_error_context(
            crypto_api_error("badarg", 882, "Bad State"),
            reported_args.clone(),
            Some(1),
        )
    })?;
    state.data()
}

// ---------------------------------------------------------------------------
// BIF: crypto_one_time/4 and /5
// ---------------------------------------------------------------------------

/// `crypto:crypto_one_time(Cipher, Key, Data, FlagOrOptions) -> binary()`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time/4`
///
/// # Errors
///
/// The same faults as `crypto_init/3,4` -- an unknown or wrong-shaped cipher
/// name, a key or IV of the wrong type or length, a malformed `FlagOrOptions`
/// -- plus `error:badarg` when `Data` is not `iodata()`. Unknown cipher atoms
/// retain OTP's structured `api_ng.c` badarg; known unavailable backends remain
/// `error:notsup`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time", arity = 4, cost = 20)]
pub fn bif_crypto_one_time_4(
    cipher: Term,
    key: Term,
    data: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    let iv = Term::binary(Vec::new());
    let stack_args = vec![
        cipher.clone(),
        key.clone(),
        data.clone(),
        flag_or_opts.clone(),
    ];
    one_time_impl(cipher, key, iv, data, flag_or_opts, stack_args)
}

/// `crypto:crypto_one_time(Cipher, Key, IV, Data, FlagOrOptions) -> binary()`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time/5`
///
/// # Errors
///
/// The same faults as `crypto_init/3,4` -- an unknown or wrong-shaped cipher
/// name, a key or IV of the wrong type or length, a malformed `FlagOrOptions`
/// -- plus `error:badarg` when `Data` is not `iodata()`. Unknown cipher atoms
/// retain OTP's structured `api_ng.c` badarg; known unavailable backends remain
/// `error:notsup`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time", arity = 5, cost = 20)]
pub fn bif_crypto_one_time_5(
    cipher: Term,
    key: Term,
    iv: Term,
    data: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    let stack_args = vec![
        cipher.clone(),
        key.clone(),
        iv.clone(),
        data.clone(),
        flag_or_opts.clone(),
    ];
    one_time_impl(cipher, key, iv, data, flag_or_opts, stack_args)
}

fn one_time_impl(
    cipher: Term,
    key: Term,
    iv: Term,
    data: Term,
    flag_or_opts: Term,
    stack_args: Vec<Term>,
) -> Result<Term, Exception> {
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let options = parse_cipher_options(&flag_or_opts)?;
    let key_bytes = flatten_iodata(&key)?;

    if cipher_key_len_is_valid(&name, key_bytes.len()).is_none() {
        return Err(
            crypto_api_error("badarg", 244, "Unknown cipher").with_synthetic_top_frame(
                crypto_atom("crypto"),
                crypto_atom("crypto_one_time"),
                proper_list(stack_args),
            ),
        );
    }

    let iv_bytes = flatten_iodata(&iv)?;
    let data_bytes = flatten_iodata(&data)?;

    let kind = resolve_cipher(&name, key_bytes.len()).map_err(|_| {
        crypto_api_error("badarg", 244, "Unknown cipher").with_synthetic_top_frame(
            crypto_atom("crypto"),
            crypto_atom("crypto_one_time"),
            proper_list(stack_args.clone()),
        )
    })?;
    // AEAD ciphers must use crypto_one_time_aead/{6,7} for one-shot use.
    if matches!(kind, CipherKind::Aead) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let inner = build_cipher_state(kind, &key_bytes, &iv_bytes, options.encrypt)?;
    let state = CipherStateResource::new(inner, options);
    let mut out = state.update(&data_bytes)?;
    out.extend_from_slice(&state.finalize_bytes()?);
    Ok(Term::binary(out))
}

// ---------------------------------------------------------------------------
// BIF: crypto_one_time_aead/6 and /7
// ---------------------------------------------------------------------------

/// `crypto:crypto_one_time_aead(Cipher, Key, IV, InText, AAD, EncFlag) -> {CT, Tag} | PT`
///
/// EncFlag=true: encrypt (returns {CipherText, Tag}).
/// EncFlag=false: decrypt with default tag length (returns PlainText).
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time_aead/6`
///
/// # Errors
///
/// The same faults as `crypto_one_time/4,5`, plus `error:badarg` when the AAD
/// is not `iodata()`, when the tag length is not a positive integer the cipher
/// accepts, or when the cipher is not an AEAD cipher. On decrypt a tag that
/// does not verify is the atom `error` in the return value, not an exception.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time_aead", arity = 6, cost = 30)]
pub fn bif_crypto_one_time_aead_6(
    cipher: Term,
    key: Term,
    iv: Term,
    in_text: Term,
    aad: Term,
    enc_flag: Term,
) -> Result<Term, Exception> {
    let encrypt = parse_bool_atom(&enc_flag)?;
    let cipher_name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let key_bytes = flatten_iodata(&key)?;
    let default_tag_len = default_aead_tag_len(&cipher, &cipher_name)?;
    let tag_or_len = Term::int(default_tag_len as i64);
    aead_impl(
        cipher,
        key_bytes,
        iv,
        in_text,
        aad,
        tag_or_len,
        AeadCallContext {
            encrypt,
            stack_args: None,
        },
    )
}

/// `crypto:crypto_one_time_aead(Cipher, Key, IV, InText, AAD, TagOrLen, EncFlag) -> Result`
///
/// EncFlag=true: TagOrLen is tag length integer. Returns {CT, Tag}.
/// EncFlag=false: TagOrLen is tag binary. Returns PT, or the atom `error` on
/// tag mismatch (OTP: `DecryptResult :: OutPlainText | error`).
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time_aead/7`
///
/// # Errors
///
/// The same faults as `crypto_one_time/4,5`, plus `error:badarg` when the AAD
/// is not `iodata()`, when the tag length is not a positive integer the cipher
/// accepts, or when the cipher is not an AEAD cipher. On decrypt a tag that
/// does not verify is the atom `error` in the return value, not an exception.
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time_aead", arity = 7, cost = 30)]
pub fn bif_crypto_one_time_aead_7(
    cipher: Term,
    key: Term,
    iv: Term,
    in_text: Term,
    aad: Term,
    tag_or_len: Term,
    enc_flag: Term,
) -> Result<Term, Exception> {
    let encrypt = parse_bool_atom(&enc_flag)?;
    let key_bytes = flatten_iodata(&key)?;
    let stack_args = vec![
        cipher.clone(),
        key.clone(),
        iv.clone(),
        in_text.clone(),
        aad.clone(),
        tag_or_len.clone(),
        enc_flag,
    ];
    aead_impl(
        cipher,
        key_bytes,
        iv,
        in_text,
        aad,
        tag_or_len,
        AeadCallContext {
            encrypt,
            stack_args: Some(stack_args),
        },
    )
}

struct AeadCallContext {
    encrypt: bool,
    stack_args: Option<Vec<Term>>,
}

fn default_aead_tag_len(cipher: &Term, name: &str) -> Result<usize, Exception> {
    // OTP: lib/crypto/src/crypto.erl:aead_tag_len/1.
    match name {
        "aes_128_gcm" | "aes_192_gcm" | "aes_256_gcm" | "aes_gcm" | "sm4_gcm" | "sm4_ccm"
        | "chacha20_poly1305" => Ok(16),
        "aes_128_ccm" | "aes_192_ccm" | "aes_256_ccm" | "aes_ccm" => Ok(12),
        _ => Err(Exception::error(Term::tuple(vec![
            crypto_atom("badarg"),
            "Not an AEAD cipher"
                .bytes()
                .rev()
                .fold(Term::nil(), |tail, byte| {
                    Term::cons(Term::int(byte as i64), tail)
                }),
        ]))
        .with_synthetic_top_frame(
            crypto_atom("crypto"),
            crypto_atom("aead_tag_len"),
            proper_list([cipher.clone()]),
        )),
    }
}

fn aead_impl(
    cipher: Term,
    key_bytes: Cow<'_, [u8]>,
    iv: Term,
    in_text: Term,
    aad: Term,
    tag_or_len: Term,
    context: AeadCallContext,
) -> Result<Term, Exception> {
    let AeadCallContext {
        encrypt,
        stack_args,
    } = context;
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let iv_bytes = flatten_iodata(&iv)?;
    let data_bytes = flatten_iodata(&in_text)?;
    let aad_bytes = flatten_iodata(&aad)?;
    // OTP accepts the authentication tag as iodata on decrypt. Normalize it
    // once here so every AEAD backend sees the same binary representation.
    let tag_or_len = if encrypt {
        tag_or_len
    } else {
        Term::binary(flatten_iodata(&tag_or_len)?.into_owned())
    };

    // Fast path: the mainline AES-128/256-GCM shape (96-bit IV, 16-byte tag)
    // runs through ring::aead (BoringSSL asm, OTP-class), consuming the
    // flattened payload as the in-place work buffer. The RustCrypto match below
    // serves everything ring does not cover (AES-192-GCM, non-96-bit IVs,
    // truncated tags, ChaCha20-Poly1305, CCM). See the `ring_gcm_*` helpers.
    if let Some(alg) = ring_gcm_alg(name.as_str(), key_bytes.len())
        && ring_gcm_eligible(&iv_bytes, &tag_or_len, encrypt)
    {
        // `ring` seals/opens in place, so the payload must be an owned mutable
        // buffer here regardless of input shape. For a single-binary `in_text`
        // (the common case) `into_owned` is the same one copy the old
        // `flatten_iodata` always did -- the borrow fast path still pays off on
        // the read-only key/iv/aad; a genuine iolist moves its already-owned
        // buffer in for free.
        return ring_gcm_run(
            alg,
            &key_bytes,
            &iv_bytes,
            data_bytes.into_owned(),
            &aad_bytes,
            &tag_or_len,
            encrypt,
        );
    }

    match name.as_str() {
        "aes_128_gcm" => aes_128_gcm_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_192_gcm" => aes_192_gcm_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_256_gcm" => aes_256_gcm_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_gcm" => match key_bytes.len() {
            16 => aes_128_gcm_op(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            24 => aes_192_gcm_op(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            32 => aes_256_gcm_op(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "chacha20_poly1305" => chacha20_poly1305_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_128_ccm" => ccm_op::<aes::Aes128>(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_192_ccm" => ccm_op::<aes::Aes192>(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_256_ccm" => ccm_op::<aes::Aes256>(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "aes_ccm" => match key_bytes.len() {
            16 => ccm_op::<aes::Aes128>(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            24 => ccm_op::<aes::Aes192>(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            32 => ccm_op::<aes::Aes256>(
                &key_bytes,
                &iv_bytes,
                &data_bytes,
                &aad_bytes,
                tag_or_len,
                encrypt,
            ),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "sm4_gcm" => sm4_gcm_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        "sm4_ccm" => sm4_ccm_op(
            &key_bytes,
            &iv_bytes,
            &data_bytes,
            &aad_bytes,
            tag_or_len,
            encrypt,
        ),
        _ => {
            let error = aead_nif_error("badarg", 215, "Unknown cipher or invalid key size");
            Err(if let Some(args) = stack_args {
                error.with_synthetic_top_frame(
                    crypto_atom("crypto"),
                    crypto_atom("crypto_one_time_aead"),
                    proper_list(args),
                )
            } else {
                error
            })
        }
    }
}

// ---------------------------------------------------------------------------
// AEAD decrypt failure result
// ---------------------------------------------------------------------------

/// The atom `error`, returned (as a *value*, not an exception) when an AEAD
/// decrypt fails its authentication-tag check.
///
/// OTP 29.0.5 contract (`lib/crypto/src/crypto.erl:1817`): the spec for
/// `crypto_one_time_aead/7` is `DecryptResult :: OutPlainText | error`. A tag
/// mismatch returns the bare atom `error` -- it does NOT raise. Verified live
/// against OTP 29.0.5: `crypto_one_time_aead(aes_128_gcm, ..., BadTag, false)`
/// evaluates to `error` for GCM and ChaCha20-Poly1305 alike, for both a
/// right-length-but-wrong tag and a short tag. Pure-BEAM code matches on this
/// value (`case crypto_one_time_aead(...) of error -> ...`), so raising an
/// exception here would be a BEAM-compat divergence.
fn aead_decrypt_error_term() -> Term {
    use std::sync::OnceLock;
    static ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"error").expect("ascii atom"));
    Term::atom(a.clone())
}

// ---------------------------------------------------------------------------
// GCM operations
//
// OTP delegates to OpenSSL which supports arbitrary IV lengths for GCM via
// EVP_CTRL_GCM_SET_IVLEN + GHASH-based J0 derivation (NIST SP 800-38D S 7.1).
// The `aes-gcm` crate's AeadInPlace trait is structurally fixed at U12 nonces
// and cannot serve the non-96-bit-IV path without internal structs. DREAM's
// GCM construction uses the `ghash` crate's UniversalHash plus a caller-
// supplied 128-bit block cipher. The same mode code therefore serves AES and
// SM4 without treating either primitive as the construction itself.
//
// ## NIST SP 800-38D algorithm summary
//
// H = E_K(0^128)                          (hash subkey, one block encrypt of 0)
//
// J0 derivation (pre-counter block):
//   if len(IV) == 96 bits:  J0 = IV || 0^31 || 1    (32-bit counter = 1 BE)
//   else:  J0 = GHASH_H(IV || 0^s || [0]_64 || [len(IV)_bits]_64)
//          where s bits pad IV up to the next 128-bit block boundary.
//
// Encrypt:
//   CT   = GCTR_K(inc32(J0), PT)   (counter at J0 with low 32 bits +1)
//   S    = GHASH_H(A || 0^u || CT || 0^v || [len(A)]_64 || [len(CT)]_64)
//   Tag  = MSB_t(GCTR_K(J0, S))    (encrypt S block with counter J0)
//
// Decrypt:
//   S    = GHASH_H(A || 0^u || CT || 0^v || [len(A)]_64 || [len(CT)]_64)
//   T'   = MSB_t(GCTR_K(J0, S))
//   if T' == Tag: PT = GCTR_K(inc32(J0), CT)  else: return error atom
//
// The 12-byte fast path follows the same code; J0 derivation just takes the
// simple branch.  No separate code path -- correctness is uniform.
// ---------------------------------------------------------------------------

/// Increment the low 32 bits of a 16-byte GCM counter block (big-endian).
/// NIST SP 800-38D inc32 function.
fn gcm_inc32(block: &mut [u8; 16]) {
    let counter = u32::from_be_bytes([block[12], block[13], block[14], block[15]]);
    let bytes = counter.wrapping_add(1).to_be_bytes();
    block[12..16].copy_from_slice(&bytes);
}

/// GCM encrypt/decrypt over a configured 128-bit block cipher.
///
/// `block_encrypt` encrypts one 16-byte block with the key baked in. This keeps
/// the GCM construction independent from the AES and SM4 primitives that use
/// it.
fn gcm_op_raw<F>(
    block_encrypt: F,
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception>
where
    F: Fn(&[u8; 16]) -> [u8; 16],
{
    use aes::cipher::generic_array::GenericArray;
    use ghash::GHash;
    use ghash::universal_hash::{KeyInit, UniversalHash};

    let badarg = || Exception::error(Term::atom(atom_badarg().clone()));

    // OTP's AEAD controller rejects an empty IV before setting key material.
    if iv.is_empty() {
        return Err(aead_nif_error("badarg", 276, "Bad IV length"));
    }

    // Step 1: H = E_K(0^128).
    let h_bytes: [u8; 16] = block_encrypt(&[0u8; 16]);
    let h_key = ghash::Key::from_slice(&h_bytes);

    // Step 2: Derive J0 (pre-counter block).
    let j0: [u8; 16] = if iv.len() == 12 {
        // 96-bit IV fast path: J0 = IV || 0^31 || 1.
        let mut j = [0u8; 16];
        j[..12].copy_from_slice(iv);
        j[15] = 1;
        j
    } else {
        // General case: J0 = GHASH_H(IV || 0^s || [0]_64 || [len_bits(IV)]_64).
        // `update_padded` handles zero-padding of IV to a 128-bit boundary.
        // The final 16-byte block carries len(0) in the high 8 bytes (= 0) and
        // len(IV)*8 in the low 8 bytes, both as big-endian 64-bit integers.
        let iv_bit_len: u64 = (iv.len() as u64) * 8;
        let mut hasher = GHash::new(h_key);
        hasher.update_padded(iv);
        let mut len_block = [0u8; 16];
        len_block[8..16].copy_from_slice(&iv_bit_len.to_be_bytes());
        hasher.update(std::slice::from_ref(GenericArray::from_slice(&len_block)));
        let tag = hasher.finalize();
        let mut j = [0u8; 16];
        j.copy_from_slice(tag.as_slice());
        j
    };

    // GCTR_K(start, input): AES counter-mode encryption from a given start
    // counter block, incrementing the low 32 bits per block.
    let gctr = |mut ctr: [u8; 16], input: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for chunk in input.chunks(16) {
            let ks = block_encrypt(&ctr);
            for (d, k) in chunk.iter().zip(ks.iter()) {
                out.push(d ^ k);
            }
            gcm_inc32(&mut ctr);
        }
        out
    };

    // inc32(J0): first keystream counter for plaintext/ciphertext.
    let mut ctr1 = j0;
    gcm_inc32(&mut ctr1);

    // Compute GHASH_H(A || 0^u || C || 0^v || [len(A)*8]_64 || [len(C)*8]_64).
    // `update_padded` zero-pads each input to the next 128-bit boundary.
    let ghash_auth = |ct_bytes: &[u8]| -> [u8; 16] {
        let aad_bit_len: u64 = (aad.len() as u64) * 8;
        let ct_bit_len: u64 = (ct_bytes.len() as u64) * 8;
        let mut hasher = GHash::new(h_key);
        hasher.update_padded(aad);
        hasher.update_padded(ct_bytes);
        let mut len_block = [0u8; 16];
        len_block[..8].copy_from_slice(&aad_bit_len.to_be_bytes());
        len_block[8..16].copy_from_slice(&ct_bit_len.to_be_bytes());
        hasher.update(std::slice::from_ref(GenericArray::from_slice(&len_block)));
        let s_tag = hasher.finalize();
        let mut s = [0u8; 16];
        s.copy_from_slice(s_tag.as_slice());
        s
    };

    // Tag = MSB_t(GCTR_K(J0, S)): encrypt one block at counter J0 (not inc32).
    let compute_tag = |s: &[u8; 16], tag_len: usize| -> Vec<u8> {
        let ks = block_encrypt(&j0);
        let full: Vec<u8> = s.iter().zip(ks.iter()).map(|(a, b)| a ^ b).collect();
        full[..tag_len.min(16)].to_vec()
    };

    if encrypt {
        let tag_len = match tag_or_len.view() {
            ReprView::Int(n) if (1..=16).contains(&n) => n as usize,
            ReprView::Int(_) => return Err(aead_nif_error("error", 327, "Can't get Tag")),
            _ => return Err(badarg()),
        };
        let ct = gctr(ctr1, data);
        let s = ghash_auth(&ct);
        let tag = compute_tag(&s, tag_len);
        Ok(Term::tuple(vec![Term::binary(ct), Term::binary(tag)]))
    } else {
        let tag_bytes = match tag_or_len.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => return Err(badarg()),
        };
        if tag_bytes.is_empty() {
            return Ok(aead_decrypt_error_term());
        }
        let s = ghash_auth(data);
        let t_prime = compute_tag(&s, tag_bytes.len());

        // Constant-time comparison (tags > 16 bytes are treated as mismatch).
        let len_ok = tag_bytes.len() <= 16;
        let mismatch: u8 = tag_bytes
            .iter()
            .zip(t_prime.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if !len_ok || mismatch != 0 {
            // OTP returns atom `error` as a value on tag mismatch, not an exception.
            Ok(aead_decrypt_error_term())
        } else {
            Ok(Term::binary(gctr(ctr1, data)))
        }
    }
}

/// The common AES-GCM shape that `ring::aead` serves at OTP-class speed:
/// AES-128/256-GCM with a full 16-byte tag. `ring` exposes `AES_128_GCM` /
/// `AES_256_GCM` (BoringSSL asm), keyed off the key length so the generic
/// `aes_gcm` alias routes too. Returns `None` for `aes_192_gcm` (no `ring`
/// AES-192-GCM) and for a wrong key length (which the RustCrypto per-cipher op
/// then rejects with `badarg`, preserving the error order).
fn ring_gcm_alg(name: &str, key_len: usize) -> Option<&'static ring::aead::Algorithm> {
    match (name, key_len) {
        ("aes_128_gcm", 16) | ("aes_gcm", 16) => Some(&ring::aead::AES_128_GCM),
        ("aes_256_gcm", 32) | ("aes_gcm", 32) => Some(&ring::aead::AES_256_GCM),
        _ => None,
    }
}

/// Whether the IV and tag land inside `ring::aead` GCM's fixed shape: a 12-byte
/// (96-bit) nonce and a full 16-byte tag. Non-96-bit IVs (manual GHASH J0
/// derivation) and truncated tags stay on the RustCrypto `gcm_op_raw` path.
fn ring_gcm_eligible(iv: &[u8], tag_or_len: &Term, encrypt: bool) -> bool {
    if iv.len() != 12 {
        return false;
    }
    if encrypt {
        matches!(tag_or_len.view(), ReprView::Int(16))
    } else {
        matches!(tag_or_len.view(), ReprView::Binary(t) if t.len() == 16)
    }
}

/// Run the AES-GCM operation through `ring::aead`. The caller has already
/// confirmed the shape via [`ring_gcm_alg`] + [`ring_gcm_eligible`], so this
/// consumes the already-flattened `data` buffer as the in-place work buffer --
/// no re-copy of the payload.
///
/// The reroute is behaviourally invisible: AES-GCM is deterministic, so `ring`
/// produces byte-identical ciphertext / tag / recovered plaintext to the
/// RustCrypto path and to OTP, and its constant-time tag check makes the same
/// accept/reject decision (a tag mismatch returns the atom `error` as a value,
/// not an exception). `key` is `alg`'s length by construction, so the
/// `UnboundKey` / `Nonce` builds are defensive arms.
fn ring_gcm_run(
    alg: &'static ring::aead::Algorithm,
    key: &[u8],
    iv: &[u8],
    mut data: Vec<u8>,
    aad: &[u8],
    tag_or_len: &Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    let badarg = || Exception::error(Term::atom(atom_badarg().clone()));

    let unbound = ring::aead::UnboundKey::new(alg, key).map_err(|_| badarg())?;
    let sealing = ring::aead::LessSafeKey::new(unbound);
    let nonce = ring::aead::Nonce::try_assume_unique_for_key(iv).map_err(|_| badarg())?;
    let ring_aad = ring::aead::Aad::from(aad);

    if encrypt {
        // Seal in place on the flattened payload; `ring` appends the 16-byte
        // tag. Split it back out for the `{CipherText, Tag}` return shape.
        sealing
            .seal_in_place_append_tag(nonce, ring_aad, &mut data)
            .map_err(|_| badarg())?;
        let ct_len = data.len() - 16;
        let tag = data[ct_len..].to_vec();
        data.truncate(ct_len);
        Ok(Term::tuple(vec![Term::binary(data), Term::binary(tag)]))
    } else {
        // `open_in_place` needs ciphertext||tag contiguous; append the tag onto
        // the flattened ciphertext, then decrypt in place.
        let ReprView::Binary(tag) = tag_or_len.view() else {
            return Err(badarg()); // unreachable: eligibility checked the 16-byte binary
        };
        let ct_len = data.len();
        data.extend_from_slice(tag);
        match sealing.open_in_place(nonce, ring_aad, &mut data) {
            Ok(_) => {
                // The plaintext occupies the leading `ct_len` bytes in place.
                data.truncate(ct_len);
                Ok(Term::binary(data))
            }
            // Tag mismatch: OTP returns the atom `error` as a value, not an exception.
            Err(_) => Ok(aead_decrypt_error_term()),
        }
    }
}

fn aes_128_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
    let key16: [u8; 16] = key
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let cipher = aes::Aes128::new_from_slice(&key16)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let aes_enc = move |block: &[u8; 16]| -> [u8; 16] {
        let mut ga = GenericArray::clone_from_slice(block);
        cipher.encrypt_block(&mut ga);
        let mut out = [0u8; 16];
        out.copy_from_slice(ga.as_slice());
        out
    };
    gcm_op_raw(aes_enc, iv, data, aad, tag_or_len, encrypt)
}

fn aes_192_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
    let key24: [u8; 24] = key
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let cipher = aes::Aes192::new_from_slice(&key24)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let aes_enc = move |block: &[u8; 16]| -> [u8; 16] {
        let mut ga = GenericArray::clone_from_slice(block);
        cipher.encrypt_block(&mut ga);
        let mut out = [0u8; 16];
        out.copy_from_slice(ga.as_slice());
        out
    };
    gcm_op_raw(aes_enc, iv, data, aad, tag_or_len, encrypt)
}

fn aes_256_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
    let key32: [u8; 32] = key
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let cipher = aes::Aes256::new_from_slice(&key32)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let aes_enc = move |block: &[u8; 16]| -> [u8; 16] {
        let mut ga = GenericArray::clone_from_slice(block);
        cipher.encrypt_block(&mut ga);
        let mut out = [0u8; 16];
        out.copy_from_slice(ga.as_slice());
        out
    };
    gcm_op_raw(aes_enc, iv, data, aad, tag_or_len, encrypt)
}

fn sm4_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use sm4::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

    if key.len() != 16 {
        return Err(aead_nif_error(
            "badarg",
            215,
            "Unknown cipher or invalid key size",
        ));
    }
    let cipher = sm4::Sm4::new_from_slice(key)
        .map_err(|_| aead_nif_error("badarg", 215, "Unknown cipher or invalid key size"))?;
    let block_encrypt = move |block: &[u8; 16]| -> [u8; 16] {
        let mut block = GenericArray::clone_from_slice(block);
        cipher.encrypt_block(&mut block);
        let mut out = [0u8; 16];
        out.copy_from_slice(block.as_slice());
        out
    };
    gcm_op_raw(block_encrypt, iv, data, aad, tag_or_len, encrypt)
}

// ---------------------------------------------------------------------------
// ChaCha20-Poly1305
// ---------------------------------------------------------------------------

fn chacha20_poly1305_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};

    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    // ChaCha20-Poly1305 uses a 12-byte nonce.
    if iv.len() != 12 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let nonce = Nonce::from_slice(iv);

    if encrypt {
        let _tag_len = match tag_or_len.view() {
            ReprView::Int(n) if n > 0 => n as usize,
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // The crate appends the 16-byte tag to the ciphertext.
        let ct_with_tag = cipher
            .encrypt(nonce, Payload { msg: data, aad })
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        let ct_len = ct_with_tag.len().saturating_sub(16);
        let ct = ct_with_tag[..ct_len].to_vec();
        let tag = ct_with_tag[ct_len..].to_vec();
        Ok(Term::tuple(vec![Term::binary(ct), Term::binary(tag)]))
    } else {
        let tag_bytes = match tag_or_len.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // Reconstruct ct+tag.
        let mut ct_with_tag = data.to_vec();
        ct_with_tag.extend_from_slice(&tag_bytes);
        match cipher.decrypt(
            nonce,
            Payload {
                msg: &ct_with_tag,
                aad,
            },
        ) {
            Ok(pt) => Ok(Term::binary(pt)),
            // Tag mismatch: OTP returns the atom `error` as a value.
            Err(_) => Ok(aead_decrypt_error_term()),
        }
    }
}

// ---------------------------------------------------------------------------
// CCM (Counter with CBC-MAC, NIST SP 800-38C)
// ---------------------------------------------------------------------------

/// CCM encrypt/decrypt over a 128-bit block cipher.
///
/// OTP uses OpenSSL's AES and SM4 CCM providers. A 12-byte nonce means L=3 and
/// permits messages below 2^24 bytes; in general, the nonce length determines
/// the maximum message length. Tags use the CCM-defined even lengths from 4
/// through 16 bytes.
///
/// Construction (NIST SP 800-38C):
/// 1. CBC-MAC over the formatted input (Flags || Nonce || len, AAD block, data blocks).
/// 2. Block-cipher CTR encryption starting at counter A_0.
/// 3. Tag = first `tag_len` bytes of CTR-encrypt(CBC-MAC) with A_0.
/// 4. Ciphertext = CTR-encrypt(plaintext) starting at A_1.
fn ccm_op<C>(
    key: &[u8],
    nonce: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception>
where
    C: aes::cipher::BlockEncrypt + aes::cipher::KeyInit + Clone,
{
    use aes::cipher::generic_array::GenericArray;

    let badarg = || Exception::error(Term::atom(atom_badarg().clone()));

    // OTP supports nonce lengths 7..=13 (L in 2..=8).
    let n_len = nonce.len();
    if !(7..=13).contains(&n_len) {
        return Err(aead_nif_error("badarg", 276, "Bad IV length"));
    }
    let l: usize = 15 - n_len; // length field size in bytes

    let (tag_len, tag_input) = if encrypt {
        let tl = match tag_or_len.view() {
            ReprView::Int(n) if n >= 0 => n as usize,
            _ => return Err(badarg()),
        };
        (tl, None)
    } else {
        let tb = match tag_or_len.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => return Err(badarg()),
        };
        let tl = tb.len();
        (tl, Some(tb))
    };

    // Validate tag_len: CCM requires even values 4, 6, 8, 10, 12, 14, 16.
    if !(4..=16).contains(&tag_len) || tag_len % 2 != 0 {
        return Err(aead_nif_error("badarg", 281, "Can't set tag"));
    }

    let msg_len = data.len();
    let max_msg_len = if l >= size_of::<usize>() {
        usize::MAX
    } else {
        (1usize << (l * 8)) - 1
    };
    if msg_len > max_msg_len {
        return Err(aead_nif_error("badarg", 310, "Can't set in-text"));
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
    let cipher = C::new_from_slice(key).map_err(|_| badarg())?;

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
        Ok(Term::tuple(vec![
            Term::binary(ctr_out),
            Term::binary(computed_tag),
        ]))
    } else {
        // Constant-time tag comparison.
        let expected_tag = tag_input.unwrap();
        if expected_tag.len() != computed_tag.len() {
            return Ok(aead_decrypt_error_term());
        }
        let mismatch: u8 = expected_tag
            .iter()
            .zip(computed_tag.iter())
            .fold(0, |acc, (a, b)| acc | (a ^ b));
        if mismatch != 0 {
            Ok(aead_decrypt_error_term())
        } else {
            Ok(Term::binary(ctr_out))
        }
    }
}

fn sm4_ccm_op(
    key: &[u8],
    nonce: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    if key.len() != 16 {
        return Err(aead_nif_error(
            "badarg",
            215,
            "Unknown cipher or invalid key size",
        ));
    }
    ccm_op::<sm4::Sm4>(key, nonce, data, aad, tag_or_len, encrypt)
}

// ---------------------------------------------------------------------------
// CBC encrypt / decrypt (block-aligned, no padding)
// ---------------------------------------------------------------------------

pub(crate) fn cbc_encrypt(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
) -> Result<Vec<u8>, Exception> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => cbc_enc_with::<aes::Aes128>(key, iv, data, &mut out)?,
        24 => cbc_enc_with::<aes::Aes192>(key, iv, data, &mut out)?,
        32 => cbc_enc_with::<aes::Aes256>(key, iv, data, &mut out)?,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
    Ok(out)
}

fn cbc_enc_with<C: BlockEncrypt + KeyInit>(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), Exception> {
    use aes::cipher::generic_array::GenericArray;
    let cipher =
        C::new_from_slice(key).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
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
) -> Result<Vec<u8>, Exception> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => cbc_dec_with::<aes::Aes128>(key, iv, data, &mut out)?,
        24 => cbc_dec_with::<aes::Aes192>(key, iv, data, &mut out)?,
        32 => cbc_dec_with::<aes::Aes256>(key, iv, data, &mut out)?,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
    Ok(out)
}

/// DES-EDE3-CBC decrypt (24-byte 3-key, 8-byte IV, 8-byte block, no padding).
///
/// Backs the PBES2 `des-EDE3-CBC` PKCS#8 encryption scheme
/// (`pki.rs::pbes2_decrypt_from_params`): `openssl pkcs8 -v2 des-ede3-cbc` and
/// OTP 29's `pem_entry_decode` both drive it. Reuses the generic 8-byte CBC loop.
pub(crate) fn des_ede3_cbc_decrypt(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, Exception> {
    use des::cipher::KeyInit;
    if key.len() != 24 || iv.len() != 8 {
        return Err(legacy_badarg());
    }
    let cipher = des::TdesEde3::new_from_slice(key).map_err(|_| legacy_badarg())?;
    let mut iv_vec = iv.to_vec();
    Ok(blk_cbc(&cipher, 8, &mut iv_vec, data, false))
}

/// Single-DES-CBC decrypt (8-byte key, 8-byte IV, 8-byte block, no padding).
///
/// Backs the PBES1 `DES-CBC` PKCS#8 encryption scheme
/// (`pki.rs::pbes1_decrypt`): `openssl pkcs8 -v1 PBE-SHA1-DES` / `PBE-MD5-DES`
/// and OTP 29's `pubkey_pbe:decode/4` (the `"DES-CBC"` arm) drive it.
pub(crate) fn des_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    use des::cipher::KeyInit;
    if key.len() != 8 || iv.len() != 8 {
        return Err(legacy_badarg());
    }
    let cipher = des::Des::new_from_slice(key).map_err(|_| legacy_badarg())?;
    let mut iv_vec = iv.to_vec();
    Ok(blk_cbc(&cipher, 8, &mut iv_vec, data, false))
}

/// RC2-CBC decrypt (8-byte IV, 8-byte block, no padding). The effective key
/// bits are `key.len() * 8`, matching OTP's `EVP_CTRL_SET_RC2_KEY_BITS` default
/// (`lib/crypto/c_src/api_ng.c`); PBES1's 8-byte key yields the 64-bit RC2 used
/// by `PBE-SHA1-RC2-64` / `PBE-MD5-RC2-64`.
///
/// Backs the PBES1 `RC2-CBC` PKCS#8 scheme (`pki.rs::pbes1_decrypt`), driven by
/// OTP 29's `pubkey_pbe:decode/4` (the `"RC2-CBC"` arm).
pub(crate) fn rc2_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    if key.is_empty() || key.len() > 128 || iv.len() != 8 {
        return Err(legacy_badarg());
    }
    let cipher = rc2::Rc2::new_with_eff_key_len(key, key.len() * 8);
    let mut iv_vec = iv.to_vec();
    Ok(blk_cbc(&cipher, 8, &mut iv_vec, data, false))
}

fn cbc_dec_with<C: BlockDecrypt + KeyInit>(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), Exception> {
    use aes::cipher::generic_array::GenericArray;
    let cipher =
        C::new_from_slice(key).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
        let next_iv: [u8; 16] = block_in.try_into().expect("16-byte chunk");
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

fn ecb_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => ecb_enc_with::<aes::Aes128>(key, data, &mut out)?,
        24 => ecb_enc_with::<aes::Aes192>(key, data, &mut out)?,
        32 => ecb_enc_with::<aes::Aes256>(key, data, &mut out)?,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
    Ok(out)
}

fn ecb_enc_with<C: BlockEncrypt + KeyInit>(
    key: &[u8],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), Exception> {
    use aes::cipher::generic_array::GenericArray;
    let cipher =
        C::new_from_slice(key).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.encrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}

fn ecb_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    let mut out = vec![0u8; data.len() / 16 * 16];
    match key.len() {
        16 => ecb_dec_with::<aes::Aes128>(key, data, &mut out)?,
        24 => ecb_dec_with::<aes::Aes192>(key, data, &mut out)?,
        32 => ecb_dec_with::<aes::Aes256>(key, data, &mut out)?,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
    Ok(out)
}

fn ecb_dec_with<C: BlockDecrypt + KeyInit>(
    key: &[u8],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), Exception> {
    use aes::cipher::generic_array::GenericArray;
    let cipher =
        C::new_from_slice(key).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.decrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}
