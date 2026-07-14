//! Regression: a `dreamvm escript` whose interpreted `main/1` body is a long flat
//! sequence of statements stays within a bounded RSS envelope.
//!
//! ## The bug this pins
//!
//! `escript` runs a non-`-mode(compile)` script through OTP's `erl_eval`, which
//! threads a *bindings map* through the evaluation of the body and updates it on
//! every expression. Once that map crosses 32 entries it is HAMT-backed, so each
//! per-statement update ran the `put_map_assoc` / `put_map_exact` opcode on a
//! large map.
//!
//! Those opcodes used to build their result with `Term::hamt_map`, which
//! re-off-heaps EVERY key/value of the whole map (a HamtMap is structurally
//! shared, so its interiors must be the heap-independent `Box`-RAII form -- but
//! the source map's entries already are). Re-copying the whole map per update
//! turned each `O(log n)` persistent insert into an `O(n)` deep copy: quadratic
//! time and an `O(n)`-per-update allocation flood, all accumulating inside one
//! un-yielding `erl_eval` slot. A ~150-statement escript body ballooned to
//! several GB of Rust-heap churn (invisible to `erlang:memory/0`, since the
//! cons/HAMT interiors live in arena/off-heap pools the BEAM accounting does not
//! total) and was reaped by the OOM killer. The fix off-heaps only the
//! newly-inserted pair and applies it via `Term::hamt_map_with_updates` (no
//! whole-map copy), so the body runs near the runtime's constant baseline.
//!
//! ## Why poll RSS
//!
//! The blowup is Rust-heap allocation that `erlang:memory/0` does not see and
//! that a process-heap-size probe does not show (the driver process's BEAM heap
//! stays small), so the only faithful signal is the OS resident set. We run the
//! escript as a child, poll `/proc/<pid>/status` for `VmRSS`, and assert the
//! peak stays under a bound that is far above the runtime baseline (~0.5 GB) yet
//! far below the pre-fix multi-GB footprint. The 5x+ gap between the two regimes
//! is well outside sampling noise, so the bound is both load-bearing and stable.

use std::path::PathBuf;
use std::process::Command;

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Build an escript whose `main/1` is `n` sequential `run(I, fun() -> ... end)`
/// statements -- the flat interpreted-body shape that drives `erl_eval`'s
/// bindings-map updates. Each `fun` evaluation is transient garbage, so a
/// bounded implementation keeps the working set flat; the pre-fix whole-map
/// re-copy made each statement's cost grow with the body length.
fn flat_body_escript(n: usize) -> String {
    let mut s = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for i in 0..n {
        s.push_str(&format!("    run({i}, fun() -> X = {i} * 2, X + 1 end),\n"));
    }
    s.push_str("    io:format(\"done ~p~n\", [ok]),\n    halt(0).\n");
    s.push_str("run(_I, F) -> _ = F(), ok.\n");
    s
}

fn write_escript(body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-flat-body-mem-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Read `VmRSS` (in KiB) for a live pid from `/proc`, or `None` once it exits.
#[cfg(target_os = "linux")]
fn rss_kb(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// A `dreamvm escript` whose interpreted body is 150 sequential statements
/// completes with a peak RSS well under 1.5 GB. Pre-fix the per-statement
/// whole-map re-copy drove RSS past 3 GB (OOM under load); the fix keeps it
/// near the constant runtime baseline.
#[test]
#[cfg(target_os = "linux")]
fn dream_escript_flat_body_rss_bounded() {
    // RSS bound: ~3x the runtime baseline (~0.5 GB), well below the pre-fix
    // multi-GB footprint. A clean failure mode either way.
    const RSS_CAP_KB: u64 = 1_500_000;

    let script = write_escript(&flat_body_escript(150));
    let dream = dream_bin();

    let mut child = Command::new(&dream)
        .arg("escript")
        .arg(&script)
        .env("RUST_LOG", "off")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn escript");

    let pid = child.id();
    let mut peak_kb: u64 = 0;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_status) => break,
            None => {
                if let Some(kb) = rss_kb(pid) {
                    peak_kb = peak_kb.max(kb);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    let status = child.wait().expect("wait");
    let _ = std::fs::remove_file(&script);

    assert!(
        status.success(),
        "dreamvm escript flat body did not exit cleanly (status {:?}); pre-fix \
         this can OOM",
        status.code(),
    );
    assert!(
        peak_kb > 0,
        "failed to sample any RSS for the escript child (pid {pid}); the \
         process exited before the first poll",
    );
    assert!(
        peak_kb < RSS_CAP_KB,
        "dreamvm escript flat body peaked at {peak_kb} KiB RSS, over the \
         {RSS_CAP_KB} KiB bound -- the per-statement whole-map re-copy \
         regression (put_map_* via Term::hamt_map instead of \
         Term::hamt_map_with_updates) is back",
    );
}
