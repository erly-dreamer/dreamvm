//! Webhook signature checks written as DREAM native functions.
//!
//! Each `#[bif(module = "webhook_fast_bif", typed)]` function becomes
//! `:webhook_fast_bif.<name>/<arity>` in Elixir. DREAM decodes the BEAM
//! arguments into the Rust parameter types and encodes the return value, so
//! `Result<T, E>` arrives in Elixir as `{:ok, t}` or `{:error, e}`.

use dreamvm::bif::bif;
use dreamvm::codec::{Bytes, Encode};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// The largest payload `verify_signature` hashes. Keeping it bounded keeps
/// each call short enough for a normal scheduler.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Why a delivery was rejected. Each variant reaches Elixir as an atom:
/// `:malformed_header`, `:payload_too_large`, or `:bad_signature`.
#[derive(Debug, PartialEq, Eq, Encode)]
pub enum SignatureError {
    /// The header is not `t=<unix seconds>,v1=<64 hex digits>`.
    MalformedHeader,
    /// The payload is larger than [`MAX_PAYLOAD_BYTES`].
    PayloadTooLarge,
    /// The digest does not match the payload, so it was signed with another
    /// secret or the payload changed in transit.
    BadSignature,
}

/// Checks a `webhook-signature` header of the form `t=<unix seconds>,v1=<hex>`.
///
/// The sender signs `"<t>.<payload>"` with HMAC-SHA256, using the timestamp
/// exactly as it appears in the header. On success this returns the
/// timestamp so the caller can reject old deliveries that an attacker
/// replays. The comparison runs in constant time.
///
/// The header and payload sizes are checked before any decoding or hashing,
/// so every call is short, bounded work that runs on the normal scheduler.
#[bif(module = "webhook_fast_bif")]
pub fn verify_signature(
    secret: &[u8],
    header: &str,
    payload: &[u8],
) -> Result<i64, SignatureError> {
    let (signed_timestamp, timestamp, expected_hex) =
        parse_header(header).ok_or(SignatureError::MalformedHeader)?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(SignatureError::PayloadTooLarge);
    }
    let expected = hex::decode(expected_hex).map_err(|_| SignatureError::MalformedHeader)?;

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts keys of any size");
    mac.update(signed_timestamp.as_bytes());
    mac.update(b".");
    mac.update(payload);
    mac.verify_slice(&expected)
        .map_err(|_| SignatureError::BadSignature)?;
    Ok(timestamp)
}

/// Returns the SHA-256 fingerprint (lowercase hex) of every payload in a batch.
///
/// A large batch takes milliseconds of CPU time, so `schedule = "dirty_cpu"`
/// runs it on DREAM's dirty CPU threads. Normal schedulers keep running other
/// processes meanwhile. Dirty functions take owned arguments (`Bytes`, not
/// `&[u8]`) because the call leaves the calling process's heap.
#[bif(module = "webhook_fast_bif", schedule = "dirty_cpu")]
pub fn digest_batch(payloads: Vec<Bytes>) -> Vec<String> {
    payloads
        .iter()
        .map(|payload| hex::encode(Sha256::digest(payload.as_ref())))
        .collect()
}

/// Splits `t=1700000000,v1=ab12...` into the timestamp text the sender
/// signed, its value, and the hex digest. An HMAC-SHA256 digest is exactly
/// 64 hex digits.
fn parse_header(header: &str) -> Option<(&str, i64, &str)> {
    let (timestamp, digest) = header.split_once(',')?;
    let signed_timestamp = timestamp.strip_prefix("t=")?;
    let value = signed_timestamp.parse().ok()?;
    let digest = digest.strip_prefix("v1=").filter(|hex| hex.len() == 64)?;
    Some((signed_timestamp, value, digest))
}

// A `#[bif]` function is still an ordinary Rust function, so plain unit tests
// call it directly without starting a VM.
#[cfg(test)]
mod tests {
    use super::*;

    fn header_for(secret: &[u8], timestamp: &str, payload: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(format!("{timestamp}.").as_bytes());
        mac.update(payload);
        format!(
            "t={timestamp},v1={}",
            hex::encode(mac.finalize().into_bytes())
        )
    }

    #[test]
    fn verify_signature_accepts_the_signed_payload_only() {
        let header = header_for(b"secret", "1700000000", b"{\"id\":1}");
        assert_eq!(
            verify_signature(b"secret", &header, b"{\"id\":1}"),
            Ok(1_700_000_000)
        );
        assert_eq!(
            verify_signature(b"secret", &header, b"{\"id\":2}"),
            Err(SignatureError::BadSignature)
        );
        assert_eq!(
            verify_signature(b"secret", "t=1,v1=00", b""),
            Err(SignatureError::MalformedHeader)
        );
    }
}
