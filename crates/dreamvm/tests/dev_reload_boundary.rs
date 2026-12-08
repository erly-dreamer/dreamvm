//! End-to-end verification of `dreamvm dev` hot reload (`ADR 0066`):
//! - Static audit proving `dlclose` is absent and `dlopen_ffi.rs` stays `< 150` lines,
//! - `64 B` `.dreamvm_abi_stamp` byte-exact verification before execution,
//! - `RustlerPrecompiled` ELF symbol detection and `:force_build` remediation diagnostic,
//! - Live Cargo leaf crate `build_dev_leaf_cdylib` + `RTLD_NODELETE` Gen 1 -> Gen 2 -> Gen 3
//!   hot-reload (`CoreBifRegistry` in-place slot update, `DevHostProxyAlloc` cross-boundary heap
//!   allocation/drop, unchanged-layout survival, and changed-layout quarantine/migration), and
//! - POSIX `SCM_RIGHTS` TCP listener handoff with zero `ECONNREFUSED`.

#![cfg(feature = "dev-reload")]
#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_bif::nif_rustler_bridge::{CoreVmRustlerCallbacks, attach_core_rustler_vm};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistry};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_host_runtime::dev_reload::{
    AbiStamp, AbiStampMismatch, DevReloadRegistry, ForeignNifClassification,
    PrecompiledNifDiagnostic, ResourceReloadAction, ServiceReloadAction, build_dev_leaf_cdylib,
    classify_nif_artifact, discover_leaf_rust_crates,
};
use dreamvm_rustler_shim as rustler;

#[test]
fn dlopen_module_stays_under_150_lines_and_forbids_dlclose() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir
        .parent()
        .expect("crates dir")
        .join("dreamvm-host-runtime/src/dev_reload");
    let dlopen_src = std::fs::read_to_string(src_dir.join("dlopen_ffi.rs"))
        .expect("read crates/dreamvm-host-runtime/src/dev_reload/dlopen_ffi.rs");
    let line_count = dlopen_src.lines().count();
    assert!(
        line_count < 150,
        "ADR 0066 bounds dlopen_ffi.rs to < 150 lines, found {line_count}"
    );
    assert!(
        dlopen_src.contains("RTLD_NODELETE"),
        "dlopen_ffi.rs must pin loaded generations with RTLD_NODELETE"
    );

    let reentrant_ffi_src = std::fs::read_to_string(src_dir.join("reentrant_ffi.rs"))
        .expect("read crates/dreamvm-host-runtime/src/dev_reload/reentrant_ffi.rs");
    let reentrant_lines = reentrant_ffi_src.lines().count();
    assert!(
        reentrant_lines < 200,
        "ADR 0066 bounds reentrant_ffi.rs to < 200 lines, found {reentrant_lines}"
    );

    for entry in std::fs::read_dir(&src_dir).expect("read src dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            let content = std::fs::read_to_string(&path).expect("read rs file");
            for (idx, line) in content.lines().enumerate() {
                let code_part = line.split("//").next().unwrap_or("");
                assert!(
                    !code_part.contains("dlclose"),
                    "forbidden `dlclose` token found in {}:{}",
                    path.display(),
                    idx + 1
                );
            }
        }
    }
}

#[test]
fn abi_stamp_rejects_every_corrupted_field_before_execution() {
    assert_eq!(core::mem::size_of::<AbiStamp>(), 64);
    let host = AbiStamp::HOST;
    host.verify(&host).expect("host stamp matches itself");

    let mut bad_magic = host;
    bad_magic.magic[7] ^= 0xFF;
    assert!(matches!(
        host.verify(&bad_magic),
        Err(AbiStampMismatch::InvalidMagic { .. })
    ));

    let mut bad_fmt = host;
    bad_fmt.format_version += 1;
    assert!(matches!(
        host.verify(&bad_fmt),
        Err(AbiStampMismatch::VersionMismatch { .. })
    ));

    let mut bad_vtable = host;
    bad_vtable.vtable_version += 1;
    assert!(matches!(
        host.verify(&bad_vtable),
        Err(AbiStampMismatch::VersionMismatch { .. })
    ));

    let mut bad_rustc = host;
    bad_rustc.rustc_digest[0] ^= 0x01;
    assert_eq!(
        host.verify(&bad_rustc),
        Err(AbiStampMismatch::RustcMismatch)
    );

    let mut bad_target = host;
    bad_target.target_profile_digest[15] ^= 0x80;
    assert_eq!(
        host.verify(&bad_target),
        Err(AbiStampMismatch::BuildMismatch)
    );

    let mut bad_word = host;
    bad_word.core_word_digest[11] ^= 0x40;
    assert_eq!(
        host.verify(&bad_word),
        Err(AbiStampMismatch::CoreWordAbiMismatch)
    );
}

