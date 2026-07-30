//! Real-OTP integration tests for `erly-code-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-code-blocking --test realotp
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
//!   `Ok(PurgeResult { did_kill: false })` (no processes to kill).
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

use erly_code_blocking::{
    AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeClient, CodeClientError,
    CodeMode, DebugInfo, DocOutcome, ModuleSource, ModuleStatus, PathCache, PathNameOrDir,
    PurgeResult, SoftPurgeResult,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_symbols::Atom;

fn connect_to_fixture(fixture: &OtpFixture) -> CodeClient {
    fixture
        .connect_live_with_retry(
            "codeclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| CodeClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.all_loaded() {
                Ok(_) => SentinelStep::Ready,
                Err(CodeClientError::NodeDown { .. }) | Err(CodeClientError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(e) => SentinelStep::Fatal(format!("all_loaded sentinel: {e:?}")),
            },
        )
        .expect("warmed CodeClient within 10s")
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
    let kernel = Atom::known("kernel");
    let which_result = live.which(&kernel).expect("which kernel");
    eprintln!("which(kernel): {which_result:?}");
    assert!(
        which_result.is_some(),
        "kernel is always loaded; which should return Some"
    );

    // -- which(nonexistent_xyzzy) -> None --
    let nonexistent = Atom::known("nonexistent_xyzzy");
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

    let code_beam = live
        .where_is_file("code.beam")
        .expect("where_is_file code.beam");
    assert!(
        matches!(&code_beam, Some(path) if path.ends_with("/code.beam")),
        "code.beam should be present on the code path: {code_beam:?}"
    );
    assert_eq!(
        live.where_is_file("erly_code_absent_xyz.beam")
            .expect("where_is_file absent"),
        None
    );
    assert!(
        matches!(
            live.is_loaded(&Atom::known("kernel"))
                .expect("is_loaded kernel"),
            Some(ModuleSource::File(path)) if path.ends_with("/kernel.beam")
        ),
        "kernel should be loaded from a BEAM file"
    );
    assert_eq!(
        live.is_loaded(&Atom::known("erly_code_absent_xyz"))
            .expect("is_loaded absent"),
        None
    );

    live.close();
}

/// Bulk code-path and cache operations against OTP.
#[test]
fn code_live_bulk_path_and_cache_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("codebulkpathtest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);
    let dirs = vec!["/definitely/absent/erly_code_bulk_path".to_owned()];
    live.add_paths(&dirs).expect("add_paths");
    live.add_paths_cache(&dirs, PathCache::Cache)
        .expect("add_paths cache");
    live.add_pathsa(&dirs).expect("add_pathsa");
    live.add_pathsa_cache(&dirs, PathCache::NoCache)
        .expect("add_pathsa nocache");
    live.add_pathsz(&dirs).expect("add_pathsz");
    live.add_pathsz_cache(&dirs, PathCache::Cache)
        .expect("add_pathsz cache");
    live.del_paths(&[
        PathNameOrDir::Name(Atom::known("erly_code_absent_xyz")),
        PathNameOrDir::Dir("/definitely/absent/erly_code_bulk_path".to_owned()),
    ])
    .expect("del_paths");
    live.clear_cache().expect("clear_cache");

    live.close();
}

/// Advanced inspection and atomic-loading shapes against pinned OTP.
#[test]
fn code_live_advanced_inspection_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("codeadvanced")) {
        Some(fixture) => fixture,
        None => return,
    };
    let mut live = connect_to_fixture(&fixture);
    let code = Atom::known("code");

    let object = live
        .get_object_code(&code)
        .expect("get_object_code")
        .expect("code object exists");
    assert_eq!(object.module, code);
    assert!(object.filename.ends_with("/code.beam"));
    assert_eq!(
        live.get_object_code(&Atom::known("erly_code_absent_xyz"))
            .expect("missing object"),
        None
    );
    assert_eq!(
        live.module_md5(&object.binary)
            .expect("module_md5")
            .expect("valid BEAM md5")
            .len(),
        16
    );
    assert!(
        live.get_chunk(&object.binary, "AtU8")
            .expect("get_chunk AtU8")
            .is_some()
    );
    assert_eq!(
        live.get_chunk(&object.binary, "ZZZZ")
            .expect("missing chunk"),
        None
    );

    assert!(matches!(
        live.get_doc(&code).expect("get_doc"),
        DocOutcome::Found(_)
    ));
    assert!(matches!(
        live.get_doc_with_sources(&code, &[])
            .expect("get_doc empty sources"),
        DocOutcome::Failed(reason) if reason.as_str() == "missing"
    ));
    assert!(
        live.modified_modules()
            .expect("modified_modules")
            .is_empty()
    );
    assert!(matches!(
        live.get_debug_info(&code).expect("get_debug_info"),
        DebugInfo::None | DebugInfo::Lines(_)
    ));
    assert_eq!(
        live.atomic_load(&[]).expect("atomic_load empty"),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Module(Atom::known("erly_code_absent_xyz"))])
            .expect("atomic_load missing"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erly_code_absent_xyz"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    assert!(matches!(
        live.clash(),
        Err(CodeClientError::BadRpc {
            call: "code:clash",
            ..
        })
    ));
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

    // -- purge(trivial_module) after first load: no processes to kill, did_kill=false --
    let trivial_source = r#"-module(erly_code_test_trivial).
-export([hello/0]).
hello() -> world.
"#;
    let module_atom = fixture
        .compile_and_load(trivial_source)
        .expect("compile_and_load trivial module");
    eprintln!("loaded module: {}", module_atom.as_str());

    let purge_result = live.purge(&module_atom).expect("purge trivial module");
    eprintln!("purge result: {purge_result:?}");
    // No processes were running old code, so purge returns false (did_kill=false).
    assert_eq!(
        purge_result,
        PurgeResult { did_kill: false },
        "first-load purge should have did_kill=false (no processes to kill)"
    );

    // -- soft_purge round trip: load a second module, reload it, then soft_purge --
    //
    // The second compile_and_load triggers "replace old code with new code" in
    // the code server, leaving the first version as "old". Then soft_purge
    // removes the old version (since no process has a reference to it in the
    // test node). Expected: Purged.
    let trivial_source_v2 = r#"-module(erly_code_test_soft).
-export([hello/0]).
hello() -> world_v1.
"#;
    let soft_module = fixture
        .compile_and_load(trivial_source_v2)
        .expect("compile_and_load soft module v1");

    // Reload the same module source (same module name). This makes the code
    // server keep the first version as "old" while the new version becomes
    // "current".
    let trivial_source_v2b = r#"-module(erly_code_test_soft).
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
