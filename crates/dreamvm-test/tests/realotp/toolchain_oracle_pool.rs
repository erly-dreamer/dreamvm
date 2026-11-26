//! Integration tests for [`OtpOraclePool`]: warm throughput, noisy-stdout
//! framing isolation, compile caching, and timeout self-healing.

use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{OtpOracleError, OtpOracleOutcome, OtpOraclePool, OtpToolchainError};

fn pool_or_skip(max_workers: usize) -> Option<OtpOraclePool> {
    match OtpOraclePool::new(max_workers) {
        Ok(pool) => Some(pool),
        Err(err) if err.is_absent() => {
            eprintln!("SKIP: no OTP toolchain installed ({err})");
            None
        }
        Err(err) => panic!("unexpected OTP oracle pool setup failure: {err}"),
    }
}

#[test]
fn warm_worker_handles_fifty_rapid_eval_and_apply_calls() {
    let Some(pool) = pool_or_skip(1) else {
        return;
    };

    // Compile a tiny module once on C BEAM and warm up the single worker.
    let compiled = pool
        .compile_erl(
            "-module(pool_adder).\n-export([add/2]).\nadd(A, B) -> A + B.\n",
            Duration::from_secs(10),
        )
        .expect("compile_erl on C BEAM");
    assert_eq!(compiled.module, "pool_adder");
    assert!(!compiled.bytes.is_empty());

    // Second compile of identical source hits the SHA-256 cache.
    let cached_start = Instant::now();
    let compiled_again = pool
        .compile_erl(
            "-module(pool_adder).\n-export([add/2]).\nadd(A, B) -> A + B.\n",
            Duration::from_secs(10),
        )
        .expect("cached compile_erl");
    assert_eq!(compiled_again, compiled);
    assert!(
        cached_start.elapsed() < Duration::from_millis(5),
        "cached compile_erl took {:?}",
        cached_start.elapsed()
    );

    // Warm up eval_erl, then run 50 sequential eval + apply_etf calls.
    let warm = pool
        .eval_erl("1 + 1.", Duration::from_secs(5))
        .expect("warm eval");
    assert_eq!(warm, OtpOracleOutcome::Value(vec![131, 97, 2]));

    let arg20 = vec![131, 97, 20];
    let arg22 = vec![131, 97, 22];
    let beams = [(compiled.module.as_str(), compiled.bytes.as_slice())];

    let started = Instant::now();
    for i in 0..25 {
        let out = pool
            .eval_erl(&format!("{i} + 1."), Duration::from_secs(5))
            .expect("eval_erl");
        assert_eq!(out, OtpOracleOutcome::Value(vec![131, 97, (i + 1) as u8]));

        let applied = pool
            .apply_etf(
                &beams,
                "pool_adder",
                "add",
                &[arg20.clone(), arg22.clone()],
                Duration::from_secs(5),
            )
            .expect("apply_etf");
        assert_eq!(applied, OtpOracleOutcome::Value(vec![131, 97, 42]));
    }
    let elapsed = started.elapsed();
    eprintln!("OtpOraclePool: 50 warm calls (25 eval + 25 apply_etf) completed in {elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(2),
        "50 warm oracle calls took {elapsed:?}, expected well under 2 s"
    );
}

#[test]
fn noisy_stdout_does_not_corrupt_packet_framing() {
    let Some(pool) = pool_or_skip(1) else {
        return;
    };

    let out = pool
        .eval_erl(
            r#"io:format("noisy stdout~n"), erlang:display({noise, 123}), 42."#,
            Duration::from_secs(5),
        )
        .expect("noisy eval_erl must keep framing intact");
    assert_eq!(out, OtpOracleOutcome::Value(vec![131, 97, 42]));

    // Subsequent call on the same worker remains completely synchronized.
    let next = pool
        .eval_erl("6 * 7.", Duration::from_secs(5))
        .expect("follow-up eval after noisy stdout");
    assert_eq!(next, OtpOracleOutcome::Value(vec![131, 97, 42]));
}

#[test]
fn timed_out_worker_is_reaped_and_pool_self_heals() {
    let Some(pool) = pool_or_skip(1) else {
        return;
    };

    // Warm up the worker first so the timeout measures the hung call rather
    // than cold BEAM boot.
    let _ = pool
        .eval_erl("ok.", Duration::from_secs(5))
        .expect("warm worker");

    let err = pool
        .eval_erl("timer:sleep(60000).", Duration::from_millis(100))
        .expect_err("hung expression must time out");
    assert!(
        matches!(err, OtpOracleError::Timeout { timeout } if timeout == Duration::from_millis(100)),
        "expected Timeout(100ms), got {err:?}"
    );

    // Very next call must spawn a fresh replacement worker and succeed.
    let recovered = pool
        .eval_erl("20 + 22.", Duration::from_secs(10))
        .expect("pool must self-heal after worker timeout");
    assert_eq!(recovered, OtpOracleOutcome::Value(vec![131, 97, 42]));
}