#[test]
fn rustler_precompiled_binary_diagnostic_prints_exact_force_build_line() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let native_dir = tmp.path().join("_build/dev/lib/explorer/priv/native");
    std::fs::create_dir_all(&native_dir).expect("mkdir");
    let base_path = native_dir.join("libexplorer-v0.9.0-nif-2.17-x86_64-unknown-linux-gnu");
    let so_path = base_path.with_extension("so");

    let mut fake_elf = Vec::from(&b"\x7fELF\x02\x01\x01\0"[..]);
    fake_elf.extend_from_slice(b"__RustlerPrecompiled__enif_alloc__");
    std::fs::write(&so_path, &fake_elf).expect("write fake ELF");

    let kind = classify_nif_artifact(&base_path);
    assert_eq!(
        kind,
        ForeignNifClassification::RustlerPrecompiled {
            package: "explorer".to_owned(),
        }
    );

    let diag = PrecompiledNifDiagnostic::new("explorer", base_path.display().to_string());
    let rendered = diag.to_string();
    // The terminal message and the `load_nif/2` reason share this line.
    let summary = diag.summary();
    assert!(
        summary.contains(&base_path.display().to_string())
            && summary.contains("`:explorer`, inferred from the path"),
        "{summary}"
    );
    assert!(rendered.contains(&summary), "{rendered}");
    assert!(
        rendered.contains("config :rustler_precompiled, :force_build, explorer: true"),
        "expected exact force_build snippet, got:\n{rendered}"
    );
    assert!(rendered.contains("[f]"));
}

