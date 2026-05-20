//! Real-OTP integration tests for `rizer-cover-live` (native path).
//!
//! Run alongside the workspace suite:
//!   cargo test -p rizer-cover-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain, OTP 27+). Self-skip gracefully via the `if !epmd_available()`
//! guard and `OtpFixture::start` returning `None` when either binary is absent.
//!
//! # Design
//!
//! OTP's native coverage only instruments modules (re)loaded WHILE a coverage
//! mode is active. Boot-loaded modules return `badarg` from `get_coverage/2`
//! (surfaced as `{'EXIT', {badarg, _}}` over rpc). Sticky stdlib cannot be
//! reloaded at all.
//!
//! Each scenario:
//! 1. Creates a unique tmp dir and writes `covworker.erl` to it from Rust.
//! 2. Compiles `covworker.erl` (with `+line_coverage`) using `erlc` from Rust
//!    so the `.beam` is ready before the OTP node boots.
//! 3. Boots a fixture node whose `-eval` adds the tmp dir to the code path and
//!    (pre-instrumentation) loads `covworker`.
//! 4. Opens two connections:
//!    - `sess_conn` / `sess_rpc`: owned by the `CoverSession`.
//!    - `aux_conn` / `aux_rpc`: for reload + drive calls (no borrow conflict).
//! 5. Calls `CoverSession::begin` (sets the coverage mode on the peer).
//! 6. Via `aux_conn`, re-loads `covworker` to instrument it.
//! 7. Via `aux_conn`, calls `covworker:go/0` a deterministic number of times.
//! 8. Asserts snapshot hits / call_counts via the session.
//! 9. Resets and re-asserts zero hits.
//! 10. Drives more calls, ends the session, asserts the final snapshot.

use std::time::Duration;

use rizer_cover_live::{
    AnchorPolicy, CoverConfig, CoverPath, CoverSession, CoverageMode, ModuleFilter,
};
use rizer_erldist_blocking::DistConnection;
use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available, try_with_retry};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

const TIMEOUT: Duration = Duration::from_secs(30);

const COVWORKER_SRC: &str = concat!(
    "-module(covworker).\n",
    "-export([go/0, helper/1]).\n",
    "go() -> helper(1) + helper(2) + helper(3).\n",
    "helper(X) -> X * 4.\n"
);

/// Compile covworker.erl with `+line_coverage` using `erlc` from the host.
///
/// Returns the tmp dir path, or an error string. Both the `.erl` and `.beam`
/// files are written to the returned directory.
fn prepare_covworker(tmpdir: &str) -> Result<(), String> {
    use std::fs;
    use std::process::Command;

    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;

    let src = format!("{tmpdir}/covworker.erl");
    fs::write(&src, COVWORKER_SRC).map_err(|e| format!("write {src}: {e}"))?;

    // Compile with +line_coverage so the same .beam works for all three modes.
    let status = Command::new("erlc")
        .args(["+line_coverage", "-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("erlc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("erlc failed: exit code {status}"));
    }

    Ok(())
}

/// Compile covworker.erl with `+debug_info` (not `+line_coverage`) for
/// form-patch tests. `+line_coverage` strips the abstract_code from the Dbgi
/// chunk (sets it to `none`); form-patch requires the full abstract_code.
fn prepare_covworker_debug_info(tmpdir: &str) -> Result<(), String> {
    use std::fs;
    use std::process::Command;

    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;

    let src = format!("{tmpdir}/covworker.erl");
    fs::write(&src, COVWORKER_SRC).map_err(|e| format!("write {src}: {e}"))?;

    let status = Command::new("erlc")
        .args(["+debug_info", "-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("erlc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("erlc failed: exit code {status}"));
    }

    Ok(())
}

fn start_cover_node(name: &str, tmpdir: &str) -> Option<OtpFixture> {
    // The eval adds the pre-compiled covworker to the code path and loads it.
    // This is the PRE-instrumentation load (before set_coverage_mode).
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, covworker}} = code:load_file(covworker), \
         timer:sleep(infinity)."
    );
    OtpFixture::start(
        &OtpNodeSpec::new(name)
            .eval(eval)
            .readiness_timeout(Duration::from_secs(15)),
    )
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

/// Drain one pending RPC call and return the reply.
fn recv_reply(
    rpc: &mut Rpc,
    conn: &mut DistConnection,
    pending_id: rizer_rpc::PendingId,
) -> Result<Term, String> {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err("recv_reply timeout".to_owned());
        }
        let events = conn
            .poll(Duration::from_millis(200))
            .map_err(|e| format!("poll: {e}"))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            conn.send(out).map_err(|e| format!("send outbound: {e}"))?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {}
            Status::Unknown => return Err("recv_reply: Status::Unknown".to_owned()),
        }
    }
}

