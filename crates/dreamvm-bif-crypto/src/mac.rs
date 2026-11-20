//! Pure MAC calculation helpers behind OTP's `crypto.beam:mac/4`.

use aes::{Aes128, Aes192, Aes256};
use blake2::{Blake2b512, Blake2s256};
use cmac::{Cmac, Mac as CmacTrait};
use dreamvm_resources::CancelToken;
use hmac::Hmac;
use md4::Md4;
use md5::Md5;
use poly1305::Poly1305;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

#[derive(Clone, Copy, Debug)]
pub(crate) enum MacFailure {
    Badarg,
    Error,
    Cancelled,
}

type MacResult = Result<Vec<u8>, MacFailure>;

pub(crate) fn compute_mac(
    mac_type: &str,
    subtype: &str,
    key: &[u8],
    data: &[u8],
    cancel: &CancelToken,
) -> MacResult {
    if cancel.is_cancelled() {
        return Err(MacFailure::Cancelled);
    }
    let result = match mac_type {
        "hmac" => hmac_bytes(subtype, key, data),
        "cmac" => cmac_bytes(subtype, key, data),
        "poly1305" => poly1305_bytes(key, data),
        _ => Err(MacFailure::Badarg),
    }?;
    if cancel.is_cancelled() {
        Err(MacFailure::Cancelled)
    } else {
        Ok(result)
    }
}

macro_rules! hmac_digest {
    ($digest:ty, $key:expr, $data:expr) => {{
        let mut mac = Hmac::<$digest>::new_from_slice($key).map_err(|_| MacFailure::Badarg)?;
        mac.update($data);
        Ok(mac.finalize().into_bytes().to_vec())
    }};
}

fn hmac_bytes(subtype: &str, key: &[u8], data: &[u8]) -> MacResult {
    match subtype {
        "sha" => {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
            Ok(ring::hmac::sign(&key, data).as_ref().to_vec())
        }
        "sha224" => hmac_digest!(Sha224, key, data),
        "sha256" => hmac_digest!(Sha256, key, data),
        "sha384" => hmac_digest!(Sha384, key, data),
        "sha512" => hmac_digest!(Sha512, key, data),
        "sha512_224" => hmac_digest!(Sha512_224, key, data),
        "sha512_256" => hmac_digest!(Sha512_256, key, data),
        "sha3_224" => hmac_digest!(Sha3_224, key, data),
        "sha3_256" => hmac_digest!(Sha3_256, key, data),
        "sha3_384" => hmac_digest!(Sha3_384, key, data),
        "sha3_512" => hmac_digest!(Sha3_512, key, data),
        "md5" => hmac_digest!(Md5, key, data),
        "ripemd160" => hmac_digest!(Ripemd160, key, data),
        "sm3" => hmac_digest!(Sm3, key, data),
        "md4" => hmac_digest!(Md4, key, data),
        "blake2b" => Ok(hmac_rfc2104::<Blake2b512>(key, data, 128)),
        "blake2s" => Ok(hmac_rfc2104::<Blake2s256>(key, data, 64)),
        "shake128" | "shake256" => Err(MacFailure::Error),
        _ => Err(MacFailure::Badarg),
    }
}

/// HMAC over variable-output BLAKE2 cores with OpenSSL's native block sizes.
fn hmac_rfc2104<D: digest::Digest>(key: &[u8], data: &[u8], block_size: usize) -> Vec<u8> {
    let mut block_key = vec![0u8; block_size];
    if key.len() > block_size {
        let hashed = D::digest(key);
        block_key[..hashed.len()].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = D::new();
    let ipad: Vec<u8> = block_key.iter().map(|byte| byte ^ 0x36).collect();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();
    let mut outer = D::new();
    let opad: Vec<u8> = block_key.iter().map(|byte| byte ^ 0x5c).collect();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize().to_vec()
}

macro_rules! cmac_digest {
    ($cipher:ty, $key:expr, $data:expr) => {{
        let mut mac =
            <Cmac<$cipher> as CmacTrait>::new_from_slice($key).map_err(|_| MacFailure::Badarg)?;
        CmacTrait::update(&mut mac, $data);
        Ok(mac.finalize().into_bytes().to_vec())
    }};
}

fn cmac_bytes(subtype: &str, key: &[u8], data: &[u8]) -> MacResult {
    match (subtype, key.len()) {
        ("aes_128_cbc" | "aes_cbc", 16) => cmac_digest!(Aes128, key, data),
        ("aes_192_cbc" | "aes_cbc", 24) => cmac_digest!(Aes192, key, data),
        ("aes_256_cbc" | "aes_cbc", 32) => cmac_digest!(Aes256, key, data),
        _ => Err(MacFailure::Badarg),
    }
}

fn poly1305_bytes(key: &[u8], data: &[u8]) -> MacResult {
    use poly1305::universal_hash::KeyInit;

    let key: &[u8; 32] = key.try_into().map_err(|_| MacFailure::Badarg)?;
    let mac = Poly1305::new(key.into());
    Ok(mac.compute_unpadded(data).as_slice().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_otp_cmac_and_poly1305_vectors() {
        let message = b"The quick brown fox jumps over the lazy dog";
        let key16 = b"0123456789abcdef";
        let key32 = b"0123456789abcdef0123456789abcdef";
        let cases = [
            (
                "cmac",
                "aes_128_cbc",
                key16.as_slice(),
                "38cef7fe48d6631669575482020db661",
            ),
            (
                "cmac",
                "aes_256_cbc",
                key32.as_slice(),
                "7685318dbe78cad7894155a5c9b298a5",
            ),
            (
                "poly1305",
                "undefined",
                key32.as_slice(),
                "db43e12c7422262b2b1a0d7802892735",
            ),
        ];
        for (kind, subtype, key, expected) in cases {
            let bytes = compute_mac(kind, subtype, key, message, &CancelToken::never()).unwrap();
            let got: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(got, expected, "{kind}/{subtype}");
        }
    }

    #[test]
    fn pinned_otp_hmac_sha256_vector() {
        let bytes = compute_mac(
            "hmac",
            "sha256",
            b"testkey",
            b"hello world",
            &CancelToken::never(),
        )
        .unwrap();
        let got: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            got,
            "15c20fd44861395effc1d2ea3190fb7e56717be406e3de0b080443853e17c877"
        );
    }

    #[test]
    fn digest_errors() {
        assert!(matches!(
            hmac_bytes("sha1", b"k", b"d"),
            Err(MacFailure::Badarg)
        ));
        assert!(matches!(
            hmac_bytes("shake128", b"k", b"d"),
            Err(MacFailure::Error)
        ));
        assert!(hmac_bytes("sha", b"k", b"d").is_ok());
    }
}
