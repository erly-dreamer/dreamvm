//! Fixture-scoped EPMD ownership (starts epmd; the fixture test also starts erl).

#![cfg(feature = "otp-harness")]
use dreamvm_test_support::otp_harness::{EpmdGuard, OtpFixture, OtpNodeSpec, free_port};
use std::net::TcpStream;

#[test]
fn epmd_a_second_guard_on_a_taken_port_is_refused_and_the_first_keeps_running() {
    if !dreamvm_test_support::otp_harness::epmd_available() {
        return;
    }
    let first = EpmdGuard::start(free_port().unwrap()).expect("start first epmd");
    assert!(
        EpmdGuard::start(first.port()).is_none(),
        "second guard borrowed another epmd"
    );
    let opts = erly_epmd::blocking::ConnectOptions {
        port: first.port(),
        ..Default::default()
    };
    erly_epmd::blocking::port_please("_ownership_probe_", "127.0.0.1", &opts)
        .expect("first epmd still answers");
    let second = EpmdGuard::start(free_port().unwrap()).expect("start independent epmd");
    drop(second);
    erly_epmd::blocking::port_please("_ownership_probe_", "127.0.0.1", &opts)
        .expect("dropping another guard preserves first");
}

#[test]
fn fixture_epmd_is_gone_after_the_fixture_drops() {
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let fixture = OtpFixture::start(&OtpNodeSpec::new("owned_epmd_drop").with_owned_epmd())
        .expect("start fixture");
    let port = fixture.epmd_port();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    drop(fixture);
    assert_eq!(
        TcpStream::connect(("127.0.0.1", port)).unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
}
