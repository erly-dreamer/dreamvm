//! #79 v0.7 SHIP LIST: relup restart-instruction fail-loud probe.
//!
//! ## What this proves
//!
//! `docs/design/distribution/cluster-atomic-load.md` §3 decides DREAM's behaviour for the
//! two relup restart instructions a `.relup` script can carry:
//!
//! - `restart_emulator` -> a clean halt (systemd/Docker/k8s restarts the
//!   node); DREAM has no in-process restart loop.
//! - `restart_new_emulator` -> `{error, no_erts_upgrade_path}`, fail loud,
//!   because DREAM cannot swap its own emulator binary mid-flight the way C
//!   BEAM does.
//!
//! Before this probe neither string appeared anywhere in `crates/`: the
//! decision was documented but unwired. Two gaps made this worse than a
//! missing feature -- they made it a SILENT wrong-answer trap:
//!
//! 1. Real OTP's `release_handler.erl::do_install_release/3` routes BOTH
//!    restart flavours through `prepare_restart_new_emulator/6` ->
//!    `heart:set_cmd/1`. DREAM withholds `-heart` from `init_args`
//!    (`dreamvm-cli`'s `daemon_cmd.rs`), so the `heart` process never
//!    registers; `heart:set_cmd/1` is `heart ! {...}`, which raises `badarg`
//!    against an unregistered name. Every relup that reached a restart
//!    instruction would crash with a confusing `badarg` -- and the
//!    `{'EXIT', Reason}` gen_server clause would STILL reboot the node
//!    afterwards, regardless of the crash. That is "silently doing the
//!    wrong thing": an operator asking for a same-ERTS `restart_emulator`
//!    relup got a badarg instead of a clean `{ok, ...}` + halt.
//! 2. `restart_new_emulator` (only legal as the FIRST relup instruction,
//!    per `release_handler_1:check_script/2`) makes real OTP build a
//!    temporary release and reply `{continue_after_restart, Vsn, Descr}`
//!    before rebooting -- a promise DREAM cannot keep (no second binary to
//!    hand off to). Left unhandled, DREAM would (after also crashing on
//!    heart:set_cmd) still reboot as the SAME binary, having told the
//!    caller to expect a continuation that never comes.
//!
//! `dreamvm-interp`'s `try_intercept_release_handler_install` and
//! `try_intercept_heart` (`crates/dreamvm-interp/src/lib.rs`) close both
//! gaps: the former fails loud with `{error, no_erts_upgrade_path}` up
//! front whenever the target release's `erts_vsn` (read from `RELEASES`)
//! differs from [`dreamvm_interp::pinned_erts_version`] -- the only ERTS
//! DREAM can ever report; the latter makes `heart:set_cmd/1` /
//! `get_cmd/0` / `clear_cmd/0` harmless no-ops (there is no heart process
//! whose command could meaningfully be set), so a same-ERTS
//! `restart_emulator` relup reaches DREAM's existing, already-tested
//! `init:reboot/0` clean-halt intercept
//! (`dreamvm_interp::lib::init_reboot_sets_halt_code_minus_one_and_returns_ok`)
//! instead of crashing partway.
//!
//! `release_handler.beam` is deliberately NOT loaded here: both new
//! intercepts fire before the real bytecode would ever be reached, so this
//! probe proves them in isolation without the OTP toolchain.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_config::{ReleaseEntry, ReleaseStatus, Releases};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, RunResult, Scheduler, SchedulerExitReason, SpawnOpts};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn preload_bytes(
    sched: &mut Scheduler,
    label: &str,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates")
}

/// Drive the scheduler until `entry` exits, returning its result value or
/// exception. None of this probe's fixture functions block on a receive or
/// spawn helper processes, so a handful of slots is generous headroom.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut idle_parks = 0;
    for _ in 0..1_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(match exc {
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                        let (class, flags, reason, stacktrace) = exception.into_parts();
                        format!(
                            "driver raised {class:?} {flags:?}: reason={:?}, stacktrace={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stacktrace),
                        )
                    }
                    error => format!("driver raised: {error:?}"),
                });
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                if idle_parks > 500 {
                    return Err("scheduler stayed idle for five seconds".into());
                }
            }
            _ => idle_parks = 0,
        }
    }
    Err("driver did not reach a terminal state in 1000 slots".into())
}

