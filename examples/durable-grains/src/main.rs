#![forbid(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

use dreamvm_durable_grains_example::run_ledger_demo;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let wal_dir = std::env::temp_dir().join(format!(
        "dreamvm-durable-grains-{}-{unique}",
        std::process::id()
    ));

    let result = run_ledger_demo(&wal_dir).await;
    let _ = std::fs::remove_dir_all(&wal_dir);
    let summary = result?;

    println!(
        "deposit_idem: balance={} duplicate_balance={}",
        summary.initial_deposit_cents, summary.duplicate_retry_cents
    );
    println!(
        "transfer: status=Settled alice={} bob={} fee={} receipt={}",
        summary.alice_post_transfer_cents,
        summary.bob_post_transfer_cents,
        summary.fee_cents,
        summary.receipt
    );
    println!(
        "crash_replay: alice={} audit_side_effects={}",
        summary.alice_replayed_cents, summary.audit_side_effects
    );
    println!("reminder: alice_notices={}", summary.alice_notices_count);
    println!("shutdown: {:?}", summary.shutdown);

    Ok(())
}
