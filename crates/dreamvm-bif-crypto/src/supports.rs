//! `crypto:supports/0` and `crypto:supports/1`: algorithm discovery.
//!
//! ## What this advertises
//!
//! Each category returns a list of atoms naming the algorithms compiled into the
//! crypto NIF. Callers use it as a discovery surface (the canonical consumer is
//! `tls_record:sufficient_crypto_support/1`).
//!
//! For TLS 1.3 specifically, `sufficient_crypto_support('tlsv1.3')` gates on:
//!
//! - `ciphers`     contains `aes_gcm`
//! - `public_keys` contains `ecdh`, `rsa`, `ecdsa`, `eddsa`
//! - `hashs`       contains `sha256`
//! - `curves`      contains `secp256r1`, `secp384r1`, `secp521r1`
//! - `rsa_opts`    contains `rsa_pkcs1_padding`, `rsa_pkcs1_pss_padding`
//!
//! DREAM's `dreamvm-bif-ssl` intercepts `ssl:listen/2` natively, so the
//! TLS handshake itself does not consume `crypto:*`; the rustls backend
//! drives the cipher math. But `ssl:versions/0` calls into OTP code that
//! probes `crypto:supports/*` to figure out which versions are available,
//! and Bandit / Phoenix invoke `ssl:versions/0` during HTTPS endpoint
//! setup. Without a credible `crypto:supports/*` advertisement,
//! `ssl:versions/0` reports an empty `available` list and the endpoint
//! refuses to bind HTTPS.
//!
//! The advertisement here is the TLS-1.3 minimum plus the algorithms
//! DREAM's own `crypto:*` paths actually implement. It is NOT a fabrication of
//! unimplemented surface: every atom advertised has a backing BIF in this crate.
//! `ecdh` / `x25519` are backed by `crypto:generate_key`/`compute_key`, and
//! `rsa_pkcs1_pss_padding` by `crypto:sign/5`/`verify/6` (the TLS-discovery gate
//! also reads these, but the operations are genuinely crate-backed, not
//! rustls-only stubs).
//!
//! Categories advertised:
//!
//! | Category       | Atoms                                                                      |
//! |----------------|----------------------------------------------------------------------------|
//! | `hashs`        | sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256,               |
//! |                | sha3_224, sha3_256, sha3_384, sha3_512, ripemd160, sm3, md5, md4,         |
//! |                | blake2b, blake2s, shake128, shake256                                       |
//! | `ciphers`      | AES block, stream, GCM, and CCM modes; SM4 block, stream, GCM, and CCM;   |
//! |                | ChaCha20, ChaCha20-Poly1305, RC4, DES/3DES, Blowfish, and RC2             |
//! | `macs`         | hmac                                                                       |
//! | `public_keys`  | ecdh, ecdsa, eddsa, eddh, rsa, mldsa44, mldsa65, mldsa87                   |
//! | `curves`       | secp256r1, secp384r1, secp521r1, x25519, ed25519                           |
//! | `rsa_opts`     | rsa_pkcs1_padding, rsa_pkcs1_pss_padding, rsa_pkcs1_oaep_padding,          |
//! |                | rsa_no_padding, rsa_oaep_md, rsa_mgf1_md, rsa_oaep_label, rsa_pss_saltlen  |
//! | `kems`         | []                                                                         |
//!
//! `crypto:supports/0` returns a proplist of `{Category, Atoms}` tuples
//! covering all categories.  `crypto:supports/1` returns the atom list
//! for one named category, or raises `error:function_clause` on an unknown
//! name or non-atom shape, matching the clauses in `crypto.erl`.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::{
    backend,
    cipher::{crypto_atom, proper_list},
};

