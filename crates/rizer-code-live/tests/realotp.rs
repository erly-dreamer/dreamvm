//! Real-OTP integration tests for `rizer-code-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-code-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully.
//!
//! Per the scope doc Definition of done:
//! - `all_loaded()` returns a non-empty `Vec<ModuleEntry>` containing at
//!   least the `kernel` module.
//! - `which(kernel)` returns `Ok(Some(_))`.
//! - `which(nonexistent_xyzzy)` returns `Ok(None)`.
//! - `module_status(kernel)` returns `Ok(ModuleStatus::Loaded)`.
//! - `purge(trivial_module)` after compile-and-load returns
//!   `Ok(PurgeResult { had_old_code: false })` (no previous version existed).
//! - `soft_purge(trivial_module_v2)` after two compile-and-loads returns
//!   `Ok(SoftPurgeResult::Purged)` (no process holds a reference).
//!
//! Test gap documented:
//! - `SoftPurgeResult::BlockedByProcess` requires a live process holding a
//!   reference to an old module version. Exercising this via the test
//!   harness would require spawning a process on the remote node that calls
//!   into the old code and suspending it before the purge -- achievable via
//!   `rpc:call` / `spawn` combinations but non-trivial with the current
//!   harness. The BlockedByProcess path is covered at the unit-test level
//!   (`tests/reply_unwrapping.rs::soft_purge_false_wire_reply_returns_blocked_by_process_not_error`)
//!   via a mock adapter returning a `false` wire reply. The real-OTP path
//!   is noted as a gap in the scope doc *Test strategy* section.

use std::time::Duration;

use rizer_code_live::{
    CodeLive, CodeLiveError, CodeMode, ModuleStatus, PurgeResult, SoftPurgeResult,
};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use rizer_symbols::Atom;

fn connect_to_fixture(fixture: &OtpFixture) -> CodeLive {
    fixture
        .connect_live_with_retry(
            "codeclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| CodeLive::connect(local, peer, cookie, opts).ok(),
            |live| match live.all_loaded() {
                Ok(_) => SentinelStep::Ready,
                Err(CodeLiveError::NodeDown { .. }) | Err(CodeLiveError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(e) => SentinelStep::Fatal(format!("all_loaded sentinel: {e:?}")),
            },
        )
        .expect("warmed CodeLive within 10s")
}

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// End-to-end test: all read verbs against a real OTP node.
#[test]
fn code_live_read_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("codetest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- all_loaded() -> non-empty list containing "kernel" --
    let modules = live.all_loaded().expect("all_loaded");
    eprintln!("all_loaded: {} module(s)", modules.len());
    assert!(
        !modules.is_empty(),
        "every BEAM node has at least a few loaded modules"
    );
    let has_kernel = modules.iter().any(|e| e.module.as_str() == "kernel");
    assert!(has_kernel, "kernel module should always be loaded");

    // -- which(kernel) -> Some(_) --
    let kernel = known_atom("kernel");
    let which_result = live.which(&kernel).expect("which kernel");
    eprintln!("which(kernel): {which_result:?}");
    assert!(
        which_result.is_some(),
        "kernel is always loaded; which should return Some"
    );

    // -- which(nonexistent_xyzzy) -> None --
    let nonexistent = known_atom("nonexistent_xyzzy");
    let which_none = live.which(&nonexistent).expect("which nonexistent");
    eprintln!("which(nonexistent_xyzzy): {which_none:?}");
    assert!(
        which_none.is_none(),
        "nonexistent module should return None from which"
    );

    // -- module_status(kernel) -> Loaded --
    let status = live.module_status(&kernel).expect("module_status kernel");
    eprintln!("module_status(kernel): {status:?}");
    assert_eq!(
        status,
        ModuleStatus::Loaded,
        "kernel should be Loaded (file matches disk)"
    );

    live.close();
}

/// State-inspection verbs: module_status_all, get_path, get_mode.
#[test]
fn code_live_state_inspection_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("codestatetest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- module_status_all() -> non-empty list containing kernel:Loaded --
    let all_statuses = live.module_status_all().expect("module_status_all");
    eprintln!("module_status_all: {} entry(ies)", all_statuses.len());
    assert!(
        !all_statuses.is_empty(),
        "module_status_all should return at least one entry"
    );
    let kernel_status = all_statuses
        .iter()
        .find(|(m, _): &&(Atom, ModuleStatus)| m.as_str() == "kernel")
        .map(|(_, s)| s);
    assert!(
        matches!(kernel_status, Some(ModuleStatus::Loaded)),
        "kernel should appear as Loaded in module_status_all; got {kernel_status:?}"
    );

    // -- get_path() -> non-empty Vec<String> --
    let path = live.get_path().expect("get_path");
    eprintln!(
        "get_path: {} entry(ies): {:?}",
        path.len(),
        &path[..path.len().min(3)]
    );
    assert!(
        !path.is_empty(),
        "get_path should return at least the kernel + stdlib dirs"
    );

    // -- get_mode() -> Interactive (fixture boots without -mode embedded) --
    let mode = live.get_mode().expect("get_mode");
    eprintln!("get_mode: {mode:?}");
    assert_eq!(
        mode,
        CodeMode::Interactive,
        "harness fixture should boot in interactive mode"
    );

    live.close();
}

/// Purge / soft_purge round trips using compile_and_load.
#[test]
fn code_live_purge_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("codepurgetest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- purge(trivial_module) after first load: no old code, had_old_code=false --
    let trivial_source = r#"-module(rizer_code_test_trivial).
-export([hello/0]).
hello() -> world.
"#;
    let module_atom = fixture
        .compile_and_load(trivial_source)
        .expect("compile_and_load trivial module");
    eprintln!("loaded module: {}", module_atom.as_str());

    let purge_result = live.purge(&module_atom).expect("purge trivial module");
    eprintln!("purge result: {purge_result:?}");
    // No previous version existed, so purge returns false (had_old_code=false).
    assert_eq!(
        purge_result,
        PurgeResult {
            had_old_code: false
        },
        "first-load purge should have had_old_code=false (no previous version)"
    );

    // -- soft_purge round trip: load a second module, reload it, then soft_purge --
    //
    // The second compile_and_load triggers "replace old code with new code" in
    // the code server, leaving the first version as "old". Then soft_purge
    // removes the old version (since no process has a reference to it in the
    // test node). Expected: Purged.
    let trivial_source_v2 = r#"-module(rizer_code_test_soft).
-export([hello/0]).
hello() -> world_v1.
"#;
    let soft_module = fixture
        .compile_and_load(trivial_source_v2)
        .expect("compile_and_load soft module v1");

    // Reload the same module source (same module name). This makes the code
    // server keep the first version as "old" while the new version becomes
    // "current".
    let trivial_source_v2b = r#"-module(rizer_code_test_soft).
-export([hello/0]).
hello() -> world_v2.
"#;
    let _soft_module_v2 = fixture
        .compile_and_load(trivial_source_v2b)
        .expect("compile_and_load soft module v2 (reload)");

    let soft_result = live.soft_purge(&soft_module).expect("soft_purge");
    eprintln!("soft_purge result: {soft_result:?}");
    // No processes in this test node hold a reference to the old version.
    assert_eq!(
        soft_result,
        SoftPurgeResult::Purged,
        "soft_purge should succeed when no processes use the old version"
    );

    live.close();
}
