//! Differential: OTP behaviour edges, DREAM vs pinned OTP 29.
//!
//! Each driver in `tests/behaviour_edges/` is a self-contained real-OTP program
//! (`supervisor`, `supervisor_bridge`, `gen_statem`, `sys`) compiled by the
//! pinned `erlc`. Both runtimes run it and every printed verdict must match;
//! the drivers also assert their own expected results, so a verdict of `pass`
//! or `ok` on OTP is the oracle:
//!
//! - supervisor `auto_shutdown` (`never`, `any_significant`, `all_significant`);
//! - `supervisor_bridge` start, child exit and terminate;
//! - `gen_statem` `state_enter` calls, repeats, and state timeouts;
//! - `code_change` returning `{error, Reason}`, raising, calling an undefined
//!   callback, and the plain upgrade through `sys:change_code/4`, for both
//!   `gen_server` and `gen_statem`.

#[allow(unused_imports)]
use crate::support;

use std::path::PathBuf;

use support::{otp_root, tempdir};

fn sources_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/behaviour_edges")
}

fn compare(label: &str, driver: &str) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("behaviour-edges");
    let sources: Vec<PathBuf> = std::fs::read_dir(sources_dir())
        .expect("read behaviour_edges")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "erl"))
        .collect();
    let output = std::process::Command::new(otp_root.join("bin").join("erlc"))
        .arg("-o")
        .arg(&code_dir)
        .args(&sources)
        .output()
        .expect("run pinned erlc");
    assert!(
        output.status.success(),
        "pinned erlc failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        &[],
        &format!("io:format(\"result -> ~0p~n\", [{driver}:run()]), halt(0)."),
        &[],
        1,
    );
}

#[test]
fn supervisor_auto_shutdown_matches_pinned_otp() {
    compare("supervisor auto_shutdown", "g7_auto_shutdown_driver");
}

#[test]
fn supervisor_bridge_matches_pinned_otp() {
    compare("supervisor_bridge", "supervisor_bridge_driver");
}

#[test]
fn gen_statem_state_enter_matches_pinned_otp() {
    compare("gen_statem state_enter", "g6_statem_adv_state_enter");
}

#[test]
fn code_change_error_return_matches_pinned_otp() {
    compare("code_change {error, _}", "g3_cc_error_test");
}

#[test]
fn code_change_exception_matches_pinned_otp() {
    compare("code_change raising", "g3_cc_exception_test");
}

#[test]
fn code_change_undefined_callback_matches_pinned_otp() {
    compare("code_change undef", "g3_cc_undef_test");
}

#[test]
fn gen_server_code_change_upgrade_matches_pinned_otp() {
    compare("gen_server code_change", "g3_code_change_test");
}

#[test]
fn gen_statem_code_change_upgrade_matches_pinned_otp() {
    compare("gen_statem code_change", "g3_statem_cc_test");
}

/// `systools:make_relup/4` over two generated releases: reads both `.rel` files,
/// resolves each application's `.app` and `.appup` from the code path, and
/// expands the appup's `update`, `add_module` and `delete_module` instructions
/// into the low-level relup. The two generations of `systools_relup_mod` share a
/// module name, so each is compiled into its own application `ebin`.
#[test]
fn systools_make_relup_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let relup_sources = sources_dir().join("relup");
    let erlc = |source: PathBuf, out: &std::path::Path| {
        std::fs::create_dir_all(out).expect("create ebin");
        let output = std::process::Command::new(otp_root.join("bin").join("erlc"))
            .arg("-o")
            .arg(out)
            .arg(&source)
            .output()
            .expect("run pinned erlc");
        assert!(
            output.status.success(),
            "erlc {} failed: {}{}",
            source.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let code_dir = tempdir("relup-probe-code");
    erlc(relup_sources.join("dream_relup_probe.erl"), &code_dir);
    // Each runtime gets a private root: make_relup writes beside its inputs.
    let run_in_root = |dream: bool| {
        let root = tempdir("relup-probe-root");
        erlc(
            relup_sources.join("v1/systools_relup_mod.erl"),
            &root.join("relapp-1/ebin"),
        );
        erlc(
            relup_sources.join("v2/systools_relup_mod.erl"),
            &root.join("relapp-2/ebin"),
        );
        erlc(
            relup_sources.join("v2/systools_relup_extra.erl"),
            &root.join("relapp-2/ebin"),
        );
        let eval = format!("dream_relup_probe:run(\"{}\").", root.display());
        let run = support::run_erl_eval(dream, &otp_root, &code_dir, &[], &eval, &[]);
        // The error line names the private root; compare it as `<root>`.
        let text = run
            .combined()
            .replace(&root.display().to_string(), "<root>");
        (run, text)
    };
    let (oracle, oracle_text) = run_in_root(false);
    assert!(
        !oracle.timed_out && oracle.code() == 0,
        "pinned OTP relup probe failed: {}",
        oracle.combined()
    );
    let oracle_verdicts = support::verdicts(&oracle_text, " -> ");
    assert!(
        oracle_verdicts.contains("relup -> {\"2\","),
        "pinned OTP did not build a relup:\n{}",
        oracle.combined()
    );
    let (dream, dream_text) = run_in_root(true);
    assert!(
        !dream.timed_out && dream.code() == 0,
        "DREAM relup probe did not finish successfully: {}",
        dream.combined()
    );
    assert_eq!(
        support::verdicts(&dream_text, " -> "),
        oracle_verdicts,
        "systools:make_relup/4 must match pinned OTP\n=== DREAM ===\n{}\n=== OTP ===\n{}",
        dream.combined(),
        oracle.combined()
    );
}
