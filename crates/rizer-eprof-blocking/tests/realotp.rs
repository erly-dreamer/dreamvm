//! Real-OTP integration tests for `rizer-eprof-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-eprof-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc DoD: connect, start gen_server, log to temp file,
//! start_profiling(Named(rex), EprofPattern::module(rex)), sleep 100ms,
//! stop_profiling, analyze(total), read file, parse, assert non-empty
//! EprofAnalysis.
//!
//! All three tests use a module-restricted pattern (`EprofPattern::module(rex)`
//! or similar) so `profile_stop` + `analyze` only iterate the traced module's
//! MFAs, completing well within a 5s budget even on a fully-loaded OTP node.

use std::thread;
use std::time::Duration;

use rizer_eprof_blocking::{EprofClient, EprofClientError, EprofMode, EprofPattern, EprofScope};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use rizer_symbols::Atom;

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap")
}

fn connect_to_fixture(fixture: &OtpFixture) -> EprofClient {
    fixture
        .connect_live_with_retry(
            "eproflive",
            Duration::from_secs(10),
            |local, peer, cookie, opts| EprofClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.probe() {
                Ok(_) => SentinelStep::Ready,
                Err(EprofClientError::NodeDown { .. })
                | Err(EprofClientError::RpcTimeout { .. })
                | Err(EprofClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
            },
        )
        .expect("warmed EprofClient within 10s")
}

/// Boot `-eval` for the workload fixture: spawn a peer-local process that
/// calls `application:which_applications/0` every 20ms forever, register
/// it under a known name, then park.
///
/// Each `which_applications/0` call dispatches to
/// `application_controller:handle_call/3` via `gen_server:call` (see
/// `application_controller.erl`), so a process profiled against
/// `Named([application_controller])` with the
/// `application_controller:handle_call/3` pattern observes a steady stream
/// of traced calls.
///
/// Generating the workload **peer-side** -- rather than over a second
/// Rust-side distribution connection -- is deliberate. A freshly-booted
/// peer clean-closes its first user dist connection during net_kernel's
/// early-life setup window often enough (~15% observed) to dominate this
/// test's failures: a second connection that loses its first call lands
/// zero traced activity and `eprof:analyze/2` returns `nothing_to_analyze`.
/// An in-node workload has no dist lifecycle to race, so the profiling
/// window is guaranteed to see activity. `catch` keeps a transient call
/// failure from killing the loop.
const WORKLOAD_EVAL: &str = "W = spawn(fun Loop() -> \
        catch application:which_applications(), \
        timer:sleep(20), \
        Loop() \
     end), \
     register(eprof_workload, W), \
     timer:sleep(infinity)";

/// `sample()` lifecycle with a module-restricted pattern: exercises the
/// convenience method end-to-end (start gen_server, log, start_profiling,
/// sleep, stop_profiling, analyze, read file, stop) without requiring
/// observed activity. The quiescent peer's named scope can legitimately
/// produce `NothingToAnalyze`; what we verify here is that the API
/// sequence completes against real OTP without protocol errors.
///
/// Scope: `Named([application_controller])`. Pattern: a single MFA in
/// the same module. **NOT `rex`**: profiling rex would mean tracing the
/// very process that handles our `eprof:analyze/2` RPC, which produces
/// surprising self-referential behaviour even though the underlying GL
/// hang is fixed (see `EprofClient::bootstrap_default_gleader`).
/// application_controller is idle but always present and never handles
/// our RPCs.
#[test]
fn sample_lifecycle_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let app_ctrl = known_atom("application_controller");
    let result = live.sample(
        &EprofScope::Named(vec![app_ctrl.clone()]),
        &EprofPattern::mfa(app_ctrl, known_atom("loop"), 1),
        Duration::from_millis(100),
    );
    match result {
        Ok(analysis) => {
            let (total_calls, _) = analysis.totals();
            eprintln!("sample: total_calls={total_calls} (no workload, may be zero)");
        }
        Err(rizer_eprof_blocking::EprofClientError::NothingToAnalyze) => {
            eprintln!("sample: nothing_to_analyze (quiescent app_controller over 100ms)");
        }
        Err(e) => panic!("sample lifecycle: unexpected error {e:?}"),
    }

    live.close();
}

