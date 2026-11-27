//! Differential coverage for `erlang:delete_module/1`.
//!
//! The test runs the same expression against the pinned OTP release and DREAM,
//! using the committed `arith` fixture as the loaded module. It checks both
//! parts of the observable contract:
//!
//! - return values for an unknown module, a loaded module, a repeated
//!   deletion, and a non-atom argument; and
//! - invalidation of `function_exported/3` and `module_loaded/1` after deletion.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{dream_bin, otp_root, tool_bin};

/// Load `arith`, exercise the delete_module return-value contract,
/// and assert the dispatch view (`function_exported` / `module_loaded`) flips
/// to false after the delete. Emits one `RESULT:` line so the comparison
/// ignores OTP's `delete_module` logger ERROR REPORT (the "must be purged"
/// message it writes on the double-delete; a logger side effect, not part of
/// the BIF's return contract).
fn probe_eval(dir: &Path) -> String {
    format!(
        "true = code:add_patha(\"{dir}\"), \
         {{module, arith}} = code:ensure_loaded(arith), \
         42 = arith:add(20, 22), \
         Fe1 = erlang:function_exported(arith, add, 2), \
         Ml1 = erlang:module_loaded(arith), \
         Unknown = erlang:delete_module(no_such_module_xyz), \
         Del1 = erlang:delete_module(arith), \
         Del2 = (catch erlang:delete_module(arith)), \
         Del2Class = case Del2 of {{'EXIT', {{C, _}}}} -> C; Other -> Other end, \
         Invalid = (catch erlang:delete_module(42)), \
         InvalidClass = case Invalid of {{'EXIT', {{IC, _}}}} -> IC; IOther -> IOther end, \
         Fe2 = erlang:function_exported(arith, add, 2), \
         Ml2 = erlang:module_loaded(arith), \
         io:format(\"RESULT: loaded=~p/~p unknown=~p del1=~p del2=~p invalid=~p invalidated=~p/~p~n\", \
                   [Fe1, Ml1, Unknown, Del1, Del2Class, InvalidClass, Fe2, Ml2]), \
         halt().",
        dir = dir.to_string_lossy(),
    )
}

/// Pull the single `RESULT:` line out of a run's stdout (drops OTP's logger
/// ERROR REPORT lines).
fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

#[test]
fn delete_module_return_contract_and_dispatch_invalidation_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("arith");
    let dir = fixture.parent().expect("arith fixture must have a parent");

    let eval = probe_eval(dir);

    // Reference: pinned OTP.
    let mut sys = Command::new(tool_bin(&otp_root, "erl"));
    sys.arg("-noshell").arg("-eval").arg(&eval);
    let reference = support::run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP erl timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(reference.code(), 0, "OTP erl stderr:\n{}", reference.stderr);

    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });

    // Pin the OTP contract directly so a reference drift is caught too.
    assert_eq!(
        ref_line,
        "RESULT: loaded=true/true unknown=undefined del1=true del2=badarg invalid=badarg invalidated=false/false",
        "unexpected OTP delete_module contract"
    );

    // DREAM.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(&eval)
        .env("DREAMVM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = support::run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "dreamvm erl timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code(), 0, "dreamvm erl stderr:\n{}", actual.stderr);

    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });

    assert_eq!(
        dream_line, ref_line,
        "DREAM erlang:delete_module contract diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
