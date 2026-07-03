//! Differential test: `public_key:pem_decode/1` cipher-info shape for PKCS#8
//! PBES2-encrypted entries.
//!
//! OTP 29.0.1 returns the cipher-info tuple as:
//!
//!   `{CipherName, #'PBES2-params'{}}`
//!
//! where `CipherName` is a charlist (e.g. `"AES-256-CBC"`) and the second
//! element is the decoded PBES2-params ASN.1 record:
//!
//! ```text
//! {'PBES2-params',
//!   {'PBES2-params_keyDerivationFunc', {1,2,840,113549,1,5,12},
//!     {'PBKDF2-params',
//!       {specified, <<Salt>>},
//!       IterCount,
//!       asn1_NOVALUE,
//!       {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}}},
//!   {'PBES2-params_encryptionScheme', EncOid,
//!     {asn1_OPENTYPE, <<4, IvLen, IV...>>}}}
//! ```
//!
//! DREAM previously returned `{<<CipherName>>, <<FullEncPkiDer>>}` (both
//! binaries), which is a DREAM-internal form invisible to OTP-originated code
//! that destructures the cipher-info tuple.
//!
//! ## Fixture provenance
//!
//! `tests/fixtures/pubkey_sweep/pkcs8_enc_aes256_sha256.pem`: RSA 2048-bit key
//! encrypted with PBES2 AES-256-CBC + PBKDF2-HMAC-SHA256, generated with
//! `openssl genrsa 2048 | openssl pkcs8 -topk8 -v2 aes-256-cbc -v2prf
//! hmacWithSHA256 -passout pass:testpassword`. Verified against OTP 29.0.1.
//!
//! `tests/fixtures/pubkey_sweep/pkcs8_enc_aes128_sha1.pem`: AES-128-CBC with
//! PBKDF2-HMAC-SHA256 (openssl 3.x default even without explicit `-v2prf`
//! flag), `passout pass:testpass128`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn unwrap_term(r: Result<NativeOutcome, Exception>, ctx: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(other) => panic!("{ctx}: unexpected NativeOutcome: {other:?}"),
        Err(e) => panic!("{ctx}: exception: {:?}", e.value),
    }
}

/// Read a `ReprOwned::Tuple` out of a `Term`, panic on mismatch.
fn assert_tuple(t: Term, expected_len: usize, ctx: &str) -> Vec<Term> {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) => {
            assert_eq!(
                v.len(),
                expected_len,
                "{ctx}: expected {expected_len}-tuple, got {}-tuple",
                v.len()
            );
            v
        }
        other => panic!("{ctx}: expected tuple, got {other:?}"),
    }
}

/// Assert a `Term` is a specific atom.
fn assert_atom(t: Term, expected: &str, ctx: &str) {
    match t.into_repr_owned() {
        ReprOwned::Atom(a) => assert_eq!(
            a.atom().as_str(),
            expected,
            "{ctx}: expected atom {expected:?}"
        ),
        other => panic!("{ctx}: expected atom {expected:?}, got {other:?}"),
    }
}

/// Assert a `Term` is an OID tuple `{A, B, C, ...}` equal to a given arc slice.
fn assert_oid_tuple(t: Term, expected_arcs: &[u64], ctx: &str) {
    let fields = match t.into_repr_owned() {
        ReprOwned::Tuple(v) => v,
        other => panic!("{ctx}: expected OID tuple, got {other:?}"),
    };
    assert_eq!(
        fields.len(),
        expected_arcs.len(),
        "{ctx}: OID arc count mismatch: got {} arcs, want {}",
        fields.len(),
        expected_arcs.len()
    );
    for (i, (f, &want)) in fields.into_iter().zip(expected_arcs.iter()).enumerate() {
        match f.into_repr_owned() {
            ReprOwned::Int(n) => assert_eq!(
                n as u64, want,
                "{ctx}: arc[{i}] mismatch: got {n}, want {want}"
            ),
            other => panic!("{ctx}: arc[{i}] is not an int: {other:?}"),
        }
    }
}

