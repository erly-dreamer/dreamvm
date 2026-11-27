//! Differential: the crypto cipher table and the generic `aes_ofb` alias,
//! DREAM vs the pinned OTP 29.0.5.
//!
//! OTP provides only the keyed `aes_{128,192,256}_ofb` providers. It omits
//! `aes_ofb` from `crypto:supports(ciphers)` and rejects it at provider lookup
//! (`api_ng.c`'s `get_init_args`) with
//! `{badarg, {"api_ng.c", 244}, "Unknown cipher"}`. DREAM once accepted the
//! alias as a convenience; a default VM must answer exactly as OTP does.
//!
//! The committed `crypto_aes_ofb_oracle` fixture returns the sorted cipher
//! list's `erlang:phash2/1` and length, whether `aes_ofb` is present, the
//! caught `crypto_one_time/5` and `crypto_init/4` results for `aes_ofb`, and
//! one keyed `aes_128_ofb` vector.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::tempdir;

const MODULE: &str = "crypto_aes_ofb_oracle";

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

#[test]
fn dream_cipher_table_and_aes_ofb_rejection_match_pinned_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = tempdir("crypto-aes-ofb");
    let fixture = directory.join(format!("{MODULE}.beam"));
    std::fs::write(
        &fixture,
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage the committed crypto fixture");
    let wall = Duration::from_secs(60);

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args([
            "-eval",
            &format!("io:format(\"~0p~n\", [{MODULE}:run()]), halt(0)."),
        ]);
    let oracle = support::run_bounded(reference, wall);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "pinned crypto probe failed: {:?}, timeout: {}\n{}\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );
    // The oracle's claims, stated so a drifted OTP cannot turn the comparison
    // vacuous: no alias, the exact provider-lookup rejection, and the keyed
    // AES-128-OFB keystream over <<"abc">> with a zero key and IV.
    let unknown = r#"{error,{badarg,{"api_ng.c",244},"Unknown cipher"}}"#;
    let expected_tail = format!(",false,{unknown},{unknown},<<7,139,40>>}}");
    assert!(
        compact(&oracle.stdout).ends_with(&compact(&expected_tail)),
        "pinned OTP oracle drifted: {}",
        oracle.stdout
    );

    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(&fixture)
        .arg(format!("{MODULE}:run/0"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, wall);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM crypto probe failed: {:?}, timeout: {}\n{}\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "DREAM's cipher table or aes_ofb answer differs from pinned OTP"
    );
}
