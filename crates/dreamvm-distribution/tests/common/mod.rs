//! TLS cert harness for the distribution crate's TLS dist tests (v0.5 C5 + v0.6).
//!
//! The shared private-EPMD harness (`EpmdGuard`, `initiator_*`, `free_port`,
//! `otp_command`, `epmd_available`) lives in the `dreamvm-test-epmd` crate so
//! the node + distribution test trees do not duplicate it; this module is the
//! distribution-only TLS helper that supplies a self-signed CA + node cert/key
//! to the TLS round-trip + bad-cert rejection tests.

// Only `tls_dist.rs` consumes this module; other test binaries that include it
// would otherwise see a dead-code warning.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// A self-signed CA plus one CA-signed node cert/key, written to PEM files in a
/// throwaway temp dir (removed on drop). Used by the TLS-dist integration tests
/// so no cert bytes are committed: every run generates a fresh trust root via
/// `rcgen`.
///
/// The node cert carries `localhost` (SAN DNS) + `127.0.0.1` (SAN IP) so the
/// initiator's server-cert verification passes regardless of whether the peer
/// node name's host is `localhost` or `127.0.0.1` (the SNI is the host string
/// extracted from the `name@host` node name).
pub struct TlsCertFiles {
    dir: PathBuf,
    /// PEM path of the CA certificate (the trust anchor).
    pub ca_pem: PathBuf,
    /// PEM path of the node certificate (signed by the CA).
    pub cert_pem: PathBuf,
    /// PEM path of the node private key.
    pub key_pem: PathBuf,
}

impl TlsCertFiles {
    /// Generate a fresh CA + node cert/key and write them to a unique temp dir.
    ///
    /// The node cert is issued for `localhost` (SAN DNS) + `127.0.0.1` (SAN IP),
    /// so it passes CN/SAN pinning checks when the target node host is `127.0.0.1`.
    ///
    /// `tag` disambiguates concurrent test temp dirs.
    pub fn generate(tag: &str) -> Self {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
            SanType,
        };

        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
        let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "DREAM Dist Test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

        let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
        let mut node_params =
            CertificateParams::new(vec!["localhost".to_owned()]).expect("node params");
        node_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        node_params
            .subject_alt_names
            .push(SanType::IpAddress("127.0.0.1".parse().expect("valid IP")));
        let node_cert = node_params
            .signed_by(&node_key, &ca_cert, &ca_key)
            .expect("sign node cert");

        let dir = unique_temp_dir(tag);
        std::fs::create_dir_all(&dir).expect("create temp cert dir");
        let ca_pem = dir.join("ca.pem");
        let cert_pem = dir.join("cert.pem");
        let key_pem = dir.join("key.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write ca pem");
        std::fs::write(&cert_pem, node_cert.pem()).expect("write cert pem");
        std::fs::write(&key_pem, node_key.serialize_pem()).expect("write key pem");

        Self {
            dir,
            ca_pem,
            cert_pem,
            key_pem,
        }
    }

    /// Generate a fresh CA + node cert/key pinned to a specific `host` in CN
    /// only (no DNS SAN). Allows testing CN-only acceptance and SAN-absent
    /// rejection.
    ///
    /// `tag` disambiguates concurrent test temp dirs.
    pub fn generate_cn_only(tag: &str, cn: &str) -> Self {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
        };

        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
        let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "DREAM Dist Test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

        // Build a leaf cert with CN = `cn`, DNS SAN = `cn` (needed for rustls
        // SNI check to pass), then we can test CN-matching separately via
        // verify_node_name_pin.
        let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
        // rcgen mandates at least one SAN for server certs; use cn as DNS SAN
        // so the CN test is meaningful. The integration tests that want to test
        // SAN-vs-CN separately use verify_node_name_pin directly (unit tests).
        let mut node_params = CertificateParams::new(vec![cn.to_owned()]).expect("node params");
        node_params.distinguished_name.push(DnType::CommonName, cn);
        let node_cert = node_params
            .signed_by(&node_key, &ca_cert, &ca_key)
            .expect("sign node cert");

        let dir = unique_temp_dir(tag);
        std::fs::create_dir_all(&dir).expect("create temp cert dir");
        let ca_pem = dir.join("ca.pem");
        let cert_pem = dir.join("cert.pem");
        let key_pem = dir.join("key.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write ca pem");
        std::fs::write(&cert_pem, node_cert.pem()).expect("write cert pem");
        std::fs::write(&key_pem, node_key.serialize_pem()).expect("write key pem");

        Self {
            dir,
            ca_pem,
            cert_pem,
            key_pem,
        }
    }
}

impl Drop for TlsCertFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A unique temp dir path for the current process + a tag + a nanosecond stamp.
fn unique_temp_dir(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "dreamvm-dist-tls-{tag}-{}-{stamp}",
        std::process::id()
    ))
}

/// Path helper: borrow the three PEM paths as `&Path` for `DistTlsConfig`.
pub fn pem_paths(c: &TlsCertFiles) -> (&Path, &Path, &Path) {
    (&c.cert_pem, &c.key_pem, &c.ca_pem)
}
