//! API tests for `rizer-companion-beams`.
//!
//! These tests exercise the Rust API -- `all()`, `for_otp_major`, struct
//! fields, and the `COMPANION_PROTOCOL_VSN` constant.  BEAM-file structural
//! validation (chunk layout, `vsn` attribute parse) is intentionally absent
//! here: it would require a `rizer-beam-format` dependency and a same-layer
//! DAG that does not pay its weight for this crate.  The `xtask
//! check-companion-beams` idempotency gate covers structural drift via the
//! gen round-trip.

use rizer_companion_beams::{COMPANION_PROTOCOL_VSN, all, for_otp_major};

#[test]
fn all_nonempty() {
    assert!(all().len() >= 3, "expected at least three bundled .beams");
}

#[test]
fn all_sorted_ascending() {
    let entries = all();
    for w in entries.windows(2) {
        assert!(
            w[0].otp_major < w[1].otp_major,
            "otp_major not strictly ascending: {} then {}",
            w[0].otp_major,
            w[1].otp_major
        );
    }
}

#[test]
fn entries_have_expected_majors() {
    let majors: Vec<u32> = all().iter().map(|b| b.otp_major).collect();
    assert!(majors.contains(&26), "missing OTP 26");
    assert!(majors.contains(&27), "missing OTP 27");
    assert!(majors.contains(&28), "missing OTP 28");
}

#[test]
fn bytes_nonempty() {
    for entry in all() {
        assert!(
            !entry.bytes.is_empty(),
            "OTP {}: bytes is empty",
            entry.otp_major
        );
    }
}

#[test]
fn module_is_rizer_companion() {
    for entry in all() {
        assert_eq!(
            entry.module.as_str(),
            "rizer_companion",
            "OTP {}: unexpected module name {:?}",
            entry.otp_major,
            entry.module.as_str()
        );
    }
}

#[test]
fn vsn_matches_protocol() {
    for entry in all() {
        assert_eq!(
            entry.companion_vsn, COMPANION_PROTOCOL_VSN,
            "OTP {}: companion_vsn {} != COMPANION_PROTOCOL_VSN {}",
            entry.otp_major, entry.companion_vsn, COMPANION_PROTOCOL_VSN
        );
    }
}

#[test]
fn for_otp_major_hits() {
    assert!(for_otp_major(26).is_some(), "expected Some for OTP 26");
    assert!(for_otp_major(27).is_some(), "expected Some for OTP 27");
    assert!(for_otp_major(28).is_some(), "expected Some for OTP 28");
    assert!(for_otp_major(99).is_none(), "expected None for OTP 99");
}
