//! Differential tests for the legacy PBES2 PKCS#8 encryption schemes DREAM
//! previously raised `notsup` for: **AES-192-CBC** and **DES-EDE3-CBC**.
//!
//! OTP 29 exposes both (a standard OpenSSL-linked build's `public_key:
//! pem_entry_decode/2` decrypts them), so they are a genuine v0.7-parity
//! residual. Fixtures were generated with `openssl pkcs8 -topk8 -v2
//! {aes-192-cbc,des-ede3-cbc} -v2prf hmacWithSHA256` over one RSA-2048 key and
//! confirmed to decrypt on OTP 29.0.1 to a single shared modulus (the
//! differential anchor). DREAM's PBES2 PBKDF2-HMAC-SHA256 derive + block-cipher
//! CBC decrypt + PKCS#7 unpad must recover the byte-identical inner key.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};

const AES192_PEM: &str = include_str!("fixtures/pubkey_sweep/pkcs8_enc_aes192_sha256.pem");
const DES3_PEM: &str = include_str!("fixtures/pubkey_sweep/pkcs8_enc_des3_sha256.pem");

/// The RSA modulus (uppercase hex) OTP 29.0.1 recovers from BOTH fixtures with
/// password "secretpassword" (both wrap the same key).
const SHARED_MODULUS_HEX: &str = "92490512751697561D2B67C3C2F22197933EE943EE6A7261F61BD09F0AD7AD999C669D6E4434B7854AFCC48CA2A53D9597DDF08A455D79BDBF87E06D87B3ED3CEF0BE1A88946890579CA2674CE8AA2E68A57AF6F1B8E44E9B8A474FF32D890EA1433167BF402DB31CCEF52FB7324356DB35BB1FCD2ADFD4D594C55BD81920EE31283C7866F7CB36B01A66DA64A602BD9F750B9BD889503CE073B388A2EC76937F67374BFF36C330F2CE0B6B0B89BF386EF1B203DA38FB5C1313E543C8465A2B0C6963204A1483DB41B609D2556D6442738144B9E36D5807CE0F82F96B9E95FC39AE4EE718660FFE1384BE6E9BA8D40C37FDF778686FEC3ED8D2BBEF0E0534C2B";

fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Result<Term, Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("public_key BIFs are synchronous"),
    })
}

fn call(table: &BifTable, module: &str, name: &str, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup(module, name, args.len() as u32)
        .unwrap_or_else(|| panic!("{module}:{name}/{} must be registered", args.len()));
    unwrap_term(table.dispatch(bif_ref, args))
}

fn int_term_to_hex(t: &Term) -> String {
    let bytes = match t.view() {
        ReprView::BigInt(n) => n.to_bytes_be().1,
        ReprView::Int(n) => {
            let mut b = (n as u128).to_be_bytes().to_vec();
            while b.first() == Some(&0) {
                b.remove(0);
            }
            b
        }
        other => panic!("expected integer term, got {other:?}"),
    };
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn first_entry(table: &BifTable, pem: &str) -> Term {
    let entries = call(
        table,
        "public_key",
        "pem_decode",
        &[Term::binary(pem.as_bytes().to_vec())],
    )
    .expect("pem_decode");
    match entries.view() {
        ReprView::Cons(h, _) => h.clone(),
        other => panic!("pem_decode returned no entries: {other:?}"),
    }
}

fn decode_modulus(table: &BifTable, pem: &str) -> String {
    let entry = first_entry(table, pem);
    let result = call(
        table,
        "public_key",
        "pem_entry_decode",
        &[entry, Term::binary(b"secretpassword".to_vec())],
    )
    .expect("pem_entry_decode with correct password");
    let ReprView::Tuple(f) = result.view() else {
        panic!("expected RSAPrivateKey tuple, got {result:?}")
    };
    assert_eq!(f.len(), 11, "RSAPrivateKey must be an 11-tuple");
    assert!(
        matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
        "tag must be 'RSAPrivateKey'"
    );
    assert!(
        matches!(f[3].view(), ReprView::Int(65537)),
        "publicExponent must be 65537"
    );
    int_term_to_hex(&f[2])
}

#[test]
fn pbes2_aes192_cbc_decrypt_matches_otp() {
    let table = BifTable::new();
    assert_eq!(
        decode_modulus(&table, AES192_PEM),
        SHARED_MODULUS_HEX,
        "AES-192-CBC PBES2 decrypt must recover the exact modulus OTP 29.0.1 recovers"
    );
}

#[test]
fn pbes2_des_ede3_cbc_decrypt_matches_otp() {
    let table = BifTable::new();
    assert_eq!(
        decode_modulus(&table, DES3_PEM),
        SHARED_MODULUS_HEX,
        "DES-EDE3-CBC PBES2 decrypt must recover the exact modulus OTP 29.0.1 recovers"
    );
}

#[test]
fn wrong_password_errors_on_both_schemes() {
    let table = BifTable::new();
    for pem in [AES192_PEM, DES3_PEM] {
        let entry = first_entry(&table, pem);
        let r = call(
            &table,
            "public_key",
            "pem_entry_decode",
            &[entry, Term::binary(b"wrongpassword".to_vec())],
        );
        assert!(r.is_err(), "wrong password must error (PKCS#7 unpad fail)");
    }
}
