//! Stress test for concurrent `OtpFixture::start` calls.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p erly-otp-harness --test concurrent_start
//!
//! Spawns N fixtures concurrently on separate threads. Every fixture in
//! the same test binary must report the SAME EPMD port: the per-binary
//! `SHARED_EPMD` OnceLock collapses what used to be a per-fixture
//! `epmd -daemon` spawn into a single shared daemon. This is the
//! ergonomic that reduces cross-binary EPMD port-allocation contention
//! from O(N*M) to O(M) without changing in-binary correctness.
//!
//! Cluster fixtures own their own `EpmdGuard` for cluster-scoped
//! isolation; they are tested separately and not exercised here.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;

use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};

/// Number of concurrent fixtures to start. Keep it small enough that
/// the test finishes in a reasonable wall-clock budget while still
/// exercising actual concurrency.
const N: usize = 4;

#[test]
fn concurrent_fixtures_share_one_epmd_port() {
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

    if skip_count == N {
        // All skipped; that's fine (toolchain became unavailable between
        // the guard check and the thread spawns).
        return;
    }
    assert!(
        !ports.is_empty(),
        "expected at least one successful fixture start"
    );

    // The per-binary `SHARED_EPMD` OnceLock means every fixture in this
    // binary must observe the same EPMD port. Validate by collapsing the
    // observed ports into a HashSet and asserting cardinality is 1.
    let unique: HashSet<u16> = ports.iter().copied().collect();
    assert_eq!(
        unique.len(),
        1,
        "expected all fixtures to share one EPMD port (SHARED_EPMD); got {:?}",
        ports,
    );
}

/// Sequential regression: a second `OtpFixture::start` in the same
/// binary must reuse the first call's EPMD daemon rather than spawning
/// a new one. Asserts the OnceLock is populated by the first call and
/// read by the second.
#[test]
fn second_fixture_reuses_shared_epmd_port() {
    if !epmd_available() || !erl_available() {
        eprintln!(
            "erly-otp-harness::concurrent_start: \
             epmd/erl unavailable; skipping"
        );
        return;
    }

    let spec_a = OtpNodeSpec::new("shared_epmd_a");
    let Some(fixture_a) = OtpFixture::start(&spec_a) else {
        eprintln!("erly-otp-harness::concurrent_start: first fixture skipped");
        return;
    };
    let port_a = fixture_a.epmd_port();

    let spec_b = OtpNodeSpec::new("shared_epmd_b");
    let Some(fixture_b) = OtpFixture::start(&spec_b) else {
        panic!("second fixture unexpectedly skipped after first succeeded");
    };
    let port_b = fixture_b.epmd_port();

    assert_eq!(
        port_a, port_b,
        "second OtpFixture::start in the same binary must reuse SHARED_EPMD's port"
    );

    drop(fixture_b);
    drop(fixture_a);
}
