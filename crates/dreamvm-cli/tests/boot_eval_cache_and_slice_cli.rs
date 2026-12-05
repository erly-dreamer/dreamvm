//! End-to-end CLI tests for DREAM's private boot and expression caches:
//! 1. Private per-user boot cache under `XDG_CACHE_HOME` (cold creation, rerun isolation, corrupt recovery, opt-out, parity; the `0o700` permission check runs on Unix only).
//! 2. Content-addressed `-eval` / `-e` expression cache (publication on the second sight, corruption recovery, opt-out, `defmodule`/syntax/warning parity).
//! 3. CLI `--slice-reductions` flag validation and runtime behavior.

#![forbid(unsafe_code)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use dreamvm_host_runtime::core_vm::PrevalidatedBootImage;
use dreamvm_test::toolchain::output_bounded;

const DREAMVM_BIN: &str = env!("CARGO_BIN_EXE_dreamvm");

fn run_with_stdin(args: &[&str], cache_home: &Path, input: &[u8]) -> std::process::Output {
    let mut child = Command::new(DREAMVM_BIN)
        .args(args)
        .env("XDG_CACHE_HOME", cache_home)
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child");
    {
        let mut stdin = child.stdin.take().expect("stdin pipe");
        stdin.write_all(input).expect("write stdin");
    }
    child.wait_with_output().expect("wait child")
}

/// Collect files under `dir` with the given extension, recursively. An absent
/// subtree scans as empty; any other enumeration or stat failure panics, so an
/// incomplete scan can never satisfy an assertion.
fn find_files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => panic!("scan {}: {e}", dir.display()),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        let is_dir = entry
            .metadata()
            .unwrap_or_else(|e| panic!("stat {}: {e}", p.display()))
            .is_dir();
        if is_dir {
            out.extend(find_files_with_ext(&p, ext));
        } else if p.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(p);
        }
    }
    out
}

