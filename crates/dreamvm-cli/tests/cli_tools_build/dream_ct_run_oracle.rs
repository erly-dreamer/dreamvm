//! `ct_run` suites compared against the C BEAM oracle.

#[allow(unused_imports)]
use crate::support;

#[cfg(unix)]
use support::cli::command_output_with_timeout_drained;

#[cfg(unix)]
fn find_file_named(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    find_path_named(root, name, false)
}

#[cfg(unix)]
fn find_dir_ending_with(root: &std::path::Path, suffix: &str) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(suffix))
            {
                return Some(path);
            }
            stack.push(path);
        }
    }
    None
}

#[cfg(unix)]
fn find_path_named(
    root: &std::path::Path,
    name: &str,
    want_dir: bool,
) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let is_dir = path.is_dir();
            if path.file_name().and_then(|n| n.to_str()) == Some(name) && is_dir == want_dir {
                return Some(path);
            }
            if is_dir {
                stack.push(path);
            }
        }
    }
    None
}

/// DT-CT-2: run OTP's Common Test runner against a prebuilt suite through
/// DREAM and assert the captured C BEAM oracle shape: two passing cases, two
/// failing cases, no skips, and ct_run's failed-testcase exit status.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_prebuilt_trivial_suite_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping DT-CT-2 acceptance: mise OTP 29.1.2 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("trivial_SUITE.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("trivial_SUITE"),
    )
    .expect("write prebuilt trivial_SUITE.beam");

    let node = format!(
        "ctdt2{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        // `ct_run` starts OTP's shell, which ends the node at end of input; hold standard
        // input open, as a terminal does, so Common Test runs to its exit status.
        .stdin(std::process::Stdio::piped())
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("trivial_SUITE")
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        "DREAM ct_run DT-CT-2 trivial_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    assert!(
        combined.contains("2 ok, 2 failed of 4 test cases"),
        "ct_run summary must match the captured C BEAM oracle\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    assert!(
        log_dir.path().join("index.html").is_file(),
        "CT logdir must contain index.html under {}",
        log_dir.path().display()
    );
    assert!(
        log_dir.path().join("all_runs.html").is_file(),
        "CT logdir must contain all_runs.html under {}",
        log_dir.path().display()
    );
    assert!(
        find_file_named(log_dir.path(), "totals.info").is_some(),
        "CT logdir must contain a timestamped run totals.info under {}",
        log_dir.path().display()
    );
    assert!(
        find_dir_ending_with(log_dir.path(), "trivial_SUITE.logs").is_some(),
        "CT logdir must contain a per-suite trivial_SUITE.logs tree under {}",
        log_dir.path().display()
    );
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    assert!(
        suite_log_text.contains("fail_one") && suite_log_text.contains("fail_two"),
        "suite.log must record the failing testcase names. suite.log:\n{suite_log_text}"
    );
}

/// DT-CT-2 (deep surface): run OTP's Common Test runner against a prebuilt
/// suite that exercises the *full* per-case surface -- a passing case, a
/// crashing failure, a `ct:fail/1` failure, an explicit `{skip, _}` return,
/// `ct:comment/1`, `ct:get_config`, `ct:pal`/`ct:log`, init/end suite-,
/// group-, and testcase-callbacks (asserted in-band so a wrong Config thread
/// or a wrong callback order fails the case), and a test group via
/// `groups/0` + `{group, _}` in `all/0`.
///
/// The captured C BEAM oracle (OTP 29.1.2, `ct:run_test/1` on the same
/// `deep_SUITE.beam`) is `{5, 2, {1, 0}}` -- 5 ok, 2 failed, 1 user-skip,
/// 0 auto-skip of 8 test cases -> `EXIT_STATUS_TEST_CASE_FAILED` (1). DREAM
/// must match the summary tally, the exit code, and the per-case results in
/// the suite.log.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_deep_suite_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping DT-CT-2 deep acceptance: mise OTP 29.1.2 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("deep_SUITE.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("deep_SUITE"),
    )
    .expect("write prebuilt deep_SUITE.beam");
    // `ct:get_config(deep_key)` requires the config file; tc_config asserts it.
    let cfg_path = suite_dir.path().join("deep_SUITE.cfg");
    std::fs::write(
        &cfg_path,
        dreamvm_test_support::fixtures::deep_suite_cfg_bytes(),
    )
    .expect("write deep_SUITE.cfg");

    let node = format!(
        "ctdeep{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        // `ct_run` starts OTP's shell, which ends the node at end of input; hold standard
        // input open, as a terminal does, so Common Test runs to its exit status.
        .stdin(std::process::Stdio::piped())
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("deep_SUITE")
        .arg("-config")
        .arg(&cfg_path)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        "DREAM ct_run DT-CT-2 deep_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    assert!(
        combined.contains("5 ok, 2 failed, 1 skipped of 8 test cases"),
        "ct_run summary must match the captured C BEAM oracle {{5,2,{{1,0}}}}\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    // Per-case results must match OTP: the crash and ct:fail cases failed, the
    // {skip,_} return skipped, and the group + comment + config cases passed.
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    for needle in [
        "deep_SUITE:tc_crash",
        "deep_SUITE:tc_ctfail",
        "deep_SUITE:tc_skip_return",
        "deep_SUITE:grp_a",
        "deep_SUITE:grp_b",
    ] {
        assert!(
            suite_log_text.contains(needle),
            "suite.log must record {needle}. suite.log:\n{suite_log_text}"
        );
    }
    assert!(
        suite_log_text.contains("skipped: \"deliberately skipped\""),
        "suite.log must record the {{skip,_}} return reason. suite.log:\n{suite_log_text}"
    );
    assert!(
        suite_log_text.contains("test_case_failed"),
        "suite.log must record the ct:fail reason. suite.log:\n{suite_log_text}"
    );
}