/// Re-load `covworker` on the peer while the coverage mode is active so it
/// becomes instrumented.
fn reload_covworker(rpc: &mut Rpc, conn: &mut DistConnection) -> Result<(), String> {
    let args = Term::List {
        elements: vec![Term::Atom(a("covworker"))],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(a("code"), a("load_file"), args);
    conn.send(msg).map_err(|e| format!("send reload: {e}"))?;
    let reply = recv_reply(rpc, conn, pending_id)?;
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            if matches!(&elems[0], Term::Atom(a) if a.as_str() == "module") {
                return Ok(());
            }
            Err(format!("reload load_file failed: {reply:?}"))
        }
        _ => Err(format!("reload load_file unexpected: {reply:?}")),
    }
}

/// RPC `covworker:go()` exactly `n` times (deterministic hit count).
fn drive_covworker(rpc: &mut Rpc, conn: &mut DistConnection, n: u32) -> Result<(), String> {
    for _ in 0..n {
        let (pending_id, msg) = rpc.call(a("covworker"), a("go"), Term::Nil);
        conn.send(msg).map_err(|e| format!("send go: {e}"))?;
        recv_reply(rpc, conn, pending_id)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 1: Function mode (booleans)
// ---------------------------------------------------------------------------

/// Function mode: setup -> begin -> reload -> drive 3 -> snapshot (hits)
/// -> reset -> snapshot (zero) -> drive 2 -> end (non-zero final).
///
/// Two connections avoid borrow-checker conflicts: `CoverSession` holds
/// exclusive `&mut` to `sess_rpc`/`sess_conn`; reload and drive use `aux_*`.
#[test]
fn native_function_mode_begin_snapshot_reset_end() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_fn1";
    if prepare_covworker(tmpdir).is_err() {
        return; // Skip if erlc is not available.
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_fn1", tmpdir) {
                Some(f) => f,
                None => return Ok(()),
            };

            // Session connection (held by CoverSession for its lifetime).
            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fn1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            // Auxiliary connection for reload + drive (no borrow conflict).
            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fn1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::Function,
                anchor_policy: AnchorPolicy::NoAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            // begin sets the coverage mode; covworker not yet instrumented.
            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            // Reload to instrument.
            reload_covworker(&mut aux_rpc, &mut aux_conn)?;

            // Drive 3 calls.
            drive_covworker(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap1 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot1: {e:?}"))?;
            let cov_mod = snap1
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in snapshot1")?;
            let has_hits = cov_mod
                .functions
                .iter()
                .any(|fc| fc.clauses.iter().any(|c| c.hit));
            if !has_hits {
                return Err(format!(
                    "expected function hits after 3 calls; cov_mod: {cov_mod:?}"
                ));
            }

            session
                .reset(TIMEOUT)
                .map_err(|e| format!("reset: {e:?}"))?;

            let snap2 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot2: {e:?}"))?;
            let still_hits = snap2.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.clauses.iter().any(|c| c.hit))
            });
            if still_hits {
                return Err("expected zero hits after reset".to_owned());
            }

            drive_covworker(&mut aux_rpc, &mut aux_conn, 2)?;

            let final_snap = session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            let final_mod = final_snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in final snapshot")?;
            let final_hits = final_mod
                .functions
                .iter()
                .any(|fc| fc.clauses.iter().any(|c| c.hit));
            if !final_hits {
                return Err("expected hits in final snapshot after 2 post-reset calls".to_owned());
            }

            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Scenario 2: FunctionCounters mode (integer call_count)
// ---------------------------------------------------------------------------

