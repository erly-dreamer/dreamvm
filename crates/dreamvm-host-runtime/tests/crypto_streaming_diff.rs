//! Real-BEAM differential from crypto's public wrappers to its private NIFs.
//!
//! The selected profile proves the private providers and yielding terminal at
//! their typed boundaries. Running this public-wrapper differential there also
//! requires migrating the broader OTP `crypto.beam` BIF import surface.

#![cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]

use std::process::Command;

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "crypto_streaming_oracle";

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("fixture atom")
}

fn run_pinned_otp(function: &str) -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result={FIXTURE}:{function}(), ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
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

fn run_dream(function: &str) -> EtfTerm {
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
        .run_scheduled(FIXTURE, function, &[])
        .expect("crypto streaming fixture must complete on DREAM");

    dreamvm_etf::dream_to_etf(&result).expect("default streaming result converts to ETF")
}

fn assert_exact_at(path: &str, dream: &EtfTerm, otp: &EtfTerm) {
    if dream == otp {
        return;
    }
    match (dream, otp) {
        (EtfTerm::Tuple(dream), EtfTerm::Tuple(otp)) if dream.len() == otp.len() => {
            for (index, (dream, otp)) in dream.iter().zip(otp).enumerate() {
                assert_exact_at(&format!("{path}.tuple[{index}]"), dream, otp);
            }
        }
        (
            EtfTerm::List {
                elements: dream,
                tail: dream_tail,
            },
            EtfTerm::List {
                elements: otp,
                tail: otp_tail,
            },
        ) if dream.len() == otp.len() => {
            for (index, (dream, otp)) in dream.iter().zip(otp).enumerate() {
                assert_exact_at(&format!("{path}.list[{index}]"), dream, otp);
            }
            assert_exact_at(&format!("{path}.tail"), dream_tail, otp_tail);
        }
        (EtfTerm::Map(dream), EtfTerm::Map(otp)) if dream.len() == otp.len() => {
            for (key, dream_value) in dream {
                let (_, otp_value) = otp
                    .iter()
                    .find(|(otp_key, _)| otp_key == key)
                    .unwrap_or_else(|| panic!("{path}: OTP map lacks DREAM key {key:?}"));
                assert_exact_at(&format!("{path}.map[{key:?}]"), dream_value, otp_value);
            }
        }
        _ => panic!("{path}: DREAM {dream:?} != pinned OTP {otp:?}"),
    }
}

#[test]
fn public_crypto_streaming_wrappers_reach_private_nifs_and_match_pinned_otp() {
    let dream = run_dream("run");
    let otp = run_pinned_otp("run");
    assert_exact_at("crypto_streaming_oracle:run/0", &dream, &otp);
}

#[test]
fn fixed_overlength_is_refused_without_returning_otp_uninitialized_tail() {
    assert_eq!(
        run_dream("fixed_overlength_dream_refusal"),
        EtfTerm::Atom(atom("safe_fixed_overlength_refusal")),
        "DREAM must report the stable line-583 failure instead of returning an unsafe tail",
    );
    assert_eq!(
        run_pinned_otp("fixed_overlength_otp_classification"),
        EtfTerm::Atom(atom("unsafe_overlength_33_prefix_matches")),
        "the pinned OTP control must remain the classified 33-byte leak with a valid digest prefix",
    );
}