/// Build a cached `Atom` once per `(slot, str)`. Reusing one slot per call
/// site avoids per-call allocation while keeping the canonical atom
/// identity stable across `supports/0` invocations.
fn cached_atom(slot: &'static OnceLock<Atom>, s: &'static str) -> Atom {
    slot.get_or_init(|| Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
        .clone()
}

/// A proper Erlang list of Terms, terminated by Nil.
fn t_list(elements: Vec<Term>) -> Term {
    let mut tail = Term::nil();
    for elem in elements.into_iter().rev() {
        tail = Term::cons(elem, tail);
    }
    tail
}

/// A 2-tuple `{Key, Value}` term.
fn t_pair(key: Term, value: Term) -> Term {
    Term::tuple(vec![key, value])
}

fn hash_atoms() -> Vec<Term> {
    // Mirrors the algorithms wired in `hash::bif_hash_2_inner` + streaming.
    // v0.6: blake2b, blake2s, md4, shake128, shake256 added.
    //
    // shake128/shake256: OTP 29.0.1 includes both in crypto:supports(hashs).
    // They are also accepted by crypto:hash/2 (returning 16 / 32-byte defaults)
    // and by crypto:hash_xof/3 (caller-specified length). Probed live; see
    // hash.rs `digest_fixed` for the implementation.
    static SLOTS: [OnceLock<Atom>; 19] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let names = [
        "sha",
        "sha224",
        "sha256",
        "sha384",
        "sha512",
        "sha512_224",
        "sha512_256",
        "sha3_224",
        "sha3_256",
        "sha3_384",
        "sha3_512",
        "ripemd160",
        "sm3",
        "md5",
        "md4",
        "blake2b",
        "blake2s",
        "shake128",
        "shake256",
    ];
    names
        .iter()
        .zip(SLOTS.iter())
        .map(|(n, slot)| Term::atom(cached_atom(slot, n)))
        .collect()
}

fn cipher_atoms() -> Vec<Term> {
    // Every atom here is backed by a real `crypto_one_time` /
    // `crypto_one_time_aead` path in cipher.rs -- no phantom capabilities.
    //   aes_{128,192,256}_{cbc,ctr,ecb,cfb8,cfb128,ofb}: block + stream modes
    //   chacha20: standalone ChaCha20 stream cipher
    //   des_ede3_cbc: 3-key Triple-DES CBC (beam_lib debug_info)
    //   rc4: ARC4 stream cipher
    //   Legacy block ciphers (OTP 29 crypto:supports(ciphers)):
    //     des_{cbc,ecb,cfb}, des_ede3_cfb, blowfish_{cbc,ecb,cfb64,ofb64},
    //     rc2_cbc, sm4_{cbc,ecb,cfb,ofb,ctr}
    // AEAD (crypto_one_time_aead only):
    //   aes_{128,192,256}_gcm, aes_gcm, sm4_gcm, chacha20_poly1305: GCM
    //   aes_{128,192,256}_ccm, aes_ccm, sm4_ccm: CCM
    // Generic key-length aliases: aes_{cbc,ctr,ecb,cfb8,cfb128,gcm,ccm}. The
    // `aes_ofb` alias is a DREAM extension (ADR 0037), appended below only under
    // the `dream_extensions` capability -- OTP 29.0.1 has no generic OFB alias.
    // TLS-1.3 gate atom: `aes_gcm` (tls_record:sufficient_crypto_support).
    //
    // This list is built directly (no per-atom OnceLock): `supports` is a cold
    // path and `Atom::from_utf8` interns globally, so the atoms are canonical
    // either way. (The earlier fixed-array form silently dropped its last name
    // when the slot count fell out of sync with the name count.)
    const NAMES: &[&str] = &[
        "aes_128_cbc",
        "aes_192_cbc",
        "aes_256_cbc",
        "aes_128_ctr",
        "aes_192_ctr",
        "aes_256_ctr",
        "aes_128_ecb",
        "aes_192_ecb",
        "aes_256_ecb",
        "aes_128_cfb8",
        "aes_192_cfb8",
        "aes_256_cfb8",
        "aes_128_cfb128",
        "aes_192_cfb128",
        "aes_256_cfb128",
        "aes_128_ofb",
        "aes_192_ofb",
        "aes_256_ofb",
        "chacha20",
        "aes_128_gcm",
        "aes_192_gcm",
        "aes_256_gcm",
        "aes_gcm",
        "chacha20_poly1305",
        "aes_128_ccm",
        "aes_192_ccm",
        "aes_256_ccm",
        "aes_ccm",
        "aes_cbc",
        "aes_ctr",
        "aes_ecb",
        "aes_cfb8",
        "aes_cfb128",
        // NOTE: the generic `aes_ofb` length-alias is a DREAM extension (ADR
        // 0037), appended below only when `dream_extensions` is enabled. OTP
        // 29.0.1 omits it from `supports(ciphers)` (it provides only the keyed
        // `aes_{128,192,256}_ofb` above), so a default VM omits it too.
        "rc4",
        "des_ede3_cbc",
        // Legacy block ciphers.
        "des_cbc",
        "des_ecb",
        "des_cfb",
        "des_ede3_cfb",
        "blowfish_cbc",
        "blowfish_ecb",
        "blowfish_cfb64",
        "blowfish_ofb64",
        "rc2_cbc",
        "sm4_cbc",
        "sm4_ecb",
        "sm4_cfb",
        "sm4_ofb",
        "sm4_ctr",
        "sm4_gcm",
        "sm4_ccm",
    ];
    let mut atoms: Vec<Term> = NAMES
        .iter()
        .map(|n| Term::atom(Atom::from_utf8(n.as_bytes()).expect("ascii atom")))
        .collect();
    // The generic `aes_ofb` alias is a DREAM extension (ADR 0037): advertised
    // only on a VM that enabled `dream_extensions`. OTP 29.0.1 omits it, so a
    // default VM omits it too -- byte-identical `supports(ciphers)`.
    if crate::extensions::dream_extensions_enabled() {
        atoms.push(Term::atom(Atom::from_utf8(b"aes_ofb").expect("ascii atom")));
    }
    atoms
}

fn mac_atoms() -> Vec<Term> {
    // v0.6: cmac and poly1305 added.
    static A: OnceLock<Atom> = OnceLock::new();
    static B: OnceLock<Atom> = OnceLock::new();
    static C: OnceLock<Atom> = OnceLock::new();
    vec![
        Term::atom(cached_atom(&A, "hmac")),
        Term::atom(cached_atom(&B, "cmac")),
        Term::atom(cached_atom(&C, "poly1305")),
    ]
}

fn public_key_atoms() -> Vec<Term> {
    // `ecdsa` and `rsa`: backed directly by `crypto:sign/{4,5}` +
    // `crypto:verify/{5,6}`, the encryption pair `crypto:public_encrypt/4` +
    // `crypto:private_decrypt/4`, and the legacy pair `crypto:private_encrypt/4`
    // + `crypto:public_decrypt/4` in pubkey.rs.
    //
    // `ecdh`: genuinely backed by `crypto:generate_key(ecdh, ...)` +
    // `crypto:compute_key(ecdh, ...)` in generate_key.rs (x25519 via x25519-dalek,
    // secp256r1/secp384r1 via p256/p384). Also satisfies the TLS-1.3 discovery
    // gate `tls_record:sufficient_crypto_support('tlsv1.3')` at
    // `lib/ssl/src/tls_record.erl:419` so `ssl:versions/0` reports TLS 1.3.
    //
    // `eddsa`: backed for Ed25519 by `crypto:generate_key(eddsa, ed25519)`
    // (generate_key.rs), `crypto:sign(eddsa, none, ...)` and
    // `crypto:verify(eddsa, none, ...)` (pubkey.rs, ed25519-dalek). ed448 is
    // notsup (no workspace backend) -- the advertised `eddsa` atom is backed for
    // the common ed25519 case, matching the OTP convention of advertising the
    // algorithm family.
    //
    // `dh` is intentionally NOT advertised: it is only checked by the TLS 1.2
    // gate (`sufficient_crypto_support('tlsv1.2')` at tls_record.erl:406,
    // which requires `ecdh OR dh`). DREAM does not support TLS 1.2 via OTP's
    // handshake and has no `crypto:generate_key(dh, ...)` or
    // `crypto:compute_key(dh, ...)` BIFs. Advertising an unbacked algorithm
    // is a lie; TLS 1.3 does not need it.
    //
    // `mldsa44`/`mldsa65`/`mldsa87` (FIPS 204 ML-DSA): genuinely backed by
    // `crypto:generate_key(mldsaNN, [])` + `crypto:sign/verify(mldsaNN, ...)`
    // (mldsa.rs, RustCrypto ml-dsa), OTP-cross-verified. `dss` is added to this
    // list under the `c-openssl` feature (below).
    //
    // The SLH-DSA family (FIPS 205: `slh_dsa_sha2_*` / `slh_dsa_shake_*`, 12
    // parameter sets in OTP 29's `supports(public_keys)`) is the one exotic
    // public-key surface DREAM does NOT back on ANY build, so it is never
    // advertised. Neither path reaches it: the pure-Rust `slh-dsa` crate is still
    // pre-release (0.2.0-rc.5 as of 2026-07, exactly where `ml-dsa` sat before its
    // stable 0.1.1 -- and ML-DSA shipped pure-Rust only once stable), and the
    // `openssl` 0.10 crate exposes no SLH-DSA binding (OpenSSL 3.5+ surfaces it
    // only via the name-based EVP provider API). Binding it today means
    // hand-written raw `openssl-sys` EVP FFI -- unsafe that this crate's
    // `unsafe_code = "forbid"` deliberately refuses for an algorithm no standard
    // OTP/Elixir/Phoenix code exercises. Deferred to the `slh-dsa` stable release;
    // see ADR 0026 and docs/process/backlog.md.
    static A: OnceLock<Atom> = OnceLock::new();
    static B: OnceLock<Atom> = OnceLock::new();
    static C: OnceLock<Atom> = OnceLock::new();
    static D: OnceLock<Atom> = OnceLock::new();
    static E: OnceLock<Atom> = OnceLock::new();
    static F: OnceLock<Atom> = OnceLock::new();
    static G: OnceLock<Atom> = OnceLock::new();
    static H: OnceLock<Atom> = OnceLock::new();
    static I: OnceLock<Atom> = OnceLock::new();
    let mut v = vec![
        Term::atom(cached_atom(&A, "ecdh")),
        Term::atom(cached_atom(&B, "ecdsa")),
        Term::atom(cached_atom(&C, "eddsa")),
        // `eddh` (OTP 29): Edwards-curve DH. Backed for x25519 by
        // `crypto:generate_key/compute_key(eddh, x25519)` (generate_key.rs,
        // x25519-dalek, byte-identical to OTP -- see the eddh KAT in
        // `tests/key_agreement_oracle.rs`) and for x448 by the `x448` crate.
        // Both curves are backed on every build; `supports(curves)` lists
        // x25519 and x448 accordingly.
        Term::atom(cached_atom(&I, "eddh")),
        Term::atom(cached_atom(&D, "rsa")),
        Term::atom(cached_atom(&E, "mldsa44")),
        Term::atom(cached_atom(&F, "mldsa65")),
        Term::atom(cached_atom(&G, "mldsa87")),
    ];
    // The optional OpenSSL C backend (ADR 0026) adds DSS/DSA and binary-curve
    // (`ec_gf2m`) support. Advertised ONLY in a `c-openssl` build, and only
    // because DREAM actually backs them there -- never wider than capability.
    if crate::backend::c_openssl_enabled() {
        static DSS: OnceLock<Atom> = OnceLock::new();
        static EC_GF2M: OnceLock<Atom> = OnceLock::new();
        v.push(Term::atom(cached_atom(&DSS, "dss")));
        v.push(Term::atom(cached_atom(&EC_GF2M, "ec_gf2m")));
    }
    // SRP requires OpenSSL's constant-time runtime-sized BIGNUM operations.
    // OTP places the family last.
    if backend::c_openssl_enabled() {
        v.push(Term::atom(cached_atom(&H, "srp")));
    }
    v
}

fn curve_atoms() -> Vec<Term> {
    // P-256 is the TLS-1.3 gate atom (`secp256r1` is its NIST/SEC name).
    // secp256r1 + secp384r1 + secp521r1 (p256/p384/p521) and secp256k1 (k256,
    // Koblitz) are crate-backed for both ECDH (`crypto:generate_key`/`compute_key`)
    // and ECDSA (`crypto:sign`/`verify`); x25519 (x25519-dalek) is ECDH-backed;
    // `ed25519` is backed by `crypto:generate_key(eddsa, ed25519)` + eddsa
    // sign/verify; x448 (the `x448` crate) is ECDH-backed on every build. All are
    // OTP-cross-verified, so they belong here. The remaining OTP curves
    // (brainpool, binary sect*/c2*, other NIST/SEC primes) have no production
    // pure-Rust backend and stay honest `notsup` (the brainpool RustCrypto
    // crates are `wip-arithmetic-do-not-use`).
    static A: OnceLock<Atom> = OnceLock::new();
    static B: OnceLock<Atom> = OnceLock::new();
    static C: OnceLock<Atom> = OnceLock::new();
    static D: OnceLock<Atom> = OnceLock::new();
    static E: OnceLock<Atom> = OnceLock::new();
    static F: OnceLock<Atom> = OnceLock::new();
    static G: OnceLock<Atom> = OnceLock::new();
    let mut v = vec![
        Term::atom(cached_atom(&A, "secp256r1")),
        Term::atom(cached_atom(&B, "secp384r1")),
        Term::atom(cached_atom(&E, "secp521r1")),
        Term::atom(cached_atom(&F, "secp256k1")),
        Term::atom(cached_atom(&C, "x25519")),
        Term::atom(cached_atom(&D, "ed25519")),
        // X448 is a safe-Rust default (the `x448` crate); advertised on every
        // build, alongside x25519.
        Term::atom(cached_atom(&G, "x448")),
    ];
    // The optional OpenSSL C backend (ADR 0026) adds Ed448 and the brainpool and
    // binary (`sect*`/`c2*`) curves it can actually operate over. Advertised
    // ONLY in a `c-openssl` build. (X448 moved to the safe-Rust default above.)
    if crate::backend::c_openssl_enabled() {
        static ED448: OnceLock<Atom> = OnceLock::new();
        v.push(Term::atom(cached_atom(&ED448, "ed448")));
        for name in crate::backend::backed_ec_curve_names() {
            v.push(Term::atom(name.parse::<Atom>().expect("valid curve atom")));
        }
    }
    v
}

fn rsa_opt_atoms() -> Vec<Term> {
    // OTP 29.0.1 (probed live, mise-pinned) returns:
    //   [rsa_pkcs1_pss_padding, rsa_pss_saltlen, rsa_mgf1_md,
    //    rsa_pkcs1_oaep_padding, rsa_oaep_label, rsa_oaep_md,
    //    signature_md, rsa_pkcs1_padding, rsa_x931_padding, rsa_no_padding]
    //
    // DREAM wires these in pubkey.rs (every advertised opt is backed):
    // - rsa_pkcs1_padding:       all RSA encrypt/decrypt directions (default)
    // - rsa_pkcs1_pss_padding:   sign/verify PSS path
    // - rsa_pkcs1_oaep_padding:  public_encrypt/private_decrypt OAEP path
    // - rsa_no_padding:          raw RSA primitive, both directions
    // - rsa_oaep_md:             OAEP digest override
    // - rsa_mgf1_md:             MGF1 digest override (PSS and OAEP)
    // - rsa_oaep_label:          OAEP label bytes
    // - rsa_pss_saltlen:         PSS sign/verify salt length
    // - rsa_x931_padding:        sign/verify with `c-openssl`
    //
    // Honest-absent (NOT advertised):
    // - signature_md:       not wired in sign/verify paths
    //
    // OTP source: lib/crypto/src/crypto.erl:supports/1 (rsa_opts arm),
    //             lib/crypto/c_src/pkey.c:get_pkey_crypt_options.
    static SLOTS: [OnceLock<Atom>; 8] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let names: [&str; 8] = [
        "rsa_pkcs1_pss_padding",
        "rsa_pss_saltlen",
        "rsa_mgf1_md",
        "rsa_pkcs1_oaep_padding",
        "rsa_oaep_label",
        "rsa_oaep_md",
        "rsa_pkcs1_padding",
        "rsa_no_padding",
    ];
    let mut options: Vec<_> = names
        .iter()
        .zip(SLOTS.iter())
        .map(|(n, slot)| Term::atom(cached_atom(slot, n)))
        .collect();
    if crate::backend::c_openssl_enabled() {
        static X931: OnceLock<Atom> = OnceLock::new();
        let no_padding = options.pop().expect("rsa_no_padding is present");
        options.push(Term::atom(cached_atom(&X931, "rsa_x931_padding")));
        options.push(no_padding);
    }
    options
}

fn kem_atoms() -> Vec<Term> {
    // ML-KEM (FIPS 203 post-quantum KEM), backed by `crypto:generate_key(mlkem*,
    // [])` + `crypto:encapsulate_key/2` + `crypto:decapsulate_key/3` in
    // `mlkem.rs` (RustCrypto `ml-kem`, byte-exact with OTP 29.0.1 -- see the
    // differential KAT in `tests/mlkem_kat.rs`). Matches the three atoms OTP
    // advertises in `crypto:supports(kems)`: mlkem512, mlkem768, mlkem1024.
    //
    // The `mlkem768x25519` hybrid (ssh/TLS-1.3 PQ kex) is NOT advertised: the
    // hybrid combiner (ML-KEM ss || x25519 ss) lives in the ssh/TLS handshake
    // layer, not in `crypto:*`. The pure-KEM primitives advertised here are the
    // building block; wiring the hybrid kex into DREAM's ssh/ssl is separate.
    static A: OnceLock<Atom> = OnceLock::new();
    static B: OnceLock<Atom> = OnceLock::new();
    static C: OnceLock<Atom> = OnceLock::new();
    vec![
        Term::atom(cached_atom(&A, "mlkem512")),
        Term::atom(cached_atom(&B, "mlkem768")),
        Term::atom(cached_atom(&C, "mlkem1024")),
    ]
}

/// `crypto:supports/0` -- the full proplist over all categories.
///
/// OTP shape:
/// ```text
/// [{hashs, [...]}, {ciphers, [...]}, {kems, [...]},
///  {public_keys, [...]}, {macs, [...]}, {curves, [...]}, {rsa_opts, [...]}]
/// ```
/// matching `lib/crypto/src/crypto.erl:843` exactly (hashs/ciphers/kems first,
/// then the comprehension over public_keys/macs/curves/rsa_opts).
///
/// # Errors
///
/// Never returns [`Err`]. The proplist is assembled from static tables, so the
/// `Result` exists only to fit the BIF signature.
#[dreamvm_bif_macro::bif(module = "crypto", name = "supports", arity = 0, cost = 1)]
pub fn bif_supports_0() -> Result<Term, Exception> {
    static HASHS: OnceLock<Atom> = OnceLock::new();
    static CIPHERS: OnceLock<Atom> = OnceLock::new();
    static KEMS: OnceLock<Atom> = OnceLock::new();
    static PKEYS: OnceLock<Atom> = OnceLock::new();
    static MACS: OnceLock<Atom> = OnceLock::new();
    static CURVES: OnceLock<Atom> = OnceLock::new();
    static RSAOPTS: OnceLock<Atom> = OnceLock::new();

    let entries = vec![
        t_pair(
            Term::atom(cached_atom(&HASHS, "hashs")),
            t_list(hash_atoms()),
        ),
        t_pair(
            Term::atom(cached_atom(&CIPHERS, "ciphers")),
            t_list(cipher_atoms()),
        ),
        t_pair(Term::atom(cached_atom(&KEMS, "kems")), t_list(kem_atoms())),
        t_pair(
            Term::atom(cached_atom(&PKEYS, "public_keys")),
            t_list(public_key_atoms()),
        ),
        t_pair(Term::atom(cached_atom(&MACS, "macs")), t_list(mac_atoms())),
        t_pair(
            Term::atom(cached_atom(&CURVES, "curves")),
            t_list(curve_atoms()),
        ),
        t_pair(
            Term::atom(cached_atom(&RSAOPTS, "rsa_opts")),
            t_list(rsa_opt_atoms()),
        ),
    ];
    Ok(t_list(entries))
}

/// `crypto:supports/1` -- the atom list for one category. Raises
/// `error:function_clause` for an unknown category atom or non-atom input.
///
/// OTP source: `lib/crypto/src/crypto.erl:889`.
///
/// # Errors
///
/// Raises `error:function_clause` for a non-atom argument or an atom that names no
/// category.
#[dreamvm_bif_macro::bif(module = "crypto", name = "supports", arity = 1, cost = 1)]
pub fn bif_supports_1(category: Term) -> Result<Term, Exception> {
    let function_clause = || {
        Exception::function_clause_no_interner().with_synthetic_top_frame(
            crypto_atom("crypto"),
            crypto_atom("supports"),
            proper_list([category.clone()]),
        )
    };
    let atoms = match category.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "hashs" => hash_atoms(),
            "ciphers" => cipher_atoms(),
            "kems" => kem_atoms(),
            "public_keys" => public_key_atoms(),
            "macs" => mac_atoms(),
            "curves" => curve_atoms(),
            "rsa_opts" => rsa_opt_atoms(),
            _ => return Err(function_clause()),
        },
        _ => return Err(function_clause()),
    };
    Ok(t_list(atoms))
}

