//! In-memory TLS certificate generation for unit tests.
//!
//! Generates a minimal CA + server cert + client cert chain using `rcgen`.
//! Called from `unit.rs` to build in-process TLS configurations without
//! depending on committed PEM files.

use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256, SanType,
};

// Each integration-test binary that consumes this helper imports the
// module separately; tests exercising TlsMode::Insecure (e.g. the adapter
// swap test) never read the CA or client material. Annotate the fields
// rather than per-test allow attributes.
#[allow(dead_code)]
pub struct TestCerts {
    pub ca_cert_der: Vec<u8>,
    pub server_cert_der: Vec<u8>,
    pub server_key_der: Vec<u8>,
    pub client_cert_der: Vec<u8>,
    pub client_key_der: Vec<u8>,
}

pub fn generate_test_certs() -> TestCerts {
    // CA key and cert.
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate CA key");
    let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");
    let ca_cert_der = ca_cert.der().to_vec();

    // Server cert signed by CA, with localhost SAN.
    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate server key");
    let mut server_params =
        CertificateParams::new(vec!["localhost".to_owned()]).expect("server params");
    server_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    server_params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid IP")));
    let server_cert = server_params
        .signed_by(&server_key, &ca_cert, &ca_key)
        .expect("sign server cert");
    let server_cert_der = server_cert.der().to_vec();
    let server_key_der = server_key.serialize_der();

    // Client cert signed by CA.
    let client_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate client key");
    let mut client_params =
        CertificateParams::new(vec!["test-client".to_owned()]).expect("client params");
    client_params
        .distinguished_name
        .push(DnType::CommonName, "test-client");
    let client_cert = client_params
        .signed_by(&client_key, &ca_cert, &ca_key)
        .expect("sign client cert");
    let client_cert_der = client_cert.der().to_vec();
    let client_key_der = client_key.serialize_der();

    TestCerts {
        ca_cert_der,
        server_cert_der,
        server_key_der,
        client_cert_der,
        client_key_der,
    }
}
