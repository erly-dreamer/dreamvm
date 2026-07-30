//! TLS client configuration cache regression.

mod harness;

use std::sync::Arc;

use dreamvm_acceptance::pki::ClusterPki;

#[test]
fn repeated_identity_lookup_reuses_parsed_client_config() {
    let pki = ClusterPki::generate("tls-client-cache", 1);
    let first = harness::tls_client::https_client_config(
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .expect("generated PKI builds a client config");
    let second = harness::tls_client::https_client_config(
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .expect("cached PKI builds a client config");

    assert!(Arc::ptr_eq(&first, &second));
}
