//! CN/SAN-to-node-name pinning for mutual-TLS distribution.
//!
//! # The impersonation hazard
//!
//! CA verification alone proves "this cert was issued by our CA". It does
//! *not* prove "this cert was issued for the specific node I am connecting
//! to". Without CN/SAN pinning, any node holding a cert from the same CA
//! can impersonate any cluster member. The attack surface is modest in a
//! well-managed cluster but becomes real the moment a node is compromised
//! or a cert is mis-issued: the attacker can present a valid CA-issued cert
//! for a *different* node and the acceptor has no basis to refuse it at the
//! TLS layer.
//!
//! # The OTP model
//!
//! OTP's TLS distribution supports a custom `verify_fun` in `ssl_dist_opts`.
//! The verify_fun receives the peer cert after chain validation passes and
//! can apply additional constraints; CN/host matching is the canonical use.
//! Note the asymmetry OTP itself has: the *initiator* (`verify_server`)
//! knows the node it dialed and pins the server cert to it; the *acceptor*
//! (`verify_client`) does not know the connecting peer's node identity at
//! TLS time, so it checks the cert against a configured allowed-host list
//! and, when that list is empty, allows any CA-valid client cert (the
//! `{[],_}` "Allow all hosts" clause).
//!
//! DREAM closes that acceptor-side identity gap. The initiator-side pin
//! (`node_name_pin`, default `true`) runs during TLS because the target node
//! is already known. On the acceptor side, erly first performs WebPKI chain
//! validation during TLS, retains the client certificate chain, completes the
//! distribution handshake, and then calls the client-side pin verifier with the
//! final node name from `send_name`. A certificate issued by the trusted CA
//! for another node is therefore rejected before the connection enters the
//! peer pool.
//!
//! # How pinning works
//!
//! Given the peer's expected `NodeName` (e.g. `node1@host.example.com`) with
//! `host = "host.example.com"`:
//!
//! 1. Walk the SAN `DNSName` entries of the peer's leaf certificate. If any
//!    DNS SAN matches the host, ACCEPT.
//! 2. Else check the Subject CN. If the CN equals the host *or* the full
//!    `name@host` string, ACCEPT.
//! 3. Else REJECT with a [`VerifyError`] naming the expected host.
//!
//! The match is an exact case-insensitive ASCII comparison. Wildcard DNS
//! names (RFC 2818) are **not** expanded: dist node names are not browser
//! hostnames, and wildcard matching opens impersonation across a wildcard
//! domain. If you need per-node certs you need per-node CN/SAN.
//!
//! # Placement in the verify pipeline
//!
//! This verifier is injected into the `additional_verifier` slot of
//! [`erly_erldist_tls_tokio::TlsClientMode`] (initiator side: verifying the
//! acceptor's server cert) and the `client_cert_verifier` slot of
//! [`erly_erldist_tls_tokio::TlsServerMode::MutualAuth`] (acceptor side:
//! verifying the initiator's client cert). Both slots run *after* rustls's
//! built-in X.509 chain validation; a wrong-CA peer is already rejected
//! before we ever see it.
//!
//! For the acceptor side the expected node name is not available at TLS time,
//! so erly invokes the hook after the distribution handshake. When pinning is
//! enabled, a missing `peer_node` is an adapter invariant violation and fails
//! closed.

use erly_erldist_tls_tokio::{ClientCertVerifier, ServerCertVerifier, VerifyError};
use erly_symbols::NodeName;
use rustls::pki_types::CertificateDer;
use x509_parser::prelude::*;

// ---------------------------------------------------------------------------
// Server-side (acceptor verifying client cert): ClientSidePinVerifier
// ---------------------------------------------------------------------------

