//! Private algorithm-list NIFs called by `crypto.beam:supports/0,1`.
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
//! | `kems`         | mlkem512, mlkem768, mlkem1024                                               |
//!
//! OTP's `crypto.beam` owns the category dispatch, proplist shape, invalid
//! category clauses, and cipher aliases. These NIFs return provider lists.

use std::sync::OnceLock;

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection, NativeOutcome,
};
use dreamvm_term::RegionSetTermBuildRejection;
use erly_symbols::Atom;

use crate::backend;

/// Build a cached `Atom` once per `(slot, str)`. Reusing one slot per call
/// site avoids per-call allocation while keeping the canonical atom
/// identity stable across algorithm discovery calls.
fn cached_atom(slot: &'static OnceLock<Atom>, s: &'static str) -> Atom {
    slot.get_or_init(|| Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
        .clone()
}

fn hash_atoms() -> Vec<Atom> {
    // Mirrors the algorithms wired in `hash::bif_hash_2_inner` + streaming.
    // v0.6: blake2b, blake2s, md4, shake128, shake256 added.
    //
    // shake128/shake256: OTP 29.0.5 includes both in crypto:supports(hashs).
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
        .map(|(n, slot)| cached_atom(slot, n))
        .collect()
}

fn cipher_atoms() -> Vec<Atom> {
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
    //   aes_{128,192,256}_gcm, sm4_gcm, chacha20_poly1305: GCM
    //   aes_{128,192,256}_ccm, sm4_ccm: CCM
    // OTP's add_cipher_aliases/1 derives generic key-length aliases from
    // these provider names. `aes_ofb` is a DREAM extension (ADR 0037),
    // appended below only under the `dream_extensions` capability.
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
        "chacha20_poly1305",
        "aes_128_ccm",
        "aes_192_ccm",
        "aes_256_ccm",
        // NOTE: the generic `aes_ofb` length-alias is a DREAM extension (ADR
        // 0037), appended below only when `dream_extensions` is enabled. OTP
        // 29.0.5 omits it from `supports(ciphers)` (it provides only the keyed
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
    let mut atoms: Vec<Atom> = NAMES
        .iter()
        .map(|n| Atom::from_utf8(n.as_bytes()).expect("ascii atom"))
        .collect();
    // The generic `aes_ofb` alias is a DREAM extension (ADR 0037): advertised
    // only on a VM that enabled `dream_extensions`. OTP 29.0.5 omits it, so a
    // default VM omits it too -- byte-identical `supports(ciphers)`.
    if crate::extensions::dream_extensions_enabled() {
        atoms.push(Atom::from_utf8(b"aes_ofb").expect("ascii atom"));
    }
    atoms
}

fn mac_atoms() -> Vec<Atom> {
    // v0.6: cmac and poly1305 added.
    static A: OnceLock<Atom> = OnceLock::new();
    static B: OnceLock<Atom> = OnceLock::new();
    static C: OnceLock<Atom> = OnceLock::new();
    vec![
        cached_atom(&A, "hmac"),
        cached_atom(&B, "cmac"),
        cached_atom(&C, "poly1305"),
    ]
}

fn public_key_atoms() -> Vec<Atom> {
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
        cached_atom(&A, "ecdh"),
        cached_atom(&B, "ecdsa"),
        cached_atom(&C, "eddsa"),
        // `eddh` (OTP 29): Edwards-curve DH. Backed for x25519 by
        // `crypto:generate_key/compute_key(eddh, x25519)` (generate_key.rs,
        // x25519-dalek, byte-identical to OTP -- see the eddh KAT in
        // `tests/key_agreement_oracle.rs`) and for x448 by the `x448` crate.
        // Both curves are backed on every build; `supports(curves)` lists
        // x25519 and x448 accordingly.
        cached_atom(&I, "eddh"),
        cached_atom(&D, "rsa"),
        cached_atom(&E, "mldsa44"),
        cached_atom(&F, "mldsa65"),
        cached_atom(&G, "mldsa87"),
    ];
    // The optional OpenSSL C backend (ADR 0026) adds DSS/DSA and binary-curve
    // (`ec_gf2m`) support. Advertised ONLY in a `c-openssl` build, and only
    // because DREAM actually backs them there -- never wider than capability.
    if crate::backend::c_openssl_enabled() {
        static DSS: OnceLock<Atom> = OnceLock::new();
        static EC_GF2M: OnceLock<Atom> = OnceLock::new();
        v.push(cached_atom(&DSS, "dss"));
        v.push(cached_atom(&EC_GF2M, "ec_gf2m"));
    }
    // SRP requires OpenSSL's constant-time runtime-sized BIGNUM operations.
    // OTP places the family last.
    if backend::c_openssl_enabled() {
        v.push(cached_atom(&H, "srp"));
    }
    v
}

