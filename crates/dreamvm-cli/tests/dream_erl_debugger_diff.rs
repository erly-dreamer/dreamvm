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
//! KNOWN-RED: the core runtime has no `erl_debugger` module, so each probe dies
//! at its first `erl_debugger:*` call. Remove the `ignore`s when the debugger
//! surface is re-hosted (see docs/process/backlog.md). The inspection cases of
//! `dream_debugger_inspection_diff.rs` share the same dependency.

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

fn compare(label: &str, eval: &str, min_lines: usize) {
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
        &["+D"],
        eval,
        &[],
        min_lines,
    );
}

#[test]
#[ignore = "KNOWN-RED: erl_debugger is not implemented on the core runtime"]
fn attach_hit_suspend_resume_and_registration_match_pinned_otp() {
    compare(
        "erl_debugger attach",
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
#[ignore = "KNOWN-RED: erl_debugger is not implemented on the core runtime"]
fn line_breakpoint_auto_hit_matches_pinned_otp() {
    compare(
        "erl_debugger auto-hit",
        "io:format(\"autohit -> ~0p~n\", [erl_debugger_autohit_test:run()]), \
         io:format(\"badkey -> ~0p~n\", [erl_debugger_autohit_test:badkey()]), \
         io:format(\"live_roots -> ~0p~n\", [erl_debugger_autohit_test:live_roots()]), \
         io:format(\"traced_live_roots -> ~0p~n\", [erl_debugger_autohit_test:traced_live_roots()]), \
         halt(0).",
        4,
    );
}

#[test]
#[ignore = "KNOWN-RED: erl_debugger is not implemented on the core runtime"]
fn breakpoint_enumeration_and_line_verdicts_match_pinned_otp() {
    compare(
        "erl_debugger enumeration",
        "[code:ensure_loaded(M) || M <- [erl_debugger_breakpoints_test, cover_target, factorial]], \
         io:format(\"probe -> ~0p~n\", \
                   [erl_debugger_breakpoints_test:probe([cover_target, factorial])]), \
         halt(0).",
        1,
    );
}