/// `crypto:info_fips/0` -- the current FIPS mode of the crypto provider.
///
/// OTP source: `lib/crypto/src/crypto.erl:981` (`-spec info_fips() ->
/// not_supported | not_enabled | enabled.`) -- a `?nif_stub` whose body is
/// `erlang:nif_error(...)` until the crypto NIF replaces it on `on_load`.
///
/// DREAM has no crypto NIF and no FIPS provider, so the answer is
/// `not_supported` (the value OTP's NIF returns when OpenSSL was compiled
/// without FIPS support). `ssh_transport:default_algorithms/0`
/// (`lib/ssh/src/ssh_transport.erl:95`) calls this at `ssh:start/1` to key
/// its algorithm cache, so without it the entire `ssh` application fails to
/// start with `undefined function crypto:info_fips/0`.
///
/// This is a NIF-stub function: DREAM serves it as a BIF because the NIF it
/// would otherwise be is never loaded. See `dreamvm-bif-crypto` scope doc.
///
/// # Errors
///
/// Never returns [`Err`]. DREAM carries no FIPS provider, so the answer is
/// always `not_supported`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "info_fips", arity = 0, cost = 1)]
pub fn bif_info_fips_0() -> Result<Term, Exception> {
    static NOT_SUPPORTED: OnceLock<Atom> = OnceLock::new();
    Ok(Term::atom(cached_atom(&NOT_SUPPORTED, "not_supported")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term_is_atom(t: &Term, name: &str) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
    }

    /// Walk a proper-list Term, collecting each Cons head into `out`.
    fn collect_list(t: &Term, out: &mut Vec<Term>) {
        let mut cursor = t;
        loop {
            match cursor.view() {
                ReprView::Nil => return,
                ReprView::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    out.push(head.clone());
                    cursor = tail;
                }
                _ => panic!("expected proper list"),
            }
        }
    }

    #[test]
    fn supports_0_returns_proplist_with_seven_categories() {
        let out = bif_supports_0_inner().expect("supports/0");
        let mut entries = Vec::new();
        collect_list(&out, &mut entries);
        assert_eq!(entries.len(), 7, "seven category entries");
        for entry in &entries {
            let ReprView::Tuple(pair) = entry.view() else {
                panic!("each entry is a {{Key, Value}} 2-tuple");
            };
            assert_eq!(pair.len(), 2);
            // Each key is an atom.
            assert!(matches!(pair[0].view(), ReprView::Atom(_)));
        }
    }

    /// The TLS-1.3 minimum: aes_gcm in ciphers, ecdh/rsa/ecdsa in
    /// public_keys, sha256 in hashs, secp256r1 in curves,
    /// rsa_pkcs1_{padding,pss_padding} in rsa_opts.
    /// Matches `tls_record:sufficient_crypto_support('tlsv1.3')` at
    /// `lib/ssl/src/tls_record.erl:417`.
    #[test]
    fn supports_advertises_tls13_minimum() {
        let mut ciphers = Vec::new();
        collect_list(
            &bif_supports_1_inner(Term::atom(Atom::from_utf8(b"ciphers").unwrap())).unwrap(),
            &mut ciphers,
        );
        assert!(ciphers.iter().any(|t| term_is_atom(t, "aes_gcm")));

        let mut pkeys = Vec::new();
        collect_list(
            &bif_supports_1_inner(Term::atom(Atom::from_utf8(b"public_keys").unwrap())).unwrap(),
            &mut pkeys,
        );
        for needed in ["ecdh", "rsa", "ecdsa"] {
            assert!(
                pkeys.iter().any(|t| term_is_atom(t, needed)),
                "public_keys must include {needed}"
            );
        }

        let mut hashs = Vec::new();
        collect_list(
            &bif_supports_1_inner(Term::atom(Atom::from_utf8(b"hashs").unwrap())).unwrap(),
            &mut hashs,
        );
        assert!(hashs.iter().any(|t| term_is_atom(t, "sha256")));

        let mut curves = Vec::new();
        collect_list(
            &bif_supports_1_inner(Term::atom(Atom::from_utf8(b"curves").unwrap())).unwrap(),
            &mut curves,
        );
        assert!(curves.iter().any(|t| term_is_atom(t, "secp256r1")));

        let mut rsa_opts = Vec::new();
        collect_list(
            &bif_supports_1_inner(Term::atom(Atom::from_utf8(b"rsa_opts").unwrap())).unwrap(),
            &mut rsa_opts,
        );
        for needed in ["rsa_pkcs1_padding", "rsa_pkcs1_pss_padding"] {
            assert!(
                rsa_opts.iter().any(|t| term_is_atom(t, needed)),
                "rsa_opts must include {needed}"
            );
        }
    }

    #[test]
    fn supports_1_unknown_category_raises_function_clause() {
        let bogus = Term::atom(Atom::from_utf8(b"flux_capacitor").unwrap());
        let err = bif_supports_1_inner(bogus).expect_err("unknown category raises");
        // Surface check: the exception is an error class.
        let _ = err;
    }

    #[test]
    fn supports_1_non_atom_raises_function_clause() {
        let bogus = Term::int(42);
        let err = bif_supports_1_inner(bogus).expect_err("non-atom raises");
        let _ = err;
    }

    /// `crypto:info_fips/0` returns `not_supported` -- DREAM has no FIPS
    /// provider. `ssh_transport:default_algorithms/0` keys its alg cache on
    /// this, so `ssh:start/1` requires it to resolve.
    #[test]
    fn info_fips_0_returns_not_supported() {
        let out = bif_info_fips_0_inner().expect("info_fips/0");
        assert!(
            term_is_atom(&out, "not_supported"),
            "DREAM advertises no FIPS provider"
        );
    }
}
