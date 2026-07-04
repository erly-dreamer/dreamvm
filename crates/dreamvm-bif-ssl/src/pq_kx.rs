//! Post-quantum hybrid TLS 1.3 key exchange: `x25519mlkem768`.
//!
//! OTP 29 (linked against OpenSSL 3.5+) offers the PQ-hybrid group
//! `x25519mlkem768` first in its default TLS 1.3 `supported_groups`
//! (`tls_v1:default_pqc_hybrid_groups/0`). rustls 0.23's *ring* provider ships
//! only classical groups (`x25519`, `secp256r1`, `secp384r1`); its ML-KEM lives
//! in the `aws-lc-rs` provider, which DREAM does not link (C toolchain / NASM).
//! DREAM therefore offered *no* PQ protection where OTP does -- a real default-on
//! parity gap (not an interop gap: the classical fallback always succeeded).
//!
//! This module closes it the DREAM-aligned way, in pure safe Rust:
//!
//! - The **ML-KEM-768** half is the RustCrypto `ml-kem` crate (FIPS 203), the
//!   same primitive `dreamvm-bif-crypto` already ships for
//!   `crypto:encapsulate_key/2` and the SSH `mlkem768x25519-sha256` kex. It is
//!   pulled as a direct external dep here (not a cross-crate edge to
//!   `dreamvm-bif-crypto`) to respect the layer DAG.
//! - The **X25519** half reuses rustls's own ring `SupportedKxGroup`
//!   (`rustls::crypto::ring::kx_group::X25519`) unchanged.
//! - The **hybrid combinator** (`Hybrid` / `Layout` / `ActiveHybrid`) is a
//!   faithful port of rustls 0.23.40's own `crypto::aws_lc_rs::pq::hybrid`
//!   reference -- the authoritative implementation of the
//!   `draft-ietf-tls-ecdhe-mlkem` wire construction. Porting (rather than
//!   re-deriving) the split/concat layout keeps the construction auditable
//!   against upstream byte-for-byte.
//!
//! ## Wire construction (`draft-ietf-tls-ecdhe-mlkem`, codepoint `0x11ec`)
//!
//! X25519MLKEM768 places the **post-quantum element first** (unlike
//! SECP256R1MLKEM768, which is classical-first):
//!
//! | share            | layout                                    | bytes |
//! |------------------|-------------------------------------------|-------|
//! | ClientHello      | ML-KEM-768 encapsulation key || X25519 pub | 1216  |
//! | ServerHello      | ML-KEM-768 ciphertext || X25519 pub        | 1120  |
//! | shared secret    | ML-KEM-768 secret || X25519 secret         |   64  |
//!
//! (`1184 + 32`, `1088 + 32`, `32 + 32`.) The client generates an ML-KEM
//! keypair + an X25519 keypair and sends both public shares; the server
//! encapsulates against the client's ML-KEM key and completes X25519, returning
//! the ciphertext + its X25519 public; the shared secret is the concatenation of
//! the two component secrets. HKDF over the concatenated secret is handled by
//! rustls's TLS 1.3 schedule (unchanged).

use std::sync::{Arc, OnceLock};

use ml_kem::MlKem768;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, Encapsulate, Kem, KeyExport};
use ml_kem::ml_kem_768::{DecapsulationKey, EncapsulationKey};
use rustls::NamedGroup;
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};

// FIPS 203 ML-KEM-768 encoded lengths (bytes).
const X25519_LEN: usize = 32;
const MLKEM768_ENCAP_KEY_LEN: usize = 1184;
const MLKEM768_CIPHERTEXT_LEN: usize = 1088;

/// A malformed / wrong-length peer key share. rustls surfaces this as an
/// `illegal_parameter` alert, matching what the peer sees on a bad key share.
fn invalid_key_share() -> rustls::Error {
    rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare)
}

