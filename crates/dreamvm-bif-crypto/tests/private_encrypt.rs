//! `crypto:private_encrypt/4` + `crypto:public_decrypt/4` -- the RSA legacy pair.
//!
//! This pair is "sign with the private key / recover with the public key" using
//! PKCS#1 v1.5 *encryption-block* padding (block type 1: `0x00 0x01 0xFF.. 0x00
//! || M`). It is the raw RSA primitive, distinct from `sign/4`/`verify/5` which
//! hash the message and prepend a DigestInfo.
//!
//! ## What these tests pin
//!
//! 1. **OTP golden vector (the load-bearing KAT).** RSA block-type-1 padding is
//!    *deterministic* (the padding is all-`0xFF`, not random), so the cipher
//!    bytes are reproducible. We embed a fixed RSA-2048 key `[E, N, D]` and the
//!    exact cipher OTP 29.0.1 produced for `<<"hi">>`, then assert:
//!    a. DREAM's `private_encrypt` produces those same bytes (encoding parity),
//!    b. DREAM's `public_decrypt` of those bytes recovers `<<"hi">>` (cross-VM:
//!    DREAM decrypts what OTP encrypted).
//!
//!    Generated with OTP 29.0.1 (`mise.toml`-pinned):
//!    ```erlang
//!    {[E,N],[E,N,D|_]} = crypto:generate_key(rsa, {2048, 65537}),
//!    crypto:private_encrypt(rsa, <<"hi">>, [E,N,D], rsa_pkcs1_padding).
//!    ```
//!
//! 2. **Self round-trip.** DREAM `private_encrypt` then DREAM `public_decrypt`
//!    on a freshly generated key returns the original message.
//!
//! 3. **Oversized message is `badarg`.** A message longer than the modulus minus
//!    11 bytes cannot be block-type-1 padded.
//!
//! OTP source: `lib/crypto/src/crypto.erl:private_encrypt/4`, `public_decrypt/4`;
//!             `lib/crypto/c_src/pkey.c:pkey_crypt_nif` (`EVP_PKEY_sign` /
//!             `EVP_PKEY_verify_recover`, `RSA_PKCS1_PADDING`).

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn int_term(n: i64) -> Term {
    Term::int(n)
}

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn list(items: Vec<Term>) -> Term {
    let mut acc = nil();
    for item in items.into_iter().rev() {
        acc = cons(item, acc);
    }
    acc
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string must have even length"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn unwrap_term(r: Result<NativeOutcome, Exception>, ctx: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from pubkey BIFs"),
        Err(e) => panic!("{ctx}: exception {:?}", e.value),
    }
}

fn bytes_of(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected binary, got {other:?}"),
    }
}

fn err_reason(r: Result<NativeOutcome, Exception>) -> String {
    match r {
        Err(e) => match e.value.into_repr_owned() {
            ReprOwned::Atom(a) => a.atom().as_str().to_string(),
            ReprOwned::Tuple(parts) if !parts.is_empty() => match parts[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                other => panic!("expected structured reason id atom, got {other:?}"),
            },
            other => panic!("expected atom reason, got {other:?}"),
        },
        Ok(t) => panic!("expected an exception, got Ok({t:?})"),
    }
}

// ---------------------------------------------------------------------------
// Fixed RSA-2048 key + OTP-produced golden cipher (OTP 29.0.1).
//
// rsa_pkcs1_padding block type 1 is deterministic, so the cipher is a stable
// vector. `<<"hi">>` private_encrypt'd under the key below yields CIPHER_HEX.
// ---------------------------------------------------------------------------