/// A leaf has its own statics, so its NIFs reach the VM's term codec only through
/// what the host passes them.
#[cfg(all(unix, debug_assertions, feature = "beam-std"))]
fn check_leaf_term_codec_in_a_vm() {
    use dreamvm_host_runtime::{Vm, VmConfig};
    use dreamvm_test::toolchain::{OtpInstallation, OtpOraclePool};
    use std::time::Duration;

    const PROBE: &str = r#"
-module('Elixir.DevProbeRustlerNif').
-on_load(init/0).
-export([check/0, rl_make_counter/1, rl_bump_counter/1]).
-export([rl_serialize/1, rl_serialize_dirty/1, rl_deserialize/1]).

init() -> erlang:load_nif("priv/dev_probe_leaf", 0).

rl_make_counter(_) -> erlang:nif_error(nif_not_loaded).
rl_bump_counter(_) -> erlang:nif_error(nif_not_loaded).
rl_serialize(_) -> erlang:nif_error(nif_not_loaded).
rl_serialize_dirty(_) -> erlang:nif_error(nif_not_loaded).
rl_deserialize(_) -> erlang:nif_error(nif_not_loaded).

check() ->
    Bin = binary:copy(<<"captured">>, 64),
    Fun = fun(X) -> {X, self(), Bin} end,
    Term = [Fun, self(), make_ref()],
    Etf = term_to_binary(Term),
    Etf = rl_serialize(Term),
    Etf = rl_serialize_dirty(Term),
    [Back | _] = binary_to_term(Etf),
    {1, _, Bin} = Back(1),
    %% A safe decode names only this VM's exports and this node's pids.
    Plain = [fun lists:reverse/1, self()],
    Plain = rl_deserialize(term_to_binary(Plain)),
    ok.
"#;

    let otp = OtpInstallation::discover().expect("pinned OTP");
    let probe = OtpOraclePool::global()
        .expect("pinned OTP toolchain")
        .compile_erl(PROBE, Duration::from_secs(15))
        .expect("the probe compiles")
        .bytes;
    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .expect("VM boots");
    vm.node()
        .load_beam_bytes_blocking(&probe)
        .expect("probe loads");
    let answer: erly_symbols::Atom = vm
        .node()
        .eval_blocking(
            "Elixir.DevProbeRustlerNif",
            "check",
            [0_i64; 0],
            Duration::from_secs(10),
        )
        .expect("the leaf's NIFs use the VM's term codec");
    assert_eq!(answer.as_str(), "ok");
    let _ = vm.stop_blocking();
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn live_leaf_cdylib_reloads_across_three_generations_with_safe_allocator_and_layout_gating() {
    let tmp = tempfile::Builder::new()
        .prefix("dreamvm-dev-leaf-test-")
        .tempdir()
        .expect("tempdir");
    // Cargo's per-target scratch directory persists across runs, so later runs
    // rebuild only the leaf and its wrapper rather than the whole runtime.
    let cache_root = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let project_root = cache_root.join("dev-probe-leaf-workspace/sample_project");
    let leaf_dir = project_root.join("native/dev_probe_leaf");
    std::fs::create_dir_all(leaf_dir.join("src")).expect("create leaf src");

    let dream_crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace crates dir");

    let cargo_toml = format!(
        r#"[package]
name = "dev_probe_leaf"
version = "0.1.0"
edition = "2024"

[dependencies]
dreamvm = {{ path = {:?} }}
rustler = {{ path = {:?} }}
"#,
        dream_crates_dir.join("dreamvm"),
        dream_crates_dir.join("dreamvm-rustler-shim"),
    );
    std::fs::write(leaf_dir.join("Cargo.toml"), cargo_toml).expect("write Cargo.toml");

    let write_leaf_src = |ret_val: i64, delta: i64, extra_field: bool| {
        let (extra_decl, extra_init) = if extra_field {
            (
                "    pub currency_code: u32,\n",
                "        currency_code: 978,\n",
            )
        } else {
            ("", "")
        };
        let src = format!(
            r#"#![forbid(unsafe_code)]

use std::sync::atomic::{{AtomicI64, Ordering}};

use dreamvm::bif::{{BifEnv, BifErr, BifFailure, BifRet, BifVal, ExceptionClass, bif}};
use dreamvm::codec::raw::TermSink;
use dreamvm::codec::{{Decode, DecodeError, Encode}};
use dreamvm::dev::ReloadableService;
use dreamvm::resources::{{Resource, ResourceError, resource}};

#[resource(name = "dev_probe_counter")]
pub struct DevProbeCounter {{
    pub count: AtomicI64,
{extra_decl}}}

#[derive(Encode, Decode, ReloadableService)]
#[reload_service(name = "dev_probe_svc", migrate = true)]
pub struct DevProbeSvc {{
    pub base: i64,
{extra_decl}}}

pub struct RustlerProbeCounter {{
    pub count: AtomicI64,
{extra_decl}}}

#[rustler::resource_impl(name = "rustler_probe_counter")]
impl rustler::Resource for RustlerProbeCounter {{}}

#[rustler::nif]
fn rl_make_counter(init: i64) -> rustler::ResourceArc<RustlerProbeCounter> {{
    rustler::ResourceArc::new(RustlerProbeCounter {{
        count: AtomicI64::new(init),
{extra_init}    }})
}}

#[rustler::nif]
fn rl_bump_counter(res: rustler::ResourceArc<RustlerProbeCounter>) -> i64 {{
    res.count.fetch_add({delta}, Ordering::SeqCst) + {delta}
}}

#[rustler::nif]
fn rl_serialize<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> rustler::Binary<'a> {{
    term.to_binary().release(env)
}}

#[rustler::nif(schedule = "DirtyCpu")]
fn rl_serialize_dirty<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> rustler::Binary<'a> {{
    term.to_binary().release(env)
}}

#[rustler::nif]
fn rl_deserialize<'a>(env: rustler::Env<'a>, etf: rustler::Binary<'a>) -> Option<rustler::Term<'a>> {{
    env.binary_to_term(etf.as_slice()).map(|(term, _)| term)
}}

rustler::init!("Elixir.DevProbeRustlerNif");

#[bif(raw, module = "dev_probe_mod", name = "make_counter", arity = 1)]
fn make_counter<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {{
    let Ok(init) = env.decode::<i64>(args[0]) else {{
        return BifRet::err(BifErr::BadArg);
    }};
    let res = Resource::new(DevProbeCounter {{
        count: AtomicI64::new(init),
{extra_init}    }});
    let Ok(val) = env.encode(&res) else {{
        return BifRet::err(BifErr::SystemLimit);
    }};
    BifRet::ok(val)
}}

