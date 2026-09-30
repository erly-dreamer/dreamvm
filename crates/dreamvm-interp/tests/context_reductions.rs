//! Public `erlang:system_info(context_reductions)` differential.
//!
//! The same committed BEAM module runs under the pinned canonical C BEAM and
//! DREAM's scheduled interpreter. OTP returns `CONTEXT_REDS` from
//! `erl_bif_info.c::system_info_1`; DREAM reports the slot budget of its sole
//! production BEAM scheduling policy.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use std::process::Command;

use dreamvm::Vm;
use dreamvm_interp::{LatencyPolicy, SchedulingPolicy};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;

const FIXTURE: &str = "context_reductions";

fn pinned_otp_context_reductions() -> Option<i64> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("skipping pinned OTP differential: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("OTP version must match the workspace pin");
    otp.require_canonical_beam()
        .expect("context-reductions oracle must be C BEAM");

    let fixture_path = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let eval = concat!(
        "[Path]=init:get_plain_arguments(),",
        "{ok,Bytes}=file:read_file(Path),",
        "{module,context_reductions}=",
        "code:load_binary(context_reductions,Path,Bytes),",
        "io:format(\"~0p\",[context_reductions:run()]),",
        "halt(0)."
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl"))
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            eval,
            "-extra",
        ])
        .arg(fixture_path)
        .output()
        .expect("run pinned OTP context-reductions oracle");
    assert!(
        output.status.success(),
        "pinned OTP context-reductions oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = String::from_utf8(output.stdout)
        .expect("OTP observation must be UTF-8")
        .trim()
        .parse()
        .expect("OTP context_reductions must be an integer");
    Some(value)
}

#[test]
fn context_reductions_matches_pinned_otp_and_the_slot_budget() {
    let Some(otp_value) = pinned_otp_context_reductions() else {
        return;
    };

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("context_reductions fixture must load");
    let dream_value = vm
        .run_scheduled_etf(FIXTURE, "run", &[])
        .map(portable)
        .expect("context_reductions fixture must run");

    assert_eq!(dream_value, integer(otp_value));
    assert_eq!(
        dream_value,
        integer(i64::from(LatencyPolicy::SLOT_BUDGET)),
        "the public key must read the production BEAM slot authority"
    );
}