/// Client-cert verifier that pins the peer's cert CN/SAN to the expected
/// node name on the acceptor side.
///
/// rustls validates the client chain first. Once the distribution handshake
/// establishes the peer's final node name, erly invokes this verifier with
/// `Some(peer_node)` and the retained certificate chain. This post-handshake
/// check is stricter than OTP's empty-allowed-host default: a CA-valid
/// certificate for another node is not enough to join the cluster.
#[derive(Debug)]
pub(crate) struct ClientSidePinVerifier {
    /// Whether to require the certificate identity to match the claimed node.
    pub(crate) pin_enabled: bool,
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

// ---------------------------------------------------------------------------
// Client-side (initiator verifying server cert): ServerSidePinVerifier
// ---------------------------------------------------------------------------

/// Server-cert verifier that pins the peer's cert CN/SAN to the expected
/// node name on the initiator side.
///
/// The initiator knows the target node name before the TLS handshake, so
/// `peer_node` is always available and the pin is checked during the
/// TLS handshake itself (mirroring OTP's `verify_server/3`).
#[derive(Debug)]
pub(crate) struct ServerSidePinVerifier;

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

// ---------------------------------------------------------------------------
// Core pin logic
// ---------------------------------------------------------------------------

/// Check that the leaf certificate's CN or SAN entries name `node`.
///
/// Acceptance rules (applied in order), with `host = node.host()`:
/// 1. Any `DNSName` SAN entry case-insensitively equals `host` -> ACCEPT.
/// 2. Any `IPAddress` SAN whose textual representation equals `host` -> ACCEPT.
///    Covers node names whose host part is a bare IP literal (e.g.
///    `node@127.0.0.1`), which is common in test/dev clusters.
/// 3. The Subject CN case-insensitively equals `host`, or the complete
///    `name@host` node name -> ACCEPT. The full-node-name form is strictly
///    narrower than the host form: it can only name this one node, so a cert
///    issued for a sibling node on the same host still fails. OTP builds node
///    identities from certificates the same way, joining a SAN `directoryName`
///    common name to a SAN `dNSName` host (`inet_tls_dist:cert_nodes/1`).
/// 4. All else -> REJECT.
///
/// SAN entries are matched against the host alone: `@` is not a legal DNS
/// label character, so a `name@host` DNS SAN is malformed rather than useful.
///
/// Wildcard expansion is intentionally not supported; see module-level docs.
///
/// # Errors
///
/// Returns `Err` if the certificate cannot be parsed or if no CN/SAN entry
/// matches the expected node. The error message names the expected node and
/// lists the CN and SAN entries seen, for diagnosis.
pub fn verify_node_name_pin(cert: &CertificateDer<'_>, node: &NodeName) -> Result<(), VerifyError> {
    let host = node.host();
    let (_, x509) = X509Certificate::from_der(cert.as_ref()).map_err(|e| {
        VerifyError::new(format!("CN/SAN pin: failed to parse peer certificate: {e}"))
    })?;

    // Step 1 + 2: check SAN entries (DNS and IP).
    if let Ok(Some(san_ext)) = x509.tbs_certificate.subject_alternative_name() {
        for gn in &san_ext.value.general_names {
            match gn {
                GeneralName::DNSName(dns) => {
                    if dns.eq_ignore_ascii_case(host) {
                        tracing::trace!(host, san = dns, "CN/SAN pin: SAN DNS match");
                        return Ok(());
                    }
                }
                GeneralName::IPAddress(bytes) => {
                    // Parse the raw bytes to a textual IP and compare. The node
                    // host might be "127.0.0.1" or "::1" etc.
                    let ip_text = ip_bytes_to_string(bytes);
                    if ip_text.as_deref().is_some_and(|s| s == host) {
                        tracing::trace!(host, ip = ?ip_text, "CN/SAN pin: SAN IP match");
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }

    // Step 3: check Subject CN against the host and against the complete
    // `name@host` node name. A CN carrying the full node name is a narrower
    // claim than the host, not a wider one.
    for cn_attr in x509.tbs_certificate.subject().iter_common_name() {
        if let Ok(cn) = cn_attr.as_str()
            && (cn.eq_ignore_ascii_case(host) || cn.eq_ignore_ascii_case(node.as_str()))
        {
            tracing::trace!(host, cn, "CN/SAN pin: CN match");
            return Ok(());
        }
    }

    // Rejected: build a diagnostic listing what we saw.
    let sans: Vec<String> = x509
        .tbs_certificate
        .subject_alternative_name()
        .ok()
        .flatten()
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

    let reason = format!(
        "CN/SAN pin rejected: expected node '{node}' (host '{host}'), \
         cert CN={cn_list:?}, SANs={sans:?}."
    );
    tracing::debug!(%reason, "CN/SAN pin: REJECTED");
    Err(VerifyError::new(reason))
}

/// Convert raw SAN IP address bytes to a display string.
///
/// X.509 IPAddress SANs are encoded as 4 bytes (IPv4) or 16 bytes (IPv6).
/// Returns `None` for any other length (malformed SAN -- not our cert to accept).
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use erly_erldist_tls_tokio::ClientCertVerifier;
    use erly_symbols::NodeName;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
    };
    use rustls::pki_types::CertificateDer;

    use super::{ClientSidePinVerifier, verify_node_name_pin};

    // -----------------------------------------------------------------------
    // Cert builder helpers
    // -----------------------------------------------------------------------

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
                .push(DnType::CommonName, "DREAM Test CA");
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let cert = params.self_signed(&key).expect("self-sign CA");
            Self { cert, key }
        }
    }

    /// Build a DER-encoded leaf cert with the given CN and SANs, signed by `ca`.
    fn leaf_cert_der(cn: &str, dns_sans: &[&str], ca: &TestCa) -> Vec<u8> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
        let mut params =
            CertificateParams::new(dns_sans.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .expect("leaf params");
        params.distinguished_name.push(DnType::CommonName, cn);
        let cert = params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("sign leaf cert");
        cert.der().to_vec()
    }

    fn to_cert_der(bytes: Vec<u8>) -> CertificateDer<'static> {
        CertificateDer::from(bytes)
    }

