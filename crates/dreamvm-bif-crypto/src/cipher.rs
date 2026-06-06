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
//! ## DREAM streaming AEAD extension
//!
//! OTP's `crypto_init/{3,4}` explicitly rejects AEAD ciphers (OTP source:
//! `lib/crypto/c_src/api_ng.c:get_init_args`, flag check `AEAD_CIPHER`).
//! DREAM provides streaming AEAD via `crypto_init/4` as an extension on top
//! of the same resource handle, matching the additive-extension policy.
//!
//! Semantics:
//! - `crypto_init(AeadCipher, Key, IV, EncFlag)` initialises an AEAD streaming
//!   state with an empty AAD (`<<>>`).  `EncFlag` is `true` (encrypt) or
//!   `false` (decrypt).
//! - `crypto_update(State, Data)` appends `Data` to an internal buffer and
//!   returns `<<>>` (no output until `crypto_final`).
//! - `crypto_final(State)` flushes:
//!   - Encrypt: returns `{CipherText, Tag}` (tuple matching `crypto_one_time_aead/7`).
//!   - Decrypt: strips the trailing `tag_len` bytes from the buffer as the tag,
//!     verifies, and returns `PlainText` (or raises `error:decrypt_error`).
//!
//! The default tag length is 16 bytes for all supported AEAD ciphers.
//!
//! OTP source: `lib/crypto/src/crypto.erl:crypto_init/3,4`, `crypto_update/2`,
//!             `crypto_final/1`, `crypto_one_time/4,5`,
//!             `crypto_one_time_aead/6,7`.
//!
//! ## Implemented ciphers
//!
//! | OTP atom            | Mode     |
//! |---------------------|----------|
//! | `aes_128_cbc`       | CBC      |
//! | `aes_192_cbc`       | CBC      |
//! | `aes_256_cbc`       | CBC      |
//! | `aes_128_ctr`       | CTR      |
//! | `aes_192_ctr`       | CTR      |
//! | `aes_256_ctr`       | CTR      |
//! | `aes_128_gcm`       | GCM AEAD |
//! | `aes_192_gcm`       | GCM AEAD |
//! | `aes_256_gcm`       | GCM AEAD |
//! | `chacha20_poly1305` | AEAD     |
//!
//! Generic aliases `aes_cbc`, `aes_ctr`, `aes_gcm` are resolved by key length,
//! matching OTP `alias/2` semantics.
//!
//! ## Streaming state mutation
//!
//! Unlike `HashStateResource` (copy-on-update), `CipherStateResource` is
//! mutated in-place by `crypto_update/2`, matching OTP's destructive NIF
//! resource update semantics.
//!
//! ## Padding
//!
//! No-padding path only (data must be block-aligned for CBC). PKCS7 padding
//! is deferred; documented in scope doc.

use std::any::Any;
use std::sync::{Arc, Mutex};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use ctr::Ctr128BE;
use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};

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

// ---------------------------------------------------------------------------
// AeadStreamState -- buffered streaming AEAD (DREAM extension)
// ---------------------------------------------------------------------------

/// Identifies which AEAD cipher is in use.
#[derive(Clone)]
enum AeadCipherKind {
    Aes128Gcm,
    Aes192Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
}

/// Streaming AEAD state.
///
/// AEAD ciphers cannot produce partial authenticated output; all input is
/// buffered in `payload` and the actual encrypt/decrypt happens in
/// `finalize()`.  `crypto_update` always returns `<<>>`.
///
/// Encrypt final: `{CipherText, Tag}`.
/// Decrypt final: verifies and returns `PlainText`, or raises
/// `error:decrypt_error` on auth failure.
///
/// Default tag length: 16 bytes (matches OTP `default_aead_tag_len/1`).
#[derive(Clone)]
struct AeadStreamState {
    kind: AeadCipherKind,
    key: Vec<u8>,
    iv: Vec<u8>,
    encrypt: bool,
    /// Buffer accumulating `crypto_update` chunks.
    payload: Vec<u8>,
    /// Default 16; no override path in `crypto_init/4` (no tag-len option).
    tag_len: usize,
}