#[test]
fn raised_exceptions_and_syntax_errors_preserve_healthy_worker() {
    let Some(pool) = pool_or_skip(1) else {
        return;
    };

    let raised = pool
        .eval_erl("1 div 0.", Duration::from_secs(5))
        .expect("raised exception is returned as OtpOracleOutcome::Raised");
    match raised {
        OtpOracleOutcome::Raised { class, reason_etf } => {
            assert_eq!(class, "error");
            assert!(!reason_etf.is_empty());
        }
        other => panic!("expected Raised, got {other:?}"),
    }

    let syntax = pool
        .eval_erl("1 + .", Duration::from_secs(5))
        .expect_err("syntax error");
    assert!(
        matches!(syntax, OtpOracleError::Syntax(_)),
        "expected Syntax error, got {syntax:?}"
    );

    let after = pool
        .eval_erl("100.", Duration::from_secs(5))
        .expect("worker stays reusable after Raised and Syntax errors");
    assert_eq!(after, OtpOracleOutcome::Value(vec![131, 97, 100]));
}

#[test]
fn global_pool_is_reusable_when_otp_is_installed() {
    match OtpOraclePool::global() {
        Ok(pool) => {
            let out = pool
                .eval_erl("21 + 21.", Duration::from_secs(10))
                .expect("global pool eval");
            assert_eq!(out, OtpOracleOutcome::Value(vec![131, 97, 42]));
        }
        Err(OtpToolchainError::Discovery { .. }) => {
            eprintln!("SKIP: no OTP toolchain installed");
        }
        Err(err) => panic!("unexpected global pool failure: {err}"),
    }
}

/// The spawn_idle density fixture's readiness acknowledgement carries its own
/// deadline: a coordinator spawned against a worker that never acknowledges
/// terminates with `worker_ready_timeout` right after that deadline instead of
/// parking forever before the useful parking-status diagnosis. The unmutated
/// fixture still completes on the same deadline machinery.
#[test]
fn non_acking_density_worker_hits_the_readiness_deadline() {
    let Some(pool) = pool_or_skip(1) else {
        return;
    };

    let source_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../dreamvm-test-support/sources/spawn_idle.erl"
    );
    let source =
        std::fs::read_to_string(source_path).expect("reading the spawn_idle fixture source");

    // Control: the committed fixture's readiness path completes well inside
    // the deadline (worker acknowledges, parking status passes, hold elapses).
    let healthy = pool
        .compile_erl(&source, Duration::from_secs(20))
        .expect("compile_erl of the unmutated spawn_idle fixture");
    let run = pool
        .apply_etf(
            &[("spawn_idle", healthy.bytes.as_slice())],
            "spawn_idle",
            "run",
            &[vec![131, 97, 1], vec![131, 97, 100]],
            Duration::from_secs(15),
        )
        .expect("apply run/2 on the unmutated fixture");
    assert_eq!(
        run,
        OtpOracleOutcome::Value(vec![131, 97, 1]),
        "run(1, 100) must return the spawned count 1"
    );

    // Failure path: a worker that acknowledges with the wrong atom never
    // satisfies the coordinator's readiness receive, so the fixture's
    // `after 2000` clause terminates it with worker_ready_timeout. Only the
    // senders are mutated; the coordinator's receive pattern stays intact.
    let non_acking = source.replace(
        "Parent ! dreamvm_process_density_worker_ready,",
        "Parent ! dreamvm_process_density_worker_absent,",
    );
    assert_ne!(non_acking, source, "the ack-atom mutation must apply");
    let compiled = pool
        .compile_erl(&non_acking, Duration::from_secs(20))
        .expect("compile_erl of the non-acking spawn_idle mutant");
    let started = Instant::now();
    let outcome = pool
        .apply_etf(
            &[("spawn_idle", compiled.bytes.as_slice())],
            "spawn_idle",
            "run",
            &[vec![131, 97, 1], vec![131, 97, 100]],
            Duration::from_secs(15),
        )
        .expect("apply run/2 on the non-acking mutant");
    let elapsed = started.elapsed();

    let OtpOracleOutcome::Raised { class, reason_etf } = outcome else {
        panic!("a non-acking worker must crash the coordinator, got: {outcome:?}");
    };
    assert_eq!(class, "error", "the deadline fires as an error exit");
    let reason = String::from_utf8_lossy(&reason_etf);
    assert!(
        reason.contains("worker_ready_timeout"),
        "the crash reason must name the readiness deadline: {reason}"
    );
    assert!(
        elapsed >= Duration::from_millis(2000),
        "the deadline must actually wait for the readiness acknowledgement: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "the readiness deadline must terminate the coordinator promptly, not hang: {elapsed:?}"
    );
}