#[test]
fn boot_cache_persists_privately_recovers_from_corruption_and_preserves_cli_parity() {
    let cache_home = tempfile::tempdir().expect("temp cache");
    let cwd_a = tempfile::tempdir().expect("temp cwd a");
    let cwd_b = tempfile::tempdir().expect("temp cwd b");

    // 1. Cold miss creates private boot-cache and eval-cache entries.
    let out1 = Command::new(DREAMVM_BIN)
        .args([
            "elixir",
            "-e",
            r#"IO.inspect({System.argv(), System.get_env("S2C1_VAR"), File.cwd!(), :init.get_argument(:progname)})"#,
            "first",
        ])
        .current_dir(cwd_a.path())
        .env("XDG_CACHE_HOME", cache_home.path())
        .env("S2C1_VAR", "val_one")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .output()
        .expect("run cold miss");
    assert!(
        out1.status.success(),
        "cold miss failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(stdout1.contains("\"first\""));
    assert!(stdout1.contains("\"val_one\""));
    assert!(stdout1.contains(&cwd_a.path().to_string_lossy().into_owned()));
    // DREAM reports its own argv[0] basename as the progname (as OTP reports
    // a bare `erl`), rendered by Elixir as a `~c` charlist.
    assert!(
        stdout1.contains(r#"[[~c"dreamvm"]]"#),
        "progname: {stdout1}"
    );

    let snaps = find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap");
    assert_eq!(snaps.len(), 1, "expected 1 boot snapshot: {snaps:?}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let leaf = snaps[0].parent().expect("u<uid> parent");
        assert_eq!(
            fs::metadata(leaf).expect("meta").permissions().mode() & 0o777,
            0o700
        );
    }

    // 2. A second run with the boot cache present (its count is re-checked
    // below) in a DIFFERENT cwd, env, and argv never leaks stale values.
    let out2 = Command::new(DREAMVM_BIN)
        .args([
            "elixir",
            "-e",
            r#"IO.inspect({System.argv(), System.get_env("S2C1_VAR"), File.cwd!(), :init.get_argument(:progname)})"#,
            "second_arg",
        ])
        .current_dir(cwd_b.path())
        .env("XDG_CACHE_HOME", cache_home.path())
        .env("S2C1_VAR", "val_two")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .output()
        .expect("run warm hit");
    assert!(
        out2.status.success(),
        "warm hit failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("\"second_arg\""));
    assert!(stdout2.contains("\"val_two\""));
    assert!(stdout2.contains(&cwd_b.path().to_string_lossy().into_owned()));
    assert!(
        stdout2.contains(r#"[[~c"dreamvm"]]"#),
        "progname: {stdout2}"
    );
    assert!(!stdout2.contains("val_one"));
    // The second run still finds exactly one snapshot, so no second image
    // was minted. That count cannot tell a cache hit from a bypass, so
    // reuse itself is not observed here; the session values above are the
    // leak checks.
    assert_eq!(
        find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap").len(),
        1,
        "the warm run must not create a second boot snapshot"
    );

    // 3. Corrupting the cached .snap automatically discards and rebuilds it.
    //    The rebuilt file is validated by decoding it as a boot image rather
    //    than by a size threshold, and no further subprocess runs here: a
    //    fresh boot would print the same output, so restore-from-rebuild is
    //    not observed by this fixture.
    fs::write(&snaps[0], b"corrupt_snap_bytes").expect("corrupt snap");
    let out3 = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "System.halt(42)"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run after corruption");
    assert_eq!(out3.status.code(), Some(42));
    let rebuilt = fs::read(&snaps[0]).expect("rebuilt snap");
    PrevalidatedBootImage::from_bytes(&rebuilt)
        .expect("corrupt snapshot was not replaced by a decodable boot image");

    // 4. `erl -noshell -eval` preserves plain args, env, and exit code
    //    (boot-cache reuse across tools is not observed here).
    let erl_out = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "-eval",
            r#"io:format("~p|~s~n", [init:get_plain_arguments(), os:getenv("ERL_S2C1")]), halt(7)."#,
            "-extra",
            "alpha",
            "beta",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env("ERL_S2C1", "erl_live")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run erl");
    assert_eq!(erl_out.status.code(), Some(7));
    assert_eq!(
        String::from_utf8_lossy(&erl_out.stdout).trim(),
        r#"["alpha","beta"]|erl_live"#
    );

    // 5. `DREAMVM_NO_BOOT_CACHE=1` succeeds in an empty cache dir without writing `.snap`.
    let opt_out_cache = tempfile::tempdir().expect("opt-out cache");
    let no_cache_out = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", r#"IO.puts("no_boot_cache_ok")"#])
        .env("XDG_CACHE_HOME", opt_out_cache.path())
        .env("DREAMVM_NO_BOOT_CACHE", "1")
        .output()
        .expect("run DREAMVM_NO_BOOT_CACHE=1");
    assert!(no_cache_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&no_cache_out.stdout).trim(),
        "no_boot_cache_ok"
    );
    assert!(
        find_files_with_ext(&opt_out_cache.path().join("dreamvm/boot-cache"), "snap").is_empty()
    );
}