/// Assert a `Term` is a proper charlist whose bytes equal `expected_str`.
fn assert_charlist(t: Term, expected_str: &str, ctx: &str) {
    let mut chars: Vec<u8> = Vec::new();
    let mut cur = t;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(head, tail) => {
                match head.into_repr_owned() {
                    ReprOwned::Int(n) if (0..=0x10FFFF).contains(&n) => {
                        // Latin-1 / ASCII charlist elements.
                        chars.push(n as u8);
                    }
                    other => panic!("{ctx}: charlist head is not a codepoint int: {other:?}"),
                }
                cur = tail;
            }
            ReprOwned::Nil => break,
            other => panic!("{ctx}: not a proper list: {other:?}"),
        }
    }
    let got = String::from_utf8_lossy(&chars);
    assert_eq!(
        got, expected_str,
        "{ctx}: charlist content mismatch: got {got:?}, want {expected_str:?}"
    );
}

/// Assert a `Term` is `{asn1_OPENTYPE, <<Bytes>>}` and return the bytes.
fn assert_opentype_binary(t: Term, ctx: &str) -> Vec<u8> {
    let fields = assert_tuple(t, 2, ctx);
    let mut it = fields.into_iter();
    assert_atom(it.next().unwrap(), "asn1_OPENTYPE", ctx);
    match it.next().unwrap().into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("{ctx}: asn1_OPENTYPE inner is not binary: {other:?}"),
    }
}

/// Call `public_key:pem_decode/1` via BifTable.
fn call_pem_decode(bif_table: &BifTable, pem_bytes: Vec<u8>) -> Term {
    let bif_ref = bif_table
        .lookup("public_key", "pem_decode", 1)
        .expect("public_key:pem_decode/1 must be registered");
    unwrap_term(
        bif_table.dispatch(bif_ref, &[bin_term(pem_bytes)]),
        "pem_decode/1",
    )
}