/// FunctionCounters mode: setup -> begin -> reload -> drive 3 ->
/// snapshot: go/0 has call_count == Some(3).
#[test]
fn native_function_counters_mode_snapshot_has_call_counts() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_fc1";
    if prepare_covworker(tmpdir).is_err() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_fc1", tmpdir) {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fc1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fc1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::FunctionCounters,
                anchor_policy: AnchorPolicy::NoAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            reload_covworker(&mut aux_rpc, &mut aux_conn)?;
            drive_covworker(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;
            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in snapshot")?;

            // go/0 must have call_count == Some(3).
            let go_fn = cov_mod
                .functions
                .iter()
                .find(|f| f.function.as_str() == "go" && f.arity == 0)
                .ok_or("go/0 not in snapshot")?;
            let clause = go_fn.clauses.first().ok_or("go/0 has no clause coverage")?;
            if clause.call_count != Some(3) {
                return Err(format!(
                    "expected call_count == Some(3) for go/0, got {:?}",
                    clause.call_count
                ));
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Scenario 3: Line mode (line hits)
// ---------------------------------------------------------------------------

/// Line mode: setup (compiled with line_coverage) -> begin -> reload ->
/// drive 3 -> snapshot has line hits for covworker.
#[test]
fn native_line_mode_snapshot_has_line_hits() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_line1";
    if prepare_covworker(tmpdir).is_err() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_cover_node("coverlive_line1", tmpdir) {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_line1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_line1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::Line,
                anchor_policy: AnchorPolicy::NoAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            reload_covworker(&mut aux_rpc, &mut aux_conn)?;
            drive_covworker(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;
            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in snapshot")?;

            // Line coverage collected under a single placeholder function.
            let has_line_hits = cov_mod
                .functions
                .iter()
                .any(|fc| fc.line_coverage.iter().any(|lc| lc.hit));
            if !has_line_hits {
                return Err(format!(
                    "expected line hits after 3 calls; cov_mod: {cov_mod:?}"
                ));
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Form-patch scenarios
//
// Form-patch works on already-loaded modules: `begin` with CoverPath::FormPatch
// calls `code:get_object_code`, rewrites the AST via `rizer-erl-rewrite`, then
// ships the instrumented source to `rizer_companion:cover_instrument/3`.  No
// reload is required after begin -- the companion reloads the instrumented module
// as part of cover_instrument.
//
// RequireAnchor ensures the companion is present on the peer before
// cover_instrument is called.
// ---------------------------------------------------------------------------

/// Covworker source for branch-mode tests: has a `case` expression so the
/// instrument pass produces per-branch sites.
const COVWORKER_BRANCH_SRC: &str = concat!(
    "-module(covworker_branch).\n",
    "-export([classify/1]).\n",
    "classify(X) ->\n",
    "    case X > 0 of\n",
    "        true  -> positive;\n",
    "        false -> nonpositive\n",
    "    end.\n"
);

fn prepare_branch_worker(tmpdir: &str) -> Result<(), String> {
    use std::fs;
    use std::process::Command;

    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;

    let src = format!("{tmpdir}/covworker_branch.erl");
    fs::write(&src, COVWORKER_BRANCH_SRC).map_err(|e| format!("write {src}: {e}"))?;

    // debug_info suffices for form-patch (Dbgi abstract_code is present).
    let status = Command::new("erlc")
        .args(["+debug_info", "-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("erlc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("erlc failed: exit code {status}"));
    }
    Ok(())
}

fn start_form_patch_node(name: &str, tmpdir: &str, module: &str) -> Option<OtpFixture> {
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, {module}}} = code:load_file({module}), \
         timer:sleep(infinity)."
    );
    OtpFixture::start(
        &OtpNodeSpec::new(name)
            .eval(eval)
            .readiness_timeout(Duration::from_secs(15)),
    )
}

/// Form-patch function mode:
/// begin (RequireAnchor, FormPatch, Function) -> drive 3 ->
/// snapshot has function hits -> reset -> zero -> drive 2 -> end non-zero.
#[test]
fn fp_function_mode_begin_snapshot_reset_end() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_fp_fn1";
    // form-patch requires abstract_code in the Dbgi chunk; +line_coverage
    // replaces it with `none`. Use +debug_info for the form-patch beam.
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_form_patch_node("coverlive_fp_fn1", tmpdir, "covworker") {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fp_fn1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            // Auxiliary connection for drive calls.
            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fp_fn1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Function,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            // begin: cover_instrument rewrites + loads covworker; no reload needed.
            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            // Drive 3 calls.
            drive_covworker(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap1 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot1: {e:?}"))?;
            let cov_mod = snap1
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in snapshot1")?;
            let has_hits = cov_mod
                .functions
                .iter()
                .any(|fc| fc.clauses.iter().any(|c| c.hit));
            if !has_hits {
                return Err(format!(
                    "expected function hits after 3 calls; cov_mod: {cov_mod:?}"
                ));
            }

            session
                .reset(TIMEOUT)
                .map_err(|e| format!("reset: {e:?}"))?;

            let snap2 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot2: {e:?}"))?;
            let still_hits = snap2.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.clauses.iter().any(|c| c.hit))
            });
            if still_hits {
                return Err("expected zero hits after reset".to_owned());
            }

            drive_covworker(&mut aux_rpc, &mut aux_conn, 2)?;

            let final_snap = session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            let final_mod = final_snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in final snapshot")?;
            let final_hits = final_mod
                .functions
                .iter()
                .any(|fc| fc.clauses.iter().any(|c| c.hit));
            if !final_hits {
                return Err("expected hits in final snapshot after 2 post-reset calls".to_owned());
            }

            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

/// Form-patch branch mode:
/// begin (RequireAnchor, FormPatch, Branch) with a module that has a case
/// expression -> drive calls hitting both branches -> snapshot has branch hits.
#[test]
fn fp_branch_mode_snapshot_has_branch_hits() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_fp_br1";
    if prepare_branch_worker(tmpdir).is_err() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture =
                match start_form_patch_node("coverlive_fp_br1", tmpdir, "covworker_branch") {
                    Some(f) => f,
                    None => return Ok(()),
                };

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fp_br1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fp_br1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Branch,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker_branch")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            // classify(1) -> positive (true branch); classify(-1) -> nonpositive
            // (false branch). Each call exercises a different branch arm.
            let drive_classify =
                |rpc: &mut Rpc, conn: &mut DistConnection, arg: i32| -> Result<(), String> {
                    let args = Term::List {
                        elements: vec![Term::Integer(arg)],
                        tail: Box::new(Term::Nil),
                    };
                    let (pending_id, msg) = rpc.call(a("covworker_branch"), a("classify"), args);
                    conn.send(msg).map_err(|e| format!("send classify: {e}"))?;
                    recv_reply(rpc, conn, pending_id)?;
                    Ok(())
                };

            drive_classify(&mut aux_rpc, &mut aux_conn, 1)?;
            drive_classify(&mut aux_rpc, &mut aux_conn, -1)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;
            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker_branch")
                .ok_or("covworker_branch not in snapshot")?;

            // Branch mode: branch_coverage entries should have hits.
            let has_branch_hits = cov_mod
                .functions
                .iter()
                .any(|fc| fc.branch_coverage.iter().any(|bc| bc.hit));
            if !has_branch_hits {
                return Err(format!("expected branch hits; cov_mod: {cov_mod:?}"));
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Form-patch Line/LineCounters mode
// ---------------------------------------------------------------------------

/// Form-patch LineCounters mode: begin (FormPatch, LineCounters) ->
/// drive 3 calls -> snapshot has line hits with correct call_counts.
///
/// covworker has two executable lines:
///   line 3: `go() -> helper(1) + helper(2) + helper(3).`
///   line 4: `helper(X) -> X * 4.`
///
/// After 3 calls to go/0:
///   line 3: call_count = 3 (go/0 body entered 3 times)
///   line 4: call_count = 9 (helper/1 called 3 times per go/0 call)
#[test]
fn fp_line_counters_mode_snapshot_has_line_hits() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmpdir = "/tmp/rizer_cov_fp_lc1";
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |_e: &String| true,
        || {
            let fixture = match start_form_patch_node("coverlive_fp_lc1", tmpdir, "covworker") {
                Some(f) => f,
                None => return Ok(()),
            };

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fp_lc1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fp_lc1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::LineCounters,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            // begin: cover_instrument rewrites + loads covworker with EveryLine sites.
            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(|e| format!("begin: {e:?}"))?;

            // Drive 3 calls to go/0.
            drive_covworker(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;
            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker")
                .ok_or("covworker not in snapshot")?;

            // Must have line hits.
            let has_line_hits = cov_mod
                .functions
                .iter()
                .any(|fc| fc.line_coverage.iter().any(|lc| lc.hit));
            if !has_line_hits {
                return Err(format!(
                    "expected line hits after 3 calls; cov_mod: {cov_mod:?}"
                ));
            }

            // Collect all LineCoverage entries across all functions.
            let all_lines: Vec<_> = cov_mod
                .functions
                .iter()
                .flat_map(|fc| fc.line_coverage.iter())
                .collect();

            // Line 3 (go/0 body): called 3 times.
            let lc3 = all_lines
                .iter()
                .find(|l| l.line == 3)
                .ok_or_else(|| format!("line 3 missing from snapshot; all_lines: {all_lines:?}"))?;
            if lc3.call_count != Some(3) {
                return Err(format!(
                    "expected line 3 call_count == Some(3), got {:?}",
                    lc3.call_count
                ));
            }

            // Line 4 (helper/1 body): called 9 times (3 per go/0 call).
            let lc4 = all_lines
                .iter()
                .find(|l| l.line == 4)
                .ok_or_else(|| format!("line 4 missing from snapshot; all_lines: {all_lines:?}"))?;
            if lc4.call_count != Some(9) {
                return Err(format!(
                    "expected line 4 call_count == Some(9), got {:?}",
                    lc4.call_count
                ));
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}
