//! Differential regression: `re:run/3` named-capture handling and
//! `re:split/3` byte-identical between DREAM and OTP for the exact pattern
//! Elixir's `Logger.Formatter.compile/1` uses.
//!
//! ## Origin
//!
//! Promoted from `crates/dreamvm/tests/phase4_regex_split_diag.rs`, a Phase 4
//! `#[ignore]`d WIP diagnostic whose body depended on out-of-tree
//! `/tmp/diag_split*.beam` fixtures and never ran. The divergence it was
//! probing -- `Logger.Formatter.compile/1` crashing in `Enum.drop/2
//! function_clause` because `Regex.split/3` returned a malformed list -- has
//! since been closed. This test pins the closed state as a real differential
//! regression so a reintroduction lights up at `cargo test`, not on a manual
//! diagnostic run.
//!
//! ## What it proves
//!
//! Elixir's `Logger.Formatter.compile/1` splits its format string with
//!   Regex.split(~r/(?<head>)\$[a-z]+(?<tail>)/, str, on: [:head, :tail], trim: true)
//! which lowers to `re:run(str, regex, [global, capture: [head, tail]])` plus
//! a pure-Elixir `do_split/6` walker. The re:run call is the only DREAM-side
//! surface; if the named-capture positions or lengths drift, the upper Elixir
//! layer mis-splits (historical symptom: `Enum.drop/2 function_clause` because
//! the split list was malformed).
//!
//! This test runs the `re:run` + `re:split` calls against the Logger.Formatter
//! pattern + subject (and a few edge cases -- adjacent placeholders, no
//! placeholders, leading newline) on both DREAM and the pinned OTP and asserts
//! byte-identical `~p`-formatted output.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. Without it the test prints a skip
//! line and exits clean.

mod support;

use support::{
    mise_otp_root, normalize_escript_module_names, run_dream_escript, run_otp_escript, tempdir,
};

/// Erlang probe exercising the Logger.Formatter regex path. The pattern is the
/// exact one in `lib/logger/lib/logger/formatter.ex` (`~r/(?<head>)\$[a-z]+(?<tail>)/`).
/// The subjects cover the default format string, the diag's original subject,
/// and the edge cases (no placeholders, single, adjacent).
const PROBE_SRC: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   Pattern = <<\"(?<head>)\\\\$[a-z]+(?<tail>)\">>,\n\
    \x20   {ok, MP} = re:compile(Pattern),\n\
    \x20   Subjects =\n\
    \x20     [<<\"$time $metadata [$level] $message\\n\">>,\n\
    \x20      <<\"\\n$time $metadata[$level] $message\\n\">>,\n\
    \x20      <<\"no placeholders\">>,\n\
    \x20      <<\"$x\">>,\n\
    \x20      <<\"$x$y$z\">>],\n\
    \x20   lists:foreach(\n\
    \x20     fun(S) ->\n\
    \x20             io:format(\"subject=~p~n\", [S]),\n\
    \x20             R1 = re:run(S, MP, [global, {capture, [head, tail]}]),\n\
    \x20             io:format(\"  head_tail=~p~n\", [R1]),\n\
    \x20             R2 = re:run(S, MP, [global, {capture, all}]),\n\
    \x20             io:format(\"  all=~p~n\", [R2]),\n\
    \x20             R3 = re:split(S, MP, [{return, binary}]),\n\
    \x20             io:format(\"  split=~p~n\", [R3])\n\
    \x20     end, Subjects),\n\
    \x20   halt(0).\n";

#[test]
fn dream_logger_formatter_regex_path_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_logger_formatter_regex_path_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir("logger-formatter-regex-split");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE_SRC).expect("write probe escript");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);

    let otp_norm = normalize_escript_module_names(&otp);
    let dream_norm = normalize_escript_module_names(&dream);

    // Oracle sanity: the default Logger.Formatter format string produces four
    // $placeholder matches with the head capture at the start of each match
    // and the tail capture right after the placeholder name. If OTP ever
    // changes that, the assertion names what we expected so the drift is
    // obvious rather than a generic "outputs differ".
    assert!(
        otp_norm.contains("head_tail={match,[[{0,0},{5,0}]"),
        "OTP oracle drifted: expected the default Logger.Formatter format to \
         produce a first head/tail capture at {{0,0}}/{{5,0}}\nOTP output:\n{otp}"
    );

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's re:run/re:split output for the Logger.Formatter pattern does \
         not match OTP byte-for-byte; a divergence here breaks Elixir's \
         Logger.Formatter.compile/1.\nDREAM output:\n{dream}\n---\nOTP \
         output:\n{otp}"
    );
}
