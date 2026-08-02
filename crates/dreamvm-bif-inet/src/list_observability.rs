//! Feature-gated counters for socket payload list construction.
//!
//! These counters measure requested construction in the caller thread. They do
//! not report whether cells survive collection, move during collection, or
//! remain reachable, and they never retain term contents.

use std::cell::Cell;

/// Exact caller-thread counts for socket payload list construction.
///
/// This surface exists only with `test-observability`. Normal builds compile
/// out the storage and use uninstrumented copies of the observed builders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SocketListConstructionCounts {
    /// Calls that requested a proper byte list from `bytes_to_charlist`.
    pub bytes_to_charlist_invocations: u64,
    /// Input bytes presented to `bytes_to_charlist` calls.
    pub bytes_to_charlist_input_bytes: u64,
    /// List cells requested by all observed socket payload builders.
    pub list_cells_constructed: u64,
    /// Binary payloads that requested a non-empty list prefix and binary tail.
    pub binary_payload_list_prefix_branches: u64,
    /// Binary payloads whose oversized header requested a proper byte list.
    pub binary_payload_proper_list_branches: u64,
}

thread_local! {
    static SOCKET_LIST_CONSTRUCTION_COUNTS: Cell<SocketListConstructionCounts> =
        const { Cell::new(SocketListConstructionCounts {
            bytes_to_charlist_invocations: 0,
            bytes_to_charlist_input_bytes: 0,
            list_cells_constructed: 0,
            binary_payload_list_prefix_branches: 0,
            binary_payload_proper_list_branches: 0,
        }) };
}

fn count_from_usize(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

pub(crate) fn record_bytes_to_charlist(input_bytes: usize) {
    SOCKET_LIST_CONSTRUCTION_COUNTS.with(|cell| {
        let mut counts = cell.get();
        counts.bytes_to_charlist_invocations =
            counts.bytes_to_charlist_invocations.saturating_add(1);
        let input_bytes = count_from_usize(input_bytes);
        counts.bytes_to_charlist_input_bytes = counts
            .bytes_to_charlist_input_bytes
            .saturating_add(input_bytes);
        counts.list_cells_constructed = counts.list_cells_constructed.saturating_add(input_bytes);
        cell.set(counts);
    });
}

pub(crate) fn record_binary_payload_list_prefix(list_cells: usize) {
    SOCKET_LIST_CONSTRUCTION_COUNTS.with(|cell| {
        let mut counts = cell.get();
        counts.binary_payload_list_prefix_branches =
            counts.binary_payload_list_prefix_branches.saturating_add(1);
        counts.list_cells_constructed = counts
            .list_cells_constructed
            .saturating_add(count_from_usize(list_cells));
        cell.set(counts);
    });
}

pub(crate) fn record_binary_payload_proper_list() {
    SOCKET_LIST_CONSTRUCTION_COUNTS.with(|cell| {
        let mut counts = cell.get();
        counts.binary_payload_proper_list_branches =
            counts.binary_payload_proper_list_branches.saturating_add(1);
        cell.set(counts);
    });
}

/// Reset socket list-construction counts for the calling thread.
///
/// Call this immediately before a focused run. Other threads have independent
/// counters and are unaffected.
pub fn reset_socket_list_construction_counts() {
    SOCKET_LIST_CONSTRUCTION_COUNTS.with(|cell| cell.set(SocketListConstructionCounts::default()));
}

/// Take and reset socket list-construction counts for the calling thread.
///
/// The returned values describe requested construction since the last reset or
/// take on this thread. Taking a snapshot leaves the next run at zero, which
/// prevents measurements from leaking across focused runs.
pub fn take_socket_list_construction_counts() -> SocketListConstructionCounts {
    SOCKET_LIST_CONSTRUCTION_COUNTS
        .with(|cell| cell.replace(SocketListConstructionCounts::default()))
}
