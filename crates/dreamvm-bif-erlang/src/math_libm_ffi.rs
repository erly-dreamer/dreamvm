//! Host math functions used by OTP's `erl_math.c` on Unix.
//!
//! OTP calls the host's `erf` and `erfc` directly. Rust `std` exposes neither,
//! and the safe pure-Rust `libm` crate differs from this host's C `erfc` by one
//! ULP in the deep tail. Calling the same host library closes that observable
//! BEAM gap. This small C ABI boundary is necessary FFI under ADR 0021.
#![allow(unsafe_code)]

#[cfg(unix)]
#[link(name = "m")]
unsafe extern "C" {
    #[link_name = "erf"]
    fn host_erf(value: libc::c_double) -> libc::c_double;
    #[link_name = "erfc"]
    fn host_erfc(value: libc::c_double) -> libc::c_double;
}

/// Evaluate `erf` with the same host math library as C BEAM.
pub(crate) fn erf(value: f64) -> f64 {
    #[cfg(unix)]
    {
        // SAFETY: C `double` has the same ABI as `f64` on the Unix targets.
        // The function receives and returns scalars and retains no pointer.
        unsafe { host_erf(value) }
    }
    #[cfg(not(unix))]
    {
        libm::erf(value)
    }
}

/// Evaluate `erfc` with the same host math library as C BEAM.
pub(crate) fn erfc(value: f64) -> f64 {
    #[cfg(unix)]
    {
        // SAFETY: The C ABI and scalar-only call satisfy the same invariants
        // as `erf` above. The host implementation owns its internal state.
        unsafe { host_erfc(value) }
    }
    #[cfg(not(unix))]
    {
        libm::erfc(value)
    }
}