const E_HEX: &str = "010001";
const N_HEX: &str = "BDB7E80BBEEC6C71D7FECD6ACACDC51BF3B5F49C5B29A32E7FC7DCDFF81C4862\
13904BAA6DBAF54265785887B64D9981983C27788D5C49FB8262ADE857B3F8A8F\
5284A563C680F02051E9792809FA32ABB26B9CE8877D96314A4C8B4A7C61E90C8\
2E46B5373836DF565B71D21D8DDAFC03B14ABB1855578E60177EA30EFAA8751A3\
ED1B087E954053002EEA0D675D22810CCD696BD1BB9F5EED5CB16131E28C3A827\
56324448BC1CFB8BFDEEEBA0FFCD3965217FE9145CECCB10B38AF546F3AB332EB\
3154C3B3696D57F943D9619C952E266A78B839820A515DAB6C7EEDE796284970\
1328CE65F9A7D632530CA37E59E26A5E5031C63A74B29E4B1F1F2BA9EA5";
const D_HEX: &str = "09A8F896C884EF4CA8ABDFB7C555CEE88A73445E45C20BFE0D21971C8C5C9C4E\
EA2219C836C8233EDB3DD27C2E8B2AFACF4E98CFE99ABE65A110F73BF2634691\
0BD29E5E5FBB08B098A42321A18CFF58E8A8A323620D80332C54EBA74F37A64CC\
6F49C4313E9B7D98D63209B8B47B2D3CC3855CECB016570E971A8D012AE2EAF99\
4DA63AC394D0410BC8EA3333EC74ABAC85F03552D0FAFF14045A87335E592255B\
35DD4C3B4BF483616D8B264411DFF4575E2EB0879342A982AB76C81F89B7318E7\
3425FCE4CE34FA37DD552367F008F0231F565CAE088B47873422A1560F258E555\
4A591A70974399C8E98B8E230079E6630CD5C609E237A51366A4263F101";
const CIPHER_HEX: &str = "07B2BC39232ADA7087C316D73308C241CCABC7B1768E20762775DC7056B0BCC5\
6751CB10A2073C504F64CFF4D692A905087D22BE27293467F39721FE88ABF662\
BAE0C76470672FF23F528F7FA9A6BB6FD8951465FCD45A748ECBE99449233A22\
FFEE63C86F6A46B4C0C1584BED69CD8C6DD4BE040F964672E2F2B5345976312B1\
E0BA23D82022CD2C0D44038966F1E57A1516D19E7BE12427EEC5C0122A05C00F8\
0E7BE973517F3625A9EF3C5EA421F929D975CAAD5A266ACA16B42729E95FB3D4D\
6DFDB436F9ACA670C35834D201A54807D8EEE07B9F3243B7D2D627191EC56498C\
E3D1000ACCBF0F7FD7523C0D04959B85FAC86DA465AA6E796E38271C84CD";

fn priv_key() -> Term {
    list(vec![
        bin_term(unhex(E_HEX)),
        bin_term(unhex(N_HEX)),
        bin_term(unhex(D_HEX)),
    ])
}

fn pub_key() -> Term {
    list(vec![bin_term(unhex(E_HEX)), bin_term(unhex(N_HEX))])
}

fn pkcs1_opts() -> Term {
    list(vec![tuple2(
        atom_term("rsa_padding"),
        atom_term("rsa_pkcs1_padding"),
    )])
}

// ---------------------------------------------------------------------------
// OTP golden vector (the load-bearing KAT)
// ---------------------------------------------------------------------------

#[test]
fn private_encrypt_matches_otp_golden_cipher() {
    // Block-type-1 padding is deterministic: DREAM must produce the exact bytes
    // OTP 29.0.1 produced for the same key + message.
    let tbl = BifTable::new();
    let bif = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let out = unwrap_term(
        tbl.dispatch(
            bif,
            &[
                atom_term("rsa"),
                bin_term(b"hi".to_vec()),
                priv_key(),
                pkcs1_opts(),
            ],
        ),
        "private_encrypt/4 golden",
    );
    assert_eq!(
        bytes_of(out),
        unhex(CIPHER_HEX),
        "DREAM private_encrypt must produce the OTP 29.0.1 block-type-1 cipher byte-for-byte"
    );
}

#[test]
fn public_decrypt_recovers_otp_golden_cipher() {
    // Cross-VM: DREAM's public_decrypt must recover the message that OTP's
    // private_encrypt produced.
    let tbl = BifTable::new();
    let bif = tbl
        .lookup("crypto", "public_decrypt", 4)
        .expect("public_decrypt/4 registered");
    let out = unwrap_term(
        tbl.dispatch(
            bif,
            &[
                atom_term("rsa"),
                bin_term(unhex(CIPHER_HEX)),
                pub_key(),
                pkcs1_opts(),
            ],
        ),
        "public_decrypt/4 golden",
    );
    assert_eq!(
        bytes_of(out),
        b"hi".to_vec(),
        "DREAM public_decrypt must recover the message OTP's private_encrypt signed"
    );
}

// ---------------------------------------------------------------------------
// DREAM self round-trip
// ---------------------------------------------------------------------------

/// Generate a fresh RSA-2048 key pair via `crypto:generate_key`.
fn gen_rsa(tbl: &BifTable) -> (Term, Term) {
    let gen_bif = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let res = unwrap_term(
        tbl.dispatch(
            gen_bif,
            &[atom_term("rsa"), tuple2(int_term(2048), int_term(65537))],
        ),
        "generate_key(rsa, {2048, 65537})",
    );
    match res.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("expected {{Pub, Priv}}, got {other:?}"),
    }
}