#[test]
fn eval_cache_handles_opt_out_defmodule_warnings_and_syntax_errors() {
    let cache_home = tempfile::tempdir().expect("temp cache");

    // 1. `DREAMVM_NO_EVAL_CACHE=1` populates no `.beam` files.
    let out_no_eval = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", r#"IO.puts("uncached")"#])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env("DREAMVM_NO_EVAL_CACHE", "1")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run DREAMVM_NO_EVAL_CACHE=1");
    assert!(out_no_eval.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_no_eval.stdout).trim(),
        "uncached"
    );
    assert!(find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam").is_empty());

    // 2. The first sight publishes no entry, the second sight publishes the
    // compiled `.beam`, and a third sight leaves it in place. Each transition
    // is observed separately, so the final artifact cannot be mistaken for an
    // earlier phase's output. (The observations are publication artifacts; a
    // third sight that recompiles deterministically is indistinguishable here.)
    let eval_cache_dir = cache_home.path().join("dreamvm/eval-cache");
    let cached_run = || {
        let out_cached = Command::new(DREAMVM_BIN)
            .args(["elixir", "-e", r#"IO.puts("cached_eval_ok")"#])
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("DREAMVM_NO_EVAL_CACHE")
            .env_remove("DREAMVM_NO_BOOT_CACHE")
            .output()
            .expect("run cached eval");
        assert!(out_cached.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out_cached.stdout).trim(),
            "cached_eval_ok"
        );
    };

    // 1st sight: only the seen marker exists, no `.beam`.
    cached_run();
    assert!(
        find_files_with_ext(&eval_cache_dir, "beam").is_empty(),
        "the first sight must not publish a cache entry"
    );

    // 2nd sight: publishes the compiled `.beam`.
    cached_run();
    let beams = find_files_with_ext(&eval_cache_dir, "beam");
    assert_eq!(beams.len(), 1, "the second sight publishes the entry");
    let compiled = fs::read(&beams[0]).expect("read compiled entry");

    // 3rd sight: the published entry survives the next run unchanged.
    cached_run();
    let beams = find_files_with_ext(&eval_cache_dir, "beam");
    assert_eq!(beams.len(), 1, "the third sight must not add entries");
    assert_eq!(
        fs::read(&beams[0]).expect("read third-sight entry"),
        compiled,
        "the published module must stay in place"
    );

    // A framed entry the VM refuses to load is compiled again and republished
    // in place, and the run still prints the expression's output.
    let beams = find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam");
    assert!(!beams.is_empty(), "the compiled entry from above");
    let mut refused = b"FOR1".to_vec();
    refused.resize(64, 0xff);
    fs::write(&beams[0], &refused).expect("replace cached module");
    let out_refused = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", r#"IO.puts("cached_eval_ok")"#])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run refused cached eval");
    assert!(out_refused.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_refused.stdout).trim(),
        "cached_eval_ok"
    );
    let replaced = fs::read(&beams[0]).expect("a refused entry is republished");
    assert!(replaced.starts_with(b"FOR1") && replaced != refused);

    // 3. `defmodule`, warnings, and syntax errors preserve exact Elixir behavior without caching broken code.
    let out_defmod = Command::new(DREAMVM_BIN)
        .args([
            "elixir",
            "-e",
            "defmodule S2C1Mod do def v, do: 99 end; IO.puts(S2C1Mod.v())",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .output()
        .expect("run defmodule");
    assert!(out_defmod.status.success());
    assert_eq!(String::from_utf8_lossy(&out_defmod.stdout).trim(), "99");

    let out_warn = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "fn -> unused = 1; :ok end.()"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .output()
        .expect("run warning");
    assert!(out_warn.status.success());
    assert!(String::from_utf8_lossy(&out_warn.stderr).contains("unused"));

    let out_syn = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "1 +"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_EVAL_CACHE")
        .output()
        .expect("run syntax error");
    assert_eq!(out_syn.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_syn.stderr).contains("TokenMissingError"));
}

#[test]
fn cli_slice_reductions_flag_validation_and_execution() {
    let cache_home = tempfile::tempdir().expect("temp cache");

    let ok_num = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "--slice-reductions",
            "250",
            "-noshell",
            "-eval",
            "io:format(\"ok_250~n\"), halt(0).",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .output()
        .expect("run slice_reductions 250");
    assert!(ok_num.status.success());
    assert_eq!(String::from_utf8_lossy(&ok_num.stdout).trim(), "ok_250");

    let ok_coop = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "--slice-reductions",
            "cooperative",
            "-noshell",
            "-eval",
            "io:format(\"ok_coop~n\"), halt(0).",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .output()
        .expect("run slice_reductions cooperative");
    assert!(ok_coop.status.success());
    assert_eq!(String::from_utf8_lossy(&ok_coop.stdout).trim(), "ok_coop");

    let bad_zero = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "--slice-reductions",
            "0",
            "-noshell",
            "-eval",
            "halt(0).",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .output()
        .expect("run slice_reductions 0");
    assert!(!bad_zero.status.success());
    assert!(String::from_utf8_lossy(&bad_zero.stderr).contains("slice_reductions"));
}

