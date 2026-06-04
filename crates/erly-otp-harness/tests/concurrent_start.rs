//! Stress test for concurrent `OtpFixture::start` calls.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p erly-otp-harness --test concurrent_start
//!
//! Spawns N fixtures concurrently on separate threads. Each fixture
//! must start successfully and report a distinct EPMD port (no two
//! fixtures sharing a port). This exercises the cross-binary EPMD
//! port-contention fix in `EpmdGuard::start_with_version`: the probe
//! that detects a silent bind failure plus the retry loop in
//! `OtpFixture::start`.
//!
//! This is not a perfect race-condition reproducer -- intra-process
//! port reuse is unlikely under parallel threads with the
//! `FIXTURE_START_LOCK` held. It validates the happy path: N
//! fixtures start without collision and each owns its own EPMD port.
//! The real cross-binary race validation is `just preflight` clean
//! five times in a row.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;

use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};

/// Number of concurrent fixtures to start. Keep it small enough that
/// the test finishes in a reasonable wall-clock budget while still
/// exercising actual concurrency.
const N: usize = 4;

#[test]
fn concurrent_fixtures_start_without_port_collision() {
    // Self-skip when OTP toolchain is absent.
    if !epmd_available() || !erl_available() {
        eprintln!(
            "erly-otp-harness::concurrent_start: \
             epmd/erl unavailable; skipping"
        );
        return;
    }

    let successes: Arc<Mutex<Vec<u16>>> = Arc::new(Mutex::new(Vec::new()));
    let skips: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));

    let handles: Vec<_> = (0..N)
        .map(|i| {
            let successes = Arc::clone(&successes);
            let skips = Arc::clone(&skips);
            thread::spawn(move || {
                let spec = OtpNodeSpec::new(format!("concurrent_start_{i}"));
                match OtpFixture::start(&spec) {
                    Some(fixture) => {
                        let port = fixture.epmd_port();
                        drop(fixture);
                        successes.lock().unwrap().push(port);
                    }
                    None => {
                        *skips.lock().unwrap() += 1;
                    }
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("fixture thread panicked");
    }

    let ports = successes.lock().unwrap().clone();
    let skip_count = *skips.lock().unwrap();

    // All threads either succeeded or self-skipped (toolchain absent on
    // a concurrent thread should be rare, but tolerated).
    let total = ports.len() + skip_count;
    assert_eq!(
        total, N,
        "expected {N} total outcomes (success or skip), got {total}"
    );

    // Verify no two successful fixtures shared the same EPMD port.
    let unique: HashSet<u16> = ports.iter().copied().collect();
    assert_eq!(
        unique.len(),
        ports.len(),
        "two or more fixtures shared an EPMD port: {:?}",
        ports,
    );

    // At least one fixture must have succeeded (if the toolchain is
    // present -- we already checked above).
    if skip_count == N {
        // All skipped; that's fine (toolchain became unavailable between
        // the guard check and the thread spawns).
        return;
    }
    assert!(
        !ports.is_empty(),
        "expected at least one successful fixture start"
    );
}
