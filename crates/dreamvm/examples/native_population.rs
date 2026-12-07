//! Private idle-population diagnostic through the public SDK.
//!
//! Rust-only processes receive without admitting code. Mixed mode activates
//! half the same original processes through the committed identity fixture,
//! then parks them at the same receive. Readiness observes the public receive
//! future returning Pending, independently of the kernel lifecycle status.
//! This observes idle population states, not active throughput. Required code,
//! spawn and exit work are explicit.
//!
//! Each phase prints and flushes a value-only marker, then waits for one stdin
//! line so the integrator can sample this child's RSS/PSS externally. Public
//! MemoryStats reports host-process-wide live bytes per allocation category,
//! and per-process summaries report heap words and queue lengths; neither
//! includes Rust allocations or allocator metadata. This
//! embedded consumer installs no CLI allocator or allocator observer. Capture
//! release and live-pid disappearance are verified separately from retained
//! directory and allocator capacity, which external process samples include.
//!
//! Run counts 10000 and 100000 only on a quiet host under the integrator's
//! resource budget. Unit tests exercise the same lifecycle with 64 processes.
//! No timing or OS-memory sampling is performed by this program.

use std::io::{self, Write};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use dreamvm::introspection::MemoryStats;
use dreamvm::prelude::*;

const MAX_POPULATION: usize = 100_000;
const DEADLINE: Duration = Duration::from_secs(120);

#[derive(Encode, Decode)]
#[term(tuple)]
struct Quit;