#[test]
fn noshell_stdin_works_across_cold_and_cached_runs() {
    let cache_home = tempfile::tempdir().expect("temp cache");
    let payload = b"hello from stdin\n";

    // Elixir: Run 1 (cold: the caches start empty; the run publishes the boot
    // snapshot and keeps the first eval sight unpublished) + Run 2 (a rerun
    // over that published state, which adds nothing new).
    let out = run_with_stdin(
        &["elixir", "-e", "IO.write(IO.read(:stdio, :all))"],
        cache_home.path(),
        payload,
    );
    assert!(
        out.status.success(),
        "elixir stdin cold run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello from stdin\n",
        "elixir stdin mismatch on the cold run"
    );
    let snaps = find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap");
    assert_eq!(
        snaps.len(),
        1,
        "the cold run must create the boot snapshot: {snaps:?}"
    );
    assert!(
        find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam").is_empty(),
        "a first sight must not publish an eval cache entry"
    );

    let warm = run_with_stdin(
        &["elixir", "-e", "IO.write(IO.read(:stdio, :all))"],
        cache_home.path(),
        payload,
    );
    assert!(
        warm.status.success(),
        "elixir stdin warm run failed: {}",
        String::from_utf8_lossy(&warm.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&warm.stdout),
        "hello from stdin\n",
        "elixir stdin mismatch on the warm run"
    );
    let beams = find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam");
    assert_eq!(
        beams.len(),
        1,
        "the second sight must have published its cached module: {beams:?}"
    );

    // Erl: Run 1 publishes the boot snapshot for the Erl payload; Run 2
    // reruns over it. The runs observe stdin plumbing and publication only,
    // not the hit mechanism.
    let snapshots_after_elixir =
        find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap").len();
    for run in 1..=2 {
        let out = run_with_stdin(
            &[
                "erl",
                "-noshell",
                "-eval",
                r#"L = io:get_line(""), io:put_chars(L), halt(0)."#,
            ],
            cache_home.path(),
            payload,
        );
        assert!(
            out.status.success(),
            "erl stdin run {run} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "hello from stdin\n",
            "erl stdin mismatch on run {run}"
        );
        // Run 1 adds the Erl snapshot beside the Elixir one; Run 2 adds none.
        let snaps = find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap");
        assert!(
            snaps.len() == snapshots_after_elixir + 1,
            "erl stdin run {run} must leave the Elixir snapshot plus exactly one Erl snapshot in place: {snaps:?}"
        );
    }
}