#[bif(raw, module = "dev_probe_mod", name = "bump_counter", arity = 1)]
fn bump_counter<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {{
    match env.decode::<Resource<DevProbeCounter>>(args[0]) {{
        Ok(res) => {{
            let updated = res
                .with_value(|c| c.count.fetch_add({delta}, Ordering::SeqCst) + {delta})
                .unwrap_or(-999);
            let val = env.encode(&updated).expect("encode int");
            BifRet::ok(val)
        }}
        Err(DecodeError::Resource(ResourceError::StaleDevResource {{
            old_gen,
            new_gen,
            ..
        }})) => {{
            // Encode negative sentinel -(old_gen * 100 + new_gen) proving StaleDevResource fired cleanly!
            let code = -(i64::from(old_gen) * 100 + i64::from(new_gen));
            let val = env.encode(&code).expect("encode stale code");
            BifRet::ok(val)
        }}
        Err(_) => BifRet::err(BifErr::BadArg),
    }}
}}

#[bif(raw, module = "dev_probe_mod", arity = 2)]
fn raise<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> Result<BifVal<'call>, BifFailure<'call>> {{
    let class: String = env.decode(args[0])?;
    Err(BifFailure::Raise {{ class: ExceptionClass::from_class_str(&class), reason: args[1] }})
}}

