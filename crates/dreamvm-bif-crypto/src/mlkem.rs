//! ML-KEM (FIPS 203): the post-quantum Key Encapsulation Mechanism.
//!
//! Backs three `crypto:*` operations for the `mlkem512` / `mlkem768` /
//! `mlkem1024` parameter sets:
//!
//! ```erlang
//! crypto:generate_key(mlkem768, [])        -> {EncapKey, ExpandedDecapKey}
//! crypto:encapsulate_key(mlkem768, EncapKey) -> {SharedSecret, Ciphertext}
//! crypto:decapsulate_key(mlkem768, DecapKey, Ciphertext) -> SharedSecret
//! ```
//!
//! ## OTP semantics (OTP 29.0.1)
//!
//! - `generate_key/2` (the `/3` form with `PrivKeyIn = undefined`) returns
//!   `{PublicKey, PrivKey}` where `PublicKey` is the raw FIPS 203 *encapsulation
//!   key* (`ek`) and `PrivKey` is the raw FIPS 203 *expanded decapsulation key*
//!   (`dk`). The `Params` argument is the empty list `[]` (matched by the
//!   `generate_key(Type, [], PrivKey)` clause, which dispatches to
//!   `evp_generate_key_nif`).
//! - `encapsulate_key/2` returns `{Secret, EncapSecret}`, the 32-byte shared
//!   secret first, then the ciphertext. The operation is
//!   randomized (no seed argument), so encapsulation is verified by round-trip
//!   plus a deterministic FIPS 203 KAT in tests.
//! - `decapsulate_key/3` returns the 32-byte `Secret`, fully deterministic
//!   including FIPS 203 implicit rejection. This is the differential KAT
//!   anchor: DREAM's RustCrypto `ml-kem` decapsulation reproduces the exact
//!   shared-secret bytes OTP/OpenSSL produced for the same `(dk, ct)` pair.
//!
//! ## Scheduling
//!
//! OTP 29.0.1 registers `evp_generate_key_nif`, `encapsulate_key_nif`, and
//! `decapsulate_key_nif` as ordinary NIFs (flags `0`). None of their EVP
//! implementations reschedules itself onto a dirty CPU scheduler. DREAM keeps
//! the same split: binary-shape and fixed-width key decoding, key generation,
//! encapsulation, and decapsulation all finish in the calling scheduler slot.
//! They never consume blocking-pool admission and have no trap-cancellation
//! boundary. The `200` reduction descriptor is an admission charge, not an
//! interruptible continuation.
//!
//! This differs from RSA prime generation and thresholded PBKDF2, for which OTP
//! explicitly schedules dirty CPU work and DREAM parks the process on its
//! bounded worker pool. If OTP changes the ML-KEM entry flags or introduces an
//! internal threshold, this scheduling choice must be reviewed against that
//! pinned source rather than inferred from the algorithm family.
//!
//! ## Byte layout (verified against OTP 29.0.1)
//!
//! OTP emits the *raw FIPS 203 byte encodings* (no DER/PKCS#8 wrapper):
//!
//! | Variant     | ek (pub) | dk (priv, expanded) | ct   | ss |
//! |-------------|----------|---------------------|------|----|
//! | `mlkem512`  | 800      | 1632                | 768  | 32 |
//! | `mlkem768`  | 1184     | 2400                | 1088 | 32 |
//! | `mlkem1024` | 1568     | 3168                | 1568 | 32 |
//!
//! The expanded `dk` layout is `dk_pke || ek || H(ek) || z`; the embedded `ek`
//! is byte-identical to the standalone public key (confirmed empirically and in
//! `tests/mlkem_kat.rs`). RustCrypto's `ml-kem`
//! [`ExpandedKeyEncoding::to_expanded_bytes`]/[`from_expanded_bytes`] produce
//! and consume exactly this format, so DREAM's keys round-trip with OTP's
//! byte-for-byte.
//!
//! ## Crate choice
//!
//! RustCrypto `ml-kem` is a pure-Rust, audited FIPS 203 implementation.
//! ML-KEM is security-critical; a hand-rolled KEM would be worse than an honest
//! `notsup`. The expanded-key encoding is `#[deprecated]` upstream (RustCrypto
//! prefers 64-byte seeds), but OTP/OpenSSL use the expanded form on the wire, so
//! DREAM must too for interop. The `#[allow(deprecated)]` annotations below are
//! that deliberate, byte-compat-driven choice, not an oversight.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use ml_kem::array::Array;
// `Kem` brings `generate_keypair`, `Encapsulate` brings `encapsulate`,
// `Decapsulate` brings `decapsulate_slice`, `KeyExport` brings `to_bytes`, and
// `ExpandedKeyEncoding` the FIPS 203 expanded dk form OTP uses (deprecated
// upstream in favour of seeds; required for byte-exact OTP interop).
#[allow(deprecated)]
use ml_kem::ExpandedKeyEncoding;
use ml_kem::kem::{Decapsulate, Encapsulate, Kem, KeyExport};

