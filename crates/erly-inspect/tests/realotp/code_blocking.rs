use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::code::blocking::{
    AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeClient, CodeClientError,
    CodeMode, DebugInfo, DocOutcome, ModuleSource, ModuleStatus, PathCache, PathNameOrDir,
    PurgeResult, SoftPurgeResult,
};
use erly_symbols::Atom;

/// Query `erlang:check_old_code/1` on the peer through a raw dist RPC,
/// independent of the code codec under test: the purge verbs below must
/// be observed to remove the old generation, not merely acknowledge it.
fn check_old_code(fixture: &OtpFixture, module: Atom) -> bool {
    let local = fixture.local_identity("codeoldcode");
    let peer = fixture.peer_node_name();
    let mut conn =
        erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &fixture.connect_options())
            .expect("raw connect for check_old_code");
    let caller = LocalCaller::try_from(&local).expect("local caller identity");
    let mut rpc = Rpc::new(caller, false);
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("check_old_code"),
        Term::List {
            elements: vec![Term::Atom(module)],
            tail: Box::new(Term::Nil),
        },
    );
    conn.send(msg).expect("send check_old_code");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timeout waiting for check_old_code reply");
        let events = conn
            .poll(rem.min(Duration::from_millis(200)))
            .expect("poll check_old_code");
        for event in events {
            rpc.on_event(event);
        }
        while let Some(out) = rpc.take_outbound() {
            conn.send(out).expect("send check_old_code outbound");
        }
        if let Status::Ready(reply) = rpc.poll(id) {
            match &reply {
                Term::Atom(a) => match a.as_str() {
                    "true" => return true,
                    "false" => return false,
                    other => panic!("check_old_code answered a non-boolean atom: {other}"),
                },
                other => panic!("check_old_code reply was not an atom: {other:?}"),
            }
        }
    }
}

fn connect_to_fixture(fixture: &OtpFixture) -> CodeClient {
    let client_name = crate::unique_client_name("codeclient");
    // Retain the last connect failure so an exhausted budget reports the
    // cause, not just the deadline.
    let mut last_connect_error = None;
    fixture
        .connect_live_with_retry(
            &client_name,
            Duration::from_secs(10),
            |local, peer, cookie, opts| match CodeClient::connect(local, peer, cookie, opts) {
                Ok(live) => Some(live),
                Err(e) => {
                    last_connect_error = Some(e);
                    None
                }
            },
            |live| match live.all_loaded() {
                Ok(_) => SentinelStep::Ready,
                Err(CodeClientError::NodeDown { .. }) | Err(CodeClientError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(e) => SentinelStep::Fatal(format!("all_loaded sentinel: {e:?}")),
            },
        )
        .unwrap_or_else(|| {
            panic!(
                "warmed CodeClient within 10s (last connect error: {:?})",
                last_connect_error
            )
        })
}

/// End-to-end test: all read verbs against a real OTP node.
#[test]
fn code_live_read_verbs_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return; // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(fixture);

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
    let Some(fixture) = crate::shared_default_fixture() else {
        return; // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(fixture);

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
    let Some(fixture) = crate::shared_default_fixture() else {
        return;
    };
    let mut live = connect_to_fixture(fixture);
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
    // A preloaded module is refused at finish-loading: after preparation
    // succeeds, OTP's finish-loading pass checks stickiness
    // (`lib/kernel/src/code_server.erl:1222`), and the preloaded area is
    // sticky. Observed against pinned OTP 29.1.2: `code:atomic_load([erlang])`
    // returns {error, [{erlang, sticky_directory}]}.
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Module(Atom::known("erlang"))])
            .expect("atomic_load preloaded module"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erlang"),
            AtomicLoadErrorReason::StickyDirectory
        )])
    );
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Module(Atom::known("erly_code_absent_xyz"))])
            .expect("atomic_load missing"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erly_code_absent_xyz"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    // `code:clash/0` fails on the peer because its `io:format` output cannot
    // be delivered through the dist-forwarded group leader, so the reply is
    // a `{badrpc, {'EXIT', {terminated, _}}}` envelope. The reason term is
    // an io-forwarding artifact of this transport (it would change if the
    // local node answered remote io requests), so the smoke pins the
    // envelope category and call label, not the reason.
    assert!(matches!(
        live.clash(),
        Err(CodeClientError::BadRpc {
            call: "code:clash",
            ..
        })
    ));
    live.close();
}

