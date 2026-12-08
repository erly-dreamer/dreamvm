use std::time::Duration;

use std::collections::BTreeMap;

use super::{Abort, AbortReason, SuiteId, Verdict, toml_key, toml_multiline};

use super::baseline::{
    BaselineProvenance, RecordedDream, diff_against_baseline, divergent_cases,
    duplicate_divergences, incomplete_record, parse_baseline, render_baseline,
    unrecorded_divergences,
};
use super::harvest::{
    SuiteLog, comparable_reasons, normalise_reason, parse_suite_log_text, unfinished_tail,
};
use super::inventory::engine_case_asymmetry;
use super::run::{
    DRIVER, EXUNIT_CONFIGURE, EXUNIT_RECORDER, Engine, driver_verdict, events_path,
    included_headers, parse_case_events, qualified_modules, run_recorded_exunit,
};
use super::status::{
    SuiteStatus, publish_status_pages, render_status, render_status_pages, suite_status,
};

fn provenance() -> BaselineProvenance {
    BaselineProvenance {
        corpus_repo: "https://github.com/erlang/otp".to_owned(),
        corpus_tag: "OTP-29.0.5".to_owned(),
        corpus_commit: "5cf5f97".to_owned(),
        otp_version: "29.0.5".to_owned(),
    }
}

fn verdicts(cases: &[(&str, Verdict)]) -> SuiteLog {
    SuiteLog::verdicts_only(
        cases
            .iter()
            .map(|(case, verdict)| ((*case).to_owned(), *verdict))
            .collect(),
    )
}

/// What a baseline would hold about a run, without the trip through TOML.
///
/// Scoped by [`comparable_reasons`], the same way the renderer scopes it,
/// so a test of the comparison is not quietly testing a different table
/// from the one that gets written. That the trip through TOML preserves it
/// is a separate test, because it is a separate risk.
fn recorded_dream(log: &SuiteLog) -> RecordedDream {
    RecordedDream {
        verdicts: log
            .verdicts
            .iter()
            .map(|(case, verdict)| (case.clone(), verdict.as_str().to_owned()))
            .collect(),
        reasons: comparable_reasons(log)
            .into_iter()
            .map(|(case, reason)| (case.clone(), reason.clone()))
            .collect(),
    }
}

/// A suite killed part way through is the case the whole partial-record
/// shape exists for: the file has to exist, has to parse, has to say which
/// engine stopped and why, and has to keep the cases that DID run. Before
/// this, `corpus regen` wrote nothing at all and the suite had no entry in
/// the corpus to hold any of it.
/// The line that names the cause is the FIRST one. DREAM's boot-eval wedge
/// prints `waiting on <waiter>` and then a snapshot of every live process,
/// and a tail-only trim spent its whole budget on the snapshot: three
/// committed partial records say a suite wedged without saying on what.
#[test]
fn an_over_long_abort_keeps_the_line_that_names_the_cause() {
    let detail = format!(
        "boot script: driver wedged after the run queue drained, waiting on a quiescent \
         node\nlive processes:\n{}\n  pid=884 kind=task status=Waiting",
        "  pid=91 kind=task status=Waiting module=test_server:run_test_case_msgloop/1\n"
            .repeat(200)
    );
    let abort = Abort::new(Engine::Dream, AbortReason::Exit, detail);

    assert!(
        abort.detail.contains("waiting on a quiescent node"),
        "the waiter must survive the trim, got: {}",
        abort.detail
    );
    assert!(
        abort.detail.contains("pid=884"),
        "the end of the run must survive too, got: {}",
        abort.detail
    );
    assert!(
        abort.detail.contains("characters elided"),
        "an elision must say it happened, got: {}",
        abort.detail
    );
}

/// A detail that fits is kept whole, with no elision marker to read as a
/// cut that did not happen.
#[test]
fn a_short_abort_detail_is_kept_whole() {
    let abort = Abort::new(Engine::Dream, AbortReason::Exit, "boot script: halted");
    assert_eq!(abort.detail, "boot script: halted");
}

#[test]
fn an_aborted_run_records_what_happened_and_what_survived() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok), ("c", Verdict::Ok)]);
    let dream = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Failed)]);
    let abort = Abort::new(
        Engine::Dream,
        AbortReason::Timeout,
        "timed out after 2700s: `\\X` was the last thing it printed",
    );

    let rendered = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        std::slice::from_ref(&abort),
        None,
    );

    let parsed: toml::Value = toml::from_str(&rendered).expect("a partial record must parse");
    // The two cases DREAM reached are real measurements and are kept.
    let recovered = parsed["suite"][0]["dream"]
        .as_table()
        .expect("dream verdicts");
    assert_eq!(recovered.len(), 2);
    assert_eq!(recovered["a"].as_str(), Some("ok"));

    let record = incomplete_record(&rendered).expect("the record says it is incomplete");
    assert_eq!(
        record.aborts,
        vec![("dream".to_owned(), "timeout".to_owned(), 2)]
    );
    // Nobody has looked at it yet, and that is what the file says.
    assert_eq!(record.classification, "UNCLASSIFIED");
    // Visible at a glance, on the first line, before any verdict.
    assert!(rendered.starts_with("# INCOMPLETE RUN."), "{rendered}");
}

/// A partial record embeds what the killed engine last printed, and a BEAM
/// writing a crash report emits ANSI escapes and carriage returns. TOML
/// forbids a raw control character in a basic string, so one of those would
/// produce a baseline nothing in this module can read.
#[test]
fn a_control_character_in_captured_output_survives_a_round_trip() {
    let captured = "\u{1b}[31merror\u{1b}[0m\r\nline two\tindented\u{0}";
    let document = format!("detail = \"\"\"\n{}\n\"\"\"\n", toml_multiline(captured));

    let parsed: toml::Value = toml::from_str(&document).expect("captured output must parse");
    assert_eq!(
        parsed["detail"]
            .as_str()
            .expect("detail is a string")
            .trim(),
        captured.trim()
    );
}

/// A partial record cannot report agreement. A truncated run has no
/// completed reference to compare against, so its cases are Unknown for the
/// same reason a case the oracle skipped is: nothing was measured.
#[test]
fn a_partial_record_reports_no_agreement() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let both = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
    let complete = render_baseline(
        &suite,
        &provenance(),
        &both,
        &both,
        Duration::from_secs(300),
        &[],
        None,
    );
    let status = suite_status(&complete, &suite).expect("complete status");
    assert_eq!((status.cases, status.agreeing, status.unknown), (2, 2, 0));

    let partial = render_baseline(
        &suite,
        &provenance(),
        &both,
        &both,
        Duration::from_secs(300),
        &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
        None,
    );
    let status = suite_status(&partial, &suite).expect("partial status");
    assert_eq!((status.cases, status.agreeing, status.unknown), (2, 0, 2));
    assert!(status.divergences.is_empty());
    assert!(status.incomplete.is_some());
}