impl AeadStreamState {
    fn new(kind: AeadCipherKind, key: Vec<u8>, iv: Vec<u8>, encrypt: bool) -> Self {
        Self {
            kind,
            key,
            iv,
            encrypt,
            payload: Vec::new(),
            tag_len: 16,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.payload.extend_from_slice(data);
    }

    fn finalize(self) -> Result<Term, Exception> {
        // Empty AAD -- no AAD in the crypto_init streaming path.
        let aad: &[u8] = &[];
        if self.encrypt {
            aead_stream_encrypt(
                &self.kind,
                &self.key,
                &self.iv,
                &self.payload,
                aad,
                self.tag_len,
            )
        } else {
            // Split buffered content into ciphertext and trailing tag.
            if self.payload.len() < self.tag_len {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let ct_len = self.payload.len() - self.tag_len;
            let ct = &self.payload[..ct_len];
            let tag_bytes = &self.payload[ct_len..];
            let tag_term = Term(Repr::Binary(tag_bytes.to_vec()));
            aead_stream_decrypt(&self.kind, &self.key, &self.iv, ct, aad, tag_term)
        }
    }
}

fn aead_stream_encrypt(
    kind: &AeadCipherKind,
    key: &[u8],
    iv: &[u8],
    plaintext: &[u8],
    aad: &[u8],
    tag_len: usize,
) -> Result<Term, Exception> {
    let tag_or_len = Term(Repr::Int(tag_len as i64));
    match kind {
        AeadCipherKind::Aes128Gcm => aes_128_gcm_op(key, iv, plaintext, aad, tag_or_len, true),
        AeadCipherKind::Aes192Gcm => aes_192_gcm_op(key, iv, plaintext, aad, tag_or_len, true),
        AeadCipherKind::Aes256Gcm => aes_256_gcm_op(key, iv, plaintext, aad, tag_or_len, true),
        AeadCipherKind::ChaCha20Poly1305 => {
            chacha20_poly1305_op(key, iv, plaintext, aad, tag_or_len, true)
        }
    }
}

fn aead_stream_decrypt(
    kind: &AeadCipherKind,
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
    tag: Term,
) -> Result<Term, Exception> {
    match kind {
        AeadCipherKind::Aes128Gcm => aes_128_gcm_op(key, iv, ciphertext, aad, tag, false),
        AeadCipherKind::Aes192Gcm => aes_192_gcm_op(key, iv, ciphertext, aad, tag, false),
        AeadCipherKind::Aes256Gcm => aes_256_gcm_op(key, iv, ciphertext, aad, tag, false),
        AeadCipherKind::ChaCha20Poly1305 => {
            chacha20_poly1305_op(key, iv, ciphertext, aad, tag, false)
        }
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum CipherStateInner {
    Cbc(CbcState),
    Ctr(CtrState),
    Aead(AeadStreamState),
}

impl CipherStateInner {
    fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, Exception> {
        match self {
            Self::Cbc(s) => s.update(data),
            Self::Ctr(s) => Ok(s.update(data)),
            Self::Aead(s) => {
                s.update(data);
                Ok(vec![])
            }
        }
    }

    /// Finalize the cipher state.
    ///
    /// For non-AEAD ciphers: returns an empty binary (no-padding path).
    /// For AEAD ciphers: returns `{CT, Tag}` on encrypt, or `PT` on decrypt.
    ///
    /// `is_aead` is set to `true` when the inner state is AEAD so the caller
    /// (`bif_crypto_final_1`) can wrap the result appropriately.
    fn finalize_term(self) -> Result<Term, Exception> {
        match self {
            Self::Cbc(_) | Self::Ctr(_) => Ok(Term(Repr::Binary(vec![]))),
            Self::Aead(s) => s.finalize(),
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
        guard
            .as_mut()
            .expect("crypto_update on finalized cipher state")
            .update(data)
    }

    /// Consume the inner state and finalize.
    ///
    /// For non-AEAD: returns `Term(Repr::Binary(vec![]))` (no-padding path).
    /// For AEAD encrypt: returns `Term(Repr::Tuple([CT, Tag]))`.
    /// For AEAD decrypt: returns `Term(Repr::Binary(plaintext))`.
    fn finalize_term(&self) -> Result<Term, Exception> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .take()
            .expect("crypto_final on already-finalized cipher state");
        inner.finalize_term()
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
    match &flag.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        Repr::Nil => Ok(true),
        Repr::Cons(_) => {
            let mut encrypt = true;
            let mut cursor = flag;
            loop {
                match &cursor.0 {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = cell.as_ref();
                        if let Repr::Tuple(pair) = &head.0
                            && pair.len() == 2
                            && let (Repr::Atom(k), Repr::Atom(v)) = (&pair[0].0, &pair[1].0)
                            && k.atom().as_str() == "encrypt"
                        {
                            encrypt = v.atom().as_str() == "true";
                            // `padding` option is accepted but ignored (no-padding path).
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
    match &flag.0 {
        Repr::Atom(a) => match a.atom().as_str() {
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
    /// AEAD ciphers -- only valid for streaming via DREAM extension.
    Aead(AeadCipherKind),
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
        "aes_128_gcm" => Ok(CipherKind::Aead(AeadCipherKind::Aes128Gcm)),
        "aes_192_gcm" => Ok(CipherKind::Aead(AeadCipherKind::Aes192Gcm)),
        "aes_256_gcm" => Ok(CipherKind::Aead(AeadCipherKind::Aes256Gcm)),
        "aes_gcm" => match key_len {
            16 => Ok(CipherKind::Aead(AeadCipherKind::Aes128Gcm)),
            24 => Ok(CipherKind::Aead(AeadCipherKind::Aes192Gcm)),
            32 => Ok(CipherKind::Aead(AeadCipherKind::Aes256Gcm)),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        "chacha20_poly1305" => Ok(CipherKind::Aead(AeadCipherKind::ChaCha20Poly1305)),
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
        CipherKind::Aead(aead_kind) => {
            // DREAM extension: streaming AEAD via crypto_init/4.
            // AES-GCM requires 12-byte IV (96-bit nonce per NIST SP 800-38D).
            // ChaCha20-Poly1305 also uses 12-byte nonce.
            // Both OTP and the RustCrypto crates enforce 12 bytes.
            match &aead_kind {
                AeadCipherKind::Aes128Gcm => {
                    if key.len() != 16 || iv.len() != 12 {
                        return Err(Exception::error(Term::atom(atom_badarg().clone())));
                    }
                }
                AeadCipherKind::Aes192Gcm => {
                    if key.len() != 24 || iv.len() != 12 {
                        return Err(Exception::error(Term::atom(atom_badarg().clone())));
                    }
                }
                AeadCipherKind::Aes256Gcm => {
                    if key.len() != 32 || iv.len() != 12 {
                        return Err(Exception::error(Term::atom(atom_badarg().clone())));
                    }
                }
                AeadCipherKind::ChaCha20Poly1305 => {
                    if key.len() != 32 || iv.len() != 12 {
                        return Err(Exception::error(Term::atom(atom_badarg().clone())));
                    }
                }
            }
            Ok(CipherStateInner::Aead(AeadStreamState::new(
                aead_kind,
                key.to_vec(),
                iv.to_vec(),
                encrypt,
            )))
        }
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
    let iv = Term(Repr::Binary(vec![]));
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
    let name = match &cipher.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let key_bytes = flatten_iodata(&key)?;
    let iv_bytes = flatten_iodata(&iv)?;
    let encrypt = parse_encrypt_flag(&flag_or_opts)?;

    let kind = resolve_cipher(&name, key_bytes.len())?;
    // DREAM extension: AEAD ciphers are supported via the streaming path
    // (OTP rejects them in ng_crypto_init_nif; DREAM adds them as an
    // additive extension -- pure-BEAM code that avoids AEAD in this path
    // observes unchanged semantics).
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
    let rr = match &state.0 {
        Repr::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let cs = downcast_cipher_resource(rr)?;
    let out = cs.update(&data_bytes)?;
    Ok(Term(Repr::Binary(out)))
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
/// AEAD decrypt: returns `PlainText` or raises `error:decrypt_error`.
///
/// OTP source: `lib/crypto/src/crypto.erl:crypto_final/1`
#[dreamvm_bif_macro::bif(module = "crypto", name = "crypto_final", arity = 1, cost = 8)]
pub fn bif_crypto_final_1(state: Term) -> Result<Term, Exception> {
    let rr = match &state.0 {
        Repr::Resource(r) => r,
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
    let iv = Term(Repr::Binary(vec![]));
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
    let name = match &cipher.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let key_bytes = flatten_iodata(&key)?;
    let iv_bytes = flatten_iodata(&iv)?;
    let data_bytes = flatten_iodata(&data)?;
    let encrypt = parse_encrypt_flag(&flag_or_opts)?;

    let kind = resolve_cipher(&name, key_bytes.len())?;
    // AEAD ciphers must use crypto_one_time_aead/{6,7} for one-shot use.
    if matches!(kind, CipherKind::Aead(_)) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let mut inner = build_cipher_state(kind, &key_bytes, &iv_bytes, encrypt)?;
    let out = inner.update(&data_bytes)?;
    Ok(Term(Repr::Binary(out)))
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
    let cipher_name = match &cipher.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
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
/// EncFlag=false: TagOrLen is tag binary. Returns PT or raises error:decrypt_error.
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
    let name = match &cipher.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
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
// Decrypt error helper
// ---------------------------------------------------------------------------

fn decrypt_error() -> Exception {
    use std::sync::OnceLock;
    static ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a =
        ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"decrypt_error").expect("ascii atom"));
    Exception::error(Term::atom(a.clone()))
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
        let tag_len = match &tag_or_len.0 {
            Repr::Int(n) if *n > 0 => *n as usize,
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        let mut buf = data.to_vec();
        let full_tag = cipher
            .encrypt_in_place_detached(iv.into(), aad, &mut buf)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        // Truncate tag to requested length (OTP allows shorter tags).
        let tag = full_tag.as_slice()[..tag_len.min(full_tag.len())].to_vec();
        Ok(Term(Repr::Tuple(vec![
            Term(Repr::Binary(buf)),
            Term(Repr::Binary(tag)),
        ])))
    } else {
        let tag_bytes = match &tag_or_len.0 {
            Repr::Binary(b) => b.clone(),
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // Build a padded 16-byte tag array (AES-GCM tag is always 16 bytes).
        let mut tag_arr = vec![0u8; 16];
        let copy_len = tag_arr.len().min(tag_bytes.len());
        tag_arr[..copy_len].copy_from_slice(&tag_bytes[..copy_len]);

        let mut buf = data.to_vec();
        cipher
            .decrypt_in_place_detached(iv.into(), aad, &mut buf, tag_arr.as_slice().into())
            .map_err(|_| decrypt_error())?;
        Ok(Term(Repr::Binary(buf)))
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
        let _tag_len = match &tag_or_len.0 {
            Repr::Int(n) if *n > 0 => *n as usize,
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // The crate appends the 16-byte tag to the ciphertext.
        let ct_with_tag = cipher
            .encrypt(nonce, Payload { msg: data, aad })
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        let ct_len = ct_with_tag.len().saturating_sub(16);
        let ct = ct_with_tag[..ct_len].to_vec();
        let tag = ct_with_tag[ct_len..].to_vec();
        Ok(Term(Repr::Tuple(vec![
            Term(Repr::Binary(ct)),
            Term(Repr::Binary(tag)),
        ])))
    } else {
        let tag_bytes = match &tag_or_len.0 {
            Repr::Binary(b) => b.clone(),
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        };
        // Reconstruct ct+tag.
        let mut ct_with_tag = data.to_vec();
        ct_with_tag.extend_from_slice(&tag_bytes);
        let pt = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &ct_with_tag,
                    aad,
                },
            )
            .map_err(|_| decrypt_error())?;
        Ok(Term(Repr::Binary(pt)))
    }
}

// ---------------------------------------------------------------------------
// CBC encrypt / decrypt (block-aligned, no padding)
// ---------------------------------------------------------------------------

fn cbc_encrypt(key: &[u8], iv: &mut [u8; 16], data: &[u8]) -> Result<Vec<u8>, Exception> {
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

fn cbc_decrypt(key: &[u8], iv: &mut [u8; 16], data: &[u8]) -> Result<Vec<u8>, Exception> {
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
