//! Regression: a `dreamvm escript` whose interpreted `main/1` body is a long flat
//! sequence of statements stays within a bounded RSS envelope.
//!
//! ## The bug this pins
//!
//! An escript with `-mode(interpret)` runs through OTP's `erl_eval`, which
//! threads a *bindings map* through the evaluation of the body and updates it on
//! every expression. Once that map crosses 32 entries it is HAMT-backed, so each
//! per-statement update ran the `put_map_assoc` / `put_map_exact` opcode on a
//! large map.
//!
//! A map update once reconstructed every key/value graph rather than retaining
//! the unchanged map structure. Repeating that whole-map copy made a flat body
//! quadratic and created an allocation flood. This law preserves the bounded
//! memory outcome through the canonical resident map-update implementation.
//!
//! ## Why poll RSS
//!
//! The bound covers runtime construction and execution, so this law observes
//! the whole child process through its OS resident set. We run the
//! escript as a child, poll `/proc/<pid>/status` for `VmRSS`, and assert the
//! peak stays under a bound that is far above the runtime baseline (~0.5 GB) yet
//! far below the pre-fix multi-GB footprint. The 5x+ gap between the two regimes
//! is well outside sampling noise, so the bound is both load-bearing and stable.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

/// Build an escript whose `main/1` is `n` sequential `run(I, fun() -> ... end)`
/// statements -- the flat interpreted-body shape that drives `erl_eval`'s
/// bindings-map updates. Each `fun` evaluation is transient garbage, so a
/// bounded implementation keeps the working set flat; the pre-fix whole-map
/// re-copy made each statement's cost grow with the body length.
fn flat_body_escript(n: usize) -> String {
    // Escript source defaults to compile mode, so select the interpreter that
    // runs `main/1` through `erl_eval` explicitly.
    let mut s =
        String::from("#!/usr/bin/env escript\n%%! -noshell\n-mode(interpret).\nmain(_) ->\n");
    for i in 0..n {
        s.push_str(&format!("    run({i}, fun() -> X = {i} * 2, X + 1 end),\n"));
    }
    s.push_str("    io:format(\"done ~p~n\", [ok]),\n    halt(0).\n");
    s.push_str("run(_I, F) -> _ = F(), ok.\n");
    s
}

fn write_escript(body: &str) -> TempFile {
    executable_tempfile("flat-body-mem", ".escript", body)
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
    let dream = support::dream_bin();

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