/// The page has to say so too. Every number on a partial row is a zero, and
/// zeroes read as "small and healthy" unless the row is marked.
#[test]
fn the_status_page_names_a_suite_that_did_not_finish() {
    let page = render_status(
        "otp",
        &[SuiteStatus {
            name: "io_SUITE.erl".to_owned(),
            path: "lib/stdlib/test/io_SUITE.erl".to_owned(),
            cases: 41,
            agreeing: 0,
            unknown: 41,
            divergences: Vec::new(),
            incomplete: Some(super::baseline::IncompleteRecord {
                classification: "ADDRESS".to_owned(),
                note: "a process parks in `file_io_server`".to_owned(),
                aborts: vec![("dream".to_owned(), "timeout".to_owned(), 41)],
            }),
        }],
        1,
    );

    assert!(page.contains("`io_SUITE.erl` (did not finish)"), "{page}");
    assert!(page.contains("## Suites that did not finish"), "{page}");
    assert!(page.contains("**timeout**, after 41 case(s)"), "{page}");
    // Not counted as agreeing, and not counted among the clean suites.
    assert!(page.contains("of which 0 agree with C BEAM"), "{page}");
    assert!(
        page.contains("0 suites are fully compared and fully agreeing"),
        "{page}"
    );
}

/// A run that finally completes replaces the partial record outright. A
/// leftover `[incomplete]` table would keep the suite out of comparison
/// forever, which is the stale-state failure this shape has to avoid.
#[test]
fn a_completed_re_record_leaves_no_partial_state_behind() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let cases = verdicts(&[("a", Verdict::Ok)]);
    let partial = render_baseline(
        &suite,
        &provenance(),
        &cases,
        &cases,
        Duration::from_secs(300),
        &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
        None,
    );

    let completed = render_baseline(
        &suite,
        &provenance(),
        &cases,
        &cases,
        Duration::from_secs(300),
        &[],
        Some(&partial),
    );

    assert!(incomplete_record(&completed).is_none(), "{completed}");
    assert!(!completed.contains("INCOMPLETE RUN"), "{completed}");
    assert!(
        suite_status(&completed, &suite)
            .expect("status")
            .incomplete
            .is_none()
    );
}

/// The judgement about WHY a suite cannot finish is the human contribution
/// to a partial record, so a second harvest that aborts the same way must
/// not ask for it again. It is carried inside `[incomplete]` rather than in
/// `suite_classification` precisely so that the test above can delete it.
#[test]
fn an_abort_classification_survives_a_second_failed_harvest() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let cases = verdicts(&[("a", Verdict::Ok)]);
    let classified = "corpus = \"otp\"\nsuite_path = \"lib/stdlib/test/io_SUITE.erl\"\n\
         [incomplete]\nclassification = \"ADDRESS\"\nnote = \"\"\"\nparks in \
         `file_io_server`\n\"\"\"\n\n[[suite]]\nname = \"io_SUITE.erl\"\n";

    let again = render_baseline(
        &suite,
        &provenance(),
        &cases,
        &cases,
        Duration::from_secs(300),
        &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
        Some(classified),
    );

    let record = incomplete_record(&again).expect("still incomplete");
    assert_eq!(record.classification, "ADDRESS");
    assert_eq!(record.note, "parks in `file_io_server`");
}

/// A classification note quotes what DREAM actually did, which is often a
/// regex or an escape, so a backslash in a note is routine. Writing one
/// unescaped into a TOML multi-line basic string produces a file nothing
/// can parse -- and because `write_baseline` reads the previous notes and
/// writes them back, the break lands on the NEXT re-record rather than on
/// the one that introduced it.
#[test]
fn a_note_with_a_backslash_survives_a_round_trip() {
    let note = "`\\X` is `Invalid escape: \\X`, and \"\"\" ends a string";
    let document = format!("note = \"\"\"\n{}\n\"\"\"\n", toml_multiline(note));

    let parsed: toml::Value = toml::from_str(&document).expect("note must parse as TOML");
    assert_eq!(
        parsed["note"].as_str().expect("note is a string").trim(),
        note
    );
}

/// A basename is not an identity, so the baseline path must not be built
/// from one. Elixir ships two `supervisor_test.exs` files and OTP two
/// `code_SUITE.erl` files; under the old flat `<basename>.toml` scheme the
/// second one recorded silently overwrote the first.
#[test]
fn same_named_suites_get_distinct_baseline_paths() {
    let root = std::path::Path::new("/w");
    let elixir = SuiteId::new("elixir", "lib/elixir/test/elixir/supervisor_test.exs");
    let ex_unit = SuiteId::new("elixir", "lib/ex_unit/test/ex_unit/supervisor_test.exs");

    assert_eq!(elixir.name(), ex_unit.name());
    assert_ne!(elixir.baseline_path(root), ex_unit.baseline_path(root));
    assert!(
        elixir
            .baseline_path(root)
            .ends_with("corpus/elixir/lib/elixir/test/elixir/supervisor_test.toml")
    );
}

/// The corpus is the first path component, so a package suite can never
/// land on an OTP or Elixir baseline even with an identical in-project
/// path. Phoenix shares three `_test.exs` names with Elixir.
#[test]
fn corpora_cannot_collide_with_each_other() {
    let root = std::path::Path::new("/w");
    let elixir = SuiteId::new("elixir", "lib/mix/test/mix/tasks/helpers_test.exs");
    let phoenix = SuiteId::new("phoenix", "test/mix/helpers_test.exs");
    assert_ne!(elixir.baseline_path(root), phoenix.baseline_path(root));
}

/// Work directories and node names are keyed by the whole identity too --
/// two same-named suites running concurrently must not share either.
#[test]
fn slug_separates_same_named_suites() {
    let a = SuiteId::new("elixir", "lib/elixir/test/elixir/supervisor_test.exs");
    let b = SuiteId::new("elixir", "lib/ex_unit/test/ex_unit/supervisor_test.exs");
    assert_ne!(a.slug(), b.slug());
    assert!(
        a.slug()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    );
}

/// A helper shared across applications is resolved from a real call. This
/// is `io_proto_SUITE`'s reference to `rtnode`, which lives in
/// `lib/kernel/test` and without which 29 of its 30 cases never run.
#[test]
fn a_call_names_the_module_it_calls() {
    let modules = qualified_modules("check() ->\n    rtnode:run(Commands).\n");
    assert!(modules.contains("rtnode"));
}

/// Prose is not a call. `ct:log("~ts: ~s", ...)` inside `rtnode` puts `ts`
/// immediately before a colon, and `ts` names a module in
/// `lib/common_test/test_server` whose closure is the whole `ts_*` family.
#[test]
fn prose_and_format_strings_name_nothing() {
    let modules = qualified_modules(
        "%% rtnode:run is described here\nlog() ->\n    ct:log(\"~ts: ~s\", [F, D]).\n",
    );
    assert_eq!(
        modules,
        ["ct"].iter().map(|m| (*m).to_owned()).collect(),
        "only the real call survives"
    );
}

/// A type annotation and a map update both put a lowercase name
/// immediately before a colon, and neither is a call.
#[test]
fn annotations_and_map_updates_are_not_calls() {
    assert!(qualified_modules("-type t() :: dummy:t().").contains("dummy"));
    assert!(!qualified_modules("-spec f(cleanup::atom()) -> ok.").contains("cleanup"));
    assert!(!qualified_modules("M = Map#{cleanup := true}.").contains("cleanup"));
}