#[test]
fn private_encrypt_public_decrypt_round_trip() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = gen_rsa(&tbl);
    let enc = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let dec = tbl
        .lookup("crypto", "public_decrypt", 4)
        .expect("public_decrypt/4 registered");

    let msg = b"the quick brown fox".to_vec();
    let cipher = unwrap_term(
        tbl.dispatch(
            enc,
            &[
                atom_term("rsa"),
                bin_term(msg.clone()),
                priv_key,
                pkcs1_opts(),
            ],
        ),
        "private_encrypt/4 round-trip",
    );
    let recovered = unwrap_term(
        tbl.dispatch(dec, &[atom_term("rsa"), cipher, pub_key, pkcs1_opts()]),
        "public_decrypt/4 round-trip",
    );
    assert_eq!(
        bytes_of(recovered),
        msg,
        "public_decrypt(private_encrypt(M)) must equal M"
    );
}

#[test]
fn round_trip_with_default_empty_options() {
    // An empty option list defaults to rsa_pkcs1_padding (OTP's default).
    let tbl = BifTable::new();
    let (pub_key, priv_key) = gen_rsa(&tbl);
    let enc = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let dec = tbl
        .lookup("crypto", "public_decrypt", 4)
        .expect("public_decrypt/4 registered");

    let msg = b"default padding".to_vec();
    let cipher = unwrap_term(
        tbl.dispatch(
            enc,
            &[atom_term("rsa"), bin_term(msg.clone()), priv_key, nil()],
        ),
        "private_encrypt/4 default opts",
    );
    let recovered = unwrap_term(
        tbl.dispatch(dec, &[atom_term("rsa"), cipher, pub_key, nil()]),
        "public_decrypt/4 default opts",
    );
    assert_eq!(bytes_of(recovered), msg);
}

// ---------------------------------------------------------------------------
// Error cases
// ---------------------------------------------------------------------------

#[test]
fn oversized_message_is_badarg() {
    // RSA-2048 = 256-byte modulus; block type 1 needs >= 11 bytes overhead, so
    // the message ceiling is 245 bytes. 246 bytes cannot be padded.
    let tbl = BifTable::new();
    let enc = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let too_big = vec![0x41u8; 246];
    let reason = err_reason(tbl.dispatch(
        enc,
        &[
            atom_term("rsa"),
            bin_term(too_big),
            priv_key(),
            pkcs1_opts(),
        ],
    ));
    assert_eq!(
        reason, "badarg",
        "a message longer than k-11 must raise badarg"
    );
}

#[test]
fn oaep_padding_is_notsup() {
    // OAEP is meaningless for the sign / verify_recover direction (OTP errors);
    // DREAM rejects it loudly as notsup rather than silently mis-padding.
    let tbl = BifTable::new();
    let enc = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let opts = list(vec![tuple2(
        atom_term("rsa_padding"),
        atom_term("rsa_pkcs1_oaep_padding"),
    )]);
    let reason = err_reason(tbl.dispatch(
        enc,
        &[atom_term("rsa"), bin_term(b"x".to_vec()), priv_key(), opts],
    ));
    assert_eq!(
        reason, "notsup",
        "OAEP padding is not valid for private_encrypt; must be notsup"
    );
}

#[test]
fn public_decrypt_rejects_corrupt_block() {
    // A cipher that does not decrypt to a valid block-type-1 structure is badarg
    // (OpenSSL's RSA_public_decrypt rejects a malformed block).
    let tbl = BifTable::new();
    let dec = tbl
        .lookup("crypto", "public_decrypt", 4)
        .expect("public_decrypt/4 registered");
    let mut corrupt = unhex(CIPHER_HEX);
    corrupt[0] ^= 0xFF; // flip a byte -> structurally invalid recovered block
    let reason = err_reason(tbl.dispatch(
        dec,
        &[atom_term("rsa"), bin_term(corrupt), pub_key(), pkcs1_opts()],
    ));
    assert_eq!(
        reason, "badarg",
        "a corrupt cipher must raise badarg on public_decrypt"
    );
}

#[test]
fn non_rsa_alg_is_structured_badarg() {
    let tbl = BifTable::new();
    let enc = tbl
        .lookup("crypto", "private_encrypt", 4)
        .expect("private_encrypt/4 registered");
    let reason = err_reason(tbl.dispatch(
        enc,
        &[
            atom_term("ecdsa"),
            bin_term(b"x".to_vec()),
            priv_key(),
            pkcs1_opts(),
        ],
    ));
    assert_eq!(
        reason, "badarg",
        "a non-rsa algorithm must retain OTP's pkey.c badarg"
    );
}
