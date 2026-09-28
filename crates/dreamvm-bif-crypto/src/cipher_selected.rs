//! Cipher algorithm core for selected private `crypto.beam` NIF leaves.
//!
//! State here owns only bytes and cipher schedules. The lexical BIF adapter
//! projects arguments, installs results, and holds resources.

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use ctr::Ctr128BE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CipherFailure {
    Badarg,
    Notsup,
    Api {
        kind: &'static str,
        line: i64,
        message: &'static str,
    },
}

fn crypto_api_error(kind: &'static str, line: i64, message: &'static str) -> CipherFailure {
    CipherFailure::Api {
        kind,
        line,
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        // Hand-rolled 8-byte CBC over the cipher-0.4 `des::TdesEde3` block
        // cipher, mirroring the AES-CBC loop below (the `cbc` mode crate is on
        // cipher 0.5, incompatible with the 0.4 ecosystem aes/ctr/des use).
        use des::cipher::generic_array::GenericArray;
        use des::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
        // Whole blocks only; a trailing partial block is dropped (OTP no-padding
        // EVP: a sub-block input yields the block-aligned prefix, `<<>>` when
        // shorter than a block). Probed live against OTP 29.0.5.
        let badarg = || CipherFailure::Badarg;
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            let mut enc = self.sr;
            aes_ecb_encrypt_block(&self.key, &mut enc).map_err(|_| CipherFailure::Badarg)?;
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                self.ks = self.reg;
                aes_ecb_encrypt_block(&self.key, &mut self.ks)
                    .map_err(|_| CipherFailure::Badarg)?;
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
        let mut out = Vec::with_capacity(data.len());
        for &inb in data {
            if self.num == 0 {
                aes_ecb_encrypt_block(&self.key, &mut self.reg)
                    .map_err(|_| CipherFailure::Badarg)?;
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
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
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, CipherFailure> {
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

fn resolve_cipher(name: &str, key_len: usize) -> Result<CipherKind, CipherFailure> {
    match name {
        "aes_128_cbc" => Ok(CipherKind::Aes128Cbc),
        "aes_192_cbc" => Ok(CipherKind::Aes192Cbc),
        "aes_256_cbc" => Ok(CipherKind::Aes256Cbc),
        "aes_cbc" => match key_len {
            16 => Ok(CipherKind::Aes128Cbc),
            24 => Ok(CipherKind::Aes192Cbc),
            32 => Ok(CipherKind::Aes256Cbc),
            _ => Err(CipherFailure::Badarg),
        },
        "aes_128_ctr" => Ok(CipherKind::Aes128Ctr),
        "aes_192_ctr" => Ok(CipherKind::Aes192Ctr),
        "aes_256_ctr" => Ok(CipherKind::Aes256Ctr),
        "aes_ctr" => match key_len {
            16 => Ok(CipherKind::Aes128Ctr),
            24 => Ok(CipherKind::Aes192Ctr),
            32 => Ok(CipherKind::Aes256Ctr),
            _ => Err(CipherFailure::Badarg),
        },
        "aes_128_ecb" => Ok(CipherKind::Aes128Ecb),
        "aes_192_ecb" => Ok(CipherKind::Aes192Ecb),
        "aes_256_ecb" => Ok(CipherKind::Aes256Ecb),
        "aes_ecb" => match key_len {
            16 => Ok(CipherKind::Aes128Ecb),
            24 => Ok(CipherKind::Aes192Ecb),
            32 => Ok(CipherKind::Aes256Ecb),
            _ => Err(CipherFailure::Badarg),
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
            _ => Err(CipherFailure::Badarg),
        },
        // CFB128: 16-byte segment (full-block) cipher feedback.
        "aes_128_cfb128" => Ok(CipherKind::Aes128Cfb128),
        "aes_192_cfb128" => Ok(CipherKind::Aes192Cfb128),
        "aes_256_cfb128" => Ok(CipherKind::Aes256Cfb128),
        "aes_cfb128" => match key_len {
            16 => Ok(CipherKind::Aes128Cfb128),
            24 => Ok(CipherKind::Aes192Cfb128),
            32 => Ok(CipherKind::Aes256Cfb128),
            _ => Err(CipherFailure::Badarg),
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
            _ => Err(CipherFailure::Badarg),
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
        _ => Err(CipherFailure::Notsup),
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
        // 3-key Triple-DES CBC: 24-byte key, 8-byte IV, 8-byte block. OTP
        // rejects any other key/IV length with badarg.
        CipherKind::DesEde3Cbc => {
            if key.len() != 24 || iv.len() != 8 {
                return Err(CipherFailure::Badarg);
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
                return Err(CipherFailure::Badarg);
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
                return Err(CipherFailure::Badarg);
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
                return Err(CipherFailure::Badarg);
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
                return Err(CipherFailure::Badarg);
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
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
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
    for (block_in, block_out) in data.chunks_exact(16).zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.decrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}
