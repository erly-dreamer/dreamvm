//! Direct host deep-certificate renderer against the pinned C BEAM decoder.
//! Uses the committed RSA certificate; no DREAM VM or replacement parser.
#![cfg(unix)]

use dreamvm_bif_crypto::decode_otp_certificate_deep_etf;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;
use std::process::Command;

const MARKER: &str = "DEEP_RSA_CERT_ETF:";
const CERTIFICATE: &[u8] = include_bytes!("fixtures/pubkey_sweep/cert_rsa.pem");

fn fields(term: &Term, length: usize) -> &[Term] {
    let Term::Tuple(fields) = term else {
        panic!("expected complete certificate record")
    };
    assert_eq!(fields.len(), length);
    fields
}

#[test]
fn host_deep_rsa_certificate_matches_full_pinned_otp_value() {
    let mut input = std::io::Cursor::new(CERTIFICATE);
    let mut certificates = rustls_pemfile::certs(&mut input);
    let der = certificates
        .next()
        .expect("committed certificate")
        .expect("valid PEM");
    assert!(
        certificates.next().is_none(),
        "exactly one original certificate"
    );
    let der = der.as_ref();
    let actual = decode_otp_certificate_deep_etf(der).expect("actual host renderer");
    let certificate = fields(&actual, 4);
    assert!(matches!(&certificate[0], Term::Atom(tag) if tag.as_str() == "OTPCertificate"));
    let tbs = fields(&certificate[1], 11);
    let spki = fields(&tbs[7], 3);
    assert!(matches!(&spki[0], Term::Atom(tag) if tag.as_str() == "OTPSubjectPublicKeyInfo"));
    let rsa = fields(&spki[2], 3);
    assert!(matches!(&rsa[0], Term::Atom(tag) if tag.as_str() == "RSAPublicKey"));
    assert!(
        matches!(&rsa[1], Term::BigInt(_)),
        "fixture reaches deep RSA magnitude rendering"
    );

    let bad: [&[u8]; 3] = [b"", b"not DER", &der[..der.len() - 1]];
    for bytes in bad {
        assert!(
            decode_otp_certificate_deep_etf(bytes).is_err(),
            "malformed certificate rejected"
        );
    }
    // Use explicit DREAM_OTP_ROOT in qualification to avoid PATH discovery.
    // Its version check reads OTP_VERSION; canonical engine identity is checked
    // INSIDE the same bounded child that authors the complete expected value.
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version()
        .expect("exact workspace OTP pin");
    let scratch = tempfile::tempdir().expect("on-disk test scratch via TMPDIR");
    std::fs::write(scratch.path().join("cert.der"), der).unwrap();
    let eval = concat!(
        "jit = erlang:system_info(emu_flavor), ",
        "{ok, Der} = file:read_file(\"cert.der\"), ",
        "Cert = public_key:pkix_decode_cert(Der, otp), ",
        "Bad = [<<>>, <<\"not DER\">>, binary:part(Der, 0, byte_size(Der)-1)], ",
        "true = lists:all(fun(B) -> ",
        "try public_key:pkix_decode_cert(B, otp) of _ -> false catch _:_ -> true end ",
        "end, Bad), ",
        "io:format(\"DEEP_RSA_CERT_ETF:~s~n\", [binary:encode_hex(term_to_binary(Cert))]), halt(0)."
    );
    let output = Command::new("timeout")
        .args(["--signal=TERM", "--kill-after=5s", "25s"])
        .arg(otp.executable("erl").expect("absolute pinned erl"))
        .args([
            "+S",
            "2:2",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            eval,
        ])
        .current_dir(scratch.path())
        .output()
        .expect("bounded actual C BEAM certificate oracle");
    assert!(
        output.status.success(),
        "OTP status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut values = stdout.lines().filter_map(|line| line.strip_prefix(MARKER));
    let hex = values.next().expect("one complete OTP certificate ETF");
    assert!(values.next().is_none(), "exactly one certificate result");
    assert!(hex.len().is_multiple_of(2));
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex"))
        .collect();
    let expected = erly_etf::decode_with_prefix(&bytes).expect("complete pinned certificate ETF");
    // Compare the ENTIRE record graph, not only the changed modulus/exponent.
    // erly decodes STRING_EXT into its ordinary SmallInteger list shape.
    assert_eq!(
        actual, expected,
        "host deep certificate differs from pinned OTP"
    );
}