/// Set up a scheduler whose derived `code:root_dir/0` is `root` (a
/// synthetic OTP-layout marker entry, `<root>/lib/kernel-11.0.1/ebin`, is
/// enough for `resolve_dream_root`'s code-path-derivation fallback -- no
/// `$DREAM_ROOT` env var needed, so this stays hermetic across parallel
/// test threads) and the `release_restart_intercept_test` fixture loaded.
fn scheduler_with_root(
    root: &Path,
) -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let marker = root.join("lib").join("kernel-11.0.1").join("ebin");
    std::fs::create_dir_all(&marker).expect("mkdir synthetic kernel ebin marker");
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(marker);
    let module = preload_bytes(
        &mut sched,
        "release_restart_intercept_test",
        dreamvm_test_fixtures::fixture_bytes("release_restart_intercept_test"),
    );
    (sched, module)
}

fn run_fixture(
    sched: &mut Scheduler,
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
) -> Result<EtfTerm, String> {
    let fn_atom = sched.atom_table().intern(function).expect("intern fn name");
    let entry_point = sched
        .prepare_selected_direct_entry(fn_atom, &[])
        .expect("prepare selected release intercept entry");
    let entry = sched.spawn_activated_module(module.clone(), entry_point, SpawnOpts::default());
    drive_to_exit(sched, &entry)
}

/// Run `function` on a scoped thread with the interpreter stack size (same
/// posture as the R3 probe): the driver never recurses deeply, but the
/// scheduler's slot loop is written assuming this stack budget.
fn run_fixture_scoped(root: &Path, function: &'static str) -> Result<EtfTerm, String> {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("release-restart-intercept-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let (mut sched, module) = scheduler_with_root(root);
                run_fixture(&mut sched, &module, function)
            })
            .expect("spawn probe thread")
            .join()
            .expect("probe thread panicked")
    })
}

fn assert_error_tuple(term: &EtfTerm, expected_reason: &str) {
    let EtfTerm::Tuple(t) = term else {
        panic!("expected {{error, {expected_reason}}}; got {term:?}");
    };
    assert_eq!(t.len(), 2, "expected a 2-tuple; got {term:?}");
    match &t[0] {
        EtfTerm::Atom(a) if a.as_str() == "error" => {}
        other => panic!("expected tag `error`; got {other:?}"),
    }
    match &t[1] {
        EtfTerm::Atom(a) if a.as_str() == expected_reason => {}
        other => panic!("expected reason `{expected_reason}`; got {other:?}"),
    }
}

