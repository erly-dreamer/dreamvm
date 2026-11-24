//! X.509 CN/SAN-to-node-name pinning for mutual-TLS and server-auth distribution.
//!
//! Standard WebPKI chain validation proves that a peer certificate was issued by
//! the configured CA, not that it belongs to the specific Erlang node being
//! dialed or accepted. Without CN/SAN pinning, any peer holding a CA-issued
//! certificate can claim any cluster node name during the distribution
//! handshake.
//!
//! [`ServerSidePinVerifier`] pins the server's leaf certificate to the target
//! [`NodeName`] during the initiator's TLS handshake (mirroring OTP's
//! `inet_tls_dist` `verify_server` hook). [`ClientSidePinVerifier`] pins the
//! client's leaf certificate on the acceptor side after the encrypted
//! distribution handshake reveals the peer's final `send_name` identity.

use erly_symbols::NodeName;
use rustls::pki_types::CertificateDer;
use x509_parser::prelude::*;

use crate::tokio::tls::config::{ClientCertVerifier, ServerCertVerifier, VerifyError};

/// Acceptor-side client-certificate verifier that pins the peer certificate's
/// CN or SAN entries to the post-handshake distribution [`NodeName`].
#[derive(Debug, Clone, Copy)]
pub struct ClientSidePinVerifier {
    /// Whether CN/SAN node-name matching is enforced (`true` by default in
    /// [`crate::tokio::tls::DistTlsConfig`]). When `false`, CA chain validation alone
    /// governs admission.
    pub pin_enabled: bool,
}

impl ClientSidePinVerifier {
    /// Construct an acceptor-side pin verifier (`pin_enabled = true` enforces
    /// CN/SAN pinning).
    #[must_use]
    pub const fn new(pin_enabled: bool) -> Self {
        Self { pin_enabled }
    }
}

impl Default for ClientSidePinVerifier {
    fn default() -> Self {
        Self { pin_enabled: true }
    }
}

impl ClientCertVerifier for ClientSidePinVerifier {
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        if !self.pin_enabled {
            return Ok(());
        }
        let peer_node = peer_node.ok_or_else(|| {
            VerifyError::new("CN/SAN pin: TLS acceptor did not supply the distribution peer node")
        })?;
        verify_node_name_pin(peer_cert, peer_node)
    }
}

/// Initiator-side server-certificate verifier that pins the server's leaf
/// certificate CN or SAN entries to the target [`NodeName`] during the TLS
/// handshake.
#[derive(Debug, Clone, Copy, Default)]
pub struct ServerSidePinVerifier;

impl ServerCertVerifier for ServerSidePinVerifier {
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        peer_node: &NodeName,
    ) -> Result<(), VerifyError> {
        verify_node_name_pin(peer_cert, peer_node)
    }
}