#[bif(raw, module = "dev_probe_mod", name = "compute", arity = 0)]
fn compute<'call>(
    env: &mut BifEnv<'_, 'call>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {{
    // Exercise alloc, alloc_zeroed, realloc, and dealloc through DevHostProxyAlloc!
    let zeroed = vec![0_u8; 512];
    assert!(zeroed.iter().all(|&b| b == 0));
    let mut heap_vec = Vec::with_capacity(4);
    for i in 0..64_i64 {{
        heap_vec.push(format!("gen-item-{{i}}"));
    }}
    let bonus = if heap_vec.len() == 64 {{ 0_i64 }} else {{ -1_i64 }};
    let answer: i64 = {ret_val} + bonus;
    let val = env.encode(&answer).expect("encode small int");
    BifRet::ok(val)
}}
"#
        );
        std::fs::write(leaf_dir.join("src/lib.rs"), src).expect("write lib.rs");
    };

    let work_dir = cache_root.join("dev-probe-leaf-workspace/work");
    let target_dir = cache_root.join("dev-probe-leaf-cache");
    let registry = rustler::__private::dev_reload_registry(tmp.path().join("generations"));

    // Pre-`dlopen` check: a corrupted or non-stamped `.so` on disk is rejected BEFORE `dlopen`!
    let corrupt_so = tmp.path().join("corrupt_unstamped.so");
    std::fs::write(&corrupt_so, b"\x7fELF\x02\x01\x01\0corrupt-no-abi-stamp").unwrap();
    let pre_err = registry
        .load_crate_generation("corrupt_pkg", &corrupt_so)
        .expect_err("unstamped disk file must be rejected before dlopen");
    assert!(
        pre_err.to_string().contains("ABI"),
        "expected pre-dlopen ABI stamp rejection, got: {pre_err}"
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = EtsRegistry::new();
    let shared_cold = SharedColdResourceTable::new();
    let mut persistent_owner = RegionOwner::with_capacity(512, 64);

    let call_compute = |slot: usize, owner: &mut RegionOwner| -> i64 {
        let (val, _) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                env.meta.resources = &shared_cold;
                let ret = CoreBifRegistry::call(slot, &mut env, &[]);
                ret.into_result()
                    .expect("BIF returned ok")
                    .raw(dreamvm_core_bif::BIF_RAW)
                    .as_small()
                    .expect("small integer")
            })
            .expect("with_bif_ctx");
        val
    };

    // Generation 1: returns 101, allocates live DevProbeCounter(41) AND RustlerProbeCounter(41)!
    write_leaf_src(101, 0, false);
    let leaves = discover_leaf_rust_crates(&project_root).expect("discover leaf crates");
    assert_eq!(leaves.len(), 1);
    let cdylib_g1 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
        .expect("build gen 1 cdylib");
    let rep1 = registry
        .load_crate_generation("dev_probe_leaf", &cdylib_g1)
        .expect("load gen 1");
    assert_eq!(rep1.dylib_gen, 1);
    let slot = CoreBifRegistry::resolve_by_names_checked("dev_probe_mod", "compute", 0, true)
        .expect("dev_probe_mod:compute/0 registered");
    let make_slot =
        CoreBifRegistry::resolve_by_names_checked("dev_probe_mod", "make_counter", 1, true)
            .expect("make_counter/1 registered");
    let bump_slot =
        CoreBifRegistry::resolve_by_names_checked("dev_probe_mod", "bump_counter", 1, true)
            .expect("bump_counter/1 registered");
    assert_eq!(call_compute(slot, &mut persistent_owner), 101);

    let raise_slot = CoreBifRegistry::resolve_by_names_checked("dev_probe_mod", "raise", 2, true)
        .expect("raise/2 registered");
    use dreamvm_core_bif::yielding::{BifColdOutcome, ExcClass, take_pending_cold_outcome};
    for (name, expected) in [
        ("error", ExcClass::Error),
        ("exit", ExcClass::Exit),
        ("throw", ExcClass::Throw),
    ] {
        persistent_owner.with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let name = env.ctx.try_binary(name.as_bytes()).expect("encode class");
            let reason = env.ctx.brand_raw(RawWord::small(42));
            assert!(CoreBifRegistry::call(raise_slot, &mut env, &[name, reason]).is_cold_outcome());
            let cold = take_pending_cold_outcome().expect("host received the leaf exception");
            assert!(matches!(*cold, BifColdOutcome::Exception { class, reason_raw, is_nif_error: false }
                if class == expected && reason_raw.as_small() == Some(42)));
        }).expect("BIF context");
    }

    // Mint a live `CoreResource<DevProbeCounter>` handle on `persistent_owner` + `shared_cold` in Gen 1!
    let (live_sdk_handle_raw, _) = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let init_arg = [env.ctx.brand_raw(RawWord::small(41))];
            CoreBifRegistry::call(make_slot, &mut env, &init_arg)
                .into_result()
                .expect("make_counter(41) ok")
                .raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("with_bif_ctx");
    let read_g1 = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let arg = [env.ctx.brand_raw(live_sdk_handle_raw)];
            CoreBifRegistry::call(bump_slot, &mut env, &arg)
                .into_result()
                .expect("bump_counter in gen 1")
                .raw(dreamvm_core_bif::BIF_RAW)
                .as_small()
                .unwrap()
        })
        .unwrap()
        .0;
    assert_eq!(read_g1, 41);

    // Also attach a real `CoreVmRustlerAdapter` on the SAME `atoms` + `shared_cold` and mint a live
    // `rustler::ResourceArc<RustlerProbeCounter>`(41) in Gen 1!
    let rustler_lease = attach_core_rustler_vm(
        shared_cold.table_id(),
        CoreVmRustlerCallbacks {
            atoms: Arc::clone(&atoms),
            resources: shared_cold.clone(),
            is_alive: Arc::new(|_| true),
            whereis: Arc::new(|_| None),
            send_slab: Arc::new(|_, _| true),
            dirty_done: Arc::new(|_| true),
            active_export: Arc::new(|_, _, _| false),
            make_export_stub: Arc::new(|_, _, _| ()),
            local_node: Arc::new(|| "nonode@nohost".to_owned()),
            nodes: Arc::new(NodeIdentityTable::new()),
            dev_reload_enabled: Arc::new(|| true),
            local_funs: None,
            allow_nif_upgrade_bypass: Arc::new(|| true),
        },
    )
    .expect("rustler runtime adapter linked");
    assert_eq!(
        rustler_lease.on_module_load(
            "Elixir.DevProbeRustlerNif",
            RawWord::pid(1, 0),
            &mut persistent_owner,
            RawWord::small(0),
            false,
        ),
        Some(Ok(()))
    );
    let rl_make_slot = CoreBifRegistry::resolve_nif_stub_by_names(
        "Elixir.DevProbeRustlerNif",
        "rl_make_counter",
        1,
    )
    .expect("rl_make_counter/1 registered");
    let rl_bump_slot = CoreBifRegistry::resolve_nif_stub_by_names(
        "Elixir.DevProbeRustlerNif",
        "rl_bump_counter",
        1,
    )
    .expect("rl_bump_counter/1 registered");
    let (live_rl_handle_raw, _) = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let init_arg = [env.ctx.brand_raw(RawWord::small(41))];
            CoreBifRegistry::call(rl_make_slot, &mut env, &init_arg)
                .into_result()
                .expect("rl_make_counter(41) ok")
                .raw(dreamvm_core_bif::BIF_RAW)
        })
        .unwrap();

    // Also verify a mismatched expected AbiStamp refuses to load BEFORE executing!
    let mut wrong_stamp = AbiStamp::HOST;
    wrong_stamp.core_word_digest[0] ^= 0x55;
    let strict_reg =
        DevReloadRegistry::with_expected_stamp(tmp.path().join("bad-gen"), wrong_stamp);
    let refused = strict_reg
        .load_crate_generation("dev_probe_leaf", &cdylib_g1)
        .expect_err("mismatched AbiStamp must refuse");
    assert!(
        refused.to_string().contains("ABI"),
        "unexpected error: {refused}"
    );

    // Generation 2: logic changed (101 -> 202, bump delta = +1), struct layouts UNCHANGED!
    // Recompiling produces a brand-new cdylib with brand-new TypeIds (`TypeId_gen2 != TypeId_gen1`)!
    write_leaf_src(202, 1, false);
    let cdylib_g2 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
        .expect("build gen 2 cdylib");
    let rep2 = registry
        .load_crate_generation("dev_probe_leaf", &cdylib_g2)
        .expect("load gen 2");
    assert_eq!(rep2.dylib_gen, 2);
    assert!(matches!(
        rep2.resource_actions.as_slice(),
        [ResourceReloadAction::QuarantinedStale { label, old_gen: 1, new_gen: 2, .. }]
            if label == "dev_probe_counter"
    ));
    assert!(matches!(
        rep2.service_actions.as_slice(),
        [ServiceReloadAction::KeepInPlace { service_name, new_gen: 2, .. }] if service_name == "dev_probe_svc"
    ));
    assert_eq!(call_compute(slot, &mut persistent_owner), 202);

    // Re-bind Rustler module for Gen 2 (`predecessor_has_nif = true` succeeds under dev_reload!).
    assert_eq!(
        rustler_lease.on_module_load(
            "Elixir.DevProbeRustlerNif",
            RawWord::pid(1, 0),
            &mut persistent_owner,
            RawWord::small(0),
            true,
        ),
        Some(Ok(()))
    );

    #[cfg(feature = "beam-std")]
    check_leaf_term_codec_in_a_vm();

    // Sound cross-`cdylib` quarantine: Gen 2 safely quarantines Gen 1 opaque handles (`TypeId`
    // differs across distinct `dlopen` images) with structured `StaleDevResource` instead of
    // performing an unsound raw pointer cast across `#[repr(Rust)]` compilations.
    let stale_sdk_g2 = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let arg = [env.ctx.brand_raw(live_sdk_handle_raw)];
            CoreBifRegistry::call(bump_slot, &mut env, &arg)
                .into_result()
                .expect("bump_counter returns sentinel for StaleDevResource")
                .raw(dreamvm_core_bif::BIF_RAW)
                .as_small()
                .unwrap()
        })
        .unwrap()
        .0;
    assert_eq!(
        stale_sdk_g2, -102,
        "Gen 2 must quarantine Gen 1 SDK Resource<DevProbeCounter> with StaleDevResource {{ old_gen: 1, new_gen: 2 }} (-102)"
    );

    let rl_stale_g2 = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let arg = [env.ctx.brand_raw(live_rl_handle_raw)];
            CoreBifRegistry::call(rl_bump_slot, &mut env, &arg).is_err()
        })
        .unwrap()
        .0;
    assert!(
        rl_stale_g2,
        "Gen 2 Rustler NIF must reject stale Gen 1 ResourceArc with {{stale_dev_resource, ...}} exception"
    );

    // Generation 3: struct layout CHANGED (+ currency_code: u32)!
    write_leaf_src(303, 10, true);
    let cdylib_g3 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
        .expect("build gen 3 cdylib");
    let rep3 = registry
        .load_crate_generation("dev_probe_leaf", &cdylib_g3)
        .expect("load gen 3");
    assert_eq!(rep3.dylib_gen, 3);
    assert!(matches!(
        rep3.resource_actions.as_slice(),
        [ResourceReloadAction::QuarantinedStale { label, old_gen: 2, new_gen: 3, .. }]
            if label == "dev_probe_counter"
    ));
    assert!(matches!(
        rep3.service_actions.as_slice(),
        [ServiceReloadAction::MigrateAtTurnBoundary { service_name, old_gen: 2, new_gen: 3, .. }]
            if service_name == "dev_probe_svc"
    ));
    assert_eq!(call_compute(slot, &mut persistent_owner), 303);
    assert_eq!(
        rustler_lease.on_module_load(
            "Elixir.DevProbeRustlerNif",
            RawWord::pid(1, 0),
            &mut persistent_owner,
            RawWord::small(0),
            true,
        ),
        Some(Ok(()))
    );

    // CRITICAL P0-1 STALE REFUSAL PROOF: Gen 3 refuses the Gen 1 handles WITHOUT dereferencing!
    let stale_sdk_g3 = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let arg = [env.ctx.brand_raw(live_sdk_handle_raw)];
            CoreBifRegistry::call(bump_slot, &mut env, &arg)
                .into_result()
                .expect("bump_counter returns sentinel for StaleDevResource")
                .raw(dreamvm_core_bif::BIF_RAW)
                .as_small()
                .unwrap()
        })
        .unwrap()
        .0;
    assert_eq!(
        stale_sdk_g3, -103,
        "Gen 3 must report StaleDevResource {{ old_gen: 1, new_gen: 3 }} (-103)"
    );

    let rl_stale_err = persistent_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_cold;
            let arg = [env.ctx.brand_raw(live_rl_handle_raw)];
            CoreBifRegistry::call(rl_bump_slot, &mut env, &arg).is_err()
        })
        .unwrap()
        .0;
    assert!(
        rl_stale_err,
        "Gen 3 Rustler NIF must reject stale Gen 1 ResourceArc with {{stale_dev_resource, ...}} exception"
    );

    let info = registry.loaded_crates();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].current_gen, 3);
    assert_eq!(info[0].retained_generations, 3);
    assert!(info[0].total_pinned_bytes > 0);

    // Two loads of one crate at once on one registry take distinct
    // generations, and history ends at the later one.
    let mut concurrent: Vec<u32> = std::thread::scope(|scope| {
        let loads: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    registry
                        .load_crate_generation("dev_probe_leaf", &cdylib_g3)
                        .expect("concurrent load")
                        .dylib_gen
                })
            })
            .collect();
        loads.into_iter().map(|load| load.join().unwrap()).collect()
    });
    concurrent.sort_unstable();
    assert_eq!(concurrent, [4, 5]);
    let info = registry.loaded_crates();
    assert_eq!((info[0].current_gen, info[0].retained_generations), (5, 5));
}

