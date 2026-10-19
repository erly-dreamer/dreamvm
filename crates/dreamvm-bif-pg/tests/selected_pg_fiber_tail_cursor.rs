//! Integration check for real host-backed PG batches through Fiber receive.
//! The test drives the installed service, scheduler mailbox, and selected
//! notification classifier, then verifies the exact decoded batch result.

#[path = "support/selected_pg_fiber.rs"]
mod selected_pg_fiber;

#[test]
fn real_pg_host_batches_reach_fiber_recv_and_preserve_batch_order() {
    let summary = selected_pg_fiber::run(64, 1);
    assert_eq!(summary.initial_members, 0);
    assert_eq!(summary.join_events, 1);
    assert_eq!(summary.leave_events, 1);
    assert_eq!(summary.decoded_pids, 128);
    assert_eq!(summary.checksum, 8_581);
}