// ---------------------------------------------------------------------------
// ML-KEM-768 as a rustls `SupportedKxGroup`.
//
// Mirrors rustls's aws-lc-rs `pq::mlkem::MlKem`, but backed by the RustCrypto
// `ml-kem` crate instead of aws-lc. A KEM is *not* a Diffie-Hellman exchange:
// `start()` (client) generates a keypair and offers the encapsulation key;
// `start_and_complete()` (server) encapsulates against the offered key; the
// client's `complete()` decapsulates the returned ciphertext. Because the
// server's output depends on the client's key share, `start_and_complete` is
// overridden rather than left to the DH-style default.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct MlKem768Group;

impl SupportedKxGroup for MlKem768Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        let (decaps_key, encaps_key) = MlKem768::generate_keypair();
        Ok(Box::new(ActiveMlKem768 {
            encaps_key_bytes: encaps_key.to_bytes().to_vec(),
            decaps_key,
        }))
    }

    fn start_and_complete(
        &self,
        client_share: &[u8],
    ) -> Result<CompletedKeyExchange, rustls::Error> {
        let key_arr: ml_kem::Key<EncapsulationKey> =
            Array::try_from(client_share).map_err(|_| invalid_key_share())?;
        let encaps_key = EncapsulationKey::new(&key_arr).map_err(|_| invalid_key_share())?;
        let (ciphertext, shared_secret) = encaps_key.encapsulate();
        Ok(CompletedKeyExchange {
            group: self.name(),
            pub_key: ciphertext.to_vec(),
            secret: SharedSecret::from(shared_secret.to_vec()),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::MLKEM768
    }

    fn usable_for_version(&self, version: rustls::ProtocolVersion) -> bool {
        version == rustls::ProtocolVersion::TLSv1_3
    }
}

struct ActiveMlKem768 {
    decaps_key: DecapsulationKey,
    encaps_key_bytes: Vec<u8>,
}

impl ActiveKeyExchange for ActiveMlKem768 {
    /// The peer's "public key" here is the ML-KEM ciphertext; decapsulating it
    /// with our private key yields the shared secret.
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let shared_secret = self
            .decaps_key
            .decapsulate_slice(peer_pub_key)
            .map_err(|_| invalid_key_share())?;
        Ok(SharedSecret::from(shared_secret.to_vec()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.encaps_key_bytes
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::MLKEM768
    }
}

// ---------------------------------------------------------------------------
// Generic hybrid combinator -- a faithful port of rustls 0.23.40's
// `crypto::aws_lc_rs::pq::hybrid` (which is `pub(crate)` upstream, so it cannot
// be reused directly). Instantiated once, for X25519MLKEM768. Keeping the
// generic split/concat `Layout` rather than inlining preserves a line-by-line
// correspondence with the upstream reference, which is the wire-format
// authority.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Layout {
    classical_share_len: usize,
    post_quantum_client_share_len: usize,
    post_quantum_server_share_len: usize,
    /// X25519MLKEM768 puts the post-quantum element first; SECP256R1MLKEM768
    /// puts it second. See `draft-ietf-tls-ecdhe-mlkem`.
    post_quantum_first: bool,
}

impl Layout {
    fn split_client_share<'a>(&self, share: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
        self.split(share, self.post_quantum_client_share_len)
    }

    fn split_server_share<'a>(&self, share: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
        self.split(share, self.post_quantum_server_share_len)
    }

    /// Split a combined share into `(post_quantum, classical)` components,
    /// rejecting a share whose length is not exactly the sum of the two parts.
    fn split<'a>(&self, share: &'a [u8], post_quantum_len: usize) -> Option<(&'a [u8], &'a [u8])> {
        if share.len() != self.classical_share_len + post_quantum_len {
            return None;
        }
        Some(if self.post_quantum_first {
            let (pq, cl) = share.split_at(post_quantum_len);
            (pq, cl)
        } else {
            let (cl, pq) = share.split_at(self.classical_share_len);
            (pq, cl)
        })
    }

    fn concat(&self, post_quantum: &[u8], classical: &[u8]) -> Vec<u8> {
        if self.post_quantum_first {
            [post_quantum, classical].concat()
        } else {
            [classical, post_quantum].concat()
        }
    }
}

