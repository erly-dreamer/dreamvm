use std::time::Duration;

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, elixir_command, elixir_ebin_path, elixirc_available, epmd_available,
    erl_available, otp_command, selected_elixir_version, try_with_retry,
};
use erly_dist::blocking::DistConnection;
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::cover::blocking::{
    AnchorPolicy, BranchKind, BranchLabel, CoverClientError, CoverConfig, CoverPath, CoverSession,
    CoverageMode, ModuleFilter,
};
use erly_symbols::Atom;

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn elixir_matrix_required() -> bool {
    selected_elixir_version().is_some()
}

const TIMEOUT: Duration = Duration::from_secs(30);

const COVWORKER_SRC: &str = concat!(
    "-module(covworker).\n",
    "-export([go/0, helper/1]).\n",
    "go() -> helper(1) + helper(2) + helper(3).\n",
    "helper(X) -> X * 4.\n"
);

/// The typed dist failures worth another boot attempt: a refused or
/// unready dist socket, a reply deadline, a channel that closed mid
/// exchange, or an EPMD name the booting peer has not registered yet.
fn is_transient_dist_error(error: &erly_dist::blocking::DistBlockingError) -> bool {
    use erly_dist::blocking::DistBlockingError as E;
    match error {
        E::Connect { source, .. } => matches!(
            source.kind(),
            std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::WouldBlock
        ),
        E::EpmdLookup { .. } | E::PeerNotRegistered { .. } => true,
        E::Timeout { .. } | E::ClosedDuringHandshake { .. } => true,
        _ => false,
    }
}

/// Classify a `connect` leg's typed dist error before rendering, tagging
/// the boot races worth another attempt.
fn connect_setup_error(error: erly_dist::blocking::DistBlockingError) -> String {
    if is_transient_dist_error(&error) {
        format!("transient connect: {error}")
    } else {
        format!("connect: {error}")
    }
}

/// Classify a `begin` leg's cover error before rendering: the reply
/// deadline, channel-close, and adapter transports are boot races;
/// everything else (decode failures, capability refusals) is fatal.
fn begin_setup_error(error: CoverClientError) -> String {
    let transient = match &error {
        CoverClientError::Timeout { .. } | CoverClientError::NodeDown { .. } => true,
        CoverClientError::Adapter { source } => source
            .downcast_ref::<erly_dist::blocking::DistBlockingError>()
            .is_some_and(is_transient_dist_error),
        _ => false,
    };
    if transient {
        format!("transient begin: {error:?}")
    } else {
        format!("begin: {error:?}")
    }
}

/// Only the tagged connect/begin legs retry, so scenario and assertion
/// failures surface on their first occurrence and the coverage assertions
/// never re-run.
fn is_transient_setup_error(error: &str) -> bool {
    error.starts_with("transient")
}

/// Compile one fixture module with the selected `erlc`.
///
/// One preparation policy for every fixture compile: directory, source
/// write, nonzero compiler exit, missing output, and any spawn failure
/// other than a missing tool are hard errors. The only skip is the
/// selected `erlc` tool being unavailable, which is the sole `Err`
/// returned (`ErrorKind::NotFound` from the spawn) for the caller's
/// optional-compiler branch.
///
/// The output check exists because `erlc` can exit zero after a compile
/// failure (for example an undefined parse transform supplied through
/// `ERL_COMPILER_OPTIONS`), leaving no `.beam` behind.
fn compile_fixture_module(
    tmpdir: &str,
    module_source: &str,
    module_file: &str,
    beam_file: &str,
    erlc_opts: &[&str],
) -> Result<(), String> {
    use std::fs;

    fs::create_dir_all(tmpdir).unwrap_or_else(|e| panic!("mkdir {tmpdir}: {e}"));

    let src = format!("{tmpdir}/{module_file}");
    fs::write(&src, module_source).unwrap_or_else(|e| panic!("write {src}: {e}"));

    let mut command = otp_command("erlc");
    command.args(erlc_opts).args(["-o", tmpdir, &src]);
    let status = match command.status() {
        Ok(status) => status,
        // A missing erlc tool is the one legitimate skip.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("erlc spawn: {e}"));
        }
        // Any other spawn failure (a non-executable candidate, permission
        // denied) must not end the test as a successful skip.
        Err(e) => panic!("erlc spawn failed for {src}: {e}"),
    };
    assert!(
        status.success(),
        "erlc failed for {src}: exit code {status}"
    );
    let beam = format!("{tmpdir}/{beam_file}");
    assert!(
        std::path::Path::new(&beam).exists(),
        "erlc produced no {beam} for {src}; a zero-exit compile failure is a hard error"
    );
    Ok(())
}

/// Compile covworker.erl with `+line_coverage` so the same `.beam` works
/// for all four native modes (Function, FunctionCounters, Line,
/// LineCounters). Both files are written to `tmpdir`.
fn prepare_covworker(tmpdir: &str) -> Result<(), String> {
    compile_fixture_module(
        tmpdir,
        COVWORKER_SRC,
        "covworker.erl",
        "covworker.beam",
        &["+line_coverage"],
    )
}

