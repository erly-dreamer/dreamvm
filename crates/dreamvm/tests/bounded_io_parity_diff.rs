//! Public-MFA differential for bounded OS/file/service-database parity edges.
//!
//! The committed real `.beam` exercises wrapper guards, exact exception tops,
//! permissive file-mode translation, and host-order service-port truncation on
//! both pinned C BEAM and DREAM against the same files and service database.

use std::{path::Path, process::Command};

use dreamvm::Vm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_test_toolchain::OtpInstallation;

#[path = "support/selected_value.rs"]
mod selected_value;

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

fn otp_result(erl: &Path, fixture_dir: &Path, sandbox: &Path) -> Term {
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-pz")
        .arg(fixture_dir)
        .env("DREAM_BOUNDED_IO_SANDBOX", sandbox)
        .arg("-eval")
        .arg(
            "Sandbox = list_to_binary(os:getenv(\"DREAM_BOUNDED_IO_SANDBOX\")), ".to_owned()
                + "Bin = term_to_binary(bounded_io_parity:run(Sandbox)), "
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP bounded-I/O oracle");
    assert!(
        output.status.success(),
        "pinned OTP bounded-I/O oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .last()
        .expect("OTP bounded-I/O oracle emitted ETF hex");
    dreamvm_etf::binary_to_term(&decode_hex(hex)).expect("decode OTP bounded-I/O oracle ETF")
}

#[test]
fn bounded_io_and_system_edges_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let sandbox = tempfile::tempdir().expect("create bounded-I/O sandbox");
    std::fs::write(sandbox.path().join("open.txt"), b"open").expect("stage open fixture");
    std::fs::write(sandbox.path().join("source.txt"), b"abc").expect("stage copy source");
    let expected = otp_result(&erl, &fixture_dir, sandbox.path());

    // Restore the shared initial state after the OTP half created dest.txt.
    let destination = sandbox.path().join("dest.txt");
    if destination.exists() {
        std::fs::remove_file(&destination).expect("reset copy destination");
    }

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("bounded_io_parity"))
        .expect("bounded_io_parity.beam must load");
    #[cfg(feature = "term-heap-kernel-migration")]
    let actual = vm
        .run_scheduled_etf(
            "bounded_io_parity",
            "run",
            &[erly_etf::Term::Binary(
                sandbox.path().as_os_str().as_encoded_bytes().to_vec(),
            )],
        )
        .expect("bounded_io_parity:run/1 must complete on DREAM");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let actual = vm
        .run_scheduled(
            "bounded_io_parity",
            "run",
            &[Term::binary(
                sandbox.path().as_os_str().as_encoded_bytes().to_vec(),
            )],
        )
        .expect("bounded_io_parity:run/1 must complete on DREAM");

    assert_eq!(
        selected_value::into_etf(actual),
        dreamvm_etf::dream_to_etf(&expected).expect("OTP result projects to ETF"),
        "OS monitor guards, prim_file edges, and service lookup semantics must match OTP"
    );
}