#[derive(Debug)]
struct Hybrid {
    classical: &'static dyn SupportedKxGroup,
    post_quantum: &'static dyn SupportedKxGroup,
    name: NamedGroup,
    layout: Layout,
}

impl SupportedKxGroup for Hybrid {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        let classical = self.classical.start()?;
        let post_quantum = self.post_quantum.start()?;
        let combined_pub_key = self
            .layout
            .concat(post_quantum.pub_key(), classical.pub_key());
        Ok(Box::new(ActiveHybrid {
            classical,
            post_quantum,
            name: self.name,
            layout: self.layout,
            combined_pub_key,
        }))
    }

    fn start_and_complete(
        &self,
        client_share: &[u8],
    ) -> Result<CompletedKeyExchange, rustls::Error> {
        let (pq_share, cl_share) = self
            .layout
            .split_client_share(client_share)
            .ok_or_else(invalid_key_share)?;
        let cl = self.classical.start_and_complete(cl_share)?;
        let pq = self.post_quantum.start_and_complete(pq_share)?;
        let combined_pub_key = self.layout.concat(&pq.pub_key, &cl.pub_key);
        let secret = self
            .layout
            .concat(pq.secret.secret_bytes(), cl.secret.secret_bytes());
        Ok(CompletedKeyExchange {
            group: self.name,
            pub_key: combined_pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn name(&self) -> NamedGroup {
        self.name
    }

    fn usable_for_version(&self, version: rustls::ProtocolVersion) -> bool {
        version == rustls::ProtocolVersion::TLSv1_3
    }
}

struct ActiveHybrid {
    classical: Box<dyn ActiveKeyExchange>,
    post_quantum: Box<dyn ActiveKeyExchange>,
    name: NamedGroup,
    layout: Layout,
    combined_pub_key: Vec<u8>,
}

impl ActiveKeyExchange for ActiveHybrid {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let (pq_share, cl_share) = self
            .layout
            .split_server_share(peer_pub_key)
            .ok_or_else(invalid_key_share)?;
        let cl = self.classical.complete(cl_share)?;
        let pq = self.post_quantum.complete(pq_share)?;
        let secret = self.layout.concat(pq.secret_bytes(), cl.secret_bytes());
        Ok(SharedSecret::from(secret))
    }

    /// Let the classical X25519 half be offered and selected on its own, so a
    /// server that does not support the hybrid can still complete via the
    /// separately-offered `x25519` group without a HelloRetryRequest.
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, rustls::Error> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn group(&self) -> NamedGroup {
        self.name
    }
}

/// The `x25519mlkem768` post-quantum hybrid key exchange group
/// (`draft-ietf-tls-ecdhe-mlkem`, codepoint `0x11ec`), post-quantum-first.
pub static X25519MLKEM768: &dyn SupportedKxGroup = &Hybrid {
    classical: rustls::crypto::ring::kx_group::X25519,
    post_quantum: &MlKem768Group,
    name: NamedGroup::X25519MLKEM768,
    layout: Layout {
        classical_share_len: X25519_LEN,
        post_quantum_client_share_len: MLKEM768_ENCAP_KEY_LEN,
        post_quantum_server_share_len: MLKEM768_CIPHERTEXT_LEN,
        post_quantum_first: true,
    },
};

/// DREAM's rustls `CryptoProvider`: the ring provider with the PQ-hybrid
/// `x25519mlkem768` group prepended to the key-exchange list, matching OTP 29's
/// default ordering (hybrid first, then the classical groups as fallback).
///
/// The classical groups are preserved so a DREAM peer still interoperates with
/// any TLS 1.3 stack that lacks ML-KEM (classical `x25519` is offered second
/// and, via [`ActiveKeyExchange::hybrid_component`], its key share is sent in
/// the same ClientHello -- so a classical-only server completes without a
/// HelloRetryRequest). Cached process-wide: the group set is static.
pub fn dream_provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            let base = rustls::crypto::ring::default_provider();
            Arc::new(CryptoProvider {
                kx_groups: vec![
                    X25519MLKEM768,
                    rustls::crypto::ring::kx_group::X25519,
                    rustls::crypto::ring::kx_group::SECP384R1,
                    rustls::crypto::ring::kx_group::SECP256R1,
                ],
                ..base
            })
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offered group set leads with the PQ hybrid, then the classical
    /// fallback -- matching OTP 29's `ssl:groups(default)` ordering (restricted
    /// to the groups rustls's ring backend can speak).
    #[test]
    fn provider_leads_with_hybrid_then_classical_fallback() {
        let groups: Vec<NamedGroup> = dream_provider()
            .kx_groups
            .iter()
            .map(|g| g.name())
            .collect();
        assert_eq!(
            groups,
            vec![
                NamedGroup::X25519MLKEM768,
                NamedGroup::X25519,
                NamedGroup::secp384r1,
                NamedGroup::secp256r1,
            ]
        );
    }

    /// End-to-end ML-KEM-768 KEM round trip through the rustls trait surface:
    /// client `start()` -> server `start_and_complete()` -> client `complete()`
    /// must agree on the 32-byte shared secret. This is the KEM data-dependency
    /// the hybrid relies on.
    #[test]
    fn mlkem768_kem_round_trip_agrees() {
        let group = MlKem768Group;
        let client = group.start().expect("client keygen");
        let client_share = client.pub_key().to_vec();
        assert_eq!(client_share.len(), MLKEM768_ENCAP_KEY_LEN);

        let server = group
            .start_and_complete(&client_share)
            .expect("server encapsulate");
        assert_eq!(server.pub_key.len(), MLKEM768_CIPHERTEXT_LEN);

        let client_secret = client
            .complete(&server.pub_key)
            .expect("client decapsulate");
        assert_eq!(client_secret.secret_bytes(), server.secret.secret_bytes());
        assert_eq!(client_secret.secret_bytes().len(), 32);
    }

    /// Full hybrid round trip: the combined shares carry both components in the
    /// draft's post-quantum-first order, and both sides derive the identical
    /// 64-byte (ML-KEM 32 || X25519 32) secret.
    #[test]
    fn x25519mlkem768_hybrid_round_trip_agrees() {
        let client = X25519MLKEM768.start().expect("client start");
        let client_share = client.pub_key().to_vec();
        assert_eq!(
            client_share.len(),
            MLKEM768_ENCAP_KEY_LEN + X25519_LEN,
            "ClientHello share = ML-KEM encaps key || X25519 pub"
        );

        let server = X25519MLKEM768
            .start_and_complete(&client_share)
            .expect("server start_and_complete");
        assert_eq!(server.group, NamedGroup::X25519MLKEM768);
        assert_eq!(
            server.pub_key.len(),
            MLKEM768_CIPHERTEXT_LEN + X25519_LEN,
            "ServerHello share = ML-KEM ciphertext || X25519 pub"
        );

        let client_secret = client.complete(&server.pub_key).expect("client complete");
        assert_eq!(
            client_secret.secret_bytes(),
            server.secret.secret_bytes(),
            "hybrid secret must agree on both sides"
        );
        assert_eq!(client_secret.secret_bytes().len(), X25519_LEN + 32);
    }

    /// A wrong-length client share is rejected rather than panicking.
    #[test]
    fn hybrid_rejects_malformed_client_share() {
        assert!(X25519MLKEM768.start_and_complete(&[0u8; 8]).is_err());
    }
}
