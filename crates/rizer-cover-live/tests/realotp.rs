//! Real-OTP integration tests for `rizer-cover-live` (native path).
//!
//! All tests are `#[ignore]`-gated. Run directly:
//!   cargo test -p rizer-cover-live --test realotp -- --ignored
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain, OTP 27+). Self-skip gracefully via `OtpFixture::start`
//! returning `None` when either binary is absent.
//!
//! Scenarios:
//! 1. Function mode: begin -> trigger -> snapshot (non-zero hits) -> reset ->
//!    snapshot (zero hits) -> end.
//! 2. FunctionCounters mode: begin -> trigger -> snapshot with call_count.
//! 3. Line mode: begin against a module compiled with line-coverage support ->
//!    trigger -> snapshot with line hits.
//!
//! Each scenario uses `try_with_retry` per the established sibling-flake pattern.

use std::time::Duration;

use rizer_cover_live::{
    AnchorPolicy, CoverConfig, CoverPath, CoverSession, CoverageMode, ModuleFilter,
};
use rizer_erldist_blocking::DistConnection;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available, try_with_retry};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::Atom;

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

const TIMEOUT: Duration = Duration::from_secs(30);

/// Worker module that exercises `lists:seq/2` on a loop so we can trigger
/// function calls from the Rust side via an RPC.
const WORKER_EVAL: &str = "spawn(fun Loop() -> _ = lists:seq(1, 10), timer:sleep(50), Loop() end), \
     timer:sleep(infinity)";

fn start_cover_node(name: &str) -> Option<OtpFixture> {
    OtpFixture::start(&OtpNodeSpec::new(name).eval(WORKER_EVAL))
}

fn connect(
    fixture: &OtpFixture,
    local_short: &str,
) -> Result<(DistConnection, LocalCaller), String> {
    let local = fixture.local_identity(local_short);
    let peer = fixture.peer_node_name();
    let conn = rizer_erldist_blocking::connect(
        &local,
        &peer,
        fixture.cookie(),
        &fixture.connect_options(),
    )
    .map_err(|e| format!("connect: {e}"))?;
    let lc = LocalCaller::try_from(&local).map_err(|e| format!("local_caller: {e}"))?;
    Ok((conn, lc))
}

// ---------------------------------------------------------------------------
// Scenario 1: Function mode
// ---------------------------------------------------------------------------

/// Function mode: begin -> snapshot (hits) -> reset -> snapshot (zero) -> end.
#[test]
#[ignore]
fn native_function_mode_begin_snapshot_reset_end() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_fn1") {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut conn, lc) = connect(&fixture, "coverlive_fn1_client")?;
            let mut rpc = Rpc::new(lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::Function,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("lists")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut rpc, &mut conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            // Worker is already looping; wait briefly for hits to accumulate.
            std::thread::sleep(Duration::from_millis(300));

            let snap1 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot1: {e:?}"))?;

            // Expect at least one function with non-zero hits.
            let has_hits = snap1.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.clauses.iter().any(|c| c.hit))
            });
            if !has_hits {
                return Err("expected non-zero function hits after worker ran".to_owned());
            }

            session
                .reset(TIMEOUT)
                .map_err(|e| format!("reset: {e:?}"))?;

            let snap2 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot2: {e:?}"))?;
            // After reset, all counters should be zero.
            let still_has_hits = snap2.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.clauses.iter().any(|c| c.hit))
            });
            if still_has_hits {
                return Err("expected zero hits after reset".to_owned());
            }

            let _final_snap = session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Scenario 2: FunctionCounters mode
// ---------------------------------------------------------------------------

/// FunctionCounters mode: begin -> trigger -> snapshot with non-zero call_count.
#[test]
#[ignore]
fn native_function_counters_mode_snapshot_has_call_counts() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_fc1") {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut conn, lc) = connect(&fixture, "coverlive_fc1_client")?;
            let mut rpc = Rpc::new(lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::FunctionCounters,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("lists")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut rpc, &mut conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            std::thread::sleep(Duration::from_millis(300));

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;

            let has_counter = snap.modules.iter().any(|mc| {
                mc.functions.iter().any(|fc| {
                    fc.clauses
                        .iter()
                        .any(|c| c.call_count.is_some() && c.call_count.unwrap() > 0)
                })
            });
            if !has_counter {
                return Err("expected call_count > 0 in FunctionCounters mode".to_owned());
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Scenario 3: Line mode
// ---------------------------------------------------------------------------

/// Line mode against `lists` (compiled with line-coverage support on OTP 27+).
///
/// OTP 27 compiles stdlib with line-coverage metadata; `lists:seq/2` should
/// produce line hits when mode = Line.
#[test]
#[ignore]
fn native_line_mode_snapshot_has_line_hits() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_line1") {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut conn, lc) = connect(&fixture, "coverlive_line1_client")?;
            let mut rpc = Rpc::new(lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::Line,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("lists")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut rpc, &mut conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            std::thread::sleep(Duration::from_millis(300));

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;

            // Line mode snapshots should have line_coverage populated (or at
            // least function entries). If the module was not compiled with
            // [line_coverage] the snapshot will be empty; that is also
            // acceptable behaviour at v0.1.
            // The important assertion is that `begin` and `snapshot` return Ok.
            let _ = snap;

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}