/// Atomic-load outcomes for a disposable compiled BEAM in an isolated
/// fixture. Mixed with a missing module, preparation fails with `nofile`
/// and the good candidate stays unloaded; alone, the same candidate is
/// accepted, loaded, and reported under the filename the request carried.
/// Observed against pinned OTP 29.1.2.
#[test]
fn code_live_atomic_load_outcomes_against_real_otp() {
    let spec = OtpNodeSpec::new("codeatomicload");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return,
    };
    let mut live = connect_to_fixture(&fixture);

    let module_name = "erly_code_atomic_probe";
    let source = format!("-module({module_name}).\n-export([hello/0]).\nhello() -> world.\n");
    let beam = crate::compile_beam_bytes(&fixture, module_name, &source);
    let module = Atom::known(module_name);
    let absent = Atom::known("erly_code_atomic_absent_xyz");

    // Mixed candidate: the missing module fails preparation with `nofile`
    // and nothing is loaded, including the good candidate.
    assert_eq!(
        live.atomic_load(&[
            AtomicLoadItem::Binary {
                module: module.clone(),
                filename: format!("{module_name}.beam"),
                binary: beam.clone(),
            },
            AtomicLoadItem::Module(absent.clone()),
        ])
        .expect("atomic_load mixed candidate"),
        AtomicLoadOutcome::Failed(vec![(absent, AtomicLoadErrorReason::NoFile)])
    );
    assert_eq!(
        live.is_loaded(&module).expect("is_loaded after failed mix"),
        None,
        "a failed atomic load must leave the candidate unloaded"
    );
    assert_eq!(
        live.which(&module).expect("which after failed mix"),
        None,
        "the failed candidate must not appear on the code server"
    );

    // Solo candidate: accepted, loaded, and reported verbatim.
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Binary {
            module: module.clone(),
            filename: format!("{module_name}.beam"),
            binary: beam,
        }])
        .expect("atomic_load accepted candidate"),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        live.is_loaded(&module).expect("is_loaded after accept"),
        Some(ModuleSource::File(format!("{module_name}.beam"))),
        "the accepted candidate must be reported under the request's filename"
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

    // soft_purge and purge against one real old generation. Both verbs
    // share one module name and its two compiled versions:
    // loading v2 turns the loaded v1 into the "old" generation, reloading
    // the current v2 binary recreates that old slot for the second verb,
    // and `check_old_code` proves the slot is occupied before each purge
    // and empty after it. Neither purge kills anyone (no process holds a
    // reference to the old code in this fixture), so both report
    // no-kill success while actually removing the old code.
    let soft_v1_source = r#"-module(erly_code_test_soft).
-export([hello/0]).
hello() -> world_v1.
"#;
    let soft_module = fixture
        .compile_and_load(soft_v1_source)
        .expect("compile_and_load soft module v1");
    let soft_v2_source = r#"-module(erly_code_test_soft).
-export([hello/0]).
hello() -> world_v2.
"#;
    fixture
        .compile_and_load(soft_v2_source)
        .expect("compile_and_load soft module v2 (reload)");

    assert!(
        check_old_code(&fixture, soft_module.clone()),
        "reloading the module must leave the first version as old code"
    );
    let soft_result = live.soft_purge(&soft_module).expect("soft_purge");
    eprintln!("soft_purge result: {soft_result:?}");
    // No processes in this test node hold a reference to the old version.
    assert_eq!(
        soft_result,
        SoftPurgeResult::Purged,
        "soft_purge should succeed when no processes use the old version"
    );
    assert!(
        !check_old_code(&fixture, soft_module.clone()),
        "a soft_purge that reports Purged must have removed the old code"
    );

    // Re-load the current binary so the code server retires it into the
    // old slot again; the hard purge then has a real old generation to
    // remove, separating the no-holder acknowledgement above from a purge
    // that actually removes one.
    fixture
        .compile_and_load(soft_v2_source)
        .expect("compile_and_load soft module v2 again (recreate old code)");
    assert!(
        check_old_code(&fixture, soft_module.clone()),
        "re-loading the current binary must make it the old generation"
    );
    let reloaded_purge = live.purge(&soft_module).expect("purge after reload");
    eprintln!("purge after reload: {reloaded_purge:?}");
    assert_eq!(
        reloaded_purge,
        PurgeResult { did_kill: false },
        "purging a real old generation with no holders must succeed without killing"
    );
    assert!(
        !check_old_code(&fixture, soft_module),
        "purge must remove the old generation on the peer"
    );

    live.close();
}