fn assert_atom(term: &EtfTerm, expected: &str) {
    match term {
        EtfTerm::Atom(a) if a.as_str() == expected => {}
        other => panic!("expected atom `{expected}`; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// restart_new_emulator -> {error, no_erts_upgrade_path}
// ---------------------------------------------------------------------------

/// A target release whose `erts_vsn` differs from
/// `dreamvm_interp::pinned_erts_version()` must fail loud with `{error,
/// no_erts_upgrade_path}` -- DREAM has no path to run a different ERTS.
#[test]
fn install_release_ancient_or_future_erts_fails_loud() {
    let work = unique_tmpdir("relup-restart-bad-erts");
    std::fs::create_dir_all(work.join("releases")).expect("mkdir releases/");
    let mismatched_erts = format!("{}-does-not-exist", dreamvm_interp::pinned_erts_version());
    Releases::write(
        &work,
        &[ReleaseEntry {
            name: "myapp".into(),
            vsn: "2".into(),
            erts_vsn: mismatched_erts,
            apps: vec![],
            status: ReleaseStatus::Unpacked,
        }],
    )
    .expect("write staged RELEASES");

    let result = run_fixture_scoped(&work, "install_release_bad_erts")
        .expect("install_release must return a value, not raise");
    assert_error_tuple(&result, "no_erts_upgrade_path");

    let _ = std::fs::remove_dir_all(&work);
}

/// Negative control: an unstaged Vsn must NOT be intercepted -- the
/// intercept only speaks up on a real ERTS mismatch, everything else falls
/// through to the real (here, deliberately unloaded) `release_handler.beam`
/// and lands on the ordinary `undef` path. Proves the fix does not
/// overreach into territory real OTP still owns.
#[test]
fn install_release_unknown_vsn_falls_through_to_undef() {
    let work = unique_tmpdir("relup-restart-unknown-vsn");
    // No RELEASES entries staged at all -- Vsn "999" cannot match.
    let err = run_fixture_scoped(&work, "install_release_unknown_vsn")
        .expect_err("release_handler is not loaded; the call must raise, not return a value");
    assert!(
        err.contains("undef") || err.to_lowercase().contains("undef"),
        "unstaged Vsn must fall through to the ordinary undef path (release_handler.beam \
         is not loaded in this probe); got: {err}"
    );

    let _ = std::fs::remove_dir_all(&work);
}

/// The same committed BEAM reaches OTP's real `release_handler` for an
/// unknown release. With no release handler server running, the exact public
/// result is the `gen_server:call/3` `noproc` exit below. DREAM deliberately
/// leaves this case to the real bytecode too; the companion DREAM test omits
/// that bytecode and therefore observes `undef` as its fallthrough witness.
#[test]
fn pinned_otp_unknown_release_reaches_the_real_handler() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    otp.require_pinned_version()
        .expect("release restart oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("release restart oracle must use canonical C BEAM");
    let fixture = dreamvm_test_fixtures::fixture_path("release_restart_intercept_test");
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,release_restart_intercept_test}} = code:load_abs(\"{}\"), \
         Result = try release_restart_intercept_test:install_release_unknown_vsn() of \
             Value -> {{unexpected_return,Value}} \
         catch \
             exit:{{noproc,{{gen_server,call,[release_handler,\
                 {{install_release,\"999\",restart,[]}},infinity]}}}} -> ok; \
             Class:Reason -> {{unexpected_exception,Class,Reason}} \
         end, io:format(\"~0p~n\", [Result]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl must exist"))
        .args(["-noshell", "-boot", "no_dot_erlang", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP release-handler fallthrough oracle");
    assert!(
        output.status.success(),
        "pinned OTP release-handler oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8"),
        "ok\n"
    );
}

// ---------------------------------------------------------------------------
// heart:* no-ops -- the shared root cause behind BOTH restart flavours
// ---------------------------------------------------------------------------

/// `heart:set_cmd/1` must succeed (`ok`), not crash with `badarg` against
/// the unregistered `heart` atom. This is what unblocks `restart_emulator`
/// reaching DREAM's existing `init:reboot/0` clean-halt intercept: real
/// `release_handler.erl` calls `heart:set_cmd/1` on the way there
/// regardless of which restart flavour is in play.
#[test]
fn heart_set_cmd_is_a_harmless_ok_not_a_badarg_crash() {
    let work = unique_tmpdir("relup-restart-heart-set-cmd");
    let result = run_fixture_scoped(&work, "heart_set_cmd")
        .expect("heart:set_cmd/1 must not raise badarg against the unregistered heart process");
    assert_atom(&result, "ok");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn heart_get_cmd_returns_ok_empty_string() {
    let work = unique_tmpdir("relup-restart-heart-get-cmd");
    let result =
        run_fixture_scoped(&work, "heart_get_cmd").expect("heart:get_cmd/0 must not raise");
    let EtfTerm::Tuple(t) = &result else {
        panic!("expected {{ok, Cmd}}; got {result:?}");
    };
    assert_eq!(t.len(), 2);
    assert_atom(&t[0], "ok");
    assert!(
        matches!(&t[1], EtfTerm::Nil),
        "cleared heart cmd must be the empty charlist; got {:?}",
        t[1]
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn heart_clear_cmd_returns_ok() {
    let work = unique_tmpdir("relup-restart-heart-clear-cmd");
    let result =
        run_fixture_scoped(&work, "heart_clear_cmd").expect("heart:clear_cmd/0 must not raise");
    assert_atom(&result, "ok");
    let _ = std::fs::remove_dir_all(&work);
}
