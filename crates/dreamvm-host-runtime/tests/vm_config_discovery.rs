//! Integration tests for `VmConfig::{with_otp, with_elixir, from_project_dir}`
//! and `scaled_deadline`.

#![cfg(all(feature = "beam-std", feature = "config"))]

use std::time::Duration;

use dreamvm_host_runtime::time::scaled_deadline;
use dreamvm_host_runtime::{ConfigError, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;

#[test]
fn vm_config_with_otp_boots_and_evaluates_stdlib() {
    let config = VmConfig::with_otp()
        .expect("VmConfig::with_otp must discover OTP via DREAMVM_OTP_ROOT or PATH")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with discovered OTP");
    let reversed: Vec<i64> = vm
        .node()
        .eval_blocking(
            "lists",
            "reverse",
            &[vec![1_i64, 2, 3]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("lists:reverse/1 succeeds");
    assert_eq!(reversed, vec![3, 2, 1]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_with_elixir_boots_and_evaluates_elixir_stdlib() {
    let config = VmConfig::with_elixir()
        .expect("VmConfig::with_elixir must discover OTP + Elixir")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with discovered Elixir");
    let args = [
        OwnedTerm::encode(&vec!["dream".to_owned(), "vm".to_owned()]).expect("encode list"),
        OwnedTerm::encode(&"-".to_owned()).expect("encode sep"),
    ];
    let joined: String = vm
        .node()
        .eval_blocking(
            "Elixir.Enum",
            "join",
            &args,
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("Enum.join/2 succeeds");
    assert_eq!(joined, "dream-vm");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_with_elixir_loads_the_public_dreamvm_elixir_modules_on_first_use() {
    let config = VmConfig::with_elixir()
        .expect("VmConfig::with_elixir must discover OTP + Elixir")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with discovered Elixir");
    let atom = |name: &str| OwnedTerm::encode(&erly_symbols::Atom::known(name)).expect("atom");
    let eval = |module: &str, function: &str, args: &[OwnedTerm]| -> OwnedTerm {
        vm.node()
            .eval_blocking(
                module,
                function,
                args,
                scaled_deadline(Duration::from_secs(5)),
            )
            .unwrap_or_else(|e| panic!("{module}:{function} failed: {e:?}"))
    };
    for module in [
        "Elixir.DreamVM",
        "Elixir.DreamVM.Native",
        "Elixir.DreamVM.Sim",
        "Elixir.DreamVM.Debug",
        "Elixir.DreamVM.Grain",
    ] {
        // Like Elixir's own modules, they are on the code path, not preloaded...
        let loaded = eval("code", "is_loaded", &[atom(module)]);
        assert_eq!(
            loaded.as_atom().map(|a| a.as_str().to_owned()).as_deref(),
            Some("false"),
            "{module} is preloaded"
        );
        // ...and the first call loads them.
        let name = eval(module, "module_info", &[atom("module")]);
        assert_eq!(
            name.as_atom().map(|a| a.as_str().to_owned()).as_deref(),
            Some(module)
        );
    }
    let exported: bool = vm
        .node()
        .eval_blocking(
            "erlang",
            "function_exported",
            &[
                atom("Elixir.DreamVM.Native"),
                atom("spawn_link"),
                OwnedTerm::encode(&3_i64).expect("arity"),
            ],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("erlang:function_exported/3 succeeds");
    assert!(exported, "DreamVM.Native.spawn_link/3 is not exported");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_from_project_dir_supports_native_none_and_otp_manifests() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("proj");
    let nested = repo.join("sub").join("dir");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Missing dreamvm.toml returns ConfigError::ProjectNotFound.
    let missing = VmConfig::from_project_dir(&nested);
    assert!(matches!(missing, Err(ConfigError::ProjectNotFound { .. })));

    // runtime = "none" boots pure native actor VM without BEAM roots.
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"native_demo\"\nruntime = \"none\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    let native_cfg = VmConfig::from_project_dir(&nested).expect("load native project");
    let native_vm = Vm::start_blocking(native_cfg).expect("start native VM");
    assert_eq!(native_vm.stop_blocking(), ShutdownOutcome::Drained);

    // runtime = "otp" discovers OTP and boots kernel + stdlib from nested subdir.
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"otp_demo\"\nruntime = \"otp\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    let otp_cfg = VmConfig::from_project_dir(&nested).expect("load otp project");
    let otp_vm = Vm::start_blocking(otp_cfg).expect("start otp VM");
    let len: i64 = otp_vm
        .node()
        .eval_blocking(
            "erlang",
            "length",
            &[vec![10_i64, 20, 30]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("erlang:length/1 succeeds");
    assert_eq!(len, 3);
    assert_eq!(otp_vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_from_project_applies_the_resolved_log_level_to_the_logger() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("proj");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let allows_debug = |manifest: &str| -> bool {
        std::fs::write(repo.join("dreamvm.toml"), manifest).unwrap();
        let config = VmConfig::from_project_dir(&repo).expect("load otp project");
        let vm = Vm::start_blocking(config).expect("start otp VM");
        let allowed: bool = vm
            .node()
            .eval_blocking(
                "logger",
                "allow",
                &[
                    erly_symbols::Atom::known("debug"),
                    erly_symbols::Atom::known("lists"),
                ],
                scaled_deadline(Duration::from_secs(5)),
            )
            .expect("logger:allow/2 succeeds");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        allowed
    };
    let base = "[project]\nname = \"log_demo\"\nruntime = \"otp\"\n\n[vm]\nschedulers = 1\n";
    assert!(!allows_debug(base), "OTP's default level is notice");
    assert!(
        allows_debug(&format!("{base}\n[logging]\nlevel = \"debug\"\n")),
        "the resolved level must reach the logger"
    );
}

#[test]
fn vm_config_honors_locked_local_override_standalone_dreamvm_config_and_malformed_manifest() {
    const LOCKED_SENTINEL: &str = "DREAMVM_CONFIG_DISCOVERY_LOCKED_CHILD";
    const STANDALONE_SENTINEL: &str = "DREAMVM_CONFIG_DISCOVERY_STANDALONE_CHILD";
    if let Some(repo_str) = std::env::var_os(LOCKED_SENTINEL) {
        let repo = std::path::PathBuf::from(repo_str);
        let cfg = VmConfig::from_project_dir(&repo).expect("DREAMVM_PROJECT_LOCKED=1 succeeds");
        let vm = Vm::start_blocking(cfg).expect("start locked native VM");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        return;
    }
    if let Some(sub_str) = std::env::var_os(STANDALONE_SENTINEL) {
        let sub = std::path::PathBuf::from(sub_str);
        let cfg =
            VmConfig::from_project_dir(&sub).expect("standalone DREAMVM_CONFIG ignores parent");
        let vm = Vm::start_blocking(cfg).expect("start standalone native VM");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("locked_proj");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"locked_demo\"\nruntime = \"none\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    // Malformed local override is ignored when DREAMVM_PROJECT_LOCKED=1:
    std::fs::write(repo.join("dreamvm.local.toml"), "broken_local = [\n").unwrap();

    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(&exe)
        .args([
            "--exact",
            "vm_config_honors_locked_local_override_standalone_dreamvm_config_and_malformed_manifest",
            "--nocapture",
        ])
        .env(LOCKED_SENTINEL, &repo)
        .env("DREAMVM_PROJECT_LOCKED", "1")
        .output()
        .expect("spawn locked child");
    assert!(
        out.status.success(),
        "locked child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Malformed `dreamvm.toml` in project dir fails loudly even under Rung 3 `DREAMVM_CONFIG`,
    // while explicit Rung 7 `DREAMVM_MANIFEST=/path/settings.toml` replaces the manifest:
    let broken_repo = tmp.path().join("broken_proj");
    let broken_sub = broken_repo.join("nested/sub");
    std::fs::create_dir_all(&broken_sub).unwrap();
    std::fs::create_dir_all(broken_repo.join(".git")).unwrap();
    std::fs::write(
        broken_repo.join("dreamvm.toml"),
        "[unknown_section]\nx = 1\n",
    )
    .unwrap();
    let res = VmConfig::from_project_dir(&broken_sub);
    assert!(matches!(res, Err(ConfigError::ProjectConfig(_))));

    let operator_cfg = tmp.path().join("settings.toml");
    std::fs::write(
        &operator_cfg,
        "[project]\nruntime = \"none\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    let out_overlay = std::process::Command::new(&exe)
        .args([
            "--exact",
            "vm_config_honors_locked_local_override_standalone_dreamvm_config_and_malformed_manifest",
            "--nocapture",
        ])
        .env(STANDALONE_SENTINEL, &broken_sub)
        .env("DREAMVM_CONFIG", &operator_cfg)
        .output()
        .expect("spawn overlay child");
    assert!(
        !out_overlay.status.success(),
        "DREAMVM_CONFIG overlay must still reject malformed base dreamvm.toml"
    );

    let out2 = std::process::Command::new(&exe)
        .args([
            "--exact",
            "vm_config_honors_locked_local_override_standalone_dreamvm_config_and_malformed_manifest",
            "--nocapture",
        ])
        .env(STANDALONE_SENTINEL, &broken_sub)
        .env("DREAMVM_MANIFEST", &operator_cfg)
        .output()
        .expect("spawn standalone child");
    assert!(
        out2.status.success(),
        "standalone DREAMVM_MANIFEST child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn vm_config_with_otp_and_elixir_honor_explicit_env_before_reading_malformed_manifest() {
    const CHILD_SENTINEL: &str = "DREAMVM_WITH_OTP_ELIXIR_ENV_PRECEDENCE_CHILD";
    if std::env::var_os(CHILD_SENTINEL).is_some() {
        let otp_cfg = VmConfig::with_otp()
            .expect("explicit DREAMVM_OTP_ROOT must succeed despite malformed dreamvm.toml")
            .schedulers(1);
        let otp_vm = Vm::start_blocking(otp_cfg).expect("start OTP VM");
        assert_eq!(otp_vm.stop_blocking(), ShutdownOutcome::Drained);

        let elx_cfg = VmConfig::with_elixir()
            .expect(
                "explicit DREAMVM_OTP_ROOT + DREAMVM_ELIXIR_ROOT must succeed despite malformed dreamvm.toml",
            )
            .schedulers(1);
        let elx_vm = Vm::start_blocking(elx_cfg).expect("start Elixir VM");
        assert_eq!(elx_vm.stop_blocking(), ShutdownOutcome::Drained);
        return;
    }

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let elixir = dreamvm_test_toolchain::ElixirInstallation::discover().expect("discover Elixir");
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join("dreamvm.toml"), "broken_toml = [unclosed\n").unwrap();

    let exe = std::env::current_exe().expect("test binary");
    let out = std::process::Command::new(exe)
        .current_dir(tmp.path())
        .args([
            "--exact",
            "vm_config_with_otp_and_elixir_honor_explicit_env_before_reading_malformed_manifest",
            "--nocapture",
        ])
        .env(CHILD_SENTINEL, "1")
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_ELIXIR_ROOT", elixir.root())
        .output()
        .expect("spawn child");
    assert!(
        out.status.success(),
        "explicit env precedence child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(feature = "embedded-otp")]
#[test]
fn vm_config_with_embedded_otp_boots_from_compiled_archive() {
    let config = VmConfig::with_embedded_otp()
        .expect("with_embedded_otp succeeds when embedded-otp feature is enabled")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with embedded OTP");
    let reversed: Vec<i64> = vm
        .node()
        .eval_blocking(
            "lists",
            "reverse",
            &[vec![4_i64, 5, 6]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("lists:reverse/1 succeeds on embedded OTP");
    assert_eq!(reversed, vec![6, 5, 4]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "embedded-elixir")]
#[test]
fn vm_config_with_embedded_elixir_boots_from_compiled_archive() {
    let config = VmConfig::with_embedded_elixir()
        .expect("with_embedded_elixir succeeds when embedded-elixir feature is enabled")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with embedded Elixir");
    let args = [
        OwnedTerm::encode(&vec!["embedded".to_owned(), "elixir".to_owned()]).expect("encode list"),
        OwnedTerm::encode(&":".to_owned()).expect("encode sep"),
    ];
    let joined: String = vm
        .node()
        .eval_blocking(
            "Elixir.Enum",
            "join",
            &args,
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("Enum.join/2 succeeds on embedded Elixir");
    assert_eq!(joined, "embedded:elixir");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_from_project_dir_applies_runtime_limits_schedulers_and_max_memory() {
    use erly_symbols::Atom;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("sdk_parity_proj");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"sdk_parity\"\nruntime = \"otp\"\n\n\
         [vm]\nschedulers = 2\ndirty_cpu_schedulers = 1\ndirty_io_schedulers = 3\nasync_threads = 2\n\n\
         [limits]\nmax_ports = 1234\nmax_ets_tables = 9000\nmax_memory = \"96MiB\"\n",
    )
    .unwrap();

    // Missing directory without DREAMVM_CONFIG returns ProjectNotFound even beneath a repo:
    let nonexistent = repo.join("does_not_exist");
    assert!(matches!(
        VmConfig::from_project_dir(&nonexistent),
        Err(ConfigError::ProjectNotFound { .. })
    ));

    let cfg = VmConfig::from_project_dir(&repo).expect("load sdk_parity manifest");
    let vm = Vm::start_blocking(cfg).expect("boot VM from manifest");
    let sys_int = |item: &'static str| -> i64 {
        vm.node()
            .eval_blocking(
                "erlang",
                "system_info",
                &[Atom::known(item)],
                scaled_deadline(Duration::from_secs(5)),
            )
            .unwrap_or_else(|e| panic!("system_info({item}) failed: {e}"))
    };
    assert_eq!(sys_int("schedulers"), 2);
    assert_eq!(sys_int("dirty_cpu_schedulers"), 1);
    assert_eq!(sys_int("dirty_io_schedulers"), 3);
    assert_eq!(sys_int("thread_pool_size"), 2);
    assert_eq!(sys_int("port_limit"), 1234);
    assert_eq!(sys_int("ets_limit"), 9000);

    // Allocating a 128 MiB binary under `max_memory = "96MiB"` must raise `system_limit`:
    let copy_args = [
        OwnedTerm::encode(&"x".to_owned()).expect("encode 1-byte binary"),
        OwnedTerm::encode(&(128_i64 * 1024 * 1024)).expect("encode len"),
    ];
    let over_err = vm
        .node()
        .eval_blocking::<_, OwnedTerm>(
            "binary",
            "copy",
            &copy_args,
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect_err("128 MiB binary allocation must fail under 96 MiB max_memory");
    assert!(
        over_err.to_string().contains("system_limit"),
        "expected system_limit error, got: {over_err}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    // Impossibly tiny `max_memory = 1` fails fast at boot:
    let tiny_err = match Vm::start_blocking(VmConfig::new().native_only().max_memory(1)) {
        Ok(unexpected_vm) => {
            let _ = unexpected_vm.stop_blocking();
            panic!("expected Vm::start_blocking with max_memory(1) to fail");
        }
        Err(err) => err,
    };
    assert!(
        tiny_err.to_string().contains("max_memory"),
        "expected max_memory diagnostic, got: {tiny_err}"
    );
}

#[test]
fn native_only_rejects_start_application_and_beam_inputs_at_boot() {
    let app_err =
        match Vm::start_blocking(VmConfig::new().native_only().start_application("stdlib")) {
            Ok(unexpected_vm) => {
                let _ = unexpected_vm.stop_blocking();
                panic!("native_only() with start_application() must fail fast");
            }
            Err(err) => err,
        };
    assert!(
        matches!(
            &app_err,
            dreamvm_host_runtime::BootError::Beam(beam)
                if beam.stage() == dreamvm_host_runtime::BeamBootStage::ApplicationBoot
        ),
        "expected BootError::Beam(ApplicationBoot), got: {app_err:?}"
    );
    assert!(
        app_err.to_string().contains("native_only"),
        "expected diagnostic mentioning native_only, got: {app_err}"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let lib_err = match Vm::start_blocking(VmConfig::new().native_only().library_dir(tmp.path())) {
        Ok(unexpected_vm) => {
            let _ = unexpected_vm.stop_blocking();
            panic!("native_only() with library_dir() must fail fast");
        }
        Err(err) => err,
    };
    assert!(
        matches!(
            &lib_err,
            dreamvm_host_runtime::BootError::Beam(beam)
                if beam.stage() == dreamvm_host_runtime::BeamBootStage::ApplicationBoot
        ),
        "expected BootError::Beam(ApplicationBoot) for library_dir, got: {lib_err:?}"
    );

    let bytes_err = match Vm::start_blocking(VmConfig::new().native_only().with_beam_bytes(vec![1]))
    {
        Ok(unexpected_vm) => {
            let _ = unexpected_vm.stop_blocking();
            panic!("native_only() with with_beam_bytes() must fail fast");
        }
        Err(err) => err,
    };
    assert!(
        matches!(
            &bytes_err,
            dreamvm_host_runtime::BootError::Beam(beam)
                if beam.stage() == dreamvm_host_runtime::BeamBootStage::ApplicationBoot
        ),
        "expected BootError::Beam(ApplicationBoot) for with_beam_bytes, got: {bytes_err:?}"
    );
}

#[test]
fn vm_config_from_project_dir_finds_a_managed_mix_subprojects_compiled_beam() {
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("rust_outer");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"rust_outer\"\nruntime = \"otp\"\n\
         beam = { kind = \"mix\", project = \"beam\" }\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    // Where `mix compile` puts the application in the environment this
    // process selects (`MIX_ENV`, else the `dev` profile).
    let mix_env = std::env::var("MIX_ENV").unwrap_or_else(|_| "dev".to_owned());
    let ebin = repo.join(format!("beam/_build/{mix_env}/lib/probe/ebin"));
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        repo.join("probe.erl"),
        "-module(probe).\n-export([answer/0]).\nanswer() -> 42.\n",
    )
    .unwrap();
    let status = std::process::Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&ebin)
        .arg(repo.join("probe.erl"))
        .stdin(std::process::Stdio::null())
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed");

    let cfg = VmConfig::from_project_dir(&repo).expect("load the project");
    let vm = Vm::start_blocking(cfg).expect("boot the project VM");
    let answer: i64 = vm
        .node()
        .eval_blocking(
            "probe",
            "answer",
            &[] as &[i64],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("the compiled Mix application is on the code path");
    assert_eq!(answer, 42);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn explicit_mix_build_wins_for_mix_and_preserves_non_mix_lib_dirs() {
    use dreamvm_host_runtime::config::MixBuild;

    const CHILD_SENTINEL: &str = "DREAMVM_CONFIG_DISCOVERY_MIX_BUILD_CHILD";
    if std::env::var_os(CHILD_SENTINEL).is_some() {
        let repo = std::path::PathBuf::from(std::env::var_os("DREAMVM_TEST_REPO_DIR").unwrap());
        let build = MixBuild {
            env: "bench".to_owned(),
            build_path: Some("out/bench".into()),
        };
        let cfg =
            VmConfig::from_project_dir_with_mix_build(&repo, &build).expect("load with mix build");
        let vm = Vm::start_blocking(cfg).expect("boot VM with mix build");
        let mix_answer: i64 = vm
            .node()
            .eval_blocking(
                "mix_probe",
                "answer",
                &[] as &[i64],
                scaled_deadline(Duration::from_secs(5)),
            )
            .expect("Mix subproject compiled into explicit MixBuild is on the code path");
        let extra_answer: i64 = vm
            .node()
            .eval_blocking(
                "extra_probe",
                "answer",
                &[] as &[i64],
                scaled_deadline(Duration::from_secs(5)),
            )
            .expect("non-Mix DREAMVM_BEAM_LIB_DIRS entry is preserved");
        assert_eq!(mix_answer, 42);
        assert_eq!(extra_answer, 99);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

        // Without the explicit MixBuild, the env points elsewhere so mix_probe is not loaded.
        let cfg_env = VmConfig::from_project_dir(&repo).expect("load without mix build");
        let vm_env = Vm::start_blocking(cfg_env).expect("boot VM without mix build");
        let env_res: Result<i64, _> = vm_env.node().eval_blocking(
            "mix_probe",
            "answer",
            &[] as &[i64],
            scaled_deadline(Duration::from_secs(5)),
        );
        assert!(
            env_res.is_err(),
            "without explicit MixBuild the environment points elsewhere"
        );
        assert_eq!(vm_env.stop_blocking(), ShutdownOutcome::Drained);
        return;
    }

    let otp =
        dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    let erlc = otp.executable("erlc").expect("erlc");
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("rust_outer");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"rust_outer\"\nruntime = \"otp\"\n\
         beam_projects = [{ kind = \"mix\", project = \"beam\" }, { kind = \"rebar3\", project = \"erl_sub\" }]\n\n\
         [vm]\nschedulers = 1\n",
    )
    .unwrap();

    // Compile Mix module into `beam/out/bench/lib/mix_probe/ebin`.
    let mix_ebin = repo.join("beam/out/bench/lib/mix_probe/ebin");
    std::fs::create_dir_all(&mix_ebin).unwrap();
    let mix_src = repo.join("mix_probe.erl");
    std::fs::write(
        &mix_src,
        "-module(mix_probe).\n-export([answer/0]).\nanswer() -> 42.\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&mix_ebin)
            .arg(&mix_src)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("erlc mix_probe")
            .success()
    );

    // Compile a non-Mix library into an external DREAMVM_BEAM_LIB_DIRS entry.
    let extra_lib = tmp.path().join("extra_lib");
    let extra_ebin = extra_lib.join("extra_probe/ebin");
    std::fs::create_dir_all(&extra_ebin).unwrap();
    let extra_src = repo.join("extra_probe.erl");
    std::fs::write(
        &extra_src,
        "-module(extra_probe).\n-export([answer/0]).\nanswer() -> 99.\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&extra_ebin)
            .arg(&extra_src)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("erlc extra_probe")
            .success()
    );

    // Also check without DREAMVM_BEAM_LIB_DIRS: rebar3 keeps the profile build
    // (`default` for `dev` profile) even when MixBuild sets env = "test".
    let rebar_ebin = repo.join("erl_sub/_build/default/lib/rebar_probe/ebin");
    std::fs::create_dir_all(&rebar_ebin).unwrap();
    let rebar_src = repo.join("rebar_probe.erl");
    std::fs::write(
        &rebar_src,
        "-module(rebar_probe).\n-export([answer/0]).\nanswer() -> 7.\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&rebar_ebin)
            .arg(&rebar_src)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("erlc rebar_probe")
            .success()
    );
    let cfg_rebar = VmConfig::from_project_dir_with_mix_build(
        &repo,
        &MixBuild {
            env: "test".to_owned(),
            build_path: Some("out/bench".into()),
        },
    )
    .expect("load with mix build (no env)");
    let vm_rebar = Vm::start_blocking(cfg_rebar).expect("boot VM checking rebar3 preservation");
    let rebar_answer: i64 = vm_rebar
        .node()
        .eval_blocking(
            "rebar_probe",
            "answer",
            &[] as &[i64],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("rebar3 subproject keeps profile resolution unaffected by MixBuild");
    assert_eq!(rebar_answer, 7);
    assert_eq!(vm_rebar.stop_blocking(), ShutdownOutcome::Drained);

    let elsewhere = tmp.path().join("elsewhere");
    let joined_env_dirs = std::env::join_paths([&elsewhere, &extra_lib]).unwrap();
    let output = std::process::Command::new(std::env::current_exe().expect("test binary path"))
        .args([
            "--exact",
            "explicit_mix_build_wins_for_mix_and_preserves_non_mix_lib_dirs",
            "--nocapture",
        ])
        .env(CHILD_SENTINEL, "1")
        .env("DREAMVM_TEST_REPO_DIR", &repo)
        .env("MIX_ENV", "prod")
        .env("MIX_BUILD_PATH", &elsewhere)
        .env("DREAMVM_BEAM_LIB_DIRS", &joined_env_dirs)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("DREAMVM_MANIFEST")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn child test");
    assert!(
        output.status.success(),
        "child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn starting_an_application_that_is_not_on_the_code_path_says_how_to_fix_it() {
    let config = VmConfig::with_otp()
        .expect("VmConfig::with_otp must discover OTP")
        .schedulers(1)
        .start_applications(["not_compiled_app"]);
    let error = match Vm::start_blocking(config) {
        Ok(vm) => {
            let _ = vm.stop_blocking();
            panic!("a missing application must fail the boot");
        }
        Err(error) => error,
    };
    let debug = format!("{error:?}");
    for text in [error.to_string(), debug] {
        assert!(
            text.contains("`not_compiled_app`") && text.contains("dreamvm run"),
            "{text}"
        );
        assert!(!text.contains("RawWord"), "{text}");
    }
}

#[test]
fn vm_config_from_project_dir_honors_available_parallelism_and_dreamvm_schedulers_env() {
    use erly_symbols::Atom;

    const CHILD_SENTINEL: &str = "DREAMVM_CONFIG_DISCOVERY_SCHED_ENV_CHILD";
    if let Ok(mode) = std::env::var(CHILD_SENTINEL) {
        let repo = std::path::PathBuf::from(std::env::var_os("DREAMVM_TEST_REPO_DIR").unwrap());
        let cfg = VmConfig::from_project_dir(&repo).expect("load project");
        let vm = Vm::start_blocking(cfg).expect("boot VM");
        let scheds: i64 = vm
            .node()
            .eval_blocking(
                "erlang",
                "system_info",
                &[Atom::known("schedulers")],
                scaled_deadline(Duration::from_secs(5)),
            )
            .expect("system_info(schedulers)");
        let expected = match mode.as_str() {
            "default" => std::thread::available_parallelism()
                .map_or(1, usize::from)
                .clamp(1, 1024) as i64,
            "env3" => 3,
            other => panic!("unknown child mode: {other}"),
        };
        assert_eq!(scheds, expected);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("sched_env_proj");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"sched_env\"\nruntime = \"otp\"\n",
    )
    .unwrap();

    let exe = std::env::current_exe().expect("test binary path");
    for (mode, env_val) in [("default", None), ("env3", Some("3"))] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([
            "--exact",
            "vm_config_from_project_dir_honors_available_parallelism_and_dreamvm_schedulers_env",
            "--nocapture",
        ])
        .env(CHILD_SENTINEL, mode)
        .env("DREAMVM_TEST_REPO_DIR", &repo)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("DREAMVM_MANIFEST");
        match env_val {
            Some(v) => {
                cmd.env("DREAMVM_SCHEDULERS", v);
            }
            None => {
                cmd.env_remove("DREAMVM_SCHEDULERS");
            }
        }
        let out =
            dreamvm_test::toolchain::output_bounded(&mut cmd, std::time::Duration::from_secs(30));
        assert!(
            out.status.success(),
            "child mode {mode} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