/// Manual sequence under a guaranteed peer-side workload: profile
/// `application_controller:handle_call/3` while an in-node process drives
/// `application:which_applications/0` every 20ms, then read out a
/// non-empty analysis.
#[test]
fn manual_named_profiling_observes_workload() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest2").eval(WORKLOAD_EVAL)) {
        Some(f) => f,
        None => return,
    };

    // Warm the live connection first. Its sentinel-probed retry both
    // survives the peer's early-life connection-teardown window and ages
    // the node past it, so the fresh connection `wait_for_registered_name`
    // opens next round-trips reliably rather than racing the same window.
    let mut live = connect_to_fixture(&fixture);

    // Confirm the boot eval registered the workload process before opening
    // the profiling window. The workload starts at boot, so by the time
    // the live connection is warm it has long been running; this is a
    // fast, fail-loud check that the eval did its job (a broken eval would
    // otherwise surface as a confusing `NothingToAnalyze`).
    assert!(
        fixture.wait_for_registered_name("eprof_workload", Duration::from_secs(5)),
        "eprof_workload never registered -- boot eval did not start the workload loop"
    );

    let app_ctrl = known_atom("application_controller");
    let pattern = EprofPattern::mfa(app_ctrl.clone(), known_atom("handle_call"), 3);

    live.start().expect("eprof:start/0");
    live.log().expect("eprof:log/1");
    live.start_profiling(&EprofScope::Named(vec![app_ctrl]), &pattern)
        .expect("start_profiling(Named(app_ctrl), mfa(app_ctrl:handle_call/3))");

    // Hold the profiling window open while the peer-side workload lands
    // `which_applications` calls (each routes through
    // application_controller's handle_call/3 = traced activity).
    thread::sleep(Duration::from_millis(200));

    live.stop_profiling().expect("stop_profiling/0");

    let analysis = live.analyze().expect("analyze()");
    let (total_calls, total_us) = analysis.totals();
    eprintln!("manual: total_calls={total_calls}, total_us={total_us}us");

    live.stop().expect("eprof:stop/0");

    assert!(
        total_calls > 0,
        "expected non-zero total calls from manual sequence under workload"
    );
    assert!(
        !analysis.processes().is_empty(),
        "expected at least one process block in the analysis"
    );

    live.close();
}

/// Procs-mode manual sequence: `analyze_procs` yields `EprofMode::Procs`
/// and a non-empty process list when profiling under a guaranteed workload.
///
/// Drives the same peer-side workload as `manual_named_profiling_observes_workload`
/// (application_controller:handle_call/3 via application:which_applications/0 every
/// 20ms). After stop_profiling, calls `analyze_procs` instead of `analyze`
/// and asserts `mode() == EprofMode::Procs` and `!processes().is_empty()`.
///
/// Exact process count and pid values are not asserted -- procs output is
/// non-deterministic in process count. Mode and non-empty are the load-bearing
/// correctness checks.
#[test]
fn analyze_procs_yields_procs_mode_and_non_empty_processes() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest4").eval(WORKLOAD_EVAL)) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    assert!(
        fixture.wait_for_registered_name("eprof_workload", Duration::from_secs(5)),
        "eprof_workload never registered -- boot eval did not start the workload loop"
    );

    let app_ctrl = known_atom("application_controller");
    let pattern = EprofPattern::mfa(app_ctrl.clone(), known_atom("handle_call"), 3);

    live.start().expect("eprof:start/0");
    live.log().expect("eprof:log/1");
    live.start_profiling(&EprofScope::Named(vec![app_ctrl]), &pattern)
        .expect("start_profiling(Named(app_ctrl), mfa(app_ctrl:handle_call/3))");

    thread::sleep(Duration::from_millis(200));

    live.stop_profiling().expect("stop_profiling/0");

    let analysis = live.analyze_procs().expect("analyze_procs()");
    let (total_calls, total_us) = analysis.totals();
    eprintln!(
        "analyze_procs: mode={:?}, processes={}, total_calls={total_calls}, total_us={total_us}us",
        analysis.mode(),
        analysis.processes().len()
    );

    assert_eq!(
        analysis.mode(),
        EprofMode::Procs,
        "analyze_procs must return EprofMode::Procs"
    );
    assert!(
        !analysis.processes().is_empty(),
        "expected at least one process block from analyze_procs under workload"
    );

    live.stop().expect("eprof:stop/0");
    live.close();
}

/// Named scope smoke test: profile `code_server` with a restricted pattern.
///
/// Pattern: `EprofPattern::module(code_server)` -- restricts instrumentation
/// to code_server's own functions so `profile_stop` + `analyze` are fast.
///
/// `code_server` uses a hand-rolled receive loop; depending on OTP version
/// the internal helpers may or may not be reachable by eprof's call_time
/// trace pattern. We accept either a non-empty analysis or
/// `NothingToAnalyze` -- what we verify here is that the `Named` scope
/// encoding with a restricted pattern round-trips against real OTP without
/// protocol errors.
///
/// No workload: the `code_server` process responds to RPC calls through
/// `rex`. Running a `code:get_path/0` workload concurrently with `sample()`
/// risks saturating `rex` so the `eprof:analyze/2` RPC cannot get through
/// within its budget. For the API-round-trip check, activity is not required
/// (NothingToAnalyze is accepted).
#[test]
fn named_scope_profiles_code_server() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let code_server = known_atom("code_server");
    let result = live.sample(
        &EprofScope::Named(vec![code_server.clone()]),
        &EprofPattern::module(code_server),
        Duration::from_millis(100),
    );
    match result {
        Ok(analysis) => {
            let (total_calls, _) = analysis.totals();
            eprintln!("named scope: total_calls={total_calls}");
        }
        Err(rizer_eprof_blocking::EprofClientError::NothingToAnalyze) => {
            eprintln!("named scope: nothing_to_analyze");
        }
        Err(e) => panic!("named scope sample: unexpected error {e:?}"),
    }

    live.close();
}
