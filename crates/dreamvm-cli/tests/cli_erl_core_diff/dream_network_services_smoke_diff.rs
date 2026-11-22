//! Differential smoke tests for two network services, DREAM vs pinned OTP 29.
//!
//! - `inets` `httpd` serving a hermetic document root: raw `gen_tcp` HTTP/1.1
//!   requests (`GET` a file, `GET` a text file, a 404, `HEAD`, a directory
//!   listing) against `mod_get`, `mod_head` and `mod_dir`; volatile headers
//!   (`Date`, `ETag`, `Last-Modified`, `Server`) are normalized by the probe and
//!   every other byte of every response must match.
//! - A persistent TLS acceptor (`ssl:transport_accept/2` then `ssl:handshake/2`
//!   in a loop) that must stay live after two clients fail the handshake for
//!   presenting no client certificate.

#[allow(unused_imports)]
use crate::support;

use std::path::PathBuf;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};
use support::{erlc, otp_root, tempdir};

const HTTPD_PROBE_SRC: &str = include_str!("../behaviour_edges/net/httpd_serve_probe.erl");
const TLS_PROBE_SRC: &str =
    include_str!("../behaviour_edges/net/tls_acceptor_failed_handshake_liveness.erl");

#[test]
fn httpd_file_serving_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("httpd-serve-code");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("httpd_serve_probe", HTTPD_PROBE_SRC)],
    );
    let run = |dream: bool| -> String {
        let work = tempdir("httpd-serve-work");
        let root = work.join("docroot");
        std::fs::create_dir_all(&root).expect("create document root");
        let out: PathBuf = work.join("responses.txt");
        let eval = format!(
            "httpd_serve_probe:run([\"{}\", \"{}\"]), halt(0).",
            root.display(),
            out.display()
        );
        let run = support::run_erl_eval(dream, &otp_root, &code_dir, &[], &eval, &[]);
        assert!(
            !run.timed_out && run.code() == 0,
            "httpd probe (dream={dream}) failed: {}",
            run.combined()
        );
        std::fs::read_to_string(&out)
            .unwrap_or_else(|e| panic!("httpd probe (dream={dream}) wrote no responses: {e}"))
    };
    let oracle = run(false);
    assert!(
        oracle.contains("===BEGIN GET_FILE_200===") && oracle.contains("HTTP/1.1 200"),
        "pinned OTP served nothing useful:\n{oracle}"
    );
    assert_eq!(run(true), oracle, "httpd responses must match pinned OTP");
}

fn mint_self_signed(dir: &std::path::Path) -> (PathBuf, PathBuf) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm tls acceptor probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key");
    (cert_path, key_path)
}

#[test]
fn tls_acceptor_stays_live_after_failed_handshakes_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("tls-acceptor-code");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("tls_acceptor_failed_handshake_liveness", TLS_PROBE_SRC)],
    );
    let certs = tempdir("tls-acceptor-certs");
    let (cert, key) = mint_self_signed(&certs);
    let eval = format!(
        "{{ok, _}} = application:ensure_all_started(ssl), \
         R = (catch tls_acceptor_failed_handshake_liveness:run(<<\"{}\">>, <<\"{}\">>)), \
         io:format(\"~s ~0p~n\", [\"result ->\", R]), halt(0).",
        cert.display(),
        key.display()
    );
    support::assert_erl_eval_matches_otp(
        "tls acceptor liveness",
        &otp_root,
        &code_dir,
        &[],
        &eval,
        &[],
        1,
    );
}
