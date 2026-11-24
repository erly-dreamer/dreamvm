#![forbid(unsafe_code)]

//! Pinned OTP and ERTS version constants shared across configuration, runtime, and CLI layers.

/// Full OTP release targeted by DREAM's `mise.toml`-pinned compatibility surface.
pub const PINNED_OTP_VERSION: &str = "29.1.2";

/// ERTS release shipped by the `mise.toml`-pinned OTP (`OTP 29.1.2` -> `erts-17.1.1`).
pub const PINNED_ERTS_VERSION: &str = "17.1.1";

/// Return the full `mise.toml`-pinned OTP release string (`"29.1.2"`).
#[must_use]
pub const fn pinned_otp_version() -> &'static str {
    PINNED_OTP_VERSION
}

/// Return the ERTS version string reported by `erlang:system_info(version)` (`"17.1.1"`).
#[must_use]
pub const fn pinned_erts_version() -> &'static str {
    PINNED_ERTS_VERSION
}

/// Return the compiled emulator build type (`"debug"` under `debug_assertions`, `"opt"` otherwise).
#[must_use]
pub const fn compiled_emulator_type() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "opt"
    }
}
