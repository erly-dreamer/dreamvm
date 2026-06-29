//! Differential pin for `code:delete/1` + auto-reload when the load and the
//! delete happen in the SAME scheduler slot, on DREAM vs the pinned OTP 29.0.1.
//!
//! ## The bug this guards
//!
//! After `code:delete(M)`, the next call to `M` must miss the dispatch table and
//! auto-reload the newest `<M>.beam` from the code path (OTP `error_handler` ->
//! `code:ensure_loaded/1`). The sibling test `dream_code_delete_reload_diff`
//! pins the two-dir / cross-slot shape; this one pins the SAME-SLOT shape: a
//! single escript process that loads v1 (`code:ensure_loaded`), overwrites the
//! one code-path `.beam` with v2, then `code:delete`s and re-calls -- all without
//! an intervening yield, so the load and the delete land in one slot.
//!
//! DREAM reconciles a slot's loads and deletes at the slot boundary as unordered
//! sets, with loads winning ties (so a `delete` THEN reload in one slot leaves
//! the module present). That tie-break is only correct when the load is the
//! LATER op. When the v1 load PRECEDES the delete in the same slot, the stale v1
//! load was wrongly kept: the drain re-registered the just-deleted version and
//! the follow-up autoload short-circuited on the stale authoritative dispatch
//! entry -- so DREAM served v1 (`after=1`) where OTP reloads v2 (`after=2`). The
//! fix makes each load/delete cancel a prior opposite op for the same module, so
//! the reconciliation is order-correct (last op wins).
//!
//! Failing-first (pre-fix) DREAM output, for the record: `after=1` where OTP
//! prints `after=2`.
//!
//! ## Why `#[ignore]`
//!
//! Shells out to `erlc` twice and boots both DREAM and the OTP reference. Run
//! with `cargo test -p dreamvm-cli --test dream_code_delete_same_slot_reload_diff
//! -- --ignored`.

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

/// Compile `-module(swapmod). v() -> <ret>.` into `out/swapmod.beam`, then move
/// it to `dest` (a distinct filename so v1 and v2 can coexist).
fn compile_swapmod_to(erlc: &Path, work: &Path, ret: u32, dest: &Path) {
    let src = work.join("swapmod.erl");
    std::fs::write(
        &src,
        format!("-module(swapmod).\n-export([v/0]).\nv() -> {ret}.\n"),
    )
    .expect("write swapmod.erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(work)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for v{ret}");
    std::fs::rename(work.join("swapmod.beam"), dest).expect("move compiled beam");
}

/// The probe escript: load v1 from the code dir, overwrite the code dir's
/// `swapmod.beam` with v2 (synchronous `file:write_file`, no shell), then
/// `code:delete` and re-call -- all in the one escript process, no intervening
/// yield. Emits one `RESULT:` line.
const PROBE: &str = r#"#!/usr/bin/env escript
main(_) ->
    Dir = "code",
    true = code:add_patha(Dir),
    {ok, B1} = file:read_file("v1.beam"),
    {ok, B2} = file:read_file("v2.beam"),
    ok = file:write_file(Dir ++ "/swapmod.beam", B1),
    {module, swapmod} = code:ensure_loaded(swapmod),
    Before = swapmod:v(),
    ok = file:write_file(Dir ++ "/swapmod.beam", B2),
    true = code:delete(swapmod),
    After = swapmod:v(),
    io:format("RESULT: before=~p after=~p~n", [Before, After]),
    ok.
"#;

fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

#[test]
#[ignore = "shells out to erlc + boots DREAM and OTP; run with --ignored"]
fn code_delete_same_slot_reload_dispatches_new_version_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };

    let scratch =
        std::env::temp_dir().join(format!("dream_delete_same_slot_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("code")).expect("create code dir");
    let erlc = otp_root.join("bin").join("erlc");
    compile_swapmod_to(&erlc, &scratch, 1, &scratch.join("v1.beam"));
    compile_swapmod_to(&erlc, &scratch, 2, &scratch.join("v2.beam"));
    std::fs::write(scratch.join("probe.escript"), PROBE).expect("write probe");

    // Reference: pinned OTP. The post-delete call reloads v2 from the path.
    let mut sys = Command::new(otp_root.join("bin").join("escript"));
    sys.arg("probe.escript").current_dir(&scratch);
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP escript timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(
        reference.code, 0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );
    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });
    assert_eq!(
        ref_line, "RESULT: before=1 after=2",
        "unexpected OTP delete+same-slot-reload sequence"
    );

    // DREAM.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("escript")
        .arg("probe.escript")
        .current_dir(&scratch)
        .env("DREAM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "DREAM escript timed out; stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    assert_eq!(actual.code, 0, "dream escript stderr:\n{}", actual.stderr);
    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });

    assert_eq!(
        dream_line, ref_line,
        "DREAM same-slot code:delete + auto-reload diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