/// A `$"` character literal must not open a string: swallowing the rest of
/// the file would silently drop every call after it.
#[test]
fn a_quote_character_literal_does_not_open_a_string() {
    let modules = qualified_modules("f() ->\n    Q = $\",\n    rtnode:run(Q).\n");
    assert!(modules.contains("rtnode"));
}

/// A shared helper's own header comes with it: `shell_test_lib` includes
/// `shell_test_lib.hrl`, and `erlc` fails without it before Common Test
/// starts. `-include_lib` names an application on the code path and is left
/// to the pinned OTP.
#[test]
fn only_local_includes_are_resolved() {
    let source =
        "-include(\"shell_test_lib.hrl\").\n-include_lib(\"common_test/include/ct.hrl\").\n";
    assert_eq!(included_headers(source), vec!["shell_test_lib.hrl"]);
}

/// A finished run's `suite.log` ends on Common Test's trailer, and that is
/// the only thing that makes it finished.
///
/// The text is a verbatim tail from a real `ct:run_test/1` against the
/// pinned OTP: five cases across two groups, one of them skipped.
#[test]
fn a_log_that_ends_on_the_trailer_is_a_finished_run() {
    let finished = "\
=case          probe_SUITE:end_per_suite
=result        ok
=elapsed       0.000000s
=group_time    0.355s
=== TEST COMPLETE, 4 ok, 0 failed, 1 skipped of 5 test cases

=finished      2026-08-18 22:07:32
=failed        0
=successful    4
=user_skipped  1
=auto_skipped  0
=elapsed_time  451678
";
    assert_eq!(unfinished_tail(finished), None);
}

/// The run this whole gate exists for: Common Test's controller was killed
/// from inside a case, the driver still halted zero, and the log
/// simply stops in the middle of the case that killed it. Before the gate,
/// this was recorded as a complete, clean two-case baseline.
///
/// Verbatim from a real run against the pinned OTP.
#[test]
fn a_log_that_stops_mid_case_is_not_a_finished_run() {
    let truncated = "\
=case          crash_SUITE:first
=logfile       crash_suite.first.html
=started       2026-08-18 22:09:13
=ended         2026-08-18 22:09:13
=result        ok
=elapsed       0.000000s
=case          crash_SUITE:boom
=logfile       crash_suite.boom.html
=started       2026-08-18 22:09:13
";
    let tail = unfinished_tail(truncated).expect("a log that stops mid-case is unfinished");
    // The evidence travels with the finding, so a reader of the partial
    // record can see where it stopped without going back to the run.
    assert!(tail.contains("crash_SUITE:boom"), "{tail}");
}

/// POSITION, not presence, and this is the case that decides between them.
///
/// `test_server_ctrl:init_tester/10` prints `=elapsed_time` as soon as
/// `ts_tc/3` returns, BEFORE the `case Result of {'EXIT',Reason} ->
/// report_severe_error(Reason), print(1, "EXIT, reason ~tp", [Reason])`
/// arm that reports the crash -- and level 1 is at or under the major log's
/// default threshold of 19, so the report lands in `suite.log` after the
/// trailer. A gate that searched the file for `=elapsed_time` would call
/// this run finished, which is precisely backwards.
///
/// The tail is verbatim from the `pg_SUITE` run that first exposed this:
/// Common Test's controller died adding a float to the atom `died` while
/// accounting a case's elapsed time, and the recorded baseline claimed a
/// clean run of the third of the suite that had finished by then.
#[test]
fn a_trailer_followed_by_a_crash_report_is_not_a_finished_run() {
    let crashed = "\
=case          pg_SUITE:single
=result        ok
=elapsed_time  1353380
=== EXIT, reason {badarith,
  [{erlang,'+',[1.514905,died],[]},
   {test_server_ctrl,handle_io_and_exits,6,[]}]}
";
    // Stated as an assertion rather than left to prose, so nobody
    // simplifies the gate back into the weaker check it started as.
    assert!(
        crashed.contains(super::harvest::CT_TRAILER),
        "searching the file for the trailer would call this run finished"
    );
    assert!(
        unfinished_tail(crashed).is_some(),
        "a trailer with a crash printed after it is not the end of a suite"
    );
}

