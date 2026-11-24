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
