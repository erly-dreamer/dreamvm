//! Public embedding coverage for runtime bundles, application bundles, and VM isolation.

#![cfg(feature = "beam-std")]

use std::io::{Cursor, Write};
use std::time::Duration;

use dreamvm_host_runtime::{
    ApplicationBundle, EmbeddedApplication, RuntimeBundle, ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn build_zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let opts = zip::write::FileOptions::default().unix_permissions(0o644);
        for &(path, contents) in entries {
            zip.start_file(path, opts).expect("start zip entry");
            zip.write_all(contents).expect("write zip entry");
        }
        zip.finish().expect("finish zip archive");
    }
    archive
}

fn build_app_archive(name: &str, version: &str, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|(p, _)| *p);
    let mut index = format!("DREAM_APPLICATION_BUNDLE_V1\nname={name}\nversion={version}\n");
    for (path, bytes) in &sorted {
        index.push_str(&format!(
            "file={path}\t{}\t644\t{}\n",
            bytes.len(),
            sha256_hex(bytes)
        ));
    }
    let mut all = Vec::with_capacity(sorted.len() + 1);
    all.push((".dreamvm/index", index.as_bytes()));
    all.extend_from_slice(&sorted);
    build_zip_archive(&all)
}

/// `lib/<app>/ebin/*` from an installed runtime's `lib`, for `apps` whose
/// directory names start with each name.
fn runtime_zip(lib: &std::path::Path, apps: &[&str]) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for entry in std::fs::read_dir(lib).expect("runtime lib dir").flatten() {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let wanted = apps.iter().any(|app| {
            dir_name == *app
                || dir_name
                    .strip_prefix(app)
                    .is_some_and(|v| v.starts_with('-'))
        });
        if !wanted {
            continue;
        }
        let ebin = entry.path().join("ebin");
        for file in std::fs::read_dir(&ebin).expect("ebin").flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(file.path()).expect("ebin file");
            files.push((format!("lib/{dir_name}/ebin/{name}"), bytes));
        }
    }
    let entries: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect();
    build_zip_archive(&entries)
}

fn otp_lib() -> std::path::PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP")
        .root()
        .join("lib")
}

fn running_applications(vm: &Vm) -> Vec<String> {
    let running: Vec<(Atom, OwnedTerm, OwnedTerm)> = vm
        .node()
        .eval_blocking::<_>(
            "application",
            "which_applications",
            (),
            Duration::from_secs(5),
        )
        .expect("application controller answers");
    running
        .into_iter()
        .map(|(app, _, _)| app.as_str().to_owned())
        .collect()
}