/// A case that runs in two groups is recorded twice, not once.
///
/// This is `pg_SUITE`'s shape reduced to its essentials, and the text is a
/// real `suite.log` from the pinned OTP: `shared` runs in `alpha` and
/// passes, then `beta`'s `init_per_group` skips the whole group and Common
/// Test auto-skips `shared` there. Under one key the later run wins, so a
/// case that ran and passed is recorded as `skipped` -- unmeasured, on the
/// status page, when it was measured and it agreed.
///
/// Note also what the auto-skipped entries prove: Common Test writes a
/// `=case` and a `=result` for a case it never ran. The occurrence count is
/// therefore a property of the suite's declared case list, not of how far
/// either engine got, which is what makes numbering by occurrence
/// comparable across the two engines.
#[test]
fn a_case_that_runs_in_two_groups_keeps_both_verdicts() {
    let log = "\
=case          skip_SUITE:init_per_group
=group_props   [{name,alpha}]
=result        ok
=case          skip_SUITE:shared
=result        ok
=case          skip_SUITE:only_alpha
=result        ok
=case          skip_SUITE:end_per_group
=group_props   [{name,alpha}]
=result        ok
=case          skip_SUITE:init_per_group
=group_props   [{name,beta}]
=result        skipped: \"no old release here\"
=case          skip_SUITE:shared
=group_props   [{name,\"beta\"}]
=result        skipped: no old release here
=case          skip_SUITE:only_beta
=group_props   [{name,\"beta\"}]
=result        skipped: no old release here
=elapsed_time  216980
";
    let verdicts = parse_suite_log_text(log).log.verdicts;

    // The pass in `alpha` survives, where it used to be overwritten.
    assert_eq!(verdicts.get("shared"), Some(&Verdict::Ok));
    // And the skip in `beta` is recorded rather than replacing it.
    assert_eq!(verdicts.get("shared #2"), Some(&Verdict::Skipped));
    // A fixture stays collapsed: one key, the last group's verdict, and no
    // per-group row added to every grouped baseline in the corpus.
    assert_eq!(verdicts.get("init_per_group"), Some(&Verdict::Skipped));
    assert!(!verdicts.contains_key("init_per_group #2"));
    // A case that runs once is untouched, which is what keeps this change
    // off every baseline whose suite has no repeats.
    assert_eq!(verdicts.get("only_alpha"), Some(&Verdict::Ok));
}

/// Both engines FAILED `logger_env_var_SUITE:logger_filters`, and a
/// verdict-only comparison called that agreement. They failed for two
/// unrelated reasons: the reference could not reach its peer node, and
/// DREAM matched a bare `error`.
///
/// Sanitized text from the two `suite.log` files one `corpus regen` of that
/// suite produced, with an example host label. The reference's reason WRAPS
/// where DREAM's does not. Common Test breaks the term at the available column,
/// so the layout is a property of the reason's length. That is the
/// difference the comparison must ignore; `{badrpc,nodedown}` against
/// `error` is the one it must see.
const OTP_LOGGER_FILTERS: &str = "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,
                        {ok,{badrpc,nodedown},
                            <0.232.0>,
                            'logger_test_lib-undefined-1539-92006@test-host'}},
                    [{logger_env_var_SUITE,logger_filters,1,
                         [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                     {test_server,ts_tc,3,
                         [{file,\"test_server.erl\"},{line,1799}]}]}, [{logger_env_var_SUITE,
                                                                      logger_filters,
                                                                      343},
                                                                     {test_server,
                                                                      ts_tc,
                                                                      1799}]
=elapsed       0.098536s
=elapsed_time  216980
";

const DREAM_LOGGER_FILTERS: &str = "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,error},
                    [{logger_env_var_SUITE,logger_filters,1,
                         [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                     {test_server,ts_tc,3,
                         [{file,\"test_server.erl\"},{line,1799}]}]}, [{logger_env_var_SUITE,
                                                                      logger_filters,
                                                                      343},
                                                                     {test_server,
                                                                      ts_tc,
                                                                      1799}]
=elapsed       0.010122s
=elapsed_time  216980
";

/// A term reason is pretty-printed across several lines, and the
/// continuation carries the part that names the missing thing. Stopping at
/// the newline records the shape of the answer and drops the answer, which
/// is exactly the half a reason comparison needs.
#[test]
fn a_reason_printed_across_lines_is_read_whole() {
    let log = parse_suite_log_text(OTP_LOGGER_FILTERS).log;

    let reason = log.reasons.get("logger_filters").expect("a reason");
    assert!(
        reason.contains("{badmatch,{ok,{badrpc,nodedown},<pid>,<node>}}"),
        "the continuation lines carry the answer: {reason}"
    );
    // The identities are per-run and the harness gives the two engines
    // different ones on purpose, so they are recorded as their class.
    assert!(!reason.contains("0.232.0"), "{reason}");
    assert!(!reason.contains("@test-host"), "{reason}");
    // And the failing frame, which is what says WHERE, survives intact.
    assert!(reason.contains("{line,343}"), "{reason}");
}

/// The verdict still comes from the `=result` line alone. A failure reason
/// is a term too, and one carrying the word `skip` would turn a recorded
/// failure into a recorded skip if the joined text decided it.
#[test]
fn a_failure_reason_that_says_skip_is_still_a_failure() {
    let log = "\
=case          m_SUITE:a
=result        failed: {{badmatch,
                        {error,skip_all}},
                    [{m_SUITE,a,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=elapsed_time  1
";
    let log = parse_suite_log_text(log).log;
    assert_eq!(log.verdicts.get("a"), Some(&Verdict::Failed));
    assert!(
        log.reasons.get("a").is_some_and(|r| r.contains("skip_all")),
        "the reason keeps the word the verdict must ignore"
    );
}

/// The blind spot `corpus run` had for as long as it compared verdicts
/// alone, and the reason this table is recorded at all.
///
/// `logger_filters` was failing when the baseline was written and is
/// failing still, so its verdict has not moved and never will while the gap
/// is open. What HAS moved is why: the recorded run could not match on
/// `{badrpc,nodedown}` and this one cannot match on `error`. That is DREAM
/// behaving differently, and a verdict column has no way to say so -- the
/// re-run was reported as matching the baseline.
///
/// Both texts are real, from the two `suite.log` files one `corpus regen`
/// produced, which is also what makes this the honest test: the difference
/// survives normalisation because it is the engine speaking, where the
/// pids, the node name and the wrap around it do not.
#[test]
fn a_case_that_starts_failing_for_a_new_reason_is_a_run_failure() {
    let recorded = recorded_dream(&parse_suite_log_text(OTP_LOGGER_FILTERS).log);
    let observed = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;

    // The verdict has not moved, so nothing above the reason comparison has
    // anything to report.
    assert_eq!(
        recorded.verdicts.get("logger_filters").map(String::as_str),
        Some("failed"),
    );
    assert_eq!(
        observed.verdicts.get("logger_filters"),
        Some(&Verdict::Failed),
    );

    let diff = diff_against_baseline(&recorded, &observed);
    assert!(diff.regressed.is_empty(), "the verdict did not move");
    assert_eq!(diff.reworded.len(), 1, "{:?}", diff.reworded);
    let report = diff.report(&SuiteId::new("otp", "lib/kernel/test/x_SUITE.erl"));
    assert!(
        report.contains("same verdict, different reason"),
        "{report}"
    );
    // Both answers, so the reader does not have to go and find the run.
    assert!(report.contains("badrpc,nodedown"), "{report}");
    assert!(report.contains("{badmatch,error}"), "{report}");
}

/// The same case, failing the same way, under a re-run the harness gave
/// different identities. Nothing here is DREAM changing, and reporting it
/// as a regression would make `corpus run` cry wolf on every symmetric
/// failure in the corpus -- which is most of what the reason table records.
#[test]
fn the_same_failure_re_run_still_matches_its_baseline() {
    let recorded = recorded_dream(&parse_suite_log_text(DREAM_LOGGER_FILTERS).log);
    // A second run of the identical failure, wrapped differently and
    // carrying a different pid, because that is what a second run looks
    // like.
    let rerun = parse_suite_log_text(
        "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,error},[{logger_env_var_SUITE,logger_filters,1,
                         [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                     {test_server,ts_tc,3,[{file,\"test_server.erl\"},{line,1799}]}]},
                    [{logger_env_var_SUITE,logger_filters,343},{test_server,ts_tc,1799}]
=elapsed_time  216980
",
    )
    .log;
    assert!(
        diff_against_baseline(&recorded, &rerun).is_empty(),
        "a re-wrapped identical failure is not a change",
    );
}

/// Five hundred baselines were recorded before any reason was kept, and the
/// ExUnit and package runners will never report one. `run` has to keep
/// verifying all of them: an absent recorded reason means "nobody wrote one
/// down", never "the reason was empty", and failing on it would take the
/// whole Elixir and Phoenix corpus red on the strength of a harness
/// limitation rather than a behaviour change.
#[test]
fn a_baseline_that_recorded_no_reason_still_verifies() {
    let observed = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;
    let recorded = RecordedDream {
        verdicts: [("logger_filters".to_owned(), "failed".to_owned())]
            .into_iter()
            .collect(),
        reasons: BTreeMap::new(),
    };
    assert!(diff_against_baseline(&recorded, &observed).is_empty());

    // And the mirror: a recorded reason against a runner that reports none.
    let recorded = recorded_dream(&observed);
    let silent = verdicts(&[("logger_filters", Verdict::Failed)]);
    assert!(diff_against_baseline(&recorded, &silent).is_empty());
}

/// What the table holds, and what it deliberately does not. Four fifths of
/// the corpus passes on both engines, and `ok` is the whole answer for
/// every one of those cases -- recording a reason per passing case would
/// grow the corpus several times over in text that decides nothing.
#[test]
fn only_a_case_that_did_not_pass_records_a_reason() {
    let log = parse_suite_log_text(
        "\
=case          m_SUITE:passes
=result        ok
=case          m_SUITE:fails
=result        failed: {{badmatch,{error,enoent}},[{m_SUITE,fails,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=case          m_SUITE:skips
=result        {skipped,\"no crypto\"}
=elapsed_time  1
",
    )
    .log;
    let recorded: Vec<&str> = comparable_reasons(&log)
        .keys()
        .map(|case| case.as_str())
        .collect();
    // The skip too: a case skipped for a NEW reason is the same blind spot
    // as a case failed for one.
    assert_eq!(recorded, vec!["fails", "skips"]);
}

/// The table is written and read by the same module, so what it records has
/// to survive the trip. A Common Test reason is a printed term, and printed
/// terms carry quotes and backslashes -- an escape the writer gets wrong
/// breaks the NEXT re-record rather than the one that wrote it, which is
/// what makes it expensive.
#[test]
fn a_recorded_reason_survives_the_round_trip() {
    let log = parse_suite_log_text(
        "\
=case          m_SUITE:a
=result        failed: {{badmatch,{error,\"a \\\\ backslash and a \\\"quote\\\"\"}},
                    [{m_SUITE,a,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=elapsed_time  1
",
    )
    .log;
    let suite = SuiteId::new("otp", "lib/stdlib/test/m_SUITE.erl");
    let rendered = render_baseline(
        &suite,
        &provenance(),
        &verdicts(&[("a", Verdict::Failed)]),
        &log,
        Duration::from_secs(1),
        &[],
        None,
    );
    let parsed = parse_baseline(&rendered, suite.name()).expect("the file it just wrote");
    assert_eq!(parsed.reasons.get("a"), log.reasons.get("a"));
    // WHOLE, not excerpted. This text is compared rather than read, so a
    // cut would quietly decide the comparison: measured over the committed
    // corpus, 107 of 145 divergence excerpts already run past the cut.
    assert!(
        !parsed.reasons["a"].ends_with(" ..."),
        "{}",
        parsed.reasons["a"]
    );
}

/// The blind spot this comparison exists to close: two engines that reached
/// the same not-`ok` verdict for two different reasons were recorded as
/// agreeing, because nothing ever read either reason.
#[test]
fn a_symmetric_failure_for_two_different_reasons_is_a_divergence() {
    let otp = parse_suite_log_text(OTP_LOGGER_FILTERS).log;
    let dream = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;

    // Same verdict on both sides -- which is all the old comparison looked
    // at, and why this row read as agreement.
    assert_eq!(otp.verdicts, dream.verdicts);
    assert_eq!(
        divergent_cases(&otp, &dream),
        vec![&"logger_filters".to_owned()]
    );
}

/// The other half, and the one that decides whether the comparison is
/// usable at all: the same failure, reported by two engines that the
/// harness gave different pids, different node names, different work
/// directories and -- because a longer identity moves every line break
/// after it -- a different wrap. None of that is the engine speaking, and
/// treating any of it as a difference would file every symmetric failure in
/// the corpus as divergent.
#[test]
fn the_same_failure_under_two_runs_is_not_a_divergence() {
    let cbeam = "\
=case          m_SUITE:a
=result        failed: {{badmatch,{error,{shutdown,<0.232.0>}}},
                    [{m_SUITE,a,1,
                         [{file,\"/home/x/dream-slot-1-disk/corpus-run/m-cbeam/m_SUITE.erl\"},
                          {line,7}]}]}
=elapsed_time  1
";
    let dream = "\
=case          m_SUITE:a
=result        failed: {{badmatch,
                        {error,{shutdown,<0.9.0>}}},
                    [{m_SUITE,a,1,
                         [{file,
                              \"/home/x/dream-slot-1-disk/corpus-run/m-dream/m_SUITE.erl\"},
                          {line,7}]}]}
=elapsed_time  1
";
    let cbeam = parse_suite_log_text(cbeam).log;
    let dream = parse_suite_log_text(dream).log;
    assert_eq!(
        cbeam.reasons.get("a"),
        dream.reasons.get("a"),
        "only the harness varied"
    );
    assert!(divergent_cases(&cbeam, &dream).is_empty());
}

/// A runner that cannot report reasons must not turn every symmetric
/// failure it records into a divergence. ExUnit's trace line carries no
/// machine-readable reason, so the Elixir and Phoenix corpora record
/// verdicts alone, and an absent reason is "this runner cannot say" rather
/// than "there was no reason".
#[test]
fn a_runner_that_reports_no_reason_still_agrees() {
    let otp = verdicts(&[("a", Verdict::Failed), ("b", Verdict::Skipped)]);
    let dream = verdicts(&[("a", Verdict::Failed), ("b", Verdict::Skipped)]);
    assert!(divergent_cases(&otp, &dream).is_empty());
}

/// What normalisation must NOT erase. Every quantity the harness varies has
/// distinctive syntax and is named explicitly; a bare integer is the
/// engine's answer -- an errno, an expected value, the line a frame names
/// -- and blanking those would erase the differences this exists to find.
#[test]
fn normalisation_keeps_the_answer_and_drops_only_the_harness() {
    // An arity is not a path, however much it looks like one.
    assert_eq!(
        normalise_reason("failed: {undef,[{lists,foo/1,[]}]}"),
        "failed:{undef,[{lists,foo/1,[]}]}"
    );
    // Two different errnos are two different answers.
    assert_ne!(
        normalise_reason("failed: {error,enoent}"),
        normalise_reason("failed: {error,eacces}")
    );
    // As are two different numbers.
    assert_ne!(
        normalise_reason("failed: {badmatch,17}"),
        normalise_reason("failed: {badmatch,18}")
    );
    // A binary is content, not an identity, even though it opens with `<`.
    assert_eq!(
        normalise_reason("failed: {badmatch,<<1,2,3>>}"),
        "failed:{badmatch,<<1,2,3>>}"
    );
    // The identities, and only the identities.
    assert_eq!(
        normalise_reason("skipped: {busy,<0.1.0>,#Ref<0.1.2.3>,#Port<0.5>,#Fun<m.0.99>}"),
        "skipped:{busy,<pid>,#Ref<>,#Port<>,#Fun<>}"
    );
}

/// A complete record whose two engines reached different TEST CASES is one
/// of them having stopped short without saying so, and the check has to see
/// it. The shape is `ets_SUITE`'s: the oracle ran the suite and DREAM
/// recorded a two-entry prefix.
#[test]
fn a_complete_record_whose_engines_reached_different_cases_is_reported() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/ets_SUITE.erl");
    let otp = verdicts(&[
        ("init_per_suite", Verdict::Ok),
        ("bad_table", Verdict::Ok),
        ("baddelete", Verdict::Ok),
    ]);
    let dream = verdicts(&[("init_per_suite", Verdict::Ok)]);
    let rendered = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[],
        None,
    );

    let report = engine_case_asymmetry(&rendered, &suite)
        .expect("a well-formed baseline parses")
        .expect("the two engines did not reach the same cases");
    assert!(report.contains("bad_table"), "{report}");
}

/// The false positive that would make the check unusable, and the reason it
/// counts test cases rather than every key.
///
/// This is `net_SUITE` reduced: DREAM's `init_per_suite` is SKIPPED, so
/// Common Test auto-skips the suite whole and never enters a group, and so
/// writes no `init_per_group` at all -- while the oracle, which got in,
/// writes one. Both engines reached the same test cases and both runs
/// FINISHED. Counting Common Test's own fixtures would call that
/// truncated.
#[test]
fn a_group_the_oracle_alone_entered_is_not_a_truncated_run() {
    let suite = SuiteId::new("otp", "lib/kernel/test/net_SUITE.erl");
    let otp = verdicts(&[
        ("init_per_suite", Verdict::Ok),
        ("init_per_group", Verdict::Ok),
        ("end_per_group", Verdict::Ok),
        ("api_b_gethostname", Verdict::Ok),
    ]);
    let dream = verdicts(&[
        ("init_per_suite", Verdict::Skipped),
        ("api_b_gethostname", Verdict::Skipped),
    ]);
    let rendered = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[],
        None,
    );

    assert_eq!(
        engine_case_asymmetry(&rendered, &suite).expect("parses"),
        None,
        "a suite skipped at init_per_suite enters no group, and that is not truncation"
    );
}

/// A record that already says it did not finish is not asked again. The
/// `[incomplete]` table is the honest answer, and re-reporting it would
/// make the check fire on every partial record in the corpus.
#[test]
fn a_partial_record_is_not_reported_as_asymmetric() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/ets_SUITE.erl");
    let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
    let dream = verdicts(&[("a", Verdict::Ok)]);
    let rendered = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[Abort::new(Engine::Dream, AbortReason::Truncated, "stopped")],
        None,
    );

    assert_eq!(
        engine_case_asymmetry(&rendered, &suite).expect("parses"),
        None
    );
}

/// A log with nothing in it is unfinished, not finished. The `find` that
/// looks for the last non-blank line returns nothing here, and defaulting
/// that to "finished" would make an empty log the safest-looking one in the
/// corpus.
#[test]
fn an_empty_log_is_not_a_finished_run() {
    assert!(unfinished_tail("").is_some());
    assert!(unfinished_tail("\n\n   \n").is_some());
}

/// Gate A reads the driver's own classification back. A finished run says
/// so and carries its tally; anything else is reported with the term
/// Common Test actually returned, because "what did it say instead" is the
/// first question a partial record has to answer.
#[test]
fn the_driver_reports_whether_common_test_finished() {
    assert_eq!(driver_verdict(b"ct_result|complete|{4,0,{1,0}}\n"), None);

    // Verbatim from a real run whose controller was killed under it:
    // `ct:run_test/1` returned a bare atom and the escript still exited 0.
    let killed = driver_verdict(b"ct_util_server got EXIT\nct_result|incomplete|killed\n")
        .expect("a run Common Test did not finish");
    assert!(killed.contains("killed"), "{killed}");

    // No sentinel at all: the emulator stopped before `ct:run_test/1`
    // returned, which an upstream suite can do to itself with `init:stop/0`.
    let silent = driver_verdict(b"Testing foo_SUITE: Starting test, 3 test cases\n")
        .expect("a driver that never reported");
    assert!(silent.contains("ct_result|"), "{silent}");
}

/// The driver must not be able to hang after it has already reported.
///
/// Gate A and Gate B stop an UNFINISHED run being recorded as complete.
/// This is the other direction: `gen_tcp_misc_SUITE` printed its tally on
/// the ORACLE side and then sat in `halt/1`'s flush -- which defaults to
/// `flush_timeout` `infinity` (`erts/preloaded/src/erlang.erl`) -- until
/// the harness killed it at the run ceiling, turning a completed 89-case
/// run into a partial record for both engines.
///
/// Asserted on the source because that is where the regression would be: a
/// later edit to [`DRIVER`] that reaches for the reflexive `halt(0)` costs
/// a whole suite and nothing else would notice. Both engines accept the
/// bounded form and exit zero on it.
#[test]
fn the_driver_halts_on_a_bounded_flush() {
    assert!(
        DRIVER.contains("erlang:halt(0, [{flush_timeout, 30000}])"),
        "the driver must bound its flush, or a suite that leaves a port \
         open outlives everything it reported"
    );
    let code: String = DRIVER
        .lines()
        .filter(|line| !line.trim_start().starts_with("%%"))
        .collect();
    assert!(
        !code.contains("halt(0)."),
        "an unbounded `halt(0)` flushes forever by default"
    );
}

#[test]
fn stem_drops_the_suite_extension() {
    assert_eq!(
        SuiteId::new("otp", "lib/stdlib/test/lists_SUITE.erl").stem(),
        "lists_SUITE"
    );
    assert_eq!(
        SuiteId::new("elixir", "lib/elixir/test/elixir/atom_test.exs").stem(),
        "atom_test"
    );
}

/// Exercise the real corpus driver and slave launcher, including the cleared
/// environment inherited by the child. The home starts with a deliberately
/// different cookie, so inheriting the operator's cookie cannot pass.
#[cfg(unix)]
#[test]
fn corpus_driver_authenticates_slave_children_on_otp() {
    run_corpus_slave_cookie_control(Engine::CBeam);
}

#[cfg(unix)]
#[test]
fn corpus_driver_authenticates_slave_children_on_dream() {
    run_corpus_slave_cookie_control(Engine::Dream);
}

#[cfg(unix)]
fn run_corpus_slave_cookie_control(engine: Engine) {
    use std::fs;
    use std::process::Command;

    let root = crate::workspace::workspace_root().unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let dream = super::run::dream_binary(&root).unwrap();
    let (epmd, port) = dreamvm_test::toolchain::SpawnedEpmd::start_on_free_port(&otp, 8)
        .expect("start the corpus control's retained private epmd");
    let _epmd = epmd;
    let label = super::run::engine_label(engine);
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join(".erlang.cookie"), "different_inherited_cookie").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        home.join(".erlang.cookie"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let home = super::run::prepare_distribution_home(work.path()).unwrap();
    assert_eq!(
        fs::metadata(home.join(".erlang.cookie"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let logs = work.path().join("logs");
    fs::create_dir(&logs).unwrap();
    fs::write(work.path().join("run.escript"), DRIVER).unwrap();
    fs::write(
        work.path().join("corpus_cookie_SUITE.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("corpus_cookie_SUITE"),
    )
    .unwrap();
    let mut command = match engine {
        Engine::CBeam => Command::new(otp.executable("escript").unwrap()),
        Engine::Dream => {
            let mut command = Command::new(&dream);
            command.arg("escript");
            command
        }
    };
    let name = format!(
        "corpus_cookie_{}_{}",
        super::run::engine_label(engine),
        std::process::id()
    );
    command
        .arg(work.path().join("run.escript"))
        .arg(work.path())
        .arg("corpus_cookie_SUITE")
        .arg(&logs)
        .arg(name)
        .arg(super::run::CORPUS_COOKIE)
        .arg("-")
        .env("HOME", home)
        .env(
            "ERL_FLAGS",
            format!("-setcookie {}", super::run::CORPUS_COOKIE),
        )
        .env("ERL_EPMD_PORT", port.to_string())
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("PROGNAME", "erl")
        .env("RUST_LOG", "off")
        .env_remove("DREAMVM_COOKIE")
        .env_remove("ERL_COOKIE")
        .current_dir(work.path());
    let output = crate::run_command_bounded(&mut command, Duration::from_secs(60));
    // Detached children retain the run directory even if authentication fails.
    crate::reaper::reap_orphans_under(work.path());
    let output = output.unwrap_or_else(|error| panic!("{label} corpus child control: {error}"));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{label}: {stdout}\n{stderr}");
    assert!(
        stdout.contains("ct_result|complete|{1,0,{0,0}}"),
        "{label}: {stdout}\n{stderr}"
    );
}

/// A full regeneration rewrites a stale generated page and deletes one whose
/// corpus has no baselines, but leaves a hand-written page alone even when it
/// quotes a generated header, and refuses to overwrite a hand-written page
/// that sits at a corpus's filename.
#[test]
fn status_publishing_touches_only_generated_pages() {
    let dir = tempfile::tempdir().expect("temp dir");
    let page = |name: &str| dir.path().join(format!("{name}.md"));
    std::fs::write(page("kept"), render_status("kept", &[], 7)).expect("write");
    std::fs::write(page("gone"), render_status("gone", &[], 0)).expect("write");
    let quoting = format!(
        "# Notes\n\nHand-written. The generated pages open with:\n\n{}\n",
        render_status("notes", &[], 0)
    );
    std::fs::write(page("notes"), &quoting).expect("write");

    let pages: BTreeMap<String, String> =
        [("kept".to_owned(), render_status("kept", &[], 0))].into();

    let stale = publish_status_pages(dir.path(), &pages, true, None).expect("check");
    let mut named: Vec<String> = stale.into_iter().map(|(path, _)| path).collect();
    named.sort();
    assert_eq!(
        named,
        [page("gone"), page("kept")].map(|p| p.display().to_string())
    );

    publish_status_pages(dir.path(), &pages, false, None).expect("write");
    assert_eq!(
        std::fs::read_to_string(page("kept")).expect("read"),
        pages["kept"]
    );
    assert!(
        !page("gone").exists(),
        "an orphaned generated page is removed"
    );
    assert_eq!(
        std::fs::read_to_string(page("notes")).expect("read"),
        quoting,
        "a hand-written page is never deleted"
    );

    let claimed: BTreeMap<String, String> =
        [("notes".to_owned(), render_status("notes", &[], 0))].into();
    let err = publish_status_pages(dir.path(), &claimed, false, Some("notes"))
        .expect_err("a hand-written page must not be overwritten");
    assert!(err.contains("is not a generated page"), "{err}");
    assert_eq!(
        std::fs::read_to_string(page("notes")).expect("read"),
        quoting
    );
}

#[test]
fn paginated_status_checks_details_and_prunes_orphans() {
    let dir = tempfile::tempdir().expect("temp dir");
    let suites = [
        SuiteStatus {
            name: "lists_SUITE.erl".to_owned(),
            path: "lib/stdlib/test/lists_SUITE.erl".to_owned(),
            cases: 4,
            agreeing: 2,
            unknown: 1,
            divergences: vec![(
                "map".to_owned(),
                "ADDRESS".to_owned(),
                "Mismatch.".to_owned(),
            )],
            incomplete: None,
        },
        SuiteStatus {
            name: "example_SUITE.erl".to_owned(),
            path: "erts/emulator/test/example_SUITE.erl".to_owned(),
            cases: 2,
            agreeing: 0,
            unknown: 2,
            divergences: Vec::new(),
            incomplete: Some(super::baseline::IncompleteRecord {
                classification: "ADDRESS".to_owned(),
                note: "The run timed out.".to_owned(),
                aborts: vec![("dream".to_owned(), "timeout".to_owned(), 2)],
            }),
        },
    ];
    let pages = render_status_pages("otp", &suites, 3);
    let summary = &pages["otp"];
    assert!(summary.contains("2 of 3 suites have records (1 partial)"));
    assert!(summary.contains("6 cases, 3 compared, 2 agreeing, 1 divergent, 3 unknown"));
    assert!(summary.contains("[`stdlib`](otp/stdlib.md) | 1 | 0 | 4 | 3 | 2 | 1 | 1 | 66.7%"));
    assert!(summary.contains("[`erts`](otp/erts.md) | 1 | 1 | 2 | 0 | 0 | 0 | 2 | n/a"));
    assert!(!summary.contains("Mismatch."));
    let stdlib = &pages["otp/stdlib"];
    assert!(stdlib.contains("(../otp.md)"));
    assert!(stdlib.contains("(../../otp-parity-gaps.md)"));
    assert!(stdlib.contains("`lib/stdlib/test/lists_SUITE.erl`"));
    assert!(stdlib.contains("**`map`** - ADDRESS. Mismatch."));
    assert!(pages["otp/erts"].contains("**timeout**, after 2 case(s)"));

    publish_status_pages(dir.path(), &pages, false, None).expect("write");
    let notes = dir.path().join("otp/notes.md");
    let manual = format!("# Notes\n\nHand-written.\n\n{stdlib}");
    std::fs::write(&notes, &manual).expect("write notes");
    let removed = dir.path().join("otp/erts.md");
    let missing = dir.path().join("otp/stdlib.md");
    std::fs::remove_file(&missing).expect("remove detail");
    let pages = render_status_pages("otp", &suites[..1], 3);

    let stale = publish_status_pages(dir.path(), &pages, true, None).expect("check");
    let named: Vec<_> = stale.into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        named,
        [dir.path().join("otp.md"), missing.clone(), removed.clone()]
            .map(|path| path.display().to_string())
    );
    assert!(removed.is_file());
    assert!(!missing.exists());

    publish_status_pages(dir.path(), &pages, false, None).expect("regenerate");
    assert!(!removed.exists());
    assert_eq!(std::fs::read_to_string(notes).expect("read notes"), manual);
    assert!(
        publish_status_pages(dir.path(), &pages, true, None)
            .expect("check")
            .is_empty()
    );
}

fn case_line(kind: &str, module: &str, name: &str) -> String {
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02X}")).collect::<String>();
    format!("\nDREAM-CASE {kind} {} {} -\n", hex(module), hex(name))
}

/// Two modules' same-titled tests are two cases, and a title with newlines,
/// carriage returns or asterisks arrives whole, because the framing is data
/// rather than display text.
#[test]
fn recorder_events_keep_module_and_exact_name() {
    let text = [
        case_line("ok", "EnumTest", "test all?/2"),
        case_line("failed", "EnumTest.Range", "test all?/2"),
        case_line("ok", "StringIOTest", "test IO.binread :line with \n"),
        case_line("ok", "StringIOTest", "test IO.binread :line with \r\n"),
        case_line("ok", "MigrationTest", "test describe * star"),
        "\nDREAM-SUITE-FINISHED\n".to_owned(),
    ]
    .concat();
    let events = parse_case_events(&text).expect("parses");
    assert!(events.finished);
    assert_eq!(events.verdicts.len(), 5);
    assert_eq!(events.verdicts["EnumTest: test all?/2"], Verdict::Ok);
    assert_eq!(
        events.verdicts["EnumTest.Range: test all?/2"],
        Verdict::Failed
    );
    assert!(
        events
            .verdicts
            .contains_key("StringIOTest: test IO.binread :line with \r\n")
    );
    assert!(
        events
            .verdicts
            .contains_key("MigrationTest: test describe * star")
    );
}

/// Skipped and excluded cases are kept as skipped; an invalidated case never
/// ran, so it is not a pass.
#[test]
fn recorder_states_map_to_verdicts() {
    let text = [
        case_line("skipped", "M", "test a"),
        case_line("excluded", "M", "test b"),
        case_line("invalid", "M", "test c"),
    ]
    .concat();
    let events = parse_case_events(&text).expect("parses");
    assert!(
        !events.finished,
        "no closing line means the run is a prefix"
    );
    assert_eq!(events.verdicts["M: test a"], Verdict::Skipped);
    assert_eq!(events.verdicts["M: test b"], Verdict::Skipped);
    assert_eq!(events.verdicts["M: test c"], Verdict::Failed);
}

#[test]
fn a_repeated_case_is_an_error_not_a_merge() {
    let text = [
        case_line("ok", "M", "test a"),
        case_line("failed", "M", "test a"),
    ]
    .concat();
    assert!(parse_case_events(&text).is_err());
}

/// A raw carriage return in a key is a byte TOML refuses; the key has to
/// survive the trip through the baseline reader.
#[test]
fn a_case_key_with_control_characters_round_trips() {
    let name = "M: test IO.read :line with \r\n and \"q\" \\ \u{1b}";
    let table = format!("{} = \"ok\"\n", toml_key(name));
    let parsed: toml::Table = toml::from_str(&table).expect("key parses");
    assert_eq!(parsed.keys().next().map(String::as_str), Some(name));
}

/// Status counts the union of both engines' cases: a case only the oracle
/// reported still has a divergence row and must still be a case.
#[test]
fn status_counts_cases_only_the_oracle_reported() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
    let dream = verdicts(&[("a", Verdict::Ok)]);
    let text = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[],
        None,
    );
    let status = suite_status(&text, &suite).expect("status");
    assert_eq!(
        (status.cases, status.agreeing, status.divergences.len()),
        (2, 1, 1)
    );
}

/// A differing verdict with no divergence row is invisible to the
/// classification gate unless the verdict tables are read too.
#[test]
fn a_differing_verdict_without_a_row_is_reported() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
    let dream = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Failed)]);
    let text = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[],
        None,
    );
    assert!(unrecorded_divergences(&text).is_empty());
    let (before, _) = text
        .rsplit_once("\n[[suite.divergence]]")
        .expect("has a row");
    assert_eq!(unrecorded_divergences(before), vec!["b".to_owned()]);
}

/// One ExUnit file through the real runner on C BEAM: the recorder is loaded
/// the way the corpus loads it, the run is bounded, and the collector decides
/// whether it finished.
fn record_fixture(source: &str, extra_config: &[&str]) -> (SuiteLog, Option<Abort>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = dir.path().join("fixture_test.exs");
    std::fs::write(&fixture, source).expect("write fixture");
    let elixir = dreamvm_test::toolchain::ElixirInstallation::discover().expect("pinned elixir");
    let mut command = std::process::Command::new(elixir.executable("elixir").expect("elixir"));
    // The corpus loads each app's test helper, which starts ExUnit, first.
    command.args([
        "-e",
        "ExUnit.start()",
        "-e",
        EXUNIT_RECORDER,
        "-e",
        EXUNIT_CONFIGURE,
    ]);
    for config in extra_config {
        command.args(["-e", config]);
    }
    command.arg("-r").arg(&fixture).current_dir(dir.path());
    let events = events_path(dir.path(), "fixture", Engine::CBeam);
    run_recorded_exunit(
        &mut command,
        &events,
        Engine::CBeam,
        Duration::from_secs(120),
    )
    .expect("collects")
}

/// Parameter instances, skipped and invalidated cases keep their own
/// identities, and an ordinary failing run still counts as finished.
#[test]
fn the_collector_keeps_parameter_instances_and_states() {
    let (log, aborted) = record_fixture(
        r#"
defmodule FixtureTest do
  use ExUnit.Case, parameterize: [%{n: 1}, %{n: 2}]
  test "same", %{n: n}, do: assert(n > 0)
  @tag :skip
  test "skipped", do: :ok
  test "fails", do: assert(false)
end
defmodule InvalidTest do
  use ExUnit.Case
  setup_all do
    raise "boom"
  end
  test "never runs", do: :ok
end
"#,
        &[],
    );
    assert!(
        aborted.is_none(),
        "a failing run is not an abort: {:?}",
        aborted.map(|a| a.detail)
    );
    let v = &log.verdicts;
    assert_eq!(v["FixtureTest[%{n: 1}]: test same"], Verdict::Ok);
    assert_eq!(v["FixtureTest[%{n: 2}]: test same"], Verdict::Ok);
    assert_eq!(v["FixtureTest[%{n: 2}]: test skipped"], Verdict::Skipped);
    assert_eq!(v["FixtureTest[%{n: 1}]: test fails"], Verdict::Failed);
    assert_eq!(v["InvalidTest: test never runs"], Verdict::Failed);
    assert_eq!(v.len(), 7);
}

/// A VM that exits before the last test, and ExUnit stopping at its failure
/// limit, leave a prefix that must be recorded as an abort even though the
/// suite-finished event may still arrive.
#[test]
fn the_collector_marks_early_exits_and_failure_limits_as_aborts() {
    let (log, aborted) = record_fixture(
        r#"
defmodule HaltTest do
  use ExUnit.Case
  test "first", do: :ok
  test "halts", do: System.halt(3)
  test "last", do: :ok
end
"#,
        &[],
    );
    assert_eq!(aborted.map(|a| a.reason), Some(AbortReason::Truncated));
    assert!(log.verdicts.len() <= 1, "the prefix, never more");

    let (log, aborted) = record_fixture(
        r#"
defmodule LimitTest do
  use ExUnit.Case
  test "a", do: assert(false)
  test "b", do: assert(false)
end
"#,
        &["ExUnit.configure(max_failures: 1)"],
    );
    assert_eq!(aborted.map(|a| a.reason), Some(AbortReason::Truncated));
    assert_eq!(log.verdicts.len(), 1);
}

/// A baseline copied to a second path declares an identity that already has its
/// canonical file; discovery names it instead of accepting both.
#[test]
fn discovery_rejects_a_baseline_copied_to_a_second_path() {
    let root = tempfile::tempdir().expect("tempdir");
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let both = verdicts(&[("a", Verdict::Ok)]);
    let text = render_baseline(
        &suite,
        &provenance(),
        &both,
        &both,
        Duration::from_secs(300),
        &[],
        None,
    );
    let canonical = suite.baseline_path(root.path());
    std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
    std::fs::write(&canonical, &text).unwrap();
    assert_eq!(super::baselined_suites(root.path()).unwrap(), vec![suite]);

    let copy = canonical.with_file_name("io_copy.toml");
    std::fs::write(&copy, &text).unwrap();
    let error = super::baselined_suites(root.path()).unwrap_err();
    assert!(error.contains("io_copy.toml"), "{error}");
}

/// Two rows for one case would let the later classification hide the earlier.
#[test]
fn a_repeated_divergence_row_is_reported() {
    let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
    let otp = verdicts(&[("a", Verdict::Ok)]);
    let dream = verdicts(&[("a", Verdict::Failed)]);
    let mut text = render_baseline(
        &suite,
        &provenance(),
        &otp,
        &dream,
        Duration::from_secs(300),
        &[],
        None,
    );
    assert!(duplicate_divergences(&text).is_empty());
    text.push_str(
        "\n[[suite.divergence]]\ncase = \"a\"\notp = \"ok\"\ndream = \"failed\"\n\
         classification = \"ADDRESS\"\nnote = \"\"\"\nclassified\n\"\"\"\n",
    );
    assert_eq!(duplicate_divergences(&text), vec!["a".to_owned()]);
}
