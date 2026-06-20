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
//! No-padding path only (data must be block-aligned for CBC). Padding-bearing
//! `{padding, _}` modes (`pkcs_padding`, `zero`, `random`) are rejected with
//! `error:notsup` rather than silently ignored -- silently dropping the option
//! would emit ciphertext OTP cannot round-trip. Only `{padding, none}` /
//! `{padding, undefined}` are accepted. Documented in the scope doc.

use std::any::Any;
use std::sync::{Arc, Mutex};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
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
        if !data.len().is_multiple_of(16) {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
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
        if !data.len().is_multiple_of(8) {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
        let badarg = || Exception::error(Term::atom(atom_badarg().clone()));
        let cipher = des::TdesEde3::new_from_slice(&self.key).map_err(|_| badarg())?;
        let mut out = vec![0u8; data.len()];
        if self.encrypt {
            for (block_in, block_out) in data.chunks(8).zip(out.chunks_mut(8)) {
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
            for (block_in, block_out) in data.chunks(8).zip(out.chunks_mut(8)) {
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
        if !data.len().is_multiple_of(16) {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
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
}

impl CipherStateInner {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        match self {
            Self::Cbc(s) => s.update(data),
            Self::Des3Cbc(s) => s.update(data),
            Self::Ctr(s) => Ok(s.update(data)),
            Self::Ecb(s) => s.update(data),
            Self::ChaCha20(s) => Ok(s.update(data)),
        }
    }
}

// ---------------------------------------------------------------------------
// CipherStateResource
// ---------------------------------------------------------------------------

/// Streaming cipher state stored as an opaque `Repr::Resource` term.
///
/// Mutated in-place by `crypto_update/2` (OTP semantics).
pub(crate) struct CipherStateResource {
    state: Mutex<Option<CipherStateInner>>,
}

impl CipherStateResource {
    fn new(inner: CipherStateInner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(inner)),
        })
    }

    fn update(&self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        // The state is consumed only by `force_close` (resource cleanup); normal
        // CBC/CTR finalization leaves it intact, matching OTP. A stale handle
        // raises `badarg`, never a VM crash.
        guard
            .as_mut()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?
            .update(data)
    }

    /// Finalize the cipher state.
    ///
    /// Only non-AEAD (CBC/CTR) ciphers reach the streaming API. Finalization
    /// returns `<<>>` (no-padding path) and leaves the state usable, matching
    /// OTP -- a later `crypto_update/2` or `crypto_final/1` continues to work
    /// (OTP source: `lib/crypto/c_src/api_ng.c`; a non-AEAD `crypto_final` does
    /// not free the state). A stale handle (after `force_close`) raises `badarg`.
    fn finalize_term(&self) -> Result<Term, Exception> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(_) => Ok(Term::binary(Vec::new())),
            None => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<CipherStateResource>())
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

fn parse_encrypt_flag(flag: &Term) -> Result<bool, Exception> {
    match flag.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        ReprView::Nil => Ok(true),
        ReprView::Cons(_, _) => {
            let mut encrypt = true;
            let mut cursor = flag;
            loop {
                match cursor.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        if let ReprView::Tuple(pair) = head.view()
                            && pair.len() == 2
                            && let (ReprView::Atom(k), ReprView::Atom(v)) =
                                (pair[0].view(), pair[1].view())
                        {
                            match k.atom().as_str() {
                                "encrypt" => encrypt = v.atom().as_str() == "true",
                                // Only the no-padding path is wired. OTP's
                                // padding-bearing modes (`pkcs_padding`, `zero`,
                                // `random`) buffer partial blocks and emit/strip a
                                // padded final block -- silently ignoring them would
                                // produce ciphertext OTP cannot round-trip. Fail
                                // loud with `notsup` instead (resilience doctrine:
                                // a flagged deviation beats a silent wrong answer).
                                // OTP padding semantics:
                                // lib/crypto/src/crypto.erl:1522-1540,
                                // lib/crypto/c_src/api_ng.c.
                                "padding" => match v.atom().as_str() {
                                    "none" | "undefined" => {}
                                    _ => {
                                        return Err(Exception::error(Term::atom(
                                            atom_notsup().clone(),
                                        )));
                                    }
                                },
                                _ => {}
                            }
                        }
                        cursor = tail;
                    }
                    _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                }
            }
            Ok(encrypt)
        }
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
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
    /// AEAD ciphers (GCM / ChaCha20-Poly1305). Recognised only so the streaming
    /// (`crypto_init`) and one-shot (`crypto_one_time`) paths can reject them
    /// with `badarg`, matching OTP's `AEAD_CIPHER` guard. AEAD operations run
    /// through the dedicated `crypto_one_time_aead/{6,7}` BIFs.
    Aead,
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
        // 3-key Triple-DES CBC. The `des3_cbc` alias is OTP's `alias/2`
        // shorthand (`lib/crypto/src/crypto.erl`); both resolve to the same
        // 24-byte-key 3DES-CBC primitive `beam_lib` uses.
        "des_ede3_cbc" | "des3_cbc" => Ok(CipherKind::DesEde3Cbc),
        "aes_128_gcm" | "aes_192_gcm" | "aes_256_gcm" | "aes_gcm" | "chacha20_poly1305" => {
            Ok(CipherKind::Aead)
        }
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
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
        // AEAD ciphers never reach the streaming state machine: `crypto_init`
        // and `crypto_one_time` reject them with `badarg` (OTP's `AEAD_CIPHER`
        // guard) before calling here, and AEAD operations run through
        // `crypto_one_time_aead/{6,7}`. Defensive arm keeps the match total.
        CipherKind::Aead => Err(Exception::error(Term::atom(atom_badarg().clone()))),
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
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_init", arity = 3, cost = 10)]
pub fn bif_crypto_init_3(cipher: Term, key: Term, flag_or_opts: Term) -> Result<Term, Exception> {
    let iv = Term::binary(Vec::new());
    crypto_init_impl(cipher, key, iv, flag_or_opts)
}

