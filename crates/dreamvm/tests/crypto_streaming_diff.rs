//! Real-BEAM differential for crypto's four public streaming-hash operations.

use std::process::Command;

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

const FIXTURE: &str = "crypto_streaming_oracle";

fn run_pinned_otp() -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result={FIXTURE}:run(), ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP crypto streaming oracle");
    assert!(
        output.status.success(),
        "pinned OTP crypto streaming oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    erly_etf::decode_with_prefix(&output.stdout)
        .expect("pinned OTP crypto streaming oracle emits one ETF term")
}

fn run_dream() -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let otp_ebins = otp.ebin_dirs().expect("pinned OTP code path must exist");
    let crypto_beam = otp_ebins
        .iter()
        .map(|ebin| ebin.join("crypto.beam"))
        .find(|candidate| candidate.is_file())
        .expect("pinned OTP crypto.beam must exist");

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp_ebins));
    vm.load(&crypto_beam)
        .expect("pinned OTP crypto.beam must load on DREAM");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("crypto streaming fixture must load on DREAM");
    let result = vm
        .run_scheduled(FIXTURE, "run", &[])
        .expect("crypto streaming fixture must complete on DREAM");

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        dreamvm_etf::dream_to_etf(&result).expect("default streaming result converts to ETF")
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        dreamvm_etf::owned_to_etf(result).expect("selected streaming result converts to ETF")
    }
}

#[test]
fn crypto_streaming_matches_pinned_otp_exactly() {
    assert_eq!(
        run_dream(),
        run_pinned_otp(),
        "public streaming-hash behavior must match pinned OTP"
    );
}