/// Verify that `cert`'s Subject Alternative Name (`DNSName` / `IPAddress`) or
/// Subject Common Name matches `node`.
///
/// Acceptance rules (RFC 6125 §6.4.4), with `host = node.host()` (and optional
/// `[...]` brackets stripped on IPv6 literals such as `n1@[::1]`):
/// 1. Malformed or duplicate `SubjectAlternativeName` extensions fail closed.
/// 2. When the certificate carries any `DNSName` or `IPAddress` SAN entry:
///    - A non-IP `host` must case-insensitively match a `DNSName` SAN entry.
///    - An IPv4/IPv6 `host` must match an `IPAddress` SAN entry's raw 4- or
///      16-byte octets (handling non-canonical IPv6 spellings with zero
///      allocations).
///    - Subject `CommonName` is **never** consulted when `DNSName` or
///      `IPAddress` SAN entries are present.
/// 3. Only when the certificate carries **zero** `DNSName` / `IPAddress` SAN
///    entries, Subject `CommonName` is consulted as a fallback (matching `host`
///    or the full `name@host` string case-insensitively).
/// 4. All other certificates (including wildcard DNS names) are rejected with
///    a diagnostic [`VerifyError`].
pub fn verify_node_name_pin(cert: &CertificateDer<'_>, node: &NodeName) -> Result<(), VerifyError> {
    use std::net::IpAddr;

    let host = node.host();
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let parsed_host_ip = bare_host.parse::<IpAddr>().ok();

    let (_, x509) = X509Certificate::from_der(cert.as_ref()).map_err(|e| {
        VerifyError::new(format!("CN/SAN pin: failed to parse peer certificate: {e}"))
    })?;

    let san_ext = x509
        .tbs_certificate
        .subject_alternative_name()
        .map_err(|e| {
            VerifyError::new(format!(
                "CN/SAN pin: malformed or duplicate SubjectAlternativeName extension: {e}"
            ))
        })?;

    let mut has_dns_or_ip_san = false;
    if let Some(san_ext) = &san_ext {
        for gn in &san_ext.value.general_names {
            match gn {
                GeneralName::DNSName(dns) => {
                    has_dns_or_ip_san = true;
                    if parsed_host_ip.is_none() && dns.eq_ignore_ascii_case(bare_host) {
                        return Ok(());
                    }
                }
                GeneralName::IPAddress(bytes) => {
                    has_dns_or_ip_san = true;
                    let matches_ip = match (parsed_host_ip, *bytes) {
                        (Some(IpAddr::V4(ip)), b) => b == ip.octets(),
                        (Some(IpAddr::V6(ip)), b) => b == ip.octets(),
                        _ => false,
                    };
                    if matches_ip {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }

    if !has_dns_or_ip_san {
        for cn_attr in x509.tbs_certificate.subject().iter_common_name() {
            if let Ok(cn) = cn_attr.as_str()
                && (cn.eq_ignore_ascii_case(host)
                    || cn.eq_ignore_ascii_case(bare_host)
                    || cn.eq_ignore_ascii_case(node.as_str()))
            {
                return Ok(());
            }
        }
    }

    let sans: Vec<String> = san_ext
        .map(|ext| {
            ext.value
                .general_names
                .iter()
                .filter_map(|gn| match gn {
                    GeneralName::DNSName(dns) => Some(format!("DNS:{dns}")),
                    GeneralName::IPAddress(b) => ip_bytes_to_string(b).map(|s| format!("IP:{s}")),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let cn_list: Vec<String> = x509
        .tbs_certificate
        .subject()
        .iter_common_name()
        .filter_map(|a| a.as_str().ok().map(str::to_owned))
        .collect();

    Err(VerifyError::new(format!(
        "CN/SAN pin rejected: expected node '{node}' (host '{host}'), \
         cert CN={cn_list:?}, SANs={sans:?}."
    )))
}

fn ip_bytes_to_string(bytes: &[u8]) -> Option<String> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    match bytes.len() {
        4 => {
            let octets: [u8; 4] = bytes.try_into().ok()?;
            Some(Ipv4Addr::from(octets).to_string())
        }
        16 => {
            let octets: [u8; 16] = bytes.try_into().ok()?;
            Some(Ipv6Addr::from(octets).to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use erly_symbols::NodeName;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256, SanType,
    };
    use rustls::pki_types::CertificateDer;

    use super::{ClientSidePinVerifier, ServerSidePinVerifier, verify_node_name_pin};
    use crate::tokio::tls::config::{ClientCertVerifier, ServerCertVerifier};

    struct TestCa {
        cert: rcgen::Certificate,
        key: rcgen::KeyPair,
    }

    impl TestCa {
        fn new() -> Self {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
            let mut params = CertificateParams::new(vec![]).expect("CA params");
            params
                .distinguished_name
                .push(DnType::CommonName, "Erly Test CA");
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let cert = params.self_signed(&key).expect("self-sign CA");
            Self { cert, key }
        }
    }

    fn leaf_cert_der(cn: &str, dns_sans: &[&str], ca: &TestCa) -> CertificateDer<'static> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
        let mut params =
            CertificateParams::new(dns_sans.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
                .expect("leaf params");
        params.distinguished_name.push(DnType::CommonName, cn);
        let cert = params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("sign leaf cert");
        CertificateDer::from(cert.der().to_vec())
    }

    fn node(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid test node name")
    }

    #[test]
    fn cn_host_and_full_node_name_rules() {
        let ca = TestCa::new();
        // RFC 6125 §6.4.4: Subject CN fallback applies only when no DNS/IP SANs exist.
        let host_cert = leaf_cert_der("host.example.com", &[], &ca);
        assert!(verify_node_name_pin(&host_cert, &node("n1@host.example.com")).is_ok());

        let node_cert = leaf_cert_der("node1@host.example.com", &[], &ca);
        assert!(verify_node_name_pin(&node_cert, &node("node1@host.example.com")).is_ok());
        assert!(verify_node_name_pin(&node_cert, &node("node2@host.example.com")).is_err());

        // When SANs are present, a non-matching SAN MUST NOT fall back to a matching CN.
        let san_suppresses_cn = leaf_cert_der("host.example.com", &["other.example.com"], &ca);
        assert!(verify_node_name_pin(&san_suppresses_cn, &node("n1@host.example.com")).is_err());
    }

    #[test]
    fn ipv6_bracketed_and_non_canonical_node_names_match_ip_san_octets() {
        let ca = TestCa::new();
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
        let mut params = CertificateParams::new(vec![]).expect("params");
        params
            .subject_alt_names
            .push(SanType::IpAddress("::1".parse().unwrap()));
        params
            .subject_alt_names
            .push(SanType::IpAddress("2001:db8::1".parse().unwrap()));
        let ipv6_cert = CertificateDer::from(
            params
                .signed_by(&key, &ca.cert, &ca.key)
                .expect("sign ipv6 cert")
                .der()
                .to_vec(),
        );

        assert!(verify_node_name_pin(&ipv6_cert, &node("n1@[::1]")).is_ok());
        assert!(verify_node_name_pin(&ipv6_cert, &node("n1@[2001:0db8::1]")).is_ok());
        assert!(verify_node_name_pin(&ipv6_cert, &node("n1@[2001:0db8::2]")).is_err());
    }

    #[test]
    fn san_dns_and_ip_matches_and_mismatches() {
        let ca = TestCa::new();
        let dns_cert = leaf_cert_der("irrelevant", &["HOST.EXAMPLE.COM"], &ca);
        assert!(
            ServerSidePinVerifier
                .verify(&dns_cert, &[], &node("n1@host.example.com"))
                .is_ok()
        );

        let bad_cert = leaf_cert_der("attacker.example.com", &["attacker.example.com"], &ca);
        let err = verify_node_name_pin(&bad_cert, &node("n1@host.example.com")).unwrap_err();
        assert!(err.reason.contains("host.example.com"));

        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
        let mut params = CertificateParams::new(vec![]).expect("params");
        params
            .subject_alt_names
            .push(SanType::IpAddress("127.0.0.1".parse().unwrap()));
        let ip_cert = CertificateDer::from(
            params
                .signed_by(&key, &ca.cert, &ca.key)
                .expect("sign ip cert")
                .der()
                .to_vec(),
        );
        assert!(verify_node_name_pin(&ip_cert, &node("n1@127.0.0.1")).is_ok());
    }

    #[test]
    fn acceptor_verifier_fails_closed_without_peer_node_when_enabled() {
        let ca = TestCa::new();
        let cert = leaf_cert_der("client.example.com", &["client.example.com"], &ca);
        let claimed = node("impostor@other.example.com");
        assert!(
            ClientSidePinVerifier::new(true)
                .verify(&cert, &[], Some(&claimed))
                .is_err()
        );
        assert!(
            ClientSidePinVerifier::new(true)
                .verify(&cert, &[], None)
                .is_err()
        );
        assert!(
            ClientSidePinVerifier::new(false)
                .verify(&cert, &[], Some(&claimed))
                .is_ok()
        );
    }
}