#[test]
fn the_otp_profile_starts_kernel_and_stdlib_and_loads_bundled_code() {
    let mod_bytes = dreamvm_test_support::fixtures::fixture_bytes("bundle_calc");
    let app_file = br#"{application, bundle_app, [
        {description, "bundled test app"},
        {vsn, "0.1.0"},
        {modules, [bundle_calc]},
        {registered, []},
        {applications, [kernel, stdlib]}
    ]}."#;
    let app_zip = build_app_archive(
        "bundle_app",
        "0.1.0",
        &[
            ("ebin/bundle_app.app", app_file),
            ("ebin/bundle_calc.beam", mod_bytes),
        ],
    );
    let app = EmbeddedApplication::from_zip_bytes("bundle_app", "0.1.0", app_zip)
        .expect("valid EmbeddedApplication");
    let app_bundle = ApplicationBundle::new(vec![app]).expect("valid ApplicationBundle");
    let runtime = RuntimeBundle::otp(
        runtime_zip(&otp_lib(), &["erts", "kernel", "stdlib"]),
        app_bundle,
    )
    .expect("valid RuntimeBundle");

    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))
        .expect("start VM with RuntimeBundle");
    let running = running_applications(&vm);
    assert!(running.iter().any(|a| a == "kernel"), "{running:?}");
    assert!(running.iter().any(|a| a == "stdlib"), "{running:?}");
    // Bundled applications stay load-only unless named.
    assert!(!running.iter().any(|a| a == "bundle_app"), "{running:?}");
    let tripled: i64 = vm
        .node()
        .eval_blocking("bundle_calc", "triple", [14_i64], Duration::from_secs(2))
        .expect("autoload bundled module from RuntimeBundle");
    assert_eq!(tripled, 42);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn the_elixir_profile_also_starts_elixir() {
    let elixir = dreamvm_test_toolchain::ElixirInstallation::discover().expect("pinned Elixir");
    let runtime = RuntimeBundle::elixir(
        runtime_zip(&otp_lib(), &["erts", "kernel", "stdlib", "compiler"]),
        runtime_zip(&elixir.root().join("lib"), &["elixir"]),
        ApplicationBundle::new(Vec::new()).expect("empty bundle"),
    )
    .expect("valid RuntimeBundle");
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))
        .expect("start VM with the elixir profile");
    let running = running_applications(&vm);
    assert!(running.iter().any(|a| a == "kernel"), "{running:?}");
    assert!(running.iter().any(|a| a == "stdlib"), "{running:?}");
    assert!(running.iter().any(|a| a == "elixir"), "{running:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn the_minimal_profile_starts_nothing() {
    let runtime = RuntimeBundle::minimal(ApplicationBundle::new(Vec::new()).expect("empty"));
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime)).expect("VM boots");
    let controller: Atom = vm
        .node()
        .eval_blocking(
            "erlang",
            "whereis",
            &[atom("application_controller")],
            Duration::from_secs(5),
        )
        .expect("whereis answers");
    assert_eq!(controller, atom("undefined"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn beam_bytes_boots_are_isolated_per_vm() {
    // One module name, `iso_probe`, whose `val/0` answers 101 in one and 202 in
    // the other.
    let bytes_a = dreamvm_test_support::fixtures::fixture_bytes("iso_probe_a").to_vec();
    let bytes_b = dreamvm_test_support::fixtures::fixture_bytes("iso_probe_b").to_vec();

    let vm_a = Vm::start_blocking(VmConfig::new().with_beam_bytes(bytes_a)).expect("boot vm_a");
    let vm_b = Vm::start_blocking(VmConfig::new().with_beam_bytes(bytes_b)).expect("boot vm_b");

    let val_a: i64 = vm_a
        .node()
        .eval_blocking("iso_probe", "val", &[] as &[i64], Duration::from_secs(2))
        .expect("eval on vm_a");
    let val_b: i64 = vm_b
        .node()
        .eval_blocking("iso_probe", "val", &[] as &[i64], Duration::from_secs(2))
        .expect("eval on vm_b");

    assert_eq!(val_a, 101);
    assert_eq!(val_b, 202);
    assert_eq!(vm_a.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(vm_b.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn code_server_loads_from_disk_embedded_primary_and_cold_ez_paths() {
    use std::process::Command;

    use dreamvm_core_code::CodePath;
    use dreamvm_host_runtime::core_vm::{ExecOutcome, InitArg, VmIsolate};
    use erly_etf::Term;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    otp.require_canonical_beam().expect("canonical OTP");
    let scratch = tempfile::tempdir().expect("test directory");
    let source = scratch.path().join("archive_code_probe.erl");
    std::fs::write(
        &source,
        r#"
-module(archive_code_probe).
-export([await_boot/0, check/1]).
await_boot() ->
    case init:notify_when_started(self()) of
        started -> ok;
        ok -> init:wait_until_started()
    end.
check(Dir) ->
    false = erlang:module_loaded(bundle_calc),
    false = code:is_loaded(bundle_calc),
    {ok, Files} = erl_prim_loader:list_dir(Dir),
    true = lists:member("bundle_calc.beam", Files),
    BeamPath = filename:join(Dir, "bundle_calc.beam"),
    {ok, Bin} = erl_prim_loader:read_file(BeamPath),
    {ok, Info} = erl_prim_loader:read_file_info(BeamPath),
    regular = element(3, Info),
    true = byte_size(Bin) > 0,
    AppPath = filename:join(Dir, "bundle_app.app"),
    AppPath = code:where_is_file("bundle_app.app"),
    ok = application:load(bundle_app),
    42 = bundle_calc:triple(14),
    {file, BeamPath} = code:is_loaded(bundle_calc),
    ok = application:unload(bundle_app),
    true = code:delete(bundle_calc),
    true = code:soft_purge(bundle_calc),
    ok.
"#,
    )
    .expect("write code probe");
    let compiled = dreamvm_test_toolchain::output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(scratch.path())
            .arg(source),
        Duration::from_secs(5),
    );
    assert!(compiled.status.success(), "OTP compile: {:?}", compiled);

    let beam = dreamvm_test_support::fixtures::fixture_bytes("bundle_calc");
    let app = br#"{application, bundle_app, [{vsn, "0.1.0"}, {modules, [bundle_calc]},
                  {applications, [kernel, stdlib]}]}."#;
    let disk = scratch.path().join("disk/ebin");
    std::fs::create_dir_all(&disk).unwrap();
    std::fs::write(disk.join("bundle_calc.beam"), beam).unwrap();
    std::fs::write(disk.join("bundle_app.app"), app).unwrap();

    let embedded = EmbeddedApplication::from_zip_bytes(
        "bundle_app",
        "0.1.0",
        build_app_archive(
            "bundle_app",
            "0.1.0",
            &[
                ("ebin/bundle_calc.beam", beam),
                ("ebin/bundle_app.app", app),
            ],
        ),
    )
    .expect("embedded app");
    let embedded_path = embedded.ebin_dir();
    let bundle = ApplicationBundle::new(vec![embedded]).expect("app bundle");

    let zip = build_zip_archive(&[
        ("bundle_app-0.1.0/ebin/bundle_calc.beam", beam),
        ("bundle_app-0.1.0/ebin/bundle_app.app", app),
    ]);
    let primary = scratch.path().join("virtual.escript");
    let cold = scratch.path().join("bundle_app-0.1.0.ez");
    std::fs::write(&cold, &zip).unwrap();
    let primary_path = primary.join("bundle_app-0.1.0/ebin");
    let cold_path = cold.join("bundle_app-0.1.0/ebin");

    let base =
        CodePath::from_dirs(["erts", "kernel", "stdlib"].map(|app| otp.app_ebin(app).unwrap()));
    let mut vm = VmIsolate::new();
    vm.configure_code_path(base.clone());
    vm.load_file(scratch.path().join("archive_code_probe.beam"))
        .unwrap();
    let root = otp.root().to_string_lossy();
    let bindir = otp.root().join(format!(
        "erts-{}/bin",
        dreamvm_host_runtime::config_pins::PINNED_ERTS_VERSION,
    ));
    let boot = otp.root().join("bin/no_dot_erlang");
    let args = [
        "-root",
        &root,
        "-bindir",
        bindir.to_str().unwrap(),
        "-progname",
        "erl",
        "-boot",
        boot.to_str().unwrap(),
        "-noshell",
    ]
    .map(InitArg::from);
    vm.set_init_args(
        vec![("root".to_owned(), vec![vec![root.into_owned()]])],
        Vec::new(),
    );
    let boot_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let output = boot_log.clone();
    vm.set_host_writer(std::sync::Arc::new(move |_, bytes| {
        output.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }));
    vm.boot_through_init(&args).unwrap();
    let ok = ExecOutcome::Value(Term::Atom(atom("ok")));
    assert_eq!(
        vm.run_scheduled_etf("archive_code_probe", "await_boot", &[])
            .unwrap(),
        ok,
        "{}",
        String::from_utf8_lossy(&boot_log.lock().unwrap()),
    );
    assert!(vm.code_server().code_server_started());

    let as_path_term = |path: &std::path::Path| Term::List {
        elements: path
            .to_str()
            .unwrap()
            .chars()
            .map(|c| Term::from_u64(u64::from(c)))
            .collect(),
        tail: Box::new(Term::Nil),
    };
    let guest = scratch.path().join("guest");
    std::fs::create_dir(&guest).unwrap();
    assert_eq!(
        vm.run_scheduled_etf("code", "add_patha", &[as_path_term(&guest)])
            .unwrap(),
        ExecOutcome::Value(Term::Atom(atom("true"))),
    );
    let mut embedded = base.clone();
    bundle.install(&mut embedded);
    let mut primary_code = base.clone();
    primary_code.set_primary_archive(primary, zip);
    primary_code.add_pathz(&primary_path);
    for (dir, path) in [
        (disk.clone(), {
            let mut path = base.clone();
            path.add_pathz(disk);
            path
        }),
        (embedded_path, embedded),
        (primary_path, primary_code),
        (cold_path.clone(), {
            let mut path = base.clone();
            path.add_pathz(cold_path);
            path
        }),
    ] {
        vm.configure_code_path(path);
        assert_eq!(
            vm.run_scheduled_etf("archive_code_probe", "check", &[as_path_term(&dir)])
                .unwrap(),
            ok,
            "archive probe for {}",
            dir.display(),
        );
    }

    let guest_path = vm.run_scheduled_etf("code", "get_path", &[]).unwrap();
    assert!(matches!(&guest_path, ExecOutcome::Value(path)
        if erly_etf::expect_list_ref(path).unwrap().first() == Some(&as_path_term(&guest))));
    let loader_path = vm
        .run_scheduled_etf("erl_prim_loader", "get_path", &[])
        .unwrap();
    let mut rejected = base;
    rejected.add_pathz(scratch.path().join("missing/ebin"));
    vm.configure_code_path(rejected);
    assert_eq!(
        vm.run_scheduled_etf("code", "get_path", &[]).unwrap(),
        guest_path
    );
    assert_eq!(
        vm.run_scheduled_etf("erl_prim_loader", "get_path", &[])
            .unwrap(),
        loader_path
    );
    assert!(
        vm.code_path_handle()
            .read()
            .unwrap()
            .get_path()
            .contains(&cold.join("bundle_app-0.1.0/ebin"))
    );
}