    fn node(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid test node name")
    }

    // -----------------------------------------------------------------------
    // CN match tests
    // -----------------------------------------------------------------------

    /// A cert whose CN equals the host is accepted.
    #[test]
    fn cn_match_accepted() {
        let ca = TestCa::new();
        // CN = "host.example.com", no SANs.
        // rcgen requires at least one SAN when SAN list is empty to avoid
        // errors -- use a dummy DNS SAN that does not match the host under test.
        let der = to_cert_der(leaf_cert_der(
            "host.example.com",
            &["other.example.com"],
            &ca,
        ));
        assert!(
            verify_node_name_pin(&der, &node("n1@host.example.com")).is_ok(),
            "CN matching the host must be accepted"
        );
    }

    /// A cert whose CN is the complete `name@host` node name is accepted for
    /// exactly that node, and rejected for a sibling node on the same host.
    ///
    /// The full-node-name CN is a narrower claim than a host CN, so admitting
    /// it cannot widen who may connect. OTP builds node identities from
    /// certificates the same way (`inet_tls_dist:cert_nodes/1` joins a SAN
    /// `directoryName` common name to a SAN `dNSName` host).
    #[test]
    fn cn_full_node_name_accepted_only_for_that_node() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "node1@host.example.com",
            &["other.example.com"],
            &ca,
        ));
        assert!(
            verify_node_name_pin(&der, &node("node1@host.example.com")).is_ok(),
            "a CN carrying the complete node name must be accepted for that node"
        );
        assert!(
            verify_node_name_pin(&der, &node("node2@host.example.com")).is_err(),
            "a full-node-name CN must not admit a sibling node on the same host"
        );
    }

    /// A cert whose CN does not match the host AND has no matching SANs is
    /// rejected. This is the core security invariant: a cert for a different
    /// node must not be accepted.
    #[test]
    fn cn_mismatch_rejected() {
        let ca = TestCa::new();
        // CN = "attacker.example.com" -- not the expected host.
        let der = to_cert_der(leaf_cert_der(
            "attacker.example.com",
            &["attacker.example.com"],
            &ca,
        ));
        let result = verify_node_name_pin(&der, &node("n1@host.example.com"));
        assert!(
            result.is_err(),
            "a cert with a mismatched CN must be rejected"
        );
        let err = result.unwrap_err();
        assert!(
            err.reason.contains("host.example.com"),
            "error message must name the expected host: {err:?}"
        );
    }

    /// A cert with a DNS SAN that matches the host is accepted even when the
    /// CN is different. SAN takes precedence in the algorithm (checked first).
    #[test]
    fn san_dns_match_accepted() {
        let ca = TestCa::new();
        // CN = something irrelevant; SAN DNS = host.example.com.
        let der = to_cert_der(leaf_cert_der("irrelevant-cn", &["host.example.com"], &ca));
        assert!(
            verify_node_name_pin(&der, &node("n1@host.example.com")).is_ok(),
            "DNS SAN matching the host must be accepted"
        );
    }

    /// Case-insensitive CN match (OTP atoms and hostnames can appear in
    /// mixed case; RFC 4517 says CN values are case-insensitive).
    #[test]
    fn cn_case_insensitive_match() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "HOST.EXAMPLE.COM",
            &["HOST.EXAMPLE.COM"],
            &ca,
        ));
        assert!(
            verify_node_name_pin(&der, &node("n1@host.example.com")).is_ok(),
            "CN match must be case-insensitive"
        );
    }

    /// Case-insensitive SAN match.
    #[test]
    fn san_case_insensitive_match() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der("irrelevant-cn", &["HOST.EXAMPLE.COM"], &ca));
        assert!(
            verify_node_name_pin(&der, &node("n1@host.example.com")).is_ok(),
            "SAN DNS match must be case-insensitive"
        );
    }

    /// When multiple SANs are present, any matching entry accepts.
    #[test]
    fn multiple_sans_one_matches() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "irrelevant-cn",
            &["other.example.com", "host.example.com", "third.example.com"],
            &ca,
        ));
        assert!(
            verify_node_name_pin(&der, &node("n1@host.example.com")).is_ok(),
            "any matching SAN should accept the cert"
        );
    }

    #[test]
    fn acceptor_pin_checks_the_post_handshake_peer_node() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "client.example.com",
            &["client.example.com"],
            &ca,
        ));
        let claimed = NodeName::parse("impostor@other.example.com").expect("valid node name");
        let result = ClientSidePinVerifier { pin_enabled: true }.verify(&der, &[], Some(&claimed));

        assert!(
            result.is_err(),
            "a trusted certificate for another host must not authorize the claimed node"
        );
    }

    #[test]
    fn enabled_acceptor_pin_fails_closed_without_a_peer_node() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "client.example.com",
            &["client.example.com"],
            &ca,
        ));
        let result = ClientSidePinVerifier { pin_enabled: true }.verify(&der, &[], None);

        assert!(
            result.is_err(),
            "missing post-handshake identity must not silently bypass the pin"
        );
    }

    #[test]
    fn disabled_acceptor_pin_uses_ca_membership_as_the_identity_policy() {
        let ca = TestCa::new();
        let der = to_cert_der(leaf_cert_der(
            "client.example.com",
            &["client.example.com"],
            &ca,
        ));
        let claimed = NodeName::parse("other@other.example.com").expect("valid node name");
        let result = ClientSidePinVerifier { pin_enabled: false }.verify(&der, &[], Some(&claimed));

        assert!(
            result.is_ok(),
            "an explicitly disabled pin must not match CN/SAN"
        );
    }
}