#[cfg(unix)]
#[test]
fn scm_rights_listener_handoff_preserves_waiting_and_new_connections() {
    use std::os::unix::net::UnixStream;

    let orig_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral tcp");
    let bound_addr = orig_listener.local_addr().expect("local addr");

    let mut client1 = TcpStream::connect(bound_addr).expect("client1 connects");
    client1
        .write_all(b"from-gen1-queue")
        .expect("write client1");

    let (tx, rx) = UnixStream::pair().expect("unix stream pair");
    dreamvm_host_runtime::dev_reload::send_listener_scm_rights(
        &tx,
        &orig_listener,
        &bound_addr.to_string(),
    )
    .expect("send SCM_RIGHTS");
    drop(orig_listener);

    let (label, inherited_listener) =
        dreamvm_host_runtime::dev_reload::recv_listener_scm_rights(&rx).expect("recv SCM_RIGHTS");
    assert_eq!(label, bound_addr.to_string());
    let fd_flags = rustix::io::fcntl_getfd(&inherited_listener).expect("fcntl_getfd");
    assert!(
        fd_flags.contains(rustix::io::FdFlags::CLOEXEC),
        "SCM_RIGHTS received listener must have FD_CLOEXEC set"
    );

    let mut client2 =
        TcpStream::connect(bound_addr).expect("client2 connects without ECONNREFUSED");
    client2.write_all(b"from-gen2-live").expect("write client2");

    let (mut s1, _) = inherited_listener.accept().expect("accept client1");
    let mut buf1 = [0u8; 15];
    s1.read_exact(&mut buf1).expect("read client1");
    assert_eq!(&buf1, b"from-gen1-queue");

    let (mut s2, _) = inherited_listener.accept().expect("accept client2");
    let mut buf2 = [0u8; 14];
    s2.read_exact(&mut buf2).expect("read client2");
    assert_eq!(&buf2, b"from-gen2-live");
}