use crate::hash::{atom_badarg, atom_notsup};

/// The ML-KEM parameter set requested by the `Type` atom.
#[derive(Clone, Copy)]
enum Variant {
    MlKem512,
    MlKem768,
    MlKem1024,
}

impl Variant {
    /// Map a `Type` atom string to a parameter set. Only the three ML-KEM
    /// atoms OTP advertises in `crypto:supports(kems)` are recognised.
    fn from_atom(name: &str) -> Option<Self> {
        match name {
            "mlkem512" => Some(Variant::MlKem512),
            "mlkem768" => Some(Variant::MlKem768),
            "mlkem1024" => Some(Variant::MlKem1024),
            _ => None,
        }
    }
}

/// Pull raw bytes out of a binary `Term`, or `error:badarg` for any non-binary.
fn binary_bytes(t: &Term) -> Result<Vec<u8>, Exception> {
    match t.view() {
        ReprView::Binary(b) => Ok(b.to_vec()),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

// ---------------------------------------------------------------------------
// Per-variant operations.
//
// The three parameter sets are distinct concrete types (`ml_kem::ml_kem_768::*`
// etc.), not values of one generic, and the cross-crate trait bounds needed to
// write a single generic function are unwieldy. With exactly three variants,
// concrete code generated per-module by a small macro is both more readable and
// more robust than fighting the type system -- three honest arms beat a
// premature generic (see the simplicity discipline).
//
// `generate`     -> {EncapKey, ExpandedDecapKey}  (FIPS 203 raw ek / expanded dk)
// `encapsulate`  -> {Secret, EncapSecret}         (32-byte ss, then ciphertext)
// `decapsulate`  -> Secret                        (deterministic, incl. implicit reject)
// ---------------------------------------------------------------------------

macro_rules! mlkem_ops {
    ($module:ident, $kem:ty) => {{
        use ml_kem::$module::{DecapsulationKey, EncapsulationKey};

        // generate_key(mlkem*, []) -> {ek, expanded_dk}
        fn generate() -> Term {
            let (dk, ek) = <$kem>::generate_keypair();
            // Public key: raw FIPS 203 encapsulation key (ek).
            let pub_bytes = ek.to_bytes().to_vec();
            // Private key: raw FIPS 203 *expanded* decapsulation key. OTP/OpenSSL
            // emit the expanded form; the seed form (64 bytes) would not match.
            #[allow(deprecated)]
            let priv_bytes = dk.to_expanded_bytes().to_vec();
            Term::tuple(vec![Term::binary(pub_bytes), Term::binary(priv_bytes)])
        }

        // encapsulate_key(mlkem*, ek) -> {ss, ct}
        fn encapsulate(pub_bytes: &[u8]) -> Result<Term, Exception> {
            // Rebuild ek from raw bytes. Wrong-length / invalid key is badarg
            // (DREAM's crypto convention; OTP's OpenSSL 3-tuple is not portable).
            // The annotated `Key<EncapsulationKey>` fixes the Array length so
            // `try_from` rejects a wrong-size slice up front.
            let key_arr: ml_kem::Key<EncapsulationKey> =
                Array::try_from(pub_bytes).map_err(|_| badarg())?;
            let ek = EncapsulationKey::new(&key_arr).map_err(|_| badarg())?;
            let (ct, ss) = ek.encapsulate();
            // OTP spec order: {Secret, EncapSecret}.
            Ok(Term::tuple(vec![
                Term::binary(ss.to_vec()),
                Term::binary(ct.to_vec()),
            ]))
        }

        // decapsulate_key(mlkem*, expanded_dk, ct) -> ss
        fn decapsulate(priv_bytes: &[u8], ct_bytes: &[u8]) -> Result<Term, Exception> {
            #[allow(deprecated)]
            let dk_arr: ml_kem::ExpandedDecapsulationKey<$kem> =
                Array::try_from(priv_bytes).map_err(|_| badarg())?;
            #[allow(deprecated)]
            let dk = DecapsulationKey::from_expanded_bytes(&dk_arr).map_err(|_| badarg())?;
            // Decapsulate straight from raw ciphertext bytes (length-checked).
            let ss = dk.decapsulate_slice(ct_bytes).map_err(|_| badarg())?;
            Ok(Term::binary(ss.to_vec()))
        }

        (
            generate as fn() -> Term,
            encapsulate as fn(&[u8]) -> Result<Term, Exception>,
            decapsulate as fn(&[u8], &[u8]) -> Result<Term, Exception>,
        )
    }};
}

/// Resolve a variant to its three concrete operation functions.
type Ops = (
    fn() -> Term,
    fn(&[u8]) -> Result<Term, Exception>,
    fn(&[u8], &[u8]) -> Result<Term, Exception>,
);

fn ops_for(variant: Variant) -> Ops {
    match variant {
        Variant::MlKem512 => mlkem_ops!(ml_kem_512, ml_kem::MlKem512),
        Variant::MlKem768 => mlkem_ops!(ml_kem_768, ml_kem::MlKem768),
        Variant::MlKem1024 => mlkem_ops!(ml_kem_1024, ml_kem::MlKem1024),
    }
}

fn generate_key(variant: Variant) -> Term {
    (ops_for(variant).0)()
}

fn encapsulate_key(variant: Variant, pub_bytes: &[u8]) -> Result<Term, Exception> {
    (ops_for(variant).1)(pub_bytes)
}

fn decapsulate_key(
    variant: Variant,
    priv_bytes: &[u8],
    ct_bytes: &[u8],
) -> Result<Term, Exception> {
    (ops_for(variant).2)(priv_bytes, ct_bytes)
}

// ---------------------------------------------------------------------------
// Dispatch entry points (called from generate_key.rs / a new BIF below)
// ---------------------------------------------------------------------------

/// `crypto:generate_key(mlkem*, [])` -- dispatched from `generate_key.rs` when
/// the `Type` atom is an ML-KEM parameter set. `params` must be the empty list
/// `[]` (OTP's `generate_key(Type, [], PrivKey)` clause); anything else is
/// `error:badarg`.
pub(crate) fn dispatch_generate(type_atom: &str, params: &Term) -> Result<Term, Exception> {
    let variant = Variant::from_atom(type_atom)
        .ok_or_else(|| Exception::error(Term::atom(atom_notsup().clone())))?;
    // OTP matches the `[]` params clause; a non-empty / non-list params is badarg.
    if !matches!(params.view(), ReprView::Nil) {
        return Err(badarg());
    }
    Ok(generate_key(variant))
}

/// `crypto:encapsulate_key(Type, OthersPublicKey)`.
///
/// OTP source: `lib/crypto/src/crypto.erl:encapsulate_key/2`. Returns
/// `{Secret, EncapSecret}` (shared secret first, ciphertext second).
///
/// # Errors
///
/// Raises `error:badarg` when `Type` is not an atom or the peer public key is
/// not a binary of the parameter set's encapsulation-key length, and
/// `error:notsup` for a parameter set this build does not carry. Malformed key
/// material is always an exception, never a panic.
#[dreamvm_bif_macro::bif(module = "crypto", name = "encapsulate_key", arity = 2, cost = 200)]
pub fn bif_encapsulate_key_2(type_term: Term, others_pub: Term) -> Result<Term, Exception> {
    let type_atom = match type_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(badarg()),
    };
    let variant = Variant::from_atom(&type_atom)
        .ok_or_else(|| Exception::error(Term::atom(atom_notsup().clone())))?;
    let pub_bytes = binary_bytes(&others_pub)?;
    encapsulate_key(variant, &pub_bytes)
}

/// `crypto:decapsulate_key(Type, MyPrivKey, EncapSecret)`.
///
/// OTP source: `lib/crypto/src/crypto.erl:decapsulate_key/3`. Returns the
/// 32-byte `Secret`, deterministic including FIPS 203 implicit rejection.
///
/// # Errors
///
/// Raises `error:badarg` when `Type` is not an atom, or when the private key or
/// ciphertext is not a binary of the parameter set's length, and
/// `error:notsup` for a parameter set this build does not carry. FIPS 203
/// implicit rejection is a normal return value, not an error: a ciphertext that
/// does not decapsulate yields a deterministic secret.
#[dreamvm_bif_macro::bif(module = "crypto", name = "decapsulate_key", arity = 3, cost = 200)]
pub fn bif_decapsulate_key_3(
    type_term: Term,
    my_priv: Term,
    encap_secret: Term,
) -> Result<Term, Exception> {
    let type_atom = match type_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(badarg()),
    };
    let variant = Variant::from_atom(&type_atom)
        .ok_or_else(|| Exception::error(Term::atom(atom_notsup().clone())))?;
    let priv_bytes = binary_bytes(&my_priv)?;
    let ct_bytes = binary_bytes(&encap_secret)?;
    decapsulate_key(variant, &priv_bytes, &ct_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(t: &Term) -> Vec<u8> {
        match t.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!("expected binary"),
        }
    }

    /// generate -> encapsulate -> decapsulate produces a matching shared secret,
    /// with the FIPS 203 byte sizes OTP emits, for all three parameter sets.
    #[test]
    fn roundtrip_all_variants() {
        // (atom, ek, dk, ct, ss) sizes from FIPS 203 / OTP 29.0.1.
        let cases = [
            ("mlkem512", 800usize, 1632usize, 768usize),
            ("mlkem768", 1184, 2400, 1088),
            ("mlkem1024", 1568, 3168, 1568),
        ];
        for (atom, ek_len, dk_len, ct_len) in cases {
            let v = Variant::from_atom(atom).unwrap();
            let kp = generate_key(v);
            let ReprView::Tuple(parts) = kp.view() else {
                panic!("keypair tuple");
            };
            let ek = bin(&parts[0]);
            let dk = bin(&parts[1]);
            assert_eq!(ek.len(), ek_len, "{atom} ek size");
            assert_eq!(dk.len(), dk_len, "{atom} dk size");
            // Expanded dk embeds ek at offset dk_pke_len; the trailing copy of
            // ek must equal the standalone public key (FIPS 203 layout).
            let dk_pke_len = dk_len - ek_len - 64;
            assert_eq!(
                &dk[dk_pke_len..dk_pke_len + ek_len],
                &ek[..],
                "{atom} embedded ek"
            );

            let enc = encapsulate_key(v, &ek).unwrap();
            let ReprView::Tuple(enc_parts) = enc.view() else {
                panic!("encap tuple");
            };
            let ss = bin(&enc_parts[0]);
            let ct = bin(&enc_parts[1]);
            assert_eq!(ss.len(), 32, "{atom} secret size");
            assert_eq!(ct.len(), ct_len, "{atom} ciphertext size");

            let ss2 = decapsulate_key(v, &dk, &ct).unwrap();
            assert_eq!(bin(&ss2), ss, "{atom} roundtrip shared secret");
        }
    }

    /// Malformed key / ciphertext material is `error:badarg`, never a panic.
    #[test]
    fn malformed_inputs_are_badarg() {
        let v = Variant::MlKem768;
        assert!(encapsulate_key(v, &[0u8; 8]).is_err());
        let (_pub, dk) = {
            let kp = generate_key(v);
            let ReprView::Tuple(p) = kp.view() else {
                panic!()
            };
            (bin(&p[0]), bin(&p[1]))
        };
        assert!(decapsulate_key(v, &dk, &[0u8; 8]).is_err());
        assert!(decapsulate_key(v, &[0u8; 8], &[0u8; 1088]).is_err());
    }

    /// Unknown ML-KEM atom is not a variant.
    #[test]
    fn unknown_atom_rejected() {
        assert!(Variant::from_atom("mlkem999").is_none());
        assert!(Variant::from_atom("kyber768").is_none());
    }

    /// generate_key dispatch: `[]` params accepted, non-empty rejected.
    #[test]
    fn generate_dispatch_params() {
        let ok = dispatch_generate("mlkem768", &Term::nil());
        assert!(ok.is_ok());
        let bad = dispatch_generate("mlkem768", &Term::int(0));
        assert!(bad.is_err());
    }
}
