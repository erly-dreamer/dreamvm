//! Fixed-work benchmark for real PG batches delivered through Fiber receive.

#[path = "../tests/support/selected_pg_fiber.rs"]
mod selected_pg_fiber;

fn main() {
    let row = std::env::var("DREAM_PG_TAIL_ROW")
        .expect("set DREAM_PG_TAIL_ROW to one maintained PG workload");
    let (batch_size, cycles) = match row.as_str() {
        "single" => (1, 256),
        "batch64" => (64, 16),
        "batch1024" => (1024, 1),
        "batch4096" => (4096, 1),
        _ => panic!("unknown PG workload row {row:?}"),
    };
    let summary = selected_pg_fiber::run(batch_size, cycles);
    // This tuple is a checked fixed-work receipt, not a payload hash.
    println!(
        "selected-pg-fiber-tail row={row} batch={batch_size} cycles={cycles} events={} decoded_pids={} checksum={} work_digest={row}:{batch_size}:{cycles}:{}:{}:{}:{}",
        summary.join_events + summary.leave_events,
        summary.decoded_pids,
        summary.checksum,
        summary.initial_members,
        summary.join_events,
        summary.leave_events,
        summary.decoded_pids,
    );
}
