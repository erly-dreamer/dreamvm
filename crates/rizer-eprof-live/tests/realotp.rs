//! Real-OTP integration tests for `rizer-eprof-live`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-eprof-live --test realotp -- --ignored --nocapture
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc DoD: connect, start gen_server, log to temp file,
//! start_profiling(All), sleep 50ms, stop_profiling, analyze(total),
//! read file, parse, assert non-empty EprofAnalysis.

use std::time::Duration;

use rizer_eprof_live::{EprofLive, EprofScope};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};

fn connect_to_fixture(fixture: &OtpFixture) -> EprofLive {
    let local = fixture.local_identity("eproflive");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    EprofLive::connect(&local, &peer, fixture.cookie(), &opts).expect("EprofLive::connect")
}

/// Sample: start gen_server, log, start_profiling(All), sleep 50ms,
/// stop_profiling, analyze(total), read file, stop.
/// Assert non-empty EprofAnalysis.
#[test]
#[ignore]
fn sample_all_returns_nonempty_analysis() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let analysis = live
        .sample(&EprofScope::All, Duration::from_millis(50))
        .expect("sample(All, 50ms)");

    let (total_calls, total_us) = analysis.totals();
    assert!(
        total_calls > 0,
        "expected non-zero total calls; the BEAM always calls something during a 50ms window"
    );
    assert!(
        !analysis.processes().is_empty(),
        "expected at least one process block in the total-mode analysis"
    );

    eprintln!(
        "sample: total_calls={total_calls}, total_us={total_us}us, processes={}",
        analysis.processes().len()
    );
    for proc in analysis.processes() {
        for row in proc.rows().iter().take(5) {
            eprintln!(
                "  {}: {} calls, {}us",
                row.mfa.to_mfa_string(),
                row.calls,
                row.time_us,
            );
        }
    }

    live.close();
}

/// Fine-grained: start -> log -> start_profiling(All) -> stop_profiling
/// -> analyze -> stop. Assert non-empty EprofAnalysis.
#[test]
#[ignore]
fn fine_grained_sequence_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    live.start().expect("eprof:start/0");
    live.log().expect("eprof:log/1");
    live.start_profiling(&EprofScope::All)
        .expect("start_profiling(All)");

    // The RPC for analyze is itself a call that eprof will have counted.
    live.stop_profiling().expect("stop_profiling/0");

    let analysis = live.analyze().expect("analyze()");
    let (total_calls, total_us) = analysis.totals();
    eprintln!("fine-grained: total_calls={total_calls}, total_us={total_us}us");

    live.stop().expect("eprof:stop/0");

    // We expect at least some calls were traced (the RPCs themselves).
    assert!(
        total_calls > 0,
        "expected non-zero total calls from fine-grained sequence"
    );

    live.close();
}

/// Named scope: start_profiling a well-known OTP process (code_server).
/// The analysis should be empty or contain only code_server activity.
#[test]
#[ignore]
fn named_scope_profiles_code_server() {
    use rizer_eprof_live::EprofScope;
    use rizer_symbols::Atom;

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let names = vec![Atom::from_utf8(b"code_server").unwrap()];
    let scope = EprofScope::Named(names);

    // Use sample for the named scope -- most convenient.
    let result = live.sample(&scope, Duration::from_millis(50));
    match result {
        Ok(analysis) => {
            let (total_calls, total_us) = analysis.totals();
            eprintln!("named scope: total_calls={total_calls}, total_us={total_us}us");
            // code_server may or may not get calls during a 50ms window;
            // either NothingToAnalyze or a valid analysis is acceptable.
        }
        Err(rizer_eprof_live::EprofLiveError::NothingToAnalyze) => {
            eprintln!("named scope: nothing_to_analyze (no code_server calls during window)");
        }
        Err(e) => panic!("unexpected error: {e:?}"),
    }

    live.close();
}