fn curve_atoms() -> Vec<Atom> {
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
        cached_atom(&A, "secp256r1"),
        cached_atom(&B, "secp384r1"),
        cached_atom(&E, "secp521r1"),
        cached_atom(&F, "secp256k1"),
        cached_atom(&C, "x25519"),
        cached_atom(&D, "ed25519"),
        // X448 is a safe-Rust default (the `x448` crate); advertised on every
        // build, alongside x25519.
        cached_atom(&G, "x448"),
    ];
    // The optional OpenSSL C backend (ADR 0026) adds Ed448 and the brainpool and
    // binary (`sect*`/`c2*`) curves it can actually operate over. Advertised
    // ONLY in a `c-openssl` build. (X448 moved to the safe-Rust default above.)
    if crate::backend::c_openssl_enabled() {
        static ED448: OnceLock<Atom> = OnceLock::new();
        v.push(cached_atom(&ED448, "ed448"));
        for name in crate::backend::backed_ec_curve_names() {
            v.push(name.parse::<Atom>().expect("valid curve atom"));
        }
    }
    v
}

fn rsa_opt_atoms() -> Vec<Atom> {
    // OTP 29.0.5 (probed live, mise-pinned) returns:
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
        .map(|(n, slot)| cached_atom(slot, n))
        .collect();
    if crate::backend::c_openssl_enabled() {
        static X931: OnceLock<Atom> = OnceLock::new();
        let no_padding = options.pop().expect("rsa_no_padding is present");
        options.push(cached_atom(&X931, "rsa_x931_padding"));
        options.push(no_padding);
    }
    options
}

fn kem_atoms() -> Vec<Atom> {
    // ML-KEM (FIPS 203 post-quantum KEM), backed by `crypto:generate_key(mlkem*,
    // [])` + `crypto:encapsulate_key/2` + `crypto:decapsulate_key/3` in
    // `mlkem.rs` (RustCrypto `ml-kem`, byte-exact with OTP 29.0.5 -- see the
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
        cached_atom(&A, "mlkem512"),
        cached_atom(&B, "mlkem768"),
        cached_atom(&C, "mlkem1024"),
    ]
}

fn return_atom_list<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    atoms: Vec<Atom>,
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let mut tail = builder.nil()?;
        for atom in atoms.into_iter().rev() {
            let head = builder.atom(atom)?;
            tail = builder.cons(head, tail)?;
        }
        builder.select(tail)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            let exception = match rejection {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                NativeCallInstallRejection::ForeignCall
                | NativeCallInstallRejection::ArgumentOutOfRange
                | NativeCallInstallRejection::TerminalAlreadyInstalled
                | NativeCallInstallRejection::BackendInvariant
                | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
            };
            call.raise(exception)
                .expect("a rejected algorithm list leaves the exception terminal available")
        }
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_hash_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, hash_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "pubkey_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_pubkey_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, public_key_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "cipher_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_cipher_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, cipher_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "kem_algorithms_nif",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_kem_algorithms_nif_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, kem_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "mac_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_mac_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, mac_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "curve_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_curve_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, curve_atoms())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "rsa_opts_algorithms",
    arity = 0,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_rsa_opts_algorithms_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_atom_list(call, args, rsa_opt_atoms())
}
