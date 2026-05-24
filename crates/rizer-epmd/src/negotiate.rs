//! Distribution version negotiation.
//!
//! OTP computes a single "best" distribution protocol version from the
//! overlapping range of what the local node supports and what the peer
//! advertises. The algorithm is a direct port of `best_version/2` and
//! `select_best_version/4` in `lib/kernel/src/erl_epmd.erl:617-629`.

/// Our low end of the supported distribution version range.
///
/// Matches `epmd_dist_low/0` in `erl_epmd.erl:472-481` and
/// `ERL_DIST_VER_LOW` in `lib/kernel/include/dist.hrl:93`,
/// which resolves to `ERL_DIST_VER_6 = 6`.
pub const OUR_DIST_LOW: u16 = 6;

/// Our high end of the supported distribution version range.
///
/// Matches `epmd_dist_high/0` in `erl_epmd.erl:459-468` and
/// `ERL_DIST_VER_HIGH` in `lib/kernel/include/dist.hrl:94`,
/// which resolves to `ERL_DIST_VER_6 = 6`.
pub const OUR_DIST_HIGH: u16 = 6;

/// Compute the best distribution version using OTP's algorithm.
///
/// Returns `0` if the peer's version range `[their_low, their_high]` does
/// not overlap with ours `[OUR_DIST_LOW, OUR_DIST_HIGH]`. Otherwise returns
/// `min(OUR_DIST_HIGH, their_high)`, which is the highest version both sides
/// support.
///
/// Reference: `erl_epmd.erl:617-629` (`best_version/2`,
/// `select_best_version/4`).
///
/// # Example
///
/// ```
/// use rizer_epmd::best_version;
///
/// // Full overlap: both sides support 6.
/// assert_eq!(best_version(6, 6), 6);
///
/// // No overlap: peer only speaks 4-5, we speak 6.
/// assert_eq!(best_version(4, 5), 0);
///
/// // Peer range extends above ours; capped at our high.
/// assert_eq!(best_version(5, 7), 6);
/// ```
pub fn best_version(their_low: u16, their_high: u16) -> u16 {
    select_best_version(OUR_DIST_LOW, OUR_DIST_HIGH, their_low, their_high)
}

/// Inner algorithm matching `select_best_version/4` in `erl_epmd.erl:624-629`.
///
/// Returns `0` when the ranges do not overlap; `min(h1, h2)` when they do.
fn select_best_version(l1: u16, h1: u16, l2: u16, h2: u16) -> u16 {
    if l1 > h2 {
        return 0;
    }
    if l2 > h1 {
        return 0;
    }
    h1.min(h2)
}
