//! Differential pin for `erlang:delete_module/1` on DREAM vs the pinned OTP
//! 29.0.1.
//!
//! ## What this guards
//!
//! `erlang:delete_module/1` is the raw BIF behind `code:delete/1`: it makes a
//! module's *current* code old without killing any process. This pins both
//! halves of its observable contract, byte-for-byte against OTP:
//!
//! 1. Return values: `undefined` for an unknown module, `true` for the loaded
//!    one, and `badarg` on a second delete (an old generation is already
//!    present -- must be purged first).
//! 2. Dispatch invalidation: after the delete the module's current code is
//!    gone, so `erlang:function_exported/3` and `erlang:module_loaded/1` both
//!    flip to `false` -- the BIF drops the module from the interpreter dispatch
//!    table (the same `desplice_and_track_deleted` hook `code:delete/1` uses),
//!    not just the code-server registry.
//!
//! Failing-first (pre-implementation) DREAM output: `erlang:delete_module/1`
//! raised `error:undefined` from the `erlang.beam` `nif_error` stub (the BIF
//! did not exist), crashing the probe before any value was printed.
//!
//! ## Scope note (auto-reload of a *newer* version after delete)
//!
//! OTP also reloads a newer `.beam` from the code path on the first call after
//! a delete (`code:delete` then call -> new version). DREAM does not yet do
//! this in-slot: its auto-load-after-delete serves the retained old code-server
//! generation instead of loading fresh from the path. That is a *pre-existing*
//! DREAM limitation shared identically by `code:delete/1` (the separate,
//! escalated dispatch-invalidation lane owns it), independent of this BIF, so
//! it is deliberately not asserted here -- `delete_module/1` is on par with
//! `code:delete/1`. This test pins the part `delete_module/1` itself owns.
//!
//! ## Why `#[ignore]`
//!
//! Shells out to `erlc` and boots both DREAM and the OTP reference. Run with
//! `cargo test -p dreamvm-cli --test dream_delete_module_diff -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// Compile `-module(swapmod). v() -> 1.` into `dir/swapmod.beam`.
fn compile_swapmod(erlc: &Path, dir: &Path) {
    std::fs::create_dir_all(dir).expect("create swapmod dir");
    let src = dir.join("swapmod.erl");
    std::fs::write(&src, "-module(swapmod).\n-export([v/0]).\nv() -> 1.\n")
        .expect("write swapmod.erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {src:?}");
    assert!(
        dir.join("swapmod.beam").exists(),
        "no swapmod.beam in {dir:?}"
    );
}

/// The probe: load swapmod, exercise the delete_module return-value contract,
/// and assert the dispatch view (`function_exported` / `module_loaded`) flips
/// to false after the delete. Emits one `RESULT:` line so the comparison
/// ignores OTP's `delete_module` logger ERROR REPORT (the "must be purged"
/// message it writes on the double-delete; a logger side effect, not part of
/// the BIF's return contract).
fn probe_eval(dir: &Path) -> String {
    format!(
        "true = code:add_patha(\"{dir}\"), \
         {{module, swapmod}} = code:ensure_loaded(swapmod), \
         Fe1 = erlang:function_exported(swapmod, v, 0), \
         Ml1 = erlang:module_loaded(swapmod), \
         Unknown = erlang:delete_module(no_such_module_xyz), \
         Del1 = erlang:delete_module(swapmod), \
         Del2 = (catch erlang:delete_module(swapmod)), \
         Del2Class = case Del2 of {{'EXIT', {{C, _}}}} -> C; Other -> Other end, \
         Fe2 = erlang:function_exported(swapmod, v, 0), \
         Ml2 = erlang:module_loaded(swapmod), \
         io:format(\"RESULT: loaded=~p/~p unknown=~p del1=~p del2=~p invalidated=~p/~p~n\", \
                   [Fe1, Ml1, Unknown, Del1, Del2Class, Fe2, Ml2]), \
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
#[ignore = "shells out to erlc + boots DREAM and OTP; run with --ignored"]
fn delete_module_return_contract_and_dispatch_invalidation_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };

    let scratch = std::env::temp_dir().join(format!("dream_delete_module_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let dir = scratch.join("m");
    let erlc = otp_root.join("bin").join("erlc");
    compile_swapmod(&erlc, &dir);

    let eval = probe_eval(&dir);

    // Reference: pinned OTP.
    let mut sys = Command::new(otp_root.join("bin").join("erl"));
    sys.arg("-noshell").arg("-eval").arg(&eval);
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP erl timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(reference.code, 0, "OTP erl stderr:\n{}", reference.stderr);

    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });

    // Pin the OTP contract directly so a reference drift is caught too.
    assert_eq!(
        ref_line,
        "RESULT: loaded=true/true unknown=undefined del1=true del2=badarg invalidated=false/false",
        "unexpected OTP delete_module contract"
    );

    // DREAM.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(&eval)
        .env("DREAM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "dream erl timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream erl stderr:\n{}", actual.stderr);

    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });

    assert_eq!(
        dream_line, ref_line,
        "DREAM erlang:delete_module contract diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
