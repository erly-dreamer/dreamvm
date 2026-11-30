//! Pinned the pinned OTP ML-DSA cross-verification evidence.
//!
//! The fixtures contain real OTP public/private encodings and OTP signatures.
//! The selected RustCrypto provider verifies OTP signatures and signs with OTP
//! private keys; tampering must fail closed.

use std::fs;
use std::path::PathBuf;

use super::{MldsaFailure, PrivateEncoding, Variant, sign, verify};

fn fixture(name: &str) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests/fixtures/mldsa");
    path.push(name);
    let hex = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    let hex = hex.trim();
    assert!(hex.len().is_multiple_of(2), "hex must be even length");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn msg() -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mldsa/msg.txt"))
        .expect("read msg.txt")
}

fn run_set(
    name: &str,
    variant: Variant,
    public_size: usize,
    private_size: usize,
    signature_size: usize,
) {
    let public = fixture(&format!("{name}_pub.hex"));
    let private = fixture(&format!("{name}_priv.hex"));
    let otp_signature = fixture(&format!("{name}_sig.hex"));
    let message = msg();

    assert_eq!(public.len(), public_size);
    assert_eq!(private.len(), private_size);
    assert_eq!(otp_signature.len(), signature_size);
    assert_eq!(verify(variant, &message, &otp_signature, &public), Ok(true));

    let mut changed_message = message.clone();
    changed_message.push(0);
    assert_eq!(
        verify(variant, &changed_message, &otp_signature, &public),
        Ok(false)
    );
    let mut changed_signature = otp_signature.clone();
    changed_signature[0] ^= 0xff;
    assert_eq!(
        verify(variant, &message, &changed_signature, &public),
        Ok(false)
    );
    assert_eq!(
        verify(
            variant,
            &message,
            &otp_signature[..otp_signature.len() - 1],
            &public
        ),
        Ok(false)
    );

    let own_signature = sign(variant, &message, &private, PrivateEncoding::Expanded).unwrap();
    assert_eq!(own_signature.len(), signature_size);
    assert_eq!(verify(variant, &message, &own_signature, &public), Ok(true));
}

#[test]
fn pinned_otp_cross_verification() {
    run_set("mldsa44", Variant::MlDsa44, 1312, 2560, 2420);
    run_set("mldsa65", Variant::MlDsa65, 1952, 4032, 3309);
    run_set("mldsa87", Variant::MlDsa87, 2592, 4896, 4627);
}

#[test]
fn malformed_keys_and_signatures() {
    let message = b"selected mldsa";
    let signature = fixture("mldsa65_sig.hex");
    assert_eq!(
        sign(
            Variant::MlDsa65,
            message,
            &[0; 100],
            PrivateEncoding::Expanded
        ),
        Err(MldsaFailure::InvalidKey)
    );
    assert_eq!(
        verify(Variant::MlDsa65, message, &signature, &[0; 10]),
        Err(MldsaFailure::InvalidKey)
    );
    assert_eq!(
        verify(
            Variant::MlDsa65,
            message,
            &signature[..100],
            &fixture("mldsa65_pub.hex")
        ),
        Ok(false)
    );
}
