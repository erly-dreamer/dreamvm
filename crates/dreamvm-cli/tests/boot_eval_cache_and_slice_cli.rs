//! End-to-end CLI tests for `S2-C1`:
//! 1. Private `0o700` `PrevalidatedBootImage` boot cache (hit, miss, corrupt recovery, opt-out, parity).
//! 2. Content-addressed `-eval` / `-e` expression cache (hit, miss, opt-out, `defmodule`/syntax/warning parity).
//! 3. CLI `--slice-reductions` flag validation and runtime behavior.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const DREAMVM_BIN: &str = env!("CARGO_BIN_EXE_dreamvm");

fn find_files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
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
        .env_remove("DREAM_NO_BOOT_CACHE")
        .env_remove("DREAM_NO_EVAL_CACHE")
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

    // 2. Warm hit in a DIFFERENT cwd, env, and argv never leaks stale values.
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
        .env_remove("DREAM_NO_BOOT_CACHE")
        .env_remove("DREAM_NO_EVAL_CACHE")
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
    assert!(!stdout2.contains("val_one"));

    // 3. Corrupting the cached .snap automatically discards and rebuilds it cleanly.
    fs::write(&snaps[0], b"corrupt_snap_bytes").expect("corrupt snap");
    let out3 = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "System.halt(42)"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAM_NO_BOOT_CACHE")
        .output()
        .expect("run after corruption");
    assert_eq!(out3.status.code(), Some(42));
    assert!(
        fs::metadata(&snaps[0]).expect("rebuilt snap").len() > 1024,
        "corrupt snapshot should have been replaced cleanly"
    );

    // 4. `erl -noshell -eval` warm cache preserves plain args, env, and exit code.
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
        .env_remove("DREAM_NO_BOOT_CACHE")
        .output()
        .expect("run erl");
    assert_eq!(erl_out.status.code(), Some(7));
    assert_eq!(
        String::from_utf8_lossy(&erl_out.stdout).trim(),
        r#"["alpha","beta"]|erl_live"#
    );

    // 5. `DREAM_NO_BOOT_CACHE=1` succeeds in an empty cache dir without writing `.snap`.
    let opt_out_cache = tempfile::tempdir().expect("opt-out cache");
    let no_cache_out = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", r#"IO.puts("no_boot_cache_ok")"#])
        .env("XDG_CACHE_HOME", opt_out_cache.path())
        .env("DREAM_NO_BOOT_CACHE", "1")
        .output()
        .expect("run DREAM_NO_BOOT_CACHE=1");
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

    // 1. `DREAM_NO_EVAL_CACHE=1` populates no `.beam` files.
    let out_no_eval = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", r#"IO.puts("uncached")"#])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env("DREAM_NO_EVAL_CACHE", "1")
        .env_remove("DREAM_NO_BOOT_CACHE")
        .output()
        .expect("run DREAM_NO_EVAL_CACHE=1");
    assert!(out_no_eval.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_no_eval.stdout).trim(),
        "uncached"
    );
    assert!(find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam").is_empty());

    // 2. Enabling eval cache populates one `.beam` and executes cleanly on miss & hit.
    for _ in 0..2 {
        let out_cached = Command::new(DREAMVM_BIN)
            .args(["elixir", "-e", r#"IO.puts("cached_eval_ok")"#])
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("DREAM_NO_EVAL_CACHE")
            .env_remove("DREAM_NO_BOOT_CACHE")
            .output()
            .expect("run cached eval");
        assert!(out_cached.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out_cached.stdout).trim(),
            "cached_eval_ok"
        );
    }
    let beams = find_files_with_ext(&cache_home.path().join("dreamvm/eval-cache"), "beam");
    assert_eq!(beams.len(), 1);

    // 3. `defmodule`, warnings, and syntax errors preserve exact Elixir behavior without caching broken code.
    let out_defmod = Command::new(DREAMVM_BIN)
        .args([
            "elixir",
            "-e",
            "defmodule S2C1Mod do def v, do: 99 end; IO.puts(S2C1Mod.v())",
        ])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAM_NO_EVAL_CACHE")
        .output()
        .expect("run defmodule");
    assert!(out_defmod.status.success());
    assert_eq!(String::from_utf8_lossy(&out_defmod.stdout).trim(), "99");

    let out_warn = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "fn -> unused = 1; :ok end.()"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAM_NO_EVAL_CACHE")
        .output()
        .expect("run warning");
    assert!(out_warn.status.success());
    assert!(String::from_utf8_lossy(&out_warn.stderr).contains("unused"));

    let out_syn = Command::new(DREAMVM_BIN)
        .args(["elixir", "-e", "1 +"])
        .env("XDG_CACHE_HOME", cache_home.path())
        .env_remove("DREAM_NO_EVAL_CACHE")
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
