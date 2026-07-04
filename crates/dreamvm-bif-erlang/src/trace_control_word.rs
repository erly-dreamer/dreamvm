//! Node-global trace control word (TCW) store.
//!
//! The trace control word is a single per-node 32-bit value, read by
//! `erlang:system_info(trace_control_word)` and mutated by
//! `erlang:system_flag(trace_control_word, Value)` (and by the `set_tcw` /
//! `get_tcw` trace match-spec action functions). OTP keeps it as one global
//! `Uint32` (`erts/emulator/beam/erl_db_util.c::db_get_trace_control_word` /
//! `db_set_trace_control_word`); the default is `0`.
//!
//! DREAM is single-node, so a process-global `AtomicU32` is the faithful home.
//! This module is the SHARED SEAM between two crates:
//!
//!   * the GETTER is reached from `dreamvm-interp`'s `system_info/1` handler
//!     (`dispatch::runtime_system_info`, the `trace_control_word` arm) via
//!     [`get`] -- `dreamvm-interp` depends on `dreamvm-bif-erlang`;
//!   * the SETTER is reached from `system_flag/2` here in `dreamvm-bif-erlang`
//!     via [`set`], which must validate `Value` is in `0..=u32::MAX` and return
//!     the prior TCW (OTP's `system_flag/2` returns the previous value).
//!
//! Both cross to the SAME `TRACE_CONTROL_WORD` cell, so a `system_flag` set is
//! observable through a subsequent `system_info` read.
//!
//! OTP source: `erl_db_util.c::db_get_trace_control_word` /
//! `db_set_trace_control_word`; `erl_bif_info.c::system_info_1`
//! `am_trace_control_word`; `bif.c::system_flag_2` `am_trace_control_word`.

use std::sync::atomic::{AtomicU32, Ordering};

/// The node-global trace control word. Default `0` (OTP's initial value).
static TRACE_CONTROL_WORD: AtomicU32 = AtomicU32::new(0);

/// Read the current trace control word (`0..=u32::MAX`).
///
/// Reached by `erlang:system_info(trace_control_word)`.
pub fn get() -> u32 {
    TRACE_CONTROL_WORD.load(Ordering::Relaxed)
}

/// Set the trace control word, returning the prior value.
///
/// Reached by `erlang:system_flag(trace_control_word, Value)`; OTP's
/// `system_flag/2` returns the previous TCW. The caller is responsible for
/// range-checking that `Value` fits in `0..=u32::MAX` (OTP raises `badarg`
/// otherwise) before narrowing to `u32`.
pub fn set(value: u32) -> u32 {
    TRACE_CONTROL_WORD.swap(value, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `set` returns the prior value and `get` observes the update -- the
    /// getter/setter reach the same cell (the cross-crate seam contract).
    #[test]
    fn set_returns_prior_and_get_observes() {
        // Default is 0.
        let prior = set(0xDEAD_BEEF);
        assert_eq!(prior, 0, "default TCW is 0");
        assert_eq!(get(), 0xDEAD_BEEF, "get observes the set value");

        let prior = set(0);
        assert_eq!(prior, 0xDEAD_BEEF, "set returns the displaced value");
        assert_eq!(get(), 0, "restored to 0");
    }
}
