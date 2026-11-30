//! Drift guard for the pinned OTP/ERTS version constants in `dreamvm_host_runtime::config_pins`.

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
        dreamvm_host_runtime::pinned_erts_version(),
        discovered_erts,
        "PINNED_ERTS_VERSION is stale: the mise.toml OTP pin ships ERTS \
         {discovered_erts}. Bump PINNED_ERTS_VERSION in dreamvm-host-runtime.",
    );
    assert_eq!(
        dreamvm_host_runtime::pinned_otp_version(),
        discovered_otp.as_str(),
        "PINNED_OTP_VERSION is stale: the mise.toml OTP pin is {discovered_otp}. \
         Bump PINNED_OTP_VERSION in dreamvm-host-runtime.",
    );
}
