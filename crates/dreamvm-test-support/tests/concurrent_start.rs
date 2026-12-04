//! EPMD ownership across concurrent fixtures.
//!
//! Fixtures started with `with_owned_epmd` each own an independent EPMD
//! instance; default-started fixtures share one lazy per-process EPMD and
//! suffix colliding short names so both registrations stay distinct (see
//! `OtpFixture::start`).

#![cfg(feature = "otp-harness")]
use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};
use std::collections::HashSet;
use std::thread;
use std::time::Duration;

#[test]
fn concurrent_fixtures_each_own_an_epmd() {
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let handles: Vec<_> = (0..4)
        .map(|i| {
            thread::spawn(move || {
                OtpFixture::start(
                    &OtpNodeSpec::new(format!("concurrent_start_{i}")).with_owned_epmd(),
                )
                .expect("start fixture")
            })
        })
        .collect();
    let fixtures: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let ports: HashSet<_> = fixtures.iter().map(OtpFixture::epmd_port).collect();
    assert_eq!(ports.len(), 4);
}

#[test]
fn two_fixtures_with_one_name_both_start() {
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let spec = OtpNodeSpec::new("same_name");
    let first = OtpFixture::start(&spec).expect("start first fixture");
    let second = OtpFixture::start(&spec).expect("start second fixture");
    // Default startup shares one EPMD and suffixes colliding names; pin
    // both halves of that contract, not just the survival outcome.
    assert_eq!(
        first.epmd_port(),
        second.epmd_port(),
        "default fixtures must share the per-process EPMD"
    );
    assert_ne!(
        first.node_name(),
        second.node_name(),
        "default fixtures must disambiguate a colliding short name"
    );
    drop(first);
    assert!(
        second.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(5)),
        "second fixture must answer independently after first drops"
    );
}
