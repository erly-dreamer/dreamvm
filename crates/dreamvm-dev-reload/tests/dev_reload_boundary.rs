#![forbid(unsafe_code)]

//! End-to-end verification of `dreamvm-dev-reload` (`ADR 0066`):
//! - Static audit proving `dlclose` is absent and `dlopen_ffi.rs` stays `< 150` lines,
//! - `64 B` `.dreamvm_abi_stamp` byte-exact verification before execution,
//! - `RustlerPrecompiled` ELF symbol detection and `:force_build` remediation diagnostic,
//! - Live Cargo leaf crate `build_dev_leaf_cdylib` + `RTLD_NODELETE` Gen 1 -> Gen 2 -> Gen 3
//!   hot-reload (`CoreBifRegistry` in-place slot update, `DevHostProxyAlloc` cross-boundary heap
//!   allocation/drop, unchanged-layout survival, and changed-layout quarantine/migration), and
//! - POSIX `SCM_RIGHTS` TCP listener handoff with zero `ECONNREFUSED`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistry};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_dev_reload::{
    AbiStamp, AbiStampMismatch, DevReloadRegistry, ForeignNifClassification,
    PrecompiledNifDiagnostic, ResourceReloadAction, ServiceReloadAction, build_dev_leaf_cdylib,
    classify_nif_artifact, discover_leaf_rust_crates,
};

#[test]
fn dlopen_module_stays_under_150_lines_and_forbids_dlclose() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    let dlopen_src = std::fs::read_to_string(src_dir.join("dlopen_ffi.rs"))
        .expect("read crates/dreamvm-dev-reload/src/dlopen_ffi.rs");
    let line_count = dlopen_src.lines().count();
    assert!(
        line_count < 150,
        "ADR 0066 bounds dlopen_ffi.rs to < 150 lines, found {line_count}"
    );
    assert!(
        dlopen_src.contains("RTLD_NODELETE"),
        "dlopen_ffi.rs must pin loaded generations with RTLD_NODELETE"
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
        Err(AbiStampMismatch::TargetOrProfileMismatch)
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
    assert!(
        rendered.contains("config :rustler_precompiled, :force_build, explorer: true"),
        "expected exact force_build snippet, got:\n{rendered}"
    );
    assert!(rendered.contains("[f]"));
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn live_leaf_cdylib_reloads_across_three_generations_with_safe_allocator_and_layout_gating() {
    let tmp = tempfile::Builder::new()
        .prefix("dreamvm-dev-leaf-test-")
        .tempdir()
        .expect("tempdir");
    let project_root = tmp.path().join("sample_project");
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
dreamvm-native = {{ path = {:?} }}
"#,
        dream_crates_dir.join("dreamvm-native")
    );
    std::fs::write(leaf_dir.join("Cargo.toml"), cargo_toml).expect("write Cargo.toml");

    let write_leaf_src = |ret_val: i64, extra_field: bool| {
        let extra = if extra_field {
            "    pub currency_code: u32,\n"
        } else {
            ""
        };
        let src = format!(
            r#"#![forbid(unsafe_code)]

use dreamvm_native::bif::{{BifRet, BifVal, CoreBifEnv, bif}};
use dreamvm_native::codec::{{Decode, Encode, encode_to_bif_ctx}};
use dreamvm_native::process::Service;
use dreamvm_native::resources::resource;

#[resource(name = "dev_probe_counter")]
pub struct DevProbeCounter {{
    pub count: u64,
{extra}}}

#[derive(Encode, Decode, Service)]
#[service(name = "dev_probe_svc", migrate = true)]
pub struct DevProbeSvc {{
    pub base: i64,
{extra}}}

#[bif(module = "dev_probe_mod", name = "compute", arity = 0)]
fn compute<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {{
    // Allocate and drop a heap String + Vec inside the cdylib to prove DevHostProxyAlloc safety!
    let mut heap_vec = Vec::with_capacity(64);
    for i in 0..32_i64 {{
        heap_vec.push(format!("gen-item-{{i}}"));
    }}
    let bonus = if heap_vec.len() == 32 {{ 0_i64 }} else {{ -1_i64 }};
    let answer: i64 = {ret_val} + bonus;
    let val = encode_to_bif_ctx(&answer, env.ctx, env.atoms).expect("encode small int");
    BifRet::ok(val)
}}
"#
        );
        std::fs::write(leaf_dir.join("src/lib.rs"), src).expect("write lib.rs");
    };

    let work_dir = tmp.path().join("work");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| tmp.path().join("target"))
        .join("dev-probe-leaf-cache");
    let registry = DevReloadRegistry::new(tmp.path().join("generations"));

    let call_compute = |slot: usize| -> i64 {
        let atoms = AtomTable::new();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(256, 64);
        let (val, _) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let ret = CoreBifRegistry::call(slot, &mut env, &[]);
                ret.into_result()
                    .expect("BIF returned ok")
                    .raw()
                    .as_small()
                    .expect("small integer")
            })
            .expect("with_bif_ctx");
        val
    };

    // Generation 1: returns 101.
    write_leaf_src(101, false);
    let leaves = discover_leaf_rust_crates(&project_root);
    assert_eq!(leaves.len(), 1);
    let cdylib_g1 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
        .expect("build gen 1 cdylib");
    let rep1 = registry
        .load_crate_generation("dev_probe_leaf", &cdylib_g1)
        .expect("load gen 1");
    assert_eq!(rep1.dylib_gen, 1);
    let slot = CoreBifRegistry::resolve_by_names("dev_probe_mod", "compute", 0)
        .expect("dev_probe_mod:compute/0 registered");
    assert_eq!(call_compute(slot), 101);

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

    // Generation 2: logic changed (101 -> 202), struct layouts UNCHANGED!
    write_leaf_src(202, false);
    let cdylib_g2 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
        .expect("build gen 2 cdylib");
    let rep2 = registry
        .load_crate_generation("dev_probe_leaf", &cdylib_g2)
        .expect("load gen 2");
    assert_eq!(rep2.dylib_gen, 2);
    assert!(matches!(
        rep2.resource_actions.as_slice(),
        [ResourceReloadAction::Preserved { label, new_gen: 2, .. }] if label == "dev_probe_counter"
    ));
    assert!(matches!(
        rep2.service_actions.as_slice(),
        [ServiceReloadAction::KeepInPlace { service_name, new_gen: 2, .. }] if service_name == "dev_probe_svc"
    ));
    assert_eq!(call_compute(slot), 202);

    // Generation 3: struct layout CHANGED (+ currency_code: u32)!
    write_leaf_src(303, true);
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
    assert_eq!(call_compute(slot), 303);

    let info = registry.loaded_crates();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].current_gen, 3);
    assert_eq!(info[0].retained_generations, 3);
    assert!(info[0].total_pinned_bytes > 0);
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
    dreamvm_dev_reload::send_listener_scm_rights(&tx, &orig_listener, &bound_addr.to_string())
        .expect("send SCM_RIGHTS");
    drop(orig_listener);

    let (label, inherited_listener) =
        dreamvm_dev_reload::recv_listener_scm_rights(&rx).expect("recv SCM_RIGHTS");
    assert_eq!(label, bound_addr.to_string());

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