/// DT-CT: discovery suite -- the broadest single-suite CT acceptance test.
/// Covers: all/0 + suite/0 + groups/0; init/end_per_{suite,group,testcase};
/// a require'd config (ct:get_config); ct:pal + ct:log output routing;
/// ct:comment; ct:fail (counted Failed); erlang:error crash (counted Failed);
/// explicit {skip,_} return (counted UserSkip); a two-case group via groups/0;
/// per-testcase timetrap override + the over-budget case (B-CT-TSSPIN guard).
///
/// The captured C BEAM oracle (OTP 29.1.2, `ct:run_test/1` on the same
/// `discovery_SUITE.beam`) is `{5, 3, {1, 0}}` -- 5 ok, 3 failed, 1 user-skip,
/// 0 auto-skip of 9 test cases -> `EXIT_STATUS_TEST_CASE_FAILED` (1). DREAM
/// must match the summary tally, the exit code, and the per-case names in the
/// suite.log.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_discovery_suite_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping DT-CT discovery acceptance: mise OTP 29.1.2 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("discovery_SUITE.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("discovery_SUITE"),
    )
    .expect("write prebuilt discovery_SUITE.beam");
    // The require in suite/0 makes ct:get_config(discovery_key) return
    // discovery_val; tc_config_require asserts this.
    let cfg_path = suite_dir.path().join("discovery_SUITE.cfg");
    std::fs::write(
        &cfg_path,
        dreamvm_test_support::fixtures::discovery_suite_cfg_bytes(),
    )
    .expect("write discovery_SUITE.cfg");

    let node = format!(
        "ctdisc{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        // `ct_run` starts OTP's shell, which ends the node at end of input; hold standard
        // input open, as a terminal does, so Common Test runs to its exit status.
        .stdin(std::process::Stdio::piped())
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("discovery_SUITE")
        .arg("-config")
        .arg(&cfg_path)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    // Allow 300 s: the timetrap case adds ~2 s; leave headroom for slow CI.
    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(300),
        "DREAM ct_run DT-CT discovery_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    // --- oracle: exit 1 (test_case_failed) ---
    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    // oracle {5,3,{1,0}}: 5 ok, 3 failed, 1 user-skip of 9 test cases.
    assert!(
        combined.contains("5 ok, 3 failed, 1 skipped of 9 test cases"),
        "ct_run summary must match the captured C BEAM oracle {{5,3,{{1,0}}}}\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    // --- per-case names must appear in the suite.log ---
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    for needle in [
        "discovery_SUITE:tc_pass",
        "discovery_SUITE:tc_comment",
        "discovery_SUITE:tc_ctfail",
        "discovery_SUITE:tc_crash",
        "discovery_SUITE:tc_skip_return",
        "discovery_SUITE:tc_config_require",
        "discovery_SUITE:grp_simple",
        "discovery_SUITE:grp_nested",
        "discovery_SUITE:tc_timetrap_exceeds",
    ] {
        assert!(
            suite_log_text.contains(needle),
            "suite.log must record {needle}. suite.log:\n{suite_log_text}"
        );
    }
    assert!(
        suite_log_text.contains("skipped: \"deliberately skipped\""),
        "suite.log must record the {{skip,_}} return reason. suite.log:\n{suite_log_text}"
    );
    assert!(
        suite_log_text.contains("test_case_failed"),
        "suite.log must record the ct:fail reason. suite.log:\n{suite_log_text}"
    );
}

/// Shared driver for the ct/eunit framework-feature suites: write the prebuilt
/// suite `.beam` (plus any extra fixtures) into a tempdir, run `dreamvm ct_run`,
/// and return the combined stdout+stderr plus the exit code. Keeps the three
/// framework-feature suite tests below to their distinctive assertions.
#[cfg(unix)]
fn run_ct_suite(
    otp_root: &std::path::Path,
    suite: &str,
    extra_fixtures: &[(&str, &[u8])],
    node_prefix: &str,
) -> (Option<i32>, String) {
    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join(format!("{suite}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(suite),
    )
    .unwrap_or_else(|e| panic!("write {suite}.beam: {e}"));
    for (name, bytes) in extra_fixtures {
        std::fs::write(suite_dir.path().join(format!("{name}.beam")), bytes)
            .unwrap_or_else(|e| panic!("write {name}.beam: {e}"));
    }

    let node = format!(
        "{node_prefix}{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        // `ct_run` starts OTP's shell, which ends the node at end of input; hold standard
        // input open, as a terminal does, so Common Test runs to its exit status.
        .stdin(std::process::Stdio::piped())
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg(suite)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        node_prefix,
    );
    let combined = format!("{}{}", out.stdout, out.stderr);
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    (out.status.code(), combined)
}

/// ct/eunit framework sweep -- CT hooks (`ct_hooks`): `hooks_SUITE` declares a
/// `{ct_hooks, [ct_hooks_cth]}` in `suite/0`. The CTH records its callback
/// sequence (init -> pre/post_init_per_suite -> per-testcase pre/post around a
/// flat case and a grouped case -> on_tc_fail for the crashing case ->
/// pre/post_end_per_suite -> terminate). The OTP 29.1.2 oracle is the 23-step
/// callback order printed to stdout (`CTH <callback> <arg>`) and the result
/// `{2, 1, {0, 0}}` -- 2 ok, 1 failed of 3 cases -> exit 1.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_hooks_suite_callback_sequence_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping ct hooks acceptance: mise OTP 29.1.2 not installed");
        return;
    };
    let cth = dreamvm_test_support::fixtures::fixture_bytes("ct_hooks_cth");
    let (code, combined) = run_ct_suite(
        &otp_root,
        "hooks_SUITE",
        &[("ct_hooks_cth", cth)],
        "cthooks",
    );

    assert_eq!(
        code,
        Some(1),
        "ct_run hooks suite must exit 1 (one failed case)\n{combined}"
    );
    assert!(
        combined.contains("2 ok, 1 failed of 3 test cases"),
        "ct_run hooks summary must match the C BEAM oracle {{2,1,{{0,0}}}}\n{combined}"
    );

    // The CTH callback sequence must match OTP exactly, in order. We assert the
    // ordered subsequence rather than the raw text so interleaved CT log lines
    // do not make the test brittle.
    let expected_sequence = [
        "CTH init ct_hooks_cth",
        "CTH pre_init_per_suite hooks_SUITE",
        "CTH post_init_per_suite hooks_SUITE",
        "CTH pre_init_per_testcase tc_one",
        "CTH post_init_per_testcase tc_one",
        "CTH pre_end_per_testcase tc_one",
        "CTH post_end_per_testcase tc_one",
        "CTH pre_init_per_group g1",
        "CTH post_init_per_group g1",
        "CTH pre_init_per_testcase tc_two",
        "CTH post_init_per_testcase tc_two",
        "CTH pre_end_per_testcase tc_two",
        "CTH post_end_per_testcase tc_two",
        "CTH pre_end_per_group g1",
        "CTH post_end_per_group g1",
        "CTH pre_init_per_testcase tc_fail",
        "CTH post_init_per_testcase tc_fail",
        "CTH pre_end_per_testcase tc_fail",
        "CTH post_end_per_testcase tc_fail",
        "CTH on_tc_fail tc_fail",
        "CTH pre_end_per_suite hooks_SUITE",
        "CTH post_end_per_suite hooks_SUITE",
        "CTH terminate",
    ];
    let mut search_from = 0usize;
    for step in expected_sequence {
        match combined[search_from..].find(step) {
            Some(rel) => search_from += rel + step.len(),
            None => panic!(
                "CT hook callback sequence diverges from OTP: expected {step:?} \
                 after position {search_from}.\nFull output:\n{combined}"
            ),
        }
    }
}