/// Extract the single entry from `[Entry]` (the list returned by pem_decode).
fn single_entry(list_term: Term, ctx: &str) -> Term {
    match list_term.into_repr_owned() {
        ReprOwned::Cons(head, tail) => match tail.into_repr_owned() {
            ReprOwned::Nil => head,
            _ => panic!("{ctx}: expected exactly 1 entry"),
        },
        other => panic!("{ctx}: expected a non-empty list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// OTP 29.0.1-verified OID arcs
// ---------------------------------------------------------------------------

// id-PBKDF2 = 1.2.840.113549.1.5.12
const PBKDF2_OID: &[u64] = &[1, 2, 840, 113549, 1, 5, 12];
// id-hmacWithSHA256 = 1.2.840.113549.2.9
const HMAC_SHA256_OID: &[u64] = &[1, 2, 840, 113549, 2, 9];
// id-aes256-CBC = 2.16.840.1.101.3.4.1.42
const AES256_CBC_OID: &[u64] = &[2, 16, 840, 1, 101, 3, 4, 1, 42];
// id-aes128-CBC = 2.16.840.1.101.3.4.1.2
const AES128_CBC_OID: &[u64] = &[2, 16, 840, 1, 101, 3, 4, 1, 2];

/// DER NULL: tag 0x05, length 0x00. Used as parameters for HMAC-SHA* PRF.
const DER_NULL: &[u8] = &[0x05, 0x00];

// ---------------------------------------------------------------------------
// Core assertion: validate the PBES2-params record shape.
//
// OTP 29.0.1 probe (from `public_key:pem_decode/1`) yields:
//
//   {'PBES2-params',
//     {'PBES2-params_keyDerivationFunc', {1,2,840,113549,1,5,12},
//       {'PBKDF2-params',
//         {specified, <<Salt>>},
//         IterCount,
//         asn1_NOVALUE,
//         {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}}},
//     {'PBES2-params_encryptionScheme', EncOid,
//       {asn1_OPENTYPE, <<4, IvLen, IV...>>}}}
// ---------------------------------------------------------------------------

struct Pbes2Shape<'a> {
    prf_oid: &'a [u64],
    enc_oid: &'a [u64],
    salt_len: usize,
    iter_count: i64,
    iv_len: usize,
}

/// Assert the full PBES2-params record shape produced by DREAM's `pem_decode/1`
/// matches OTP 29.0.1.
fn assert_pbes2_params(pbes2_term: Term, shape: &Pbes2Shape<'_>) {
    // Top: {'PBES2-params', KdfFunc, EncScheme}
    let pbes2 = assert_tuple(pbes2_term, 3, "'PBES2-params' record must be a 3-tuple");
    let mut it = pbes2.into_iter();
    assert_atom(it.next().unwrap(), "PBES2-params", "PBES2-params tag");
    let kdf_func = it.next().unwrap();
    let enc_scheme = it.next().unwrap();

    // KeyDerivationFunc: {'PBES2-params_keyDerivationFunc', {1,2,840,113549,1,5,12}, PBKDF2-params}
    let kdf = assert_tuple(kdf_func, 3, "PBES2-params_keyDerivationFunc");
    let mut kdf_it = kdf.into_iter();
    assert_atom(
        kdf_it.next().unwrap(),
        "PBES2-params_keyDerivationFunc",
        "KdfFunc tag",
    );
    assert_oid_tuple(
        kdf_it.next().unwrap(),
        PBKDF2_OID,
        "KdfFunc OID must be id-PBKDF2",
    );
    let pbkdf2_params = kdf_it.next().unwrap();

    // PBKDF2-params: {'PBKDF2-params', {specified, <<Salt>>}, IterCount, asn1_NOVALUE, PRF}
    let pb = assert_tuple(pbkdf2_params, 5, "PBKDF2-params");
    let mut pb_it = pb.into_iter();
    assert_atom(pb_it.next().unwrap(), "PBKDF2-params", "PBKDF2-params tag");

    // salt: {specified, <<Salt>>}
    let salt_choice = pb_it.next().unwrap();
    let sc = assert_tuple(salt_choice, 2, "salt CHOICE");
    let mut sc_it = sc.into_iter();
    assert_atom(sc_it.next().unwrap(), "specified", "salt CHOICE tag");
    let salt_bin = sc_it.next().unwrap();
    match salt_bin.into_repr_owned() {
        ReprOwned::Binary(b) => assert_eq!(
            b.len(),
            shape.salt_len,
            "salt length mismatch: got {}, want {}",
            b.len(),
            shape.salt_len
        ),
        other => panic!("salt binary: expected Binary, got {other:?}"),
    }

    // iterationCount
    match pb_it.next().unwrap().into_repr_owned() {
        ReprOwned::Int(n) => assert_eq!(
            n, shape.iter_count,
            "iterationCount mismatch: got {n}, want {}",
            shape.iter_count
        ),
        other => panic!("iterationCount: expected Int, got {other:?}"),
    }

    // keyLength: asn1_NOVALUE (optional field absent in OTP's encoding)
    assert_atom(
        pb_it.next().unwrap(),
        "asn1_NOVALUE",
        "keyLength must be asn1_NOVALUE",
    );

    // prf: {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}
    let prf = assert_tuple(pb_it.next().unwrap(), 3, "PBKDF2-params_prf");
    let mut prf_it = prf.into_iter();
    assert_atom(prf_it.next().unwrap(), "PBKDF2-params_prf", "PRF tag");
    assert_oid_tuple(prf_it.next().unwrap(), shape.prf_oid, "PRF OID");
    let prf_params = assert_opentype_binary(prf_it.next().unwrap(), "PRF parameters");
    assert_eq!(
        prf_params, DER_NULL,
        "PRF parameters must be DER NULL {{5,0}}"
    );

    // EncryptionScheme: {'PBES2-params_encryptionScheme', EncOid, {asn1_OPENTYPE, <<4, IvLen, IV...>>}}
    let enc = assert_tuple(enc_scheme, 3, "PBES2-params_encryptionScheme");
    let mut enc_it = enc.into_iter();
    assert_atom(
        enc_it.next().unwrap(),
        "PBES2-params_encryptionScheme",
        "EncScheme tag",
    );
    assert_oid_tuple(enc_it.next().unwrap(), shape.enc_oid, "EncScheme OID");

    let iv_der = assert_opentype_binary(enc_it.next().unwrap(), "EncScheme IV params");
    // IV is wrapped in an OCTET STRING TLV: 0x04, len, IV bytes.
    assert!(
        !iv_der.is_empty() && iv_der[0] == 0x04,
        "IV parameters must start with OCTET STRING tag 0x04"
    );
    let iv_len_byte = iv_der.get(1).copied().unwrap_or(0) as usize;
    assert_eq!(
        iv_len_byte, shape.iv_len,
        "IV length mismatch: DER says {iv_len_byte}, want {}",
        shape.iv_len
    );
    assert_eq!(
        iv_der.len(),
        2 + shape.iv_len,
        "IV DER blob total length mismatch"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `pem_decode/1` on a PBES2-encrypted PKCS#8 entry must return the cipher-info
/// as `{CipherName_charlist, #'PBES2-params'{}}`, matching OTP 29.0.1.
///
/// Verified against OTP 29.0.1:
///   `public_key:pem_decode(PemBin)` ->
///   `[{'PrivateKeyInfo', <<EncData>>, {"AES-256-CBC", #'PBES2-params'{...}}}]`
///
/// This test FAILS before the fix (DREAM returns `{<<Binary>>, <<Binary>>}`)
/// and PASSES after (DREAM returns `{Charlist, #'PBES2-params'{...}}`).
#[test]
fn pem_decode_pbes2_cipher_info_matches_otp_aes256_sha256() {
    let fixture = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pubkey_sweep/pkcs8_enc_aes256_sha256.pem"),
    )
    .expect("read pkcs8_enc_aes256_sha256.pem fixture");

    let bif_table = BifTable::new();
    let list = call_pem_decode(&bif_table, fixture);

    // pem_decode returns a list with one entry.
    let entry = single_entry(list, "pem_decode result");
    let entry_fields = assert_tuple(entry, 3, "pem entry");
    let mut ef = entry_fields.into_iter();

    // field 1: tag atom 'PrivateKeyInfo'
    assert_atom(ef.next().unwrap(), "PrivateKeyInfo", "entry tag");

    // field 2: encrypted data binary (ciphertext, not the inner PrivateKeyInfo DER)
    match ef.next().unwrap().into_repr_owned() {
        ReprOwned::Binary(b) => assert!(
            !b.is_empty(),
            "encrypted data field must be a non-empty binary"
        ),
        other => panic!("encrypted data field: expected Binary, got {other:?}"),
    }

    // field 3: {CipherName_charlist, #'PBES2-params'{}}
    let cipher_info = assert_tuple(ef.next().unwrap(), 2, "cipher_info");
    let mut ci = cipher_info.into_iter();

    // CipherName must be a charlist "AES-256-CBC", NOT a binary.
    assert_charlist(ci.next().unwrap(), "AES-256-CBC", "cipher name");

    // Second element is the PBES2-params record.
    assert_pbes2_params(
        ci.next().unwrap(),
        &Pbes2Shape {
            prf_oid: HMAC_SHA256_OID,
            enc_oid: AES256_CBC_OID,
            salt_len: 16,
            iter_count: 2048,
            iv_len: 16,
        },
    );
}

/// Same check for an AES-128-CBC / HMAC-SHA256 PBES2 entry.
///
/// Verified against OTP 29.0.1: cipher_info is `{"AES-128-CBC", #'PBES2-params'{...}}`.
#[test]
fn pem_decode_pbes2_cipher_info_matches_otp_aes128_sha256() {
    let fixture = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pubkey_sweep/pkcs8_enc_aes128_sha1.pem"),
    )
    .expect("read pkcs8_enc_aes128_sha1.pem fixture");

    let bif_table = BifTable::new();
    let list = call_pem_decode(&bif_table, fixture);

    let entry = single_entry(list, "pem_decode result");
    let entry_fields = assert_tuple(entry, 3, "pem entry");
    let mut ef = entry_fields.into_iter();

    assert_atom(ef.next().unwrap(), "PrivateKeyInfo", "entry tag");
    match ef.next().unwrap().into_repr_owned() {
        ReprOwned::Binary(b) => assert!(!b.is_empty(), "encrypted data must be non-empty"),
        other => panic!("encrypted data: expected Binary, got {other:?}"),
    }

    let cipher_info = assert_tuple(ef.next().unwrap(), 2, "cipher_info");
    let mut ci = cipher_info.into_iter();

    assert_charlist(ci.next().unwrap(), "AES-128-CBC", "cipher name");
    assert_pbes2_params(
        ci.next().unwrap(),
        &Pbes2Shape {
            prf_oid: HMAC_SHA256_OID,
            enc_oid: AES128_CBC_OID,
            salt_len: 16,
            iter_count: 2048,
            iv_len: 16,
        },
    );
}
