//! Differential: the `erl_debugger` process debugger, DREAM vs pinned OTP 29
//! started with `+D`.
//!
//! Each case runs the committed `.beam` fixtures on both runtimes and compares
//! every printed verdict:
//!
//! - attach / breakpoint-hit / suspend / resume through
//!   `erts_internal:breakpoint/4`, the registration verdicts of
//!   `erl_debugger:register/1` and `unregister/2`, and the argument handling of
//!   `erl_debugger:breakpoint/3`;
//! - a line breakpoint armed with `erl_debugger:breakpoint/3` that fires without
//!   an explicit helper call, the `badkey` verdict for an unloaded module, and
//!   restored live roots after a collection;
//! - `erl_debugger:breakpoints/1,3` enumeration and the line verdict taxonomy
//!   (`badkey` against `unsupported`) over modules compiled with
//!   `+beam_debug_info`, with `cover:compile_beam/1`, and plainly.
//!
//! Without `+D` (the default) pinned OTP reports `erl_debugger:supported() ==
//! false` and raises `undef` from every other `erl_debugger` BIF; DREAM supports
//! exactly that configuration, and the first test compares it live through the
//! committed fixtures' entry points. The `+D` cases are a planned capability
//! and stay known-red: `dreamvm_debugger_inspection_diff.rs` shares the same
//! dependency.

mod support;

use support::{otp_root, tempdir};

/// Fixtures staged beside the probe: (committed fixture, module name on disk).
const FIXTURES: &[(&str, &str)] = &[
    ("erl_debugger_attach_test", "erl_debugger_attach_test"),
    ("erl_debugger_autohit_test", "erl_debugger_autohit_test"),
    (
        "erl_debugger_breakpoints_test",
        "erl_debugger_breakpoints_test",
    ),
    ("cover_compiled", "cover_target"),
    ("factorial", "factorial"),
];

fn compare(label: &str, vm_args: &[&str], eval: &str, min_lines: usize) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("erl-debugger");
    for (fixture, module) in FIXTURES {
        std::fs::write(
            code_dir.join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(fixture),
        )
        .expect("stage fixture");
    }
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        vm_args,
        eval,
        &[],
        min_lines,
    );
}

#[test]
fn fixture_entry_points_without_debugger_support_match_pinned_otp() {
    compare(
        "erl_debugger without +D",
        &[],
        "G = fun(Label, Fun) -> \
                R = try Fun() catch C:Reason -> {C, Reason} end, \
                io:format(\"~s -> ~0p~n\", [Label, R]) end, \
         G(\"supported\", fun() -> erl_debugger:supported() end), \
         G(\"attach\", fun() -> erl_debugger_attach_test:registration_probe() end), \
         G(\"autohit_badkey\", fun() -> erl_debugger_autohit_test:badkey() end), \
         halt(0).",
        3,
    );
}

#[test]
#[ignore = "PLANNED CAPABILITY: debugger support (+D): attach, suspend and resume"]
fn planned_attach_hit_suspend_resume_and_registration_match_pinned_otp() {
    compare(
        "erl_debugger attach",
        &["+D"],
        "code:ensure_loaded(erl_debugger_autohit_test), \
         io:format(\"run -> ~0p~n\", [erl_debugger_attach_test:run()]), \
         io:format(\"registration -> ~0p~n\", [erl_debugger_attach_test:registration_probe()]), \
         io:format(\"breakpoint_args -> ~0p~n\", \
                   [erl_debugger_attach_test:breakpoint_probe(erl_debugger_autohit_test, 26)]), \
         halt(0).",
        3,
    );
}

#[test]
#[ignore = "PLANNED CAPABILITY: debugger support (+D): line breakpoint auto-hit"]
fn planned_line_breakpoint_auto_hit_matches_pinned_otp() {
    compare(
        "erl_debugger auto-hit",
        &["+D"],
        "io:format(\"autohit -> ~0p~n\", [erl_debugger_autohit_test:run()]), \
         io:format(\"badkey -> ~0p~n\", [erl_debugger_autohit_test:badkey()]), \
         io:format(\"live_roots -> ~0p~n\", [erl_debugger_autohit_test:live_roots()]), \
         io:format(\"traced_live_roots -> ~0p~n\", [erl_debugger_autohit_test:traced_live_roots()]), \
         halt(0).",
        4,
    );
}

#[test]
#[ignore = "PLANNED CAPABILITY: debugger support (+D): breakpoint enumeration and line verdicts"]
fn planned_breakpoint_enumeration_and_line_verdicts_match_pinned_otp() {
    compare(
        "erl_debugger enumeration",
        &["+D"],
        "[code:ensure_loaded(M) || M <- [erl_debugger_breakpoints_test, cover_target, factorial]], \
         io:format(\"probe -> ~0p~n\", \
                   [erl_debugger_breakpoints_test:probe([cover_target, factorial])]), \
         halt(0).",
        1,
    );
}