/// Compile covworker.erl with `+debug_info` (not `+line_coverage`) for
/// form-patch tests. `+line_coverage` strips the abstract_code from the Dbgi
/// chunk (sets it to `none`); form-patch requires the full abstract_code.
fn prepare_covworker_debug_info(tmpdir: &str) -> Result<(), String> {
    compile_fixture_module(
        tmpdir,
        COVWORKER_SRC,
        "covworker.erl",
        "covworker.beam",
        &["+debug_info"],
    )
}

fn start_cover_node(name: &str, tmpdir: &str) -> Option<OtpFixture> {
    // The eval adds the pre-compiled covworker to the code path and loads it.
    // This is the PRE-instrumentation load (before set_coverage_mode).
    // Register `cover_ready` once `-eval` has finished so fast-booting dist
    // connections cannot race `code:load_file(covworker)`.
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, covworker}} = code:load_file(covworker), \
         register(cover_ready, self()), \
         timer:sleep(infinity)."
    );
    let fixture = OtpFixture::start(
        &OtpNodeSpec::new(name)
            .extra_pa(tmpdir)
            .with_coverage_support()
            .eval(eval)
            .readiness_timeout(Duration::from_secs(15)),
    )?;
    assert!(
        fixture.wait_for_registered_name("cover_ready", Duration::from_secs(10)),
        "cover peer {name} did not finish -eval initialization"
    );
    Some(fixture)
}

fn connect(
    fixture: &OtpFixture,
    local_short: &str,
) -> Result<(DistConnection, LocalCaller), String> {
    let local = fixture.local_identity(local_short);
    let peer = fixture.peer_node_name();
    let conn =
        erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &fixture.connect_options())
            .map_err(connect_setup_error)?;
    let lc = LocalCaller::try_from(&local).map_err(|e| format!("local_caller: {e}"))?;
    Ok((conn, lc))
}

/// Drain one pending RPC call and return the reply.
fn recv_reply(
    rpc: &mut Rpc,
    conn: &mut DistConnection,
    pending_id: erly_dist::rpc::PendingId,
) -> Result<Term, String> {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if std::time::Instant::now() >= deadline {
            // Retire the in-flight correlation before surfacing the
            // timeout: this attempt owns the auxiliary `Rpc` locally, so
            // the pending entry must not outlive the failed wait.
            rpc.cancel(pending_id);
            return Err("recv_reply timeout".to_owned());
        }
        let events = conn
            .poll(Duration::from_millis(200))
            .map_err(|e| format!("poll: {e}"))?;
        for ev in events {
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
            // {module, covworker} is the success shape; the acknowledged
            // module must be the one this helper requested.
            if matches!(&elems[0], Term::Atom(a) if a.as_str() == "module")
                && matches!(&elems[1], Term::Atom(m) if m.as_str() == "covworker")
            {
                return Ok(());
            }
            Err(format!("reload load_file failed: {reply:?}"))
        }
        _ => Err(format!("reload load_file unexpected: {reply:?}")),
    }
}