#[test]
fn boot_cache_preserves_pre_extra_plain_args_terminal_s_dot_erlang_home_and_eval_stacktrace() {
    let cache_home = tempfile::tempdir().expect("temp cache");

    // Warm OTP boot cache first
    let warm = Command::new(DREAMVM_BIN)
        .args(["erl", "-noshell", "-eval", "halt(0)."])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("warm erl cache");
    assert!(warm.status.success());

    // 1. Bare tokens before `-extra` (after `--`) appear in `init:get_plain_arguments/0`.
    let plain_out = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "--",
            "alpha",
            "beta",
            "-eval",
            r#"io:format("~p~n", [init:get_plain_arguments()]), halt(0)."#,
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run pre-extra plain args");
    assert!(plain_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&plain_out.stdout).trim(),
        r#"["alpha","beta"]"#
    );

    // 2. Terminal `-S Mod Fun` passes a single charlist list argument (arity 1)
    // and consumes trailing `-extra` literally into the `-S` arg list.
    let term_s = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "--",
            "plain1",
            "-S",
            "init",
            "get_status",
            "-extra",
            "foo",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run terminal -S");
    assert!(!term_s.status.success());
    let term_s_err = String::from_utf8_lossy(&term_s.stderr);
    assert!(
        term_s_err.contains("init:get_status/1") && term_s_err.contains(r#"[["-extra","foo"]]"#),
        "expected arity-1 -S call with literal [\"-extra\",\"foo\"] in stderr: {term_s_err}"
    );

    // 2b. Lone `-` before `-extra` is empty-atom flag `''`, leaving pre-`-` tokens in plain args.
    let lone_dash = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "--",
            "alpha",
            "-",
            "beta",
            "-eval",
            r#"io:format("~p|~p~n", [init:get_plain_arguments(), init:get_argument('')]), halt(0)."#,
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run lone dash");
    assert!(
        lone_dash.status.success(),
        "lone dash failed: {}",
        String::from_utf8_lossy(&lone_dash.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&lone_dash.stdout).trim(),
        r#"["alpha"]|{ok,[["beta"]]}"#
    );

    // 3. `-home <DIR>` with a `.erlang` startup file evaluates that file. The
    // boot-cache bypass this exercises is selection-side and is not
    // independently observed here.
    let custom_home = tempfile::tempdir().expect("custom home");
    fs::write(
        custom_home.path().join(".erlang"),
        "io:put_chars(\"from_custom_home_dot_erlang\\n\").\n",
    )
    .expect("write .erlang");
    let home_out = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "-home",
            custom_home.path().to_str().unwrap(),
            "-eval",
            "halt(0).",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run -home .erlang");
    assert!(home_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&home_out.stdout).trim(),
        "from_custom_home_dot_erlang"
    );

    // 4. Eval-cache uncaught exceptions keep the synthetic eval module out of
    // the stacktrace on every run (seen, compile, and hit). The per-phase
    // cache route itself is not observed here.
    for run in 1..=3 {
        let boom = Command::new(DREAMVM_BIN)
            .args(["elixir", "-e", r#"raise "boom""#])
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("DREAMVM_NO_BOOT_CACHE")
            .env_remove("DREAMVM_NO_EVAL_CACHE")
            .output()
            .expect("run raise boom");
        assert_eq!(boom.status.code(), Some(1));
        let err = String::from_utf8_lossy(&boom.stderr);
        assert!(err.contains("RuntimeError"), "run {run}: {err}");
        assert!(
            !err.contains("DreamVM.EvalCache"),
            "synthetic eval module leaked into stacktrace on run {run}: {err}"
        );
    }
}

#[test]
fn warm_boot_cache_bypasses_embedded_snapshot_when_toolchain_otp_root_configured() {
    let cache_home = tempfile::tempdir().expect("temp cache");
    let warm_cwd = tempfile::tempdir().expect("warm cwd");

    // 1. Populate the embedded OTP boot snapshot in `cache_home`:
    let warm = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .current_dir(warm_cwd.path())
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("warm embedded boot cache");
    assert!(
        warm.status.success(),
        "warm failed: {}",
        String::from_utf8_lossy(&warm.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&warm.stdout).trim(),
        "/__dream_embedded_otp__"
    );
    let snaps = find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap");
    assert_eq!(snaps.len(), 1, "expected warm boot snapshot: {snaps:?}");

    // 2. Configure `[toolchain] otp_root` in `dreamvm.toml` pointing to an on-disk OTP tree;
    // even with a warm boot cache, `erl` must boot from the configured `[toolchain] otp_root`
    // rather than returning the cached `/__dream_embedded_otp__` snapshot!
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let proj = tempfile::tempdir().expect("proj");
    let custom_otp = proj.path().join("custom_otp");
    fs::create_dir_all(&custom_otp).unwrap();
    for entry in fs::read_dir(otp.root()).unwrap().flatten() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(entry.path(), custom_otp.join(entry.file_name())).unwrap();
    }
    fs::write(
        proj.path().join("dreamvm.toml"),
        "[project]\nname = \"warm_cache_toolchain\"\n\n[toolchain]\notp_root = \"custom_otp\"\n",
    )
    .unwrap();

    let out = Command::new(DREAMVM_BIN)
        .args([
            "erl",
            "-noshell",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .current_dir(proj.path())
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_NO_BOOT_CACHE")
        .output()
        .expect("run with warm boot cache and [toolchain] otp_root");
    assert!(
        out.status.success(),
        "toolchain run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed_root = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    assert_eq!(
        fs::canonicalize(&printed_root).unwrap(),
        fs::canonicalize(&custom_otp).unwrap(),
        "warm boot cache must not shadow [toolchain] otp_root (got {})",
        printed_root.display()
    );
}

#[test]
fn boot_cache_never_hides_a_local_boot_script_or_a_later_boot_flag() {
    let cache_home = tempfile::tempdir().expect("temp cache");
    let cwd = tempfile::tempdir().expect("temp cwd");
    let erl = |dir: &Path, extra: &[&str]| {
        Command::new(DREAMVM_BIN)
            .arg("erl")
            .args(extra)
            .args(["-eval", "halt(3)."])
            .current_dir(dir)
            .env("XDG_CACHE_HOME", cache_home.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .env_remove("DREAMVM_NO_BOOT_CACHE")
            .stdin(Stdio::null())
            .output()
            .expect("run erl")
    };

    // Warm the cache with the stock script.
    let warm = erl(cwd.path(), &["-noshell", "-boot", "no_dot_erlang"]);
    assert_eq!(warm.status.code(), Some(3), "{warm:?}");

    // Init reads a local `no_dot_erlang.boot` before the root fallback, so a
    // malformed one must fail the boot instead of being skipped by the cache.
    fs::write(cwd.path().join("no_dot_erlang.boot"), b"not a boot script").expect("shadow");
    let shadowed = erl(cwd.path(), &["-noshell", "-boot", "no_dot_erlang"]);
    assert_ne!(shadowed.status.code(), Some(3), "{shadowed:?}");
    fs::remove_file(cwd.path().join("no_dot_erlang.boot")).expect("unshadow");

    // Init boots from the first `-boot`; a later missing script is ignored.
    let repeated = erl(
        cwd.path(),
        &[
            "-noshell",
            "-boot",
            "start_clean",
            "-boot",
            "missing_script",
        ],
    );
    assert_eq!(repeated.status.code(), Some(3), "{repeated:?}");
}

/// A warm boot restores processes that already hold unique integers: `code_server`
/// keys each cached code path with one. Mix appends every archive under
/// `MIX_ARCHIVES` as a cached path, so a unique integer issued again after the
/// restore pointed the archive at another directory's listing and hid its
/// modules (Hex among them, failing every `mix compile` with Hex dependencies).
#[test]
fn warm_boot_cache_keeps_mix_archives_loadable() {
    let cache_home = tempfile::tempdir().expect("temp cache");
    let archives = tempfile::tempdir().expect("temp archives");
    let ebin = archives
        .path()
        .join("probe_archive-0.1.0/probe_archive-0.1.0/ebin");
    fs::create_dir_all(&ebin).expect("archive ebin");
    let elixir = |expression: &str| {
        let mut command = Command::new(DREAMVM_BIN);
        command
            .args(["elixir", "-e", expression])
            .env("XDG_CACHE_HOME", cache_home.path())
            .env("MIX_ARCHIVES", archives.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .env_remove("DREAMVM_NO_BOOT_CACHE")
            .env_remove("DREAMVM_NO_EVAL_CACHE")
            .stdin(Stdio::null());
        // Each run takes about a second; the bound catches a hung boot.
        let output = output_bounded(&mut command, Duration::from_secs(60));
        assert!(output.status.success(), "{expression}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    // The cold run saves the boot image and compiles the archive's one module.
    let beam = ebin.join("Elixir.ArchiveProbe.beam");
    elixir(&format!(
        "{{:module, _, beam, _}} = defmodule ArchiveProbe, do: def(ok, do: :ok)\n\
         File.write!({:?}, beam)",
        beam.to_str().expect("UTF-8 temp path")
    ));
    assert!(beam.is_file(), "the cold run must write the archive module");
    let snaps = find_files_with_ext(&cache_home.path().join("dreamvm/boot-cache"), "snap");
    assert_eq!(snaps.len(), 1, "expected 1 boot snapshot: {snaps:?}");

    // The warm run restores that image. Starting Mix appends the archive.
    let warm = elixir("Mix.start()\nIO.inspect(Code.ensure_loaded?(ArchiveProbe))");
    assert_eq!(
        warm.trim(),
        "true",
        "the archive module must load on a warm boot"
    );
}
