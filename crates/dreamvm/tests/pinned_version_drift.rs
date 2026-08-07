//! Drift guard for the pinned OTP/ERTS version constants.
//!
//! `dreamvm-interp` declares the OTP and ERTS versions DREAM emulates
//! (`PINNED_OTP_VERSION` / `PINNED_ERTS_VERSION`) as hand-maintained constants,
//! because it is a layer-6 crate that must not reach out to the toolchain at
//! build time. That makes them a silent-drift hazard: bumping the OTP pin in
//! `mise.toml` without moving these constants leaves DREAM reporting the wrong
//! ERTS (the exact failure behind the 29.0.1 -> 29.0.5 r4 RELEASES
//! "divergence"). This test cross-checks the constants against the
//! `mise.toml`-pinned OTP install on disk, so the gate fails the moment the
//! two fall out of sync. It skips gracefully when no OTP install is
//! discoverable (pure-Rust CI without the BEAM toolchain).

#![cfg(test)]

mod support;

use std::fs;

#[test]
fn pinned_versions_match_the_discovered_otp_install() {
    let Some(root) = support::otp_root(file!()) else {
        return;
    };

    // `releases/start_erl.data` is `<erts_vsn> <otp_release_major>` (e.g.
    // "17.0.5 29"); `releases/<major>/OTP_VERSION` is the full OTP version.
    let start_erl_path = root.join("releases/start_erl.data");
    let start_erl = fs::read_to_string(&start_erl_path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", start_erl_path.display()));
    let mut parts = start_erl.split_whitespace();
    let discovered_erts = parts.next().expect("start_erl.data missing ERTS token");
    let otp_major = parts
        .next()
        .expect("start_erl.data missing OTP major token");

    let otp_version_path = root.join(format!("releases/{otp_major}/OTP_VERSION"));
    let discovered_otp = fs::read_to_string(&otp_version_path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", otp_version_path.display()))
        .trim()
        .to_string();

    assert_eq!(
        dreamvm_interp::pinned_erts_version(),
        discovered_erts,
        "PINNED_ERTS_VERSION is stale: the mise.toml OTP pin ships ERTS \
         {discovered_erts}. Bump PINNED_ERTS_VERSION in \
         dreamvm-interp/src/dispatch/runtime_system_info.rs.",
    );
    assert_eq!(
        dreamvm_interp::pinned_otp_version(),
        discovered_otp.as_str(),
        "PINNED_OTP_VERSION is stale: the mise.toml OTP pin is {discovered_otp}. \
         Bump PINNED_OTP_VERSION in \
         dreamvm-interp/src/dispatch/runtime_system_info.rs.",
    );
}