// ---------------------------------------------------------------------------
// BIF: crypto_init/4
// ---------------------------------------------------------------------------

/// `crypto:crypto_init(Cipher, Key, IV, FlagOrOptions) -> State`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_init/4`
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_init", arity = 4, cost = 10)]
pub fn bif_crypto_init_4(
    cipher: Term,
    key: Term,
    iv: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    crypto_init_impl(cipher, key, iv, flag_or_opts)
}

fn crypto_init_impl(
    cipher: Term,
    key: Term,
    iv: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let key_bytes = flatten_iodata(&key)?;
    let iv_bytes = flatten_iodata(&iv)?;
    let encrypt = parse_encrypt_flag(&flag_or_opts)?;

    let kind = resolve_cipher(&name, key_bytes.len())?;
    // OTP rejects AEAD ciphers in the streaming init path: `ng_crypto_init_nif`
    // raises `badarg` via the `AEAD_CIPHER` guard
    // (lib/crypto/c_src/api_ng.c:240-251). Accepting AEAD here would NOT be an
    // additive extension -- it changes the observable result of a pure-BEAM
    // `crypto_init(aes_128_gcm, ...)` call from `badarg` to success, which
    // violates BEAM-compat. AEAD is reached only through the dedicated
    // `crypto_one_time_aead/{6,7}` MFAs (which OTP also uses).
    if matches!(kind, CipherKind::Aead) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let inner = build_cipher_state(kind, &key_bytes, &iv_bytes, encrypt)?;
    let arc = CipherStateResource::new(inner);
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
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_update", arity = 2, cost = 15)]
pub fn bif_crypto_update_2(state: Term, data: Term) -> Result<Term, Exception> {
    let data_bytes = flatten_iodata(&data)?;
    let rr = match state.view() {
        ReprView::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let cs = downcast_cipher_resource(rr)?;
    let out = cs.update(&data_bytes)?;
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
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_final", arity = 1, cost = 8)]
pub fn bif_crypto_final_1(state: Term) -> Result<Term, Exception> {
    let rr = match state.view() {
        ReprView::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let cs = downcast_cipher_resource(rr)?;
    cs.finalize_term()
}

// ---------------------------------------------------------------------------
// BIF: crypto_one_time/4 and /5
// ---------------------------------------------------------------------------

/// `crypto:crypto_one_time(Cipher, Key, Data, FlagOrOptions) -> binary()`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time/4`
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time", arity = 4, cost = 20)]
pub fn bif_crypto_one_time_4(
    cipher: Term,
    key: Term,
    data: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    let iv = Term::binary(Vec::new());
    one_time_impl(cipher, key, iv, data, flag_or_opts)
}

/// `crypto:crypto_one_time(Cipher, Key, IV, Data, FlagOrOptions) -> binary()`
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time/5`
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_one_time", arity = 5, cost = 20)]
pub fn bif_crypto_one_time_5(
    cipher: Term,
    key: Term,
    iv: Term,
    data: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    one_time_impl(cipher, key, iv, data, flag_or_opts)
}

fn one_time_impl(
    cipher: Term,
    key: Term,
    iv: Term,
    data: Term,
    flag_or_opts: Term,
) -> Result<Term, Exception> {
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let key_bytes = flatten_iodata(&key)?;
    let iv_bytes = flatten_iodata(&iv)?;
    let data_bytes = flatten_iodata(&data)?;
    let encrypt = parse_encrypt_flag(&flag_or_opts)?;

    let kind = resolve_cipher(&name, key_bytes.len())?;
    // AEAD ciphers must use crypto_one_time_aead/{6,7} for one-shot use.
    if matches!(kind, CipherKind::Aead) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let mut inner = build_cipher_state(kind, &key_bytes, &iv_bytes, encrypt)?;
    let out = inner.update(&data_bytes)?;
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
    let default_tag_len = default_aead_tag_len(&cipher_name)?;
    let tag_or_len = Term::int(default_tag_len as i64);
    aead_impl(cipher, key_bytes, iv, in_text, aad, tag_or_len, encrypt)
}

/// `crypto:crypto_one_time_aead(Cipher, Key, IV, InText, AAD, TagOrLen, EncFlag) -> Result`
///
/// EncFlag=true: TagOrLen is tag length integer. Returns {CT, Tag}.
/// EncFlag=false: TagOrLen is tag binary. Returns PT, or the atom `error` on
/// tag mismatch (OTP: `DecryptResult :: OutPlainText | error`).
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_one_time_aead/7`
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
    aead_impl(cipher, key_bytes, iv, in_text, aad, tag_or_len, encrypt)
}

fn default_aead_tag_len(cipher: &str) -> Result<usize, Exception> {
    // OTP: lib/crypto/src/crypto.erl:aead_tag_len/1.
    match cipher {
        "aes_128_gcm" | "aes_192_gcm" | "aes_256_gcm" | "aes_gcm" | "chacha20_poly1305" => Ok(16),
        "aes_128_ccm" | "aes_192_ccm" | "aes_256_ccm" | "aes_ccm" => Ok(12),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

fn aead_impl(
    cipher: Term,
    key_bytes: Vec<u8>,
    iv: Term,
    in_text: Term,
    aad: Term,
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let iv_bytes = flatten_iodata(&iv)?;
    let data_bytes = flatten_iodata(&in_text)?;
    let aad_bytes = flatten_iodata(&aad)?;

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
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

// ---------------------------------------------------------------------------
// AEAD decrypt failure result
// ---------------------------------------------------------------------------

/// The atom `error`, returned (as a *value*, not an exception) when an AEAD
/// decrypt fails its authentication-tag check.
///
/// OTP 29.0.1 contract (`lib/crypto/src/crypto.erl:1817`): the spec for
/// `crypto_one_time_aead/7` is `DecryptResult :: OutPlainText | error`. A tag
/// mismatch returns the bare atom `error` -- it does NOT raise. Verified live
/// against OTP 29.0.1: `crypto_one_time_aead(aes_128_gcm, ..., BadTag, false)`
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
// AES-GCM operations
// ---------------------------------------------------------------------------

fn aes_128_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes_gcm::Aes128Gcm;
    let c = Aes128Gcm::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    gcm_op_with_cipher(&c, iv, data, aad, tag_or_len, encrypt)
}

fn aes_192_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes_gcm::AesGcm;
    type Aes192Gcm = AesGcm<aes::Aes192, aes_gcm::aead::consts::U12>;
    let c = Aes192Gcm::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    gcm_op_with_cipher(&c, iv, data, aad, tag_or_len, encrypt)
}

fn aes_256_gcm_op(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception> {
    use aes_gcm::Aes256Gcm;
    let c = Aes256Gcm::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    gcm_op_with_cipher(&c, iv, data, aad, tag_or_len, encrypt)
}

fn gcm_op_with_cipher<C>(
    cipher: &C,
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag_or_len: Term,
    encrypt: bool,
) -> Result<Term, Exception>
where
    C: aes_gcm::aead::AeadInPlace,
{
    if encrypt {
        let tag_len = match tag_or_len.view() {
            ReprView::Int(n) if n > 0 => n as usize,
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        let mut buf = data.to_vec();
        let full_tag = cipher
            .encrypt_in_place_detached(iv.into(), aad, &mut buf)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        // Truncate tag to requested length (OTP allows shorter tags).
        let tag = full_tag.as_slice()[..tag_len.min(full_tag.len())].to_vec();
        Ok(Term::tuple(vec![Term::binary(buf), Term::binary(tag)]))
    } else {
        let tag_bytes = match tag_or_len.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // Build a padded 16-byte tag array (AES-GCM tag is always 16 bytes).
        let mut tag_arr = vec![0u8; 16];
        let copy_len = tag_arr.len().min(tag_bytes.len());
        tag_arr[..copy_len].copy_from_slice(&tag_bytes[..copy_len]);

        let mut buf = data.to_vec();
        match cipher.decrypt_in_place_detached(iv.into(), aad, &mut buf, tag_arr.as_slice().into())
        {
            Ok(()) => Ok(Term::binary(buf)),
            // Tag mismatch: OTP returns the atom `error` as a value, not an
            // exception (DecryptResult :: OutPlainText | error).
            Err(_) => Ok(aead_decrypt_error_term()),
        }
    }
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
// CBC encrypt / decrypt (block-aligned, no padding)
// ---------------------------------------------------------------------------

pub(crate) fn cbc_encrypt(
    key: &[u8],
    iv: &mut [u8; 16],
    data: &[u8],
) -> Result<Vec<u8>, Exception> {
    debug_assert_eq!(data.len() % 16, 0);
    let mut out = vec![0u8; data.len()];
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
    for (block_in, block_out) in data.chunks(16).zip(out.chunks_mut(16)) {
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
    debug_assert_eq!(data.len() % 16, 0);
    let mut out = vec![0u8; data.len()];
    match key.len() {
        16 => cbc_dec_with::<aes::Aes128>(key, iv, data, &mut out)?,
        24 => cbc_dec_with::<aes::Aes192>(key, iv, data, &mut out)?,
        32 => cbc_dec_with::<aes::Aes256>(key, iv, data, &mut out)?,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
    Ok(out)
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
    for (block_in, block_out) in data.chunks(16).zip(out.chunks_mut(16)) {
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
    debug_assert_eq!(data.len() % 16, 0);
    let mut out = vec![0u8; data.len()];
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
    for (block_in, block_out) in data.chunks(16).zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.encrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}

fn ecb_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    debug_assert_eq!(data.len() % 16, 0);
    let mut out = vec![0u8; data.len()];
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
    for (block_in, block_out) in data.chunks(16).zip(out.chunks_mut(16)) {
        let mut ga: GenericArray<u8, <C as aes::cipher::BlockSizeUser>::BlockSize> =
            GenericArray::clone_from_slice(block_in);
        cipher.decrypt_block(&mut ga);
        block_out.copy_from_slice(ga.as_slice());
    }
    Ok(())
}
