//! Public-MFA differential for advertised crypto metadata.
//!
//! A committed real `.beam` asks `crypto:supports/1` for every advertised hash
//! and cipher, obtains each `hash_info/1` or `cipher_info/1` map, and sorts the
//! resulting rows. The same bytecode runs on pinned C BEAM and DREAM so missing
//! metadata, map-shape drift, and value drift are compared structurally.

use std::{path::Path, process::Command};

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;

#[path = "support/selected_value.rs"]
mod selected_value;

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

fn otp_result(erl: &Path, fixture_dir: &Path) -> Term {
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-pz")
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Bin = term_to_binary(crypto_info_completeness:run()), ".to_owned()
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP crypto metadata oracle");
    assert!(
        output.status.success(),
        "pinned OTP crypto metadata oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .last()
        .expect("OTP crypto metadata oracle emitted ETF hex");
    erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP crypto metadata ETF")
}

#[test]
fn every_advertised_hash_and_cipher_info_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let otp_ebins = otp.ebin_dirs().expect("pinned OTP code path must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp_ebins.clone()));
    let crypto_beam = otp_ebins
        .iter()
        .map(|ebin| ebin.join("crypto.beam"))
        .find(|candidate| candidate.is_file())
        .expect("pinned OTP crypto.beam must exist");
    vm.load(&crypto_beam)
        .expect("pinned OTP crypto.beam must load on DREAM");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "crypto_info_completeness",
    ))
    .expect("crypto_info_completeness.beam must load");
    let actual = vm
        .run_scheduled("crypto_info_completeness", "run", &[])
        .expect("crypto_info_completeness:run/0 must complete on DREAM");

    // ETF maps preserve wire association order, which is not BEAM map identity.
    // Import both trees under one VM and compare their exact semantic values.
    let scheduler = dreamvm_sched::Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm::build_bif_table(),
    )
    .expect("qualified test VM clock");
    let function = scheduler
        .atom_table()
        .intern("comparison")
        .expect("comparison atom");
    let prepared = scheduler
        .prepare_selected_direct_entry(function, &[selected_value::into_etf(actual), expected])
        .expect("build comparison operands under one exact VM");
    let mut values = prepared.args.into_iter();
    let mut comparison = dreamvm_term::OwnedTermExactCompareWorkspace::new(
        values.next().expect("DREAM value"),
        values.next().expect("OTP value"),
        Default::default(),
        Default::default(),
    );
    let ordering = (0..100_000)
        .find_map(|_| {
            match comparison
                .resume(256)
                .unwrap_or_else(|_| panic!("exact comparison fails"))
            {
                dreamvm_term::OwnedTermExactCompareProgress::Pending { .. } => None,
                dreamvm_term::OwnedTermExactCompareProgress::Ready { ordering, .. } => {
                    Some(ordering)
                }
            }
        })
        .expect("exact comparison completes within its bounded drive");
    assert_eq!(
        ordering,
        std::cmp::Ordering::Equal,
        "every algorithm advertised by crypto:supports/1 must have the exact \
         pinned-OTP hash_info/1 or cipher_info/1 map"
    );
}
