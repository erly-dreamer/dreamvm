//! Per-run PKI for the acceptance cluster.
//!
//! Mints a single CA plus the leaf certificates the cluster needs:
//!
//! - one **dist cert** per node, used for `-proto_dist inet_tls` node-to-node
//!   TLS, wired into each node's `dream.toml [dist]`;
//! - one **client-facing HTTPS cert**, used by the LiveView-over-HTTPS leg (the
//!   Phoenix endpoint's `https:` keyfile/certfile) and by the harness's own TLS
//!   client when it connects to a node's client-facing port.
//!
//! Every leaf carries `localhost` (SAN DNS) and `127.0.0.1` (SAN IP) so
//! verification passes whether a peer is addressed as `localhost` or
//! `127.0.0.1`, matching the SAN pattern the dist-TLS harness uses.
//!
//! Nothing is committed: the PEM files land in a unique temp dir removed on
//! drop. Mutual TLS for dist means every node's cert chains to the one CA, so
//! each node trusts every other node.

use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DnType, IsCa, KeyPair,
    PKCS_ECDSA_P256_SHA256, SanType,
};

/// One CA-signed leaf: the certificate PEM path and its private-key PEM path.
#[derive(Debug, Clone)]
pub struct LeafFiles {
    /// PEM path of the leaf certificate (signed by the harness CA).
    pub cert_pem: PathBuf,
    /// PEM path of the leaf private key.
    pub key_pem: PathBuf,
}

/// The PKI for one acceptance run: a CA, three per-node dist leaves, and one
/// client-facing HTTPS leaf. All PEM files live under a temp dir removed on
/// drop, so no cert bytes are ever committed.
#[derive(Debug)]
pub struct ClusterPki {
    dir: PathBuf,
    /// PEM path of the CA certificate -- the single trust anchor every leaf
    /// chains to. Wired into each node's `dream.toml [dist] tls_ca`.
    pub ca_pem: PathBuf,
    /// Per-node dist leaves, indexed parallel to the node list (n1, n2, n3).
    pub node_dist: Vec<LeafFiles>,
    /// The client-facing HTTPS leaf (the G1b LiveView-over-TLS cert).
    pub https: LeafFiles,
}

impl ClusterPki {
    /// Generate a fresh CA, `node_count` dist leaves, and one HTTPS leaf.
    ///
    /// `tag` disambiguates concurrent temp dirs (the process id and a nanosecond
    /// stamp are folded in as well).
    ///
    /// # Panics
    ///
    /// Panics on any `rcgen` or filesystem failure. This is test setup, so
    /// failing fast is correct: a half-built PKI would otherwise surface as a
    /// confusing TLS handshake error far downstream.
    pub fn generate(tag: &str, node_count: usize) -> Self {
        let (ca_cert, ca_key) = self_signed_ca();

        let dir = unique_temp_dir(tag);
        std::fs::create_dir_all(&dir).expect("create temp PKI dir");
        let ca_pem = dir.join("ca.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write CA pem");

        let node_dist = (0..node_count)
            .map(|i| {
                let leaf = signed_leaf(&format!("n{}-dist", i + 1), &ca_cert, &ca_key);
                write_leaf(&dir, &format!("n{}-dist", i + 1), &leaf)
            })
            .collect();

        let https_leaf = signed_leaf("https", &ca_cert, &ca_key);
        let https = write_leaf(&dir, "https", &https_leaf);

        Self {
            dir,
            ca_pem,
            node_dist,
            https,
        }
    }
}

impl Drop for ClusterPki {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A self-signed CA certificate + its key pair.
fn self_signed_ca() -> (Certificate, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
    let mut params = CertificateParams::new(vec![]).expect("CA params");
    params
        .distinguished_name
        .push(DnType::CommonName, "DREAM Acceptance CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let cert = params.self_signed(&key).expect("self-sign CA");
    (cert, key)
}

/// An in-memory CA-signed leaf certificate + its key pair, carrying the
/// `localhost` DNS + `127.0.0.1` IP SANs.
struct InMemoryLeaf {
    cert: Certificate,
    key: KeyPair,
}

/// Generate a leaf certificate signed by `ca`, with the loopback SAN set.
fn signed_leaf(cn: &str, ca_cert: &Certificate, ca_key: &KeyPair) -> InMemoryLeaf {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("leaf params");
    params.distinguished_name.push(DnType::CommonName, cn);
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid IP")));
    let cert = params
        .signed_by(&key, ca_cert, ca_key)
        .expect("sign leaf cert");
    InMemoryLeaf { cert, key }
}

/// Write a leaf's cert + key PEM into `dir` under `name`, returning the paths.
fn write_leaf(dir: &Path, name: &str, leaf: &InMemoryLeaf) -> LeafFiles {
    let cert_pem = dir.join(format!("{name}.cert.pem"));
    let key_pem = dir.join(format!("{name}.key.pem"));
    std::fs::write(&cert_pem, leaf.cert.pem()).expect("write leaf cert pem");
    std::fs::write(&key_pem, leaf.key.serialize_pem()).expect("write leaf key pem");
    LeafFiles { cert_pem, key_pem }
}

/// A unique temp-dir path: temp root + tag + process id + a nanosecond stamp.
fn unique_temp_dir(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "dreamvm-accept-{tag}-{}-{stamp}",
        std::process::id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_ca_three_dist_leaves_and_one_https_leaf() {
        let pki = ClusterPki::generate("unit", 3);
        assert!(pki.ca_pem.is_file(), "CA pem must be written");
        assert_eq!(pki.node_dist.len(), 3, "one dist leaf per node");
        for leaf in &pki.node_dist {
            assert!(leaf.cert_pem.is_file(), "dist cert pem must be written");
            assert!(leaf.key_pem.is_file(), "dist key pem must be written");
        }
        assert!(
            pki.https.cert_pem.is_file(),
            "https cert pem must be written"
        );
        assert!(pki.https.key_pem.is_file(), "https key pem must be written");
    }

    #[test]
    fn temp_dir_is_removed_on_drop() {
        let dir = {
            let pki = ClusterPki::generate("drop", 1);
            pki.dir.clone()
        };
        assert!(!dir.exists(), "the PKI temp dir must be removed on drop");
    }

    #[test]
    fn ca_pem_is_a_certificate() {
        let pki = ClusterPki::generate("pem-shape", 1);
        let bytes = std::fs::read(&pki.ca_pem).expect("read CA pem");
        let text = String::from_utf8(bytes).expect("PEM is UTF-8");
        assert!(
            text.contains("BEGIN CERTIFICATE"),
            "CA pem must be a PEM certificate, got: {text:.40}"
        );
    }
}
