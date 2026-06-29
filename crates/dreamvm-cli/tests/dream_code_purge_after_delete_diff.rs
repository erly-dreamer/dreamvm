//! Differential pin for `code:purge/1` after a `code:delete/1` on DREAM vs the
//! pinned OTP 29.0.1.
//!
//! ## What this guards
//!
//! `code:delete(M)` makes M's current code old (curr -> old) without killing any
//! process; a subsequent `code:purge(M)` frees that old generation and returns
//! `true` iff it had to kill a lingering process, else `false`. The contract this
//! pins is the LIVENESS one: `code:purge/1` must RETURN. A prior DREAM defect
//! hung the VM here -- not a wrong value, a wedged scheduler.
//!
//! The probe is run via `erl -eval`, so the `code:purge/1` call reaches the
//! interpreter through `erl_eval` -> `erlang:apply/3` (the apply dispatch site),
//! NOT a direct compiled `call_ext`. That is the path the original defect wedged
//! on: the purge live-frame orchestrator parked a cross-process scan, trapped,
//! and resumed by RE-DISPATCHING the same call instruction -- which only works
//! for a direct `call_ext` (where the instruction pointer is the call site). Via
//! `apply/3` the resume IP is the apply trampoline's continuation, so the second
//! orchestration pass never ran, the verdict was never computed, and the process
//! wedged with `code:purge/1` never returning. An escript (compiled `call_ext`)
//! did NOT reproduce it; this `-eval` shape does.
//!
//! ## Why `#[ignore]`
//!
//! Shells out to `erlc` and boots both DREAM and the OTP reference. Run with
//! `cargo test -p dreamvm-cli --test dream_code_purge_after_delete_diff -- --ignored`.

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

/// The probe: load swapmod, delete it, then purge it. Emits one `RESULT:` line
/// carrying the `code:purge/1` return value. The whole point is that `purge`
/// RETURNS (the line is printed) rather than wedging the VM.
fn probe_eval(dir: &Path) -> String {
    format!(
        "true = code:add_patha(\"{dir}\"), \
         {{module, swapmod}} = code:ensure_loaded(swapmod), \
         1 = swapmod:v(), \
         true = code:delete(swapmod), \
         Purged = code:purge(swapmod), \
         io:format(\"RESULT: purge=~p~n\", [Purged]), \
         halt().",
        dir = dir.to_string_lossy(),
    )
}

fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

#[test]
#[ignore = "shells out to erlc + boots DREAM and OTP; run with --ignored"]
fn code_purge_after_delete_returns_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };

    let scratch = std::env::temp_dir().join(format!("dream_code_purge_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let dir = scratch.join("m");
    let erlc = otp_root.join("bin").join("erlc");
    compile_swapmod(&erlc, &dir);

    let eval = probe_eval(&dir);

    // Reference: pinned OTP. `code:purge/1` after a delete on a freshly-loaded
    // module (no lingering process in the old code) returns `false`.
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
    assert_eq!(
        ref_line, "RESULT: purge=false",
        "unexpected OTP code:purge contract"
    );

    // DREAM. The bounded run is the liveness check: the baseline defect wedged
    // here, so `timed_out` is the failing-first signal.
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
        "DREAM hung on code:purge after code:delete (the liveness defect); stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    assert_eq!(actual.code, 0, "dream erl stderr:\n{}", actual.stderr);

    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });
    assert_eq!(
        dream_line, ref_line,
        "DREAM code:purge-after-delete diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
