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

/// Why a signature header was rejected. Each variant reaches Elixir as an
/// atom: `:malformed_header` or `:bad_signature`.
#[derive(Debug, PartialEq, Eq, Encode)]
pub enum SignatureError {
    /// The header is not `t=<unix seconds>,v1=<hex digest>`.
    MalformedHeader,
    /// The digest does not match the payload, so it was signed with another
    /// secret or the payload changed in transit.
    BadSignature,
}

/// Checks a `webhook-signature` header of the form `t=<unix seconds>,v1=<hex>`.
///
/// The sender signs `"<t>.<payload>"` with HMAC-SHA256. On success this
/// returns the signed timestamp so the caller can reject old deliveries that
/// an attacker replays. The comparison runs in constant time.
///
/// This is short, bounded work, so it runs on the normal scheduler.
#[bif(module = "webhook_fast_bif", typed)]
pub fn verify_signature(
    secret: &[u8],
    header: &str,
    payload: &[u8],
) -> Result<i64, SignatureError> {
    let (timestamp, expected_hex) = parse_header(header).ok_or(SignatureError::MalformedHeader)?;
    let expected = hex::decode(expected_hex).map_err(|_| SignatureError::MalformedHeader)?;

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts keys of any size");
    mac.update(timestamp.to_string().as_bytes());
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
#[bif(module = "webhook_fast_bif", typed, schedule = "dirty_cpu")]
pub fn digest_batch(payloads: Vec<Bytes>) -> Vec<String> {
    payloads
        .iter()
        .map(|payload| hex::encode(Sha256::digest(payload.as_ref())))
        .collect()
}

/// Splits `t=1700000000,v1=ab12...` into its timestamp and hex digest.
fn parse_header(header: &str) -> Option<(i64, &str)> {
    let (timestamp, digest) = header.split_once(',')?;
    let timestamp = timestamp.strip_prefix("t=")?.parse().ok()?;
    let digest = digest.strip_prefix("v1=")?;
    Some((timestamp, digest))
}