/// RPC `covworker:go()` exactly `n` times (deterministic hit count).
///
/// A completed call counts as workload only when the reply is go/0's
/// product (24): a completed RPC error (a badrpc envelope, a remote EXIT)
/// must not advance the loop as if the call had run.
fn drive_covworker(rpc: &mut Rpc, conn: &mut DistConnection, n: u32) -> Result<(), String> {
    for _ in 0..n {
        let (pending_id, msg) = rpc.call(a("covworker"), a("go"), Term::Nil);
        conn.send(msg).map_err(|e| format!("send go: {e}"))?;
        let reply = recv_reply(rpc, conn, pending_id)?;
        if erly_etf::term_to_u64(&reply) != Some(24) {
            return Err(format!("covworker:go() returned {reply:?}; expected 24"));
        }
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
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_covworker(tmpdir).is_err() {
        return; // Skip if erlc is not available.
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_cover_node("coverlive_fn1", tmpdir) else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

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
            // Native Function mode: per-function hit, no per-clause data.
            let has_hits = cov_mod.functions.iter().any(|fc| fc.hit == Some(true));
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
            let still_hits = snap2
                .modules
                .iter()
                .any(|mc| mc.functions.iter().any(|fc| fc.hit == Some(true)));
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
            let final_hits = final_mod.functions.iter().any(|fc| fc.hit == Some(true));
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
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_covworker(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_cover_node("coverlive_fc1", tmpdir) else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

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
            // Native FunctionCounters: function-level call_count, no clauses.
            if go_fn.call_count != Some(3) {
                return Err(format!(
                    "expected call_count == Some(3) for go/0, got {:?}",
                    go_fn.call_count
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
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_covworker(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_cover_node("coverlive_line1", tmpdir) else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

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
// Scenario 4: LineCounters mode (integer call_count per line)
// ---------------------------------------------------------------------------

/// LineCounters mode: setup (compiled with line_coverage) -> begin -> reload ->
/// drive 3 -> snapshot: at least one LineCoverage has call_count > 0.
#[test]
fn native_line_counters_mode_snapshot_has_call_counts() {
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_covworker(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_cover_node("coverlive_lc1", tmpdir) else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_lc1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_lc1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::Native,
                mode: CoverageMode::LineCounters,
                anchor_policy: AnchorPolicy::NoAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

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

            // LineCounters: at least one LineCoverage entry must have call_count > 0.
            let has_nonzero_count = cov_mod.functions.iter().any(|fc| {
                fc.line_coverage
                    .iter()
                    .any(|lc| lc.call_count.is_some_and(|k| k > 0))
            });
            if !has_nonzero_count {
                return Err(format!(
                    "expected at least one line with call_count > 0 after 3 calls; \
                     cov_mod: {cov_mod:?}"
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
// calls `code:get_object_code`, rewrites the AST via `erly-erl-rewrite`, then
// ships the instrumented source to `erly_companion:cover_instrument/5`.  No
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
    // debug_info suffices for form-patch (Dbgi abstract_code is present).
    compile_fixture_module(
        tmpdir,
        COVWORKER_BRANCH_SRC,
        "covworker_branch.erl",
        "covworker_branch.beam",
        &["+debug_info"],
    )
}

fn start_form_patch_node(name: &str, tmpdir: &str, module: &str) -> Option<OtpFixture> {
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, {module}}} = code:load_file({module}), \
         register(cover_ready, self()), \
         timer:sleep(infinity)."
    );
    let fixture = OtpFixture::start(
        &OtpNodeSpec::new(name)
            .extra_pa(tmpdir)
            .eval(eval)
            .readiness_timeout(Duration::from_secs(15)),
    )?;
    assert!(
        fixture.wait_for_registered_name("cover_ready", Duration::from_secs(10)),
        "form-patch peer {name} did not finish -eval initialization"
    );
    Some(fixture)
}

/// Form-patch function mode:
/// begin (RequireAnchor, FormPatch, Function) -> drive 3 ->
/// snapshot has function hits -> reset -> zero -> drive 2 -> end non-zero.
#[test]
fn fp_function_mode_begin_snapshot_reset_end() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    // form-patch requires abstract_code in the Dbgi chunk; +line_coverage
    // replaces it with `none`. Use +debug_info for the form-patch beam.
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_form_patch_node("coverlive_fp_fn1", tmpdir, "covworker") else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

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
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_branch_worker(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_form_patch_node("coverlive_fp_br1", tmpdir, "covworker_branch")
    else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

            // classify(1) -> positive (true branch); classify(-1) -> nonpositive
            // (false branch). Each call exercises a different branch arm.
            let drive_classify = |rpc: &mut Rpc,
                                  conn: &mut DistConnection,
                                  arg: i32,
                                  expected: &str|
             -> Result<(), String> {
                let args = Term::List {
                    elements: vec![Term::Integer(arg)],
                    tail: Box::new(Term::Nil),
                };
                let (pending_id, msg) = rpc.call(a("covworker_branch"), a("classify"), args);
                conn.send(msg).map_err(|e| format!("send classify: {e}"))?;
                let reply = recv_reply(rpc, conn, pending_id)?;
                match &reply {
                    Term::Atom(r) if r.as_str() == expected => Ok(()),
                    other => Err(format!(
                        "classify({arg}) returned {other:?}; expected {expected:?}"
                    )),
                }
            };

            drive_classify(&mut aux_rpc, &mut aux_conn, 1, "positive")?;
            drive_classify(&mut aux_rpc, &mut aux_conn, -1, "nonpositive")?;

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
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_form_patch_node("coverlive_fp_lc1", tmpdir, "covworker") else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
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
                .map_err(begin_setup_error)?;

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

// ---------------------------------------------------------------------------
// Elixir form-patch scenarios (chunk B c3a)
//
// The `elixir_erl` OTP application must be on the peer's code path. The
// peer is booted with `-pa <elixir_ebin>` so `elixir_erl:debug_info/4`
// is available. The Elixir module is compiled at test time via `elixirc`
// and loaded via the standard code path + load_file mechanism.
//
// Self-skip conditions (NOT #[ignore]):
// - `epmd` not on PATH
// - `erl` not on PATH
// - `elixirc` not on PATH (Elixir toolchain absent)
// - `elixir_ebin_path()` cannot locate the Elixir ebin dir
// ---------------------------------------------------------------------------

/// Small Elixir module used for form-patch coverage tests.
///
/// Three distinct executable lines (2-4):
///   line 2: `def add(a, b), do: a + b`
///   line 3: `def multiply(a, b), do: a * b`
///   line 4: `def square(x), do: multiply(x, x)`
const ELIXIR_CALC_SRC: &str = concat!(
    "defmodule ElixirCalc do\n",
    "  def add(a, b), do: a + b\n",
    "  def multiply(a, b), do: a * b\n",
    "  def square(x), do: multiply(x, x)\n",
    "end\n"
);

/// Compile `ELIXIR_CALC_SRC` with `elixirc` into `tmpdir`.
/// Returns `Err` if `elixirc` is unavailable or fails.
fn prepare_elixir_calc(tmpdir: &str) -> Result<(), String> {
    use std::fs;

    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;

    let src = format!("{tmpdir}/elixir_calc.ex");
    fs::write(&src, ELIXIR_CALC_SRC).map_err(|e| format!("write {src}: {e}"))?;

    let status = elixir_command("elixirc")
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .args(["-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("elixirc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("elixirc failed: exit code {status}"));
    }

    // elixirc produces `Elixir.ElixirCalc.beam`
    let beam = format!("{tmpdir}/Elixir.ElixirCalc.beam");
    if !std::path::Path::new(&beam).exists() {
        return Err(format!("elixirc output not found at {beam}"));
    }
    Ok(())
}

fn elixir_ebin_or_skip() -> Option<String> {
    let required = elixir_matrix_required();
    if !epmd_available() || !erl_available() || !elixirc_available() {
        assert!(
            !required,
            "Elixir matrix row requires epmd, erl, and elixirc"
        );
        return None;
    }
    match elixir_ebin_path() {
        Some(path) => Some(path),
        None => {
            assert!(!required, "Elixir matrix row requires an Elixir ebin path");
            None
        }
    }
}

fn prepare_elixir_calc_or_skip(tmpdir: &str) -> Option<String> {
    let ebin = elixir_ebin_or_skip()?;
    if let Err(e) = prepare_elixir_calc(tmpdir) {
        assert!(
            !elixir_matrix_required(),
            "Elixir matrix row failed to compile ElixirCalc: {e}"
        );
        return None;
    }
    Some(ebin)
}

/// Boot a peer node with the Elixir ebin directory on its code path,
/// pre-loading the given Elixir module (e.g. `'Elixir.ElixirCalc'`).
fn start_elixir_node(
    name: &str,
    tmpdir: &str,
    elixir_ebin: &str,
    module_atom: &str,
) -> Option<OtpFixture> {
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, '{module_atom}'}} = code:load_file('{module_atom}'), \
         register(cover_ready, self()), \
         timer:sleep(infinity)."
    );
    let fixture = OtpFixture::start(
        &OtpNodeSpec::new(name)
            .extra_pa(elixir_ebin)
            .extra_pa(tmpdir)
            .eval(eval)
            .readiness_timeout(Duration::from_secs(20)),
    )?;
    assert!(
        fixture.wait_for_registered_name("cover_ready", Duration::from_secs(10)),
        "elixir cover peer {name} did not finish -eval initialization"
    );
    Some(fixture)
}

/// Drive `ElixirCalc.add/2` exactly `n` times.
///
/// A completed call counts as workload only when the reply is add(3, 4)'s
/// sum (7).
fn drive_elixir_calc(rpc: &mut Rpc, conn: &mut DistConnection, n: u32) -> Result<(), String> {
    for _ in 0..n {
        let args = Term::List {
            elements: vec![Term::Integer(3), Term::Integer(4)],
            tail: Box::new(Term::Nil),
        };
        let (pending_id, msg) = rpc.call(a("Elixir.ElixirCalc"), a("add"), args);
        conn.send(msg).map_err(|e| format!("send: {e}"))?;
        let reply = recv_reply(rpc, conn, pending_id)?;
        if erly_etf::term_to_u64(&reply) != Some(7) {
            return Err(format!(
                "ElixirCalc.add(3, 4) returned {reply:?}; expected 7"
            ));
        }
    }
    Ok(())
}

/// Elixir form-patch Line mode:
/// - Boot peer with Elixir ebin on code path.
/// - Load `Elixir.ElixirCalc` (compiled from `ELIXIR_CALC_SRC`).
/// - `CoverSession::begin` with `FormPatch + Line + RequireAnchor`.
///   The Elixir Dbgi branch: `elixir_erl:debug_info(erlang_v1, ...)` -> forms.
/// - Drive 3 calls to `ElixirCalc.add/2`.
/// - Snapshot: assert non-empty line coverage with at least one hit.
#[test]
fn fp_elixir_line_mode_snapshot_has_line_hits() {
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    let Some(elixir_ebin) = prepare_elixir_calc_or_skip(tmpdir) else {
        return;
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let fixture = start_elixir_node(
                "coverlive_elixir_line1",
                tmpdir,
                &elixir_ebin,
                "Elixir.ElixirCalc",
            )
            .ok_or_else(|| "failed to start ElixirCalc peer node".to_string())?;

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_elixir_line1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_elixir_line1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Line,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("Elixir.ElixirCalc")]),
                companion_required_for_form_patch: true,
            };

            // begin: elixir_erl:debug_info -> forms -> Instrument -> cover_instrument
            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

            // Drive 3 calls to add/2.
            drive_elixir_calc(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;

            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "Elixir.ElixirCalc")
                .ok_or("Elixir.ElixirCalc not in snapshot")?;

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

/// Elixir form-patch LineCounters mode:
/// - Same setup as `fp_elixir_line_mode_snapshot_has_line_hits`.
/// - Assert at least one line has `call_count > 0`.
#[test]
fn fp_elixir_line_counters_mode_snapshot_has_call_counts() {
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    let Some(elixir_ebin) = prepare_elixir_calc_or_skip(tmpdir) else {
        return;
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let fixture = start_elixir_node(
                "coverlive_elixir_lc1",
                tmpdir,
                &elixir_ebin,
                "Elixir.ElixirCalc",
            )
            .ok_or_else(|| "failed to start ElixirCalc peer node".to_string())?;

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_elixir_lc1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_elixir_lc1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::LineCounters,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("Elixir.ElixirCalc")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

            // Drive 4 calls so call_count is unambiguously > 0.
            drive_elixir_calc(&mut aux_rpc, &mut aux_conn, 4)?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;

            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "Elixir.ElixirCalc")
                .ok_or("Elixir.ElixirCalc not in snapshot")?;

            let all_lines: Vec<_> = cov_mod
                .functions
                .iter()
                .flat_map(|fc| fc.line_coverage.iter())
                .collect();

            let has_nonzero_count = all_lines
                .iter()
                .any(|lc| matches!(lc.call_count, Some(n) if n > 0));
            if !has_nonzero_count {
                return Err(format!(
                    "expected at least one line with call_count > 0; all_lines: {all_lines:?}"
                ));
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

/// Elixir form-patch: reset clears counters; post-reset drive accumulates
/// fresh hits. Validates the reset path on the Elixir branch end-to-end.
#[test]
fn fp_elixir_line_mode_reset_clears_and_reaccumulates() {
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    let Some(elixir_ebin) = prepare_elixir_calc_or_skip(tmpdir) else {
        return;
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let fixture = start_elixir_node(
                "coverlive_elixir_rst1",
                tmpdir,
                &elixir_ebin,
                "Elixir.ElixirCalc",
            )
            .ok_or_else(|| "failed to start ElixirCalc peer node".to_string())?;

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_elixir_rst1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_elixir_rst1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Line,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("Elixir.ElixirCalc")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

            // Drive 3 calls, snapshot, expect hits.
            drive_elixir_calc(&mut aux_rpc, &mut aux_conn, 3)?;

            let snap1 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot1: {e:?}"))?;
            let has_hits1 = snap1.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.line_coverage.iter().any(|lc| lc.hit))
            });
            if !has_hits1 {
                return Err(format!("expected hits after 3 calls; snap1: {snap1:?}"));
            }

            // Reset -> expect zero hits.
            session
                .reset(TIMEOUT)
                .map_err(|e| format!("reset: {e:?}"))?;

            let snap2 = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot2 after reset: {e:?}"))?;
            let has_hits2 = snap2.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.line_coverage.iter().any(|lc| lc.hit))
            });
            if has_hits2 {
                return Err("expected zero hits after reset".to_owned());
            }

            // Drive 2 more calls, end, expect hits again.
            drive_elixir_calc(&mut aux_rpc, &mut aux_conn, 2)?;

            let final_snap = session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            let has_final_hits = final_snap.modules.iter().any(|mc| {
                mc.functions
                    .iter()
                    .any(|fc| fc.line_coverage.iter().any(|lc| lc.hit))
            });
            if !has_final_hits {
                return Err("expected hits in final snapshot after 2 post-reset calls".to_owned());
            }

            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Form-patch branch mode: real labels + source lines
// ---------------------------------------------------------------------------

/// Form-patch branch mode:
/// begin (FormPatch, Branch) with `covworker_branch` -> drive both arms ->
/// snapshot BranchCoverage entries have correct node_line, label, and
/// branch_kind derived from the enriched InstrumentContext.
///
/// covworker_branch source (COVWORKER_BRANCH_SRC):
///   line 1: -module(covworker_branch).
///   line 2: -export([classify/1]).
///   line 3: classify(X) ->
///   line 4:     case X > 0 of
///   line 5:         true  -> positive;
///   line 6:         false -> nonpositive
///   line 7:     end.
///
/// Expected: 2 BranchCoverage entries, both with node_line=4, branch_kind=Case,
/// Clause{index=0,total=2} and Clause{index=1,total=2}, both hit.
#[test]
fn fp_branch_mode_snapshot_has_real_labels_and_node_lines() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    if prepare_branch_worker(tmpdir).is_err() {
        return;
    }
    // Start the peer once, before the retry loop: a missing fixture skips
    // the run and must not be accepted as success after a transient
    // setup failure.
    let Some(fixture) = start_form_patch_node("coverlive_fp_br2", tmpdir, "covworker_branch")
    else {
        return; // Skip if a peer node cannot be started at all.
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_fp_br2_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_fp_br2_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Branch,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("covworker_branch")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

            // Drive both arms: classify(1) -> true arm, classify(-1) -> false arm.
            let drive_classify = |rpc: &mut Rpc,
                                  conn: &mut DistConnection,
                                  arg: i32,
                                  expected: &str|
             -> Result<(), String> {
                let args = Term::List {
                    elements: vec![Term::Integer(arg)],
                    tail: Box::new(Term::Nil),
                };
                let (pending_id, msg) = rpc.call(a("covworker_branch"), a("classify"), args);
                conn.send(msg).map_err(|e| format!("send classify: {e}"))?;
                let reply = recv_reply(rpc, conn, pending_id)?;
                match &reply {
                    Term::Atom(r) if r.as_str() == expected => Ok(()),
                    other => Err(format!(
                        "classify({arg}) returned {other:?}; expected {expected:?}"
                    )),
                }
            };

            drive_classify(&mut aux_rpc, &mut aux_conn, 1, "positive")?;
            drive_classify(&mut aux_rpc, &mut aux_conn, -1, "nonpositive")?;

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;
            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "covworker_branch")
                .ok_or("covworker_branch not in snapshot")?;

            // Collect all BranchCoverage entries across all functions.
            let mut branches: Vec<_> = cov_mod
                .functions
                .iter()
                .flat_map(|fc| fc.branch_coverage.iter())
                .collect();

            // covworker_branch has one case with 2 arms; expect exactly 2 entries.
            if branches.len() != 2 {
                return Err(format!(
                    "expected 2 branch entries, got {}; cov_mod: {cov_mod:?}",
                    branches.len()
                ));
            }

            // Sort by clause index for deterministic ordering.
            branches.sort_by_key(|bc| match bc.label {
                BranchLabel::Clause { index, .. } => index,
            });

            // Both arms were exercised.
            for (i, bc) in branches.iter().enumerate() {
                if !bc.hit {
                    return Err(format!("arm {i} not hit; full entry: {bc:?}"));
                }
            }

            // node_line is the `case` keyword line (line 4).
            for bc in &branches {
                if bc.node_line != 4 {
                    return Err(format!(
                        "expected node_line=4 (the `case` line), got {}; entry: {bc:?}",
                        bc.node_line
                    ));
                }
            }

            // branch_kind is Case.
            for bc in &branches {
                if bc.branch_kind != BranchKind::Case {
                    return Err(format!(
                        "expected BranchKind::Case, got {:?}; entry: {bc:?}",
                        bc.branch_kind
                    ));
                }
            }

            // Labels: Clause{index=0,total=2} and Clause{index=1,total=2}.
            match branches[0].label {
                BranchLabel::Clause { index, total } => {
                    if index != 0 || total != 2 {
                        return Err(format!(
                            "arm 0: expected Clause{{0,2}}, got Clause{{{index},{total}}}"
                        ));
                    }
                }
            }
            match branches[1].label {
                BranchLabel::Clause { index, total } => {
                    if index != 1 || total != 2 {
                        return Err(format!(
                            "arm 1: expected Clause{{1,2}}, got Clause{{{index},{total}}}"
                        ));
                    }
                }
            }

            // Neither arm is compiler-synthesized.
            for bc in &branches {
                if bc.generated {
                    return Err(format!(
                        "expected generated=false for Erlang case arm; entry: {bc:?}"
                    ));
                }
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}

// ---------------------------------------------------------------------------
// Elixir form-patch branch mode
// ---------------------------------------------------------------------------
//
// Validates that Elixir branch coverage works through the form-patch path.
// Elixir's `erlang_v1` debug info carries the original `.ex` source lines on
// branch nodes, so no join layer is needed.
//
// Key observations (confirmed via probe against OTP 28 / Elixir 1.19.4):
//
//   - A hand-written `case` in Elixir source produces clause annos WITHOUT the
//     `{generated, true}` flag -> `BranchCoverage.generated == false`.
//
//   - An `if` in Elixir source lowers to a `case` node whose BOTH arms carry
//     `[{generated,true},{location,L}]` in their clause annos ->
//     `BranchCoverage.generated == true` on every `if` arm.
//     The `false` arm is emitted first (index 0); the `true` arm is index 1.
//
//   - The `case` node anno for an `if`-lowered case is a bare integer (no
//     column), so `node_line` is the line of the `if` keyword in the `.ex`
//     source.
//
// Policy: branch mode COUNTS synthetic (`generated == true`) arms and flags
// them via `BranchCoverage.generated`. Suppression is left to a downstream
// cover-report renderer.

/// Elixir form-patch Branch mode:
/// - Boot peer with Elixir ebin on code path.
/// - Load `Elixir.ElixirBranchy` (compiled from `ELIXIR_BRANCHY_SRC`).
/// - `CoverSession::begin` with `FormPatch + Branch + RequireAnchor`.
/// - Drive all arms of `classify/1` (3 hand-written case arms) and both arms
///   of `check/1` (2 compiler-synthesized `if`-lowered arms).
/// - Assert `BranchCoverage` entries:
///   - `classify/1`: `case` at `.ex` line 3, 3 arms, `branch_kind=Case`,
///     `generated=false`, all hit.
///   - `check/1`: `case` at `.ex` line 11 (`if` keyword line), 2 arms,
///     `branch_kind=Case`, `generated=true`, all hit.
///
/// `ELIXIR_BRANCHY_SRC` source with line numbers:
///   line  1: `defmodule ElixirBranchy do`
///   line  2: `  def classify(x) do`
///   line  3: `    case x do`
///   line  4: `      :pos -> :positive`
///   line  5: `      :neg -> :negative`
///   line  6: `      _ -> :other`
///   line  7: `    end`
///   line  8: `  end`
///   line  9: (blank)
///   line 10: `  def check(x) do`
///   line 11: `    if x > 0 do`
///   line 12: `      :positive`
///   line 13: `    else`
///   line 14: `      :nonpositive`
///   line 15: `    end`
///   line 16: `  end`
///   line 17: `end`
const ELIXIR_BRANCHY_SRC: &str = concat!(
    "defmodule ElixirBranchy do\n",
    "  def classify(x) do\n",
    "    case x do\n",
    "      :pos -> :positive\n",
    "      :neg -> :negative\n",
    "      _ -> :other\n",
    "    end\n",
    "  end\n",
    "\n",
    "  def check(x) do\n",
    "    if x > 0 do\n",
    "      :positive\n",
    "    else\n",
    "      :nonpositive\n",
    "    end\n",
    "  end\n",
    "end\n",
);

/// Compile `ELIXIR_BRANCHY_SRC` with `elixirc` into `tmpdir`.
fn prepare_elixir_branchy(tmpdir: &str) -> Result<(), String> {
    use std::fs;

    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;

    let src = format!("{tmpdir}/elixir_branchy.ex");
    fs::write(&src, ELIXIR_BRANCHY_SRC).map_err(|e| format!("write {src}: {e}"))?;

    let status = elixir_command("elixirc")
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .args(["-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("elixirc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("elixirc failed: exit code {status}"));
    }

    let beam = format!("{tmpdir}/Elixir.ElixirBranchy.beam");
    if !std::path::Path::new(&beam).exists() {
        return Err(format!("elixirc output not found at {beam}"));
    }
    Ok(())
}

fn prepare_elixir_branchy_or_skip(tmpdir: &str) -> Option<String> {
    let ebin = elixir_ebin_or_skip()?;
    if let Err(e) = prepare_elixir_branchy(tmpdir) {
        assert!(
            !elixir_matrix_required(),
            "Elixir matrix row failed to compile ElixirBranchy: {e}"
        );
        return None;
    }
    Some(ebin)
}

#[test]
fn fp_elixir_branch_mode_generated_flag_and_node_lines() {
    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    let Some(elixir_ebin) = prepare_elixir_branchy_or_skip(tmpdir) else {
        return;
    };
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_secs(2),
        |e: &String| is_transient_setup_error(e),
        || {
            let fixture = start_elixir_node(
                "coverlive_elixir_br1",
                tmpdir,
                &elixir_ebin,
                "Elixir.ElixirBranchy",
            )
            .ok_or_else(|| "failed to start ElixirBranchy peer node".to_string())?;

            let (mut sess_conn, sess_lc) = connect(&fixture, "coverlive_elixir_br1_sess")?;
            let mut sess_rpc = Rpc::new(sess_lc, false);

            let (mut aux_conn, aux_lc) = connect(&fixture, "coverlive_elixir_br1_aux")?;
            let mut aux_rpc = Rpc::new(aux_lc, false);

            let config = CoverConfig {
                path: CoverPath::FormPatch,
                mode: CoverageMode::Branch,
                anchor_policy: AnchorPolicy::RequireAnchor,
                module_filter: ModuleFilter::Include(vec![a("Elixir.ElixirBranchy")]),
                companion_required_for_form_patch: true,
            };

            let mut session = CoverSession::begin(&mut sess_rpc, &mut sess_conn, config, TIMEOUT)
                .map_err(begin_setup_error)?;

            // Drive all 3 arms of classify/1.
            // arm 0: :pos, arm 1: :neg, arm 2: wildcard (anything else).
            // The expected return atom must come back before the call counts.
            for (arg, expected) in &[
                ("pos", "positive"),
                ("neg", "negative"),
                ("other_val", "other"),
            ] {
                let args = Term::List {
                    elements: vec![Term::Atom(a(arg))],
                    tail: Box::new(Term::Nil),
                };
                let (pending_id, msg) =
                    aux_rpc.call(a("Elixir.ElixirBranchy"), a("classify"), args);
                aux_conn
                    .send(msg)
                    .map_err(|e| format!("send classify({arg}): {e}"))?;
                let reply = recv_reply(&mut aux_rpc, &mut aux_conn, pending_id)?;
                match &reply {
                    Term::Atom(r) if r.as_str() == *expected => {}
                    other => Err(format!(
                        "classify({arg}) returned {other:?}; expected {expected:?}"
                    ))?,
                }
            }

            // Drive both arms of check/1.
            // Elixir if: false arm is index 0, true arm is index 1.
            // check(1): 1>0 == true -> true arm (index 1).
            // check(-1): -1>0 == false -> false arm (index 0).
            for (n, expected) in &[(1i32, "positive"), (-1i32, "nonpositive")] {
                let args = Term::List {
                    elements: vec![Term::Integer(*n)],
                    tail: Box::new(Term::Nil),
                };
                let (pending_id, msg) = aux_rpc.call(a("Elixir.ElixirBranchy"), a("check"), args);
                aux_conn
                    .send(msg)
                    .map_err(|e| format!("send check({n}): {e}"))?;
                let reply = recv_reply(&mut aux_rpc, &mut aux_conn, pending_id)?;
                match &reply {
                    Term::Atom(r) if r.as_str() == *expected => {}
                    other => Err(format!(
                        "check({n}) returned {other:?}; expected {expected:?}"
                    ))?,
                }
            }

            let snap = session
                .snapshot(TIMEOUT)
                .map_err(|e| format!("snapshot: {e:?}"))?;

            let cov_mod = snap
                .modules
                .iter()
                .find(|m| m.module.as_str() == "Elixir.ElixirBranchy")
                .ok_or("Elixir.ElixirBranchy not in snapshot")?;

            // ----------------------------------------------------------------
            // classify/1: 3-arm hand-written case, node_line=3, generated=false
            // ----------------------------------------------------------------
            let classify_fn = cov_mod
                .functions
                .iter()
                .find(|fc| fc.function.as_str() == "classify" && fc.arity == 1)
                .ok_or("classify/1 not in snapshot")?;

            let mut classify_branches: Vec<_> = classify_fn.branch_coverage.iter().collect();

            if classify_branches.len() != 3 {
                return Err(format!(
                    "classify/1: expected 3 branch entries, got {}; cov_mod: {cov_mod:?}",
                    classify_branches.len()
                ));
            }

            classify_branches.sort_by_key(|bc| match bc.label {
                BranchLabel::Clause { index, .. } => index,
            });

            for (i, bc) in classify_branches.iter().enumerate() {
                // `case` keyword is on line 3.
                if bc.node_line != 3 {
                    return Err(format!(
                        "classify/1 arm {i}: expected node_line=3, got {}; entry: {bc:?}",
                        bc.node_line
                    ));
                }
                if bc.branch_kind != BranchKind::Case {
                    return Err(format!(
                        "classify/1 arm {i}: expected BranchKind::Case, got {:?}; entry: {bc:?}",
                        bc.branch_kind
                    ));
                }
                // Hand-written case arms carry no `{generated,true}` in their
                // clause anno -> generated must be false.
                if bc.generated {
                    return Err(format!(
                        "classify/1 arm {i}: expected generated=false; entry: {bc:?}"
                    ));
                }
                if !bc.hit {
                    return Err(format!(
                        "classify/1 arm {i}: expected hit=true; entry: {bc:?}"
                    ));
                }
                match bc.label {
                    BranchLabel::Clause { index, total } => {
                        if index != i as u32 || total != 3 {
                            return Err(format!(
                                "classify/1 arm {i}: expected Clause{{{i},3}}, got Clause{{{index},{total}}}"
                            ));
                        }
                    }
                }
            }

            // ----------------------------------------------------------------
            // check/1: 2-arm if-lowered case, node_line=11, generated=true
            // ----------------------------------------------------------------
            let check_fn = cov_mod
                .functions
                .iter()
                .find(|fc| fc.function.as_str() == "check" && fc.arity == 1)
                .ok_or("check/1 not in snapshot")?;

            let mut check_branches: Vec<_> = check_fn.branch_coverage.iter().collect();

            if check_branches.len() != 2 {
                return Err(format!(
                    "check/1: expected 2 branch entries, got {}; cov_mod: {cov_mod:?}",
                    check_branches.len()
                ));
            }

            check_branches.sort_by_key(|bc| match bc.label {
                BranchLabel::Clause { index, .. } => index,
            });

            for (i, bc) in check_branches.iter().enumerate() {
                // `if` keyword is on line 11; the lowered `case` node anno is
                // a bare integer (line 11) with no column.
                if bc.node_line != 11 {
                    return Err(format!(
                        "check/1 arm {i}: expected node_line=11 (`if` line), got {}; entry: {bc:?}",
                        bc.node_line
                    ));
                }
                if bc.branch_kind != BranchKind::Case {
                    return Err(format!(
                        "check/1 arm {i}: expected BranchKind::Case (`if` lowers to `case`), got {:?}; entry: {bc:?}",
                        bc.branch_kind
                    ));
                }
                // Both if-arms carry `{generated,true}` in their clause anno.
                if !bc.generated {
                    return Err(format!(
                        "check/1 arm {i}: expected generated=true (if-lowered arm); entry: {bc:?}"
                    ));
                }
                if !bc.hit {
                    return Err(format!("check/1 arm {i}: expected hit=true; entry: {bc:?}"));
                }
                match bc.label {
                    BranchLabel::Clause { index, total } => {
                        if index != i as u32 || total != 2 {
                            return Err(format!(
                                "check/1 arm {i}: expected Clause{{{i},2}}, got Clause{{{index},{total}}}"
                            ));
                        }
                    }
                }
            }

            session.end(TIMEOUT).map_err(|e| format!("end: {e:?}"))?;
            Ok(())
        },
    );
    result.expect("all retry attempts failed");
}
