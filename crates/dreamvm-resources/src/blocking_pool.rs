//! Process-wide blocking-pool stamp -- the truthful answer to "how big is the
//! offload pool" (v0.8 F2).
//!
//! # Why a stamp and not a read
//!
//! DREAM's dirty/offload traps land on tokio's blocking pool
//! (`Handle::spawn_blocking`). Tokio does not expose that pool's CAP through any
//! runtime handle: `RuntimeMetrics` answers `num_blocking_threads()` (how many
//! exist right now) and `num_idle_blocking_threads()`, both of which are the
//! pool's momentary POPULATION, not its ceiling. Reporting a live population as
//! `pool_size` would be a plausible lie of exactly the kind
//! `08-observability.md` forbids -- it reads low on an idle node and climbs
//! under load, so an operator would draw the wrong conclusion from every sample.
//!
//! The ceiling is knowable, but only at the one place that decides it: the
//! composition root that builds the runtime. So it is STAMPED there, by the same
//! first-write-wins `OnceLock` pattern (and for the same layering reason) as
//! [`crate::build_info`]: the writer is the CLI's daemon boot (layer 9), the
//! reader is `dreamvm:blocking_pool_info/0` in `dreamvm-bif-erlang` (layer 6),
//! and a shared low crate is the only home that does not force an upward edge.
//!
//! An unstamped process -- an embedding host that built its own runtime, a unit
//! test -- answers [`None`], and the BIF answers the `unknown` atom. That is
//! honest: nobody told it, and it has no way to find out.

use std::sync::OnceLock;

static BLOCKING_POOL_SIZE: OnceLock<usize> = OnceLock::new();

/// Record the blocking pool's configured ceiling. Called by the composition root
/// with the SAME value it hands `tokio::runtime::Builder::max_blocking_threads`,
/// so the stamp cannot drift from the runtime it describes.
///
/// First write wins; a second stamp is ignored.
pub fn stamp_blocking_pool_size(max_blocking_threads: usize) {
    let _ = BLOCKING_POOL_SIZE.set(max_blocking_threads);
}

/// The blocking pool's configured ceiling, or [`None`] if nothing stamped one.
pub fn blocking_pool_size() -> Option<usize> {
    BLOCKING_POOL_SIZE.get().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unstamped process answers `None` -- the honest "nobody told me". The
    /// BIF turns this into the `unknown` sentinel rather than guessing tokio's
    /// default, because a DREAM binary that did not stamp is precisely a binary
    /// whose runtime DREAM did not build.
    ///
    /// (Stamping is a process-global one-shot, so the positive case is proven
    /// where it actually happens -- the daemon boot -- not by racing a `OnceLock`
    /// against sibling tests in this binary.)
    #[test]
    fn an_unstamped_process_reports_no_pool_size() {
        assert_eq!(
            blocking_pool_size(),
            None,
            "nothing in this test binary builds a DREAM daemon runtime, so no \
             pool size has been stamped"
        );
    }
}