/// ct/eunit framework sweep -- nested groups, a `[parallel]` inner group, and
/// `{save_config, _}`/`saved_config` Config threading. `groups_SUITE` nests an
/// `inner` `[parallel]` group inside `outer`, and a `sv` case saves a token
/// that a following `consume` case reads back from `saved_config`. The OTP
/// 29.1.2 oracle is `{7, 0, {0, 0}}` -- all 7 cases pass -> exit 0.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_groups_suite_nested_parallel_save_config_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping ct groups acceptance: mise OTP 29.1.2 not installed");
        return;
    };
    let (code, combined) = run_ct_suite(&otp_root, "groups_SUITE", &[], "ctgroups");

    assert_eq!(
        code,
        Some(0),
        "ct_run groups suite must exit 0 (all cases pass)\n{combined}"
    );
    assert!(
        combined.contains("7 ok, 0 failed of 7 test cases"),
        "ct_run groups summary must match the C BEAM oracle {{7,0,{{0,0}}}}\n{combined}"
    );
}

/// ct/eunit framework sweep -- the aggregate CLI view of the
/// `{Ok, Failed, {UserSkip, AutoSkip}}` result tuple, and its effect on the
/// `ct_run` exit code. `skip_split_SUITE` runs a passing case, a group whose
/// `init_per_group` crashes (every case in it auto-skips), and a group whose
/// `init_per_group` returns `{skip, _}` (every case user-skips). The OTP
/// 29.1.2 oracle is `{1, 0, {1, 1}}` -- 1 ok, 1 user-skip, 1 auto-skip; the
/// summary line collapses both skip kinds into "2 skipped".
///
/// Exit code: OTP's own `ct_run:analyze_test_result/2`
/// (`lib/common_test/src/ct_run.erl:177-193`) maps `{_,0,{_,AutoSkip}}` with
/// `AutoSkip > 0` and no `-exit_status ignore_config` flag to
/// `?EXIT_STATUS_TEST_CASE_FAILED` (1) -- an auto-skip is treated as a failure
/// for the exit contract unless explicitly told to ignore it. DREAM forwards to
/// OTP's `ct_run.beam`, so it must reproduce that exit-code derivation: a
/// nonzero auto-skip with no override yields exit 1 even though zero cases
/// "failed". (The race-prone manual `ct_run` binary halts before the async run
/// completes, so it is NOT a valid oracle here; `analyze_test_result/2` is.)
///
/// The CLI summary does not surface the `{UserSkip, AutoSkip}` split itself, so
/// this test pins only the aggregate: the exit code and the combined skip
/// count. A run with two auto-skips and no user-skip would satisfy both. The
/// per-class split is observed on the event surface by
/// `dream_ct_event_handler_stream_matches_otp`, which asserts both skip events
/// and compares the full event transcript with OTP.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_skip_split_suite_aggregate_matches_c_beam_oracle() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping ct skip-split acceptance: mise OTP 29.1.2 not installed");
        return;
    };
    let (code, combined) = run_ct_suite(&otp_root, "skip_split_SUITE", &[], "ctskip");

    // AutoSkipped > 0 with no `-exit_status ignore_config` -> exit 1 per OTP's
    // analyze_test_result/2.
    assert_eq!(
        code,
        Some(1),
        "ct_run skip-split suite must exit 1 (nonzero auto-skip, no exit_status \
         override) per OTP analyze_test_result/2\n{combined}"
    );
    assert!(
        combined.contains("1 ok, 0 failed, 2 skipped of 3 test cases"),
        "ct_run skip-split summary must match the aggregate of the C BEAM oracle \
         {{1,0,{{1,1}}}} (user-skip and auto-skip collapse to \"2 skipped\")\n{combined}"
    );
}