struct Capture(Arc<AtomicUsize>);
impl Drop for Capture {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

fn checkpoint(
    phase: &str,
    node: &Node,
    processes: usize,
    interactive: bool,
    drops: usize,
) -> MemoryStats {
    let observed = node.memory_stats_blocking().expect("live VM snapshot");
    println!(
        "native_population phase={phase} child={} processes={processes} processes_bytes={} total_bytes={} capture_drops={drops}",
        std::process::id(),
        observed.processes_bytes,
        observed.total_bytes(),
    );
    io::stdout().flush().expect("phase marker flushes");
    if interactive {
        let mut line = String::new();
        assert_ne!(
            io::stdin()
                .read_line(&mut line)
                .expect("phase release line"),
            0,
            "measurement controller disconnected"
        );
    }
    observed
}

struct Report {
    populated_heap_words: u64,
    drops: usize,
    shutdown: ShutdownOutcome,
}

fn run_population(count: usize, mixed: bool, interactive: bool) -> Report {
    assert!((1..=MAX_POPULATION).contains(&count));
    #[cfg(not(feature = "beam-core"))]
    assert!(
        !mixed,
        "mixed population needs BEAM execution: build with the `beam-core` feature (or `full`)"
    );
    let config = VmConfig::new();
    #[cfg(feature = "beam-core")]
    let config = if mixed {
        config.with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(
            "convergence_apply_identity",
        ))
    } else {
        config
    };
    let vm = Vm::start_blocking(config).expect("population VM starts");
    #[cfg(feature = "beam-core")]
    if mixed {
        let _: Pid = vm
            .node()
            .eval_blocking(
                "convergence_apply_identity",
                "target_self",
                &[] as &[u64],
                DEADLINE,
            )
            .expect("explicit identity code admission outside population");
    }
    checkpoint("baseline", vm.node(), 0, interactive, 0);
    let drops = Arc::new(AtomicUsize::new(0));
    // Capacity is the known population bound, and every sender emits once.
    // No readiness sender or channel allocation remains at the population cut.
    let (ready, ready_rx) = mpsc::sync_channel(count);
    let mut handles = Vec::with_capacity(count);
    for index in 0..count {
        let ready = ready.clone();
        let capture = Capture(Arc::clone(&drops));
        handles.push(
            vm.node()
                .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                    let original = ctx.self_pid();
                    #[cfg(feature = "beam-core")]
                    if mixed && index % 2 == 0 {
                        let returned: Pid = ctx
                            .apply("convergence_apply_identity", "target_self", &[] as &[u64])
                            .await
                            .unwrap();
                        assert_eq!(returned, original);
                    }
                    // Report readiness only after the actual public receive
                    // future is pending, not from the kernel status atom.
                    let received = {
                        use std::future::Future as _;
                        let mut receive = std::pin::pin!(ctx.recv::<Quit>());
                        let mut ready = Some(ready);
                        std::future::poll_fn(|cx| {
                            let result = receive.as_mut().poll(cx);
                            if result.is_pending()
                                && let Some(ready) = ready.take()
                            {
                                ready.send(index).expect("host observes pending receive");
                            }
                            result
                        })
                        .await
                    };
                    assert!(matches!(received, Some(Delivery::Info(Quit))));
                    assert_eq!(ctx.self_pid(), original);
                    drop(capture);
                    Ok(())
                }))
                .expect("bounded native population admission"),
        );
    }
    drop(ready);
    let deadline = Instant::now() + DEADLINE;
    let mut ready_indices = vec![false; count];
    for _ in 0..count {
        let index = ready_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("all bodies finish optional activation");
        assert!(!ready_indices[index]);
        ready_indices[index] = true;
    }
    drop(ready_rx);
    drop(ready_indices);
    let mut populated_heap_words = 0;
    for process in &handles {
        let summary = process
            .summary_blocking()
            .unwrap()
            .expect("live receiving process");
        assert_eq!(summary.pid, process.pid());
        assert!(summary.alive);
        assert_eq!(summary.message_queue_len, 0);
        populated_heap_words += summary.total_heap_words;
    }
    assert_eq!(drops.load(Ordering::Acquire), 0);
    checkpoint(
        if mixed {
            "mixed_receiving"
        } else {
            "rust_receiving"
        },
        vm.node(),
        count,
        interactive,
        0,
    );
    for process in &handles {
        process
            .send_blocking(Quit)
            .expect("one bounded exit message per process");
    }
    for process in handles.drain(..) {
        let reason = process
            .wait_timeout_blocking(DEADLINE)
            .expect("original process retires");
        assert!(
            reason
                .as_atom()
                .is_some_and(|reason| matches!(reason.as_str(), "normal" | "noproc"))
        );
        assert!(process.summary_blocking().unwrap().is_none());
    }
    drop(handles);
    assert_eq!(drops.load(Ordering::Acquire), count);
    checkpoint("reclaimed_live_vm", vm.node(), 0, interactive, count);
    let shutdown = vm.stop_blocking();
    assert_eq!(shutdown, ShutdownOutcome::Drained);
    println!(
        "native_population phase=stopped capture_drops={} shutdown=drained",
        drops.load(Ordering::Acquire)
    );
    Report {
        populated_heap_words,
        drops: drops.load(Ordering::Acquire),
        shutdown,
    }
}

fn main() {
    let mut count = 10_000;
    let mut mixed = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--count" => {
                count = args
                    .next()
                    .expect("count value")
                    .parse()
                    .expect("positive population count")
            }
            "--mixed" => mixed = true,
            _ => panic!("usage: native_population [--count N] [--mixed]"),
        }
    }
    let report = run_population(count, mixed, true);
    if !mixed {
        assert_eq!(report.populated_heap_words, 0);
    }
    assert_eq!(report.drops, count);
    assert_eq!(report.shutdown, ShutdownOutcome::Drained);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn assert_population(mixed: bool) {
        let report = run_population(64, mixed, false);
        if !mixed {
            assert_eq!(
                report.populated_heap_words, 0,
                "plain receiving Rust homes construct no BEAM dictionary terms"
            );
        }
        assert_eq!(report.drops, 64);
        assert_eq!(report.shutdown, ShutdownOutcome::Drained);
    }
    #[test]
    fn rust_population_releases_captures_and_live_pids() {
        assert_population(false);
    }
    #[test]
    #[cfg(feature = "beam-core")]
    fn mixed_population_releases_captures_and_live_pids() {
        assert_population(true);
    }
}
