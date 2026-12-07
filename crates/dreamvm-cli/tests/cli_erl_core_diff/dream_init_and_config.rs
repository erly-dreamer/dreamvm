//! End-to-end CLI tests for `dreamvm init` and `dreamvm config {check, effective}`.

use predicates::prelude::*;

use crate::support::cli::dreamvm_cli;

#[test]
fn dreamvm_init_detects_mix_and_cargo_refuses_overwrite_without_force_and_updates_gitignore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("mix.exs"),
        "defmodule BillingWeb.MixProject do\n  def project, do: [app: :billing_web, version: \"0.1.0\"]\nend\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("native/src")).unwrap();
    std::fs::write(
        root.join("native/Cargo.toml"),
        "[workspace]\n[package]\nname = \"billing_native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
    )
    .unwrap();
    std::fs::write(root.join("native/src/lib.rs"), "").unwrap();

    dreamvm_cli()
        .arg("init")
        .arg(root)
        .assert()
        .success()
        .stdout(predicate::str::contains("billing_web"))
        .stdout(predicate::str::contains("runtime = `elixir`"));

    let dream_toml = std::fs::read_to_string(root.join("dreamvm.toml")).unwrap();
    assert!(
        dream_toml.contains("name = \"billing_web\""),
        "{dream_toml}"
    );
    assert!(dream_toml.contains("runtime = \"elixir\""), "{dream_toml}");
    assert!(
        dream_toml.contains("beam = { kind = \"mix\" }"),
        "{dream_toml}"
    );
    assert!(
        dream_toml.contains("manifest = \"native/Cargo.toml\""),
        "{dream_toml}"
    );

    let gitignore = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(gitignore.contains("/dreamvm.local.toml"), "{gitignore}");
    assert!(gitignore.contains("/.dreamvm/"), "{gitignore}");

    let cargo_cfg = std::fs::read_to_string(root.join("native/.cargo/config.toml")).unwrap();
    assert!(cargo_cfg.contains("[patch.crates-io"), "{cargo_cfg}");
    assert!(
        cargo_cfg.contains("[patch.crates-io.dreamvm]") || cargo_cfg.contains("dreamvm ="),
        "{cargo_cfg}"
    );
    assert!(cargo_cfg.contains("crates/dreamvm"), "{cargo_cfg}");

    // Second `dreamvm init` without `--force` must refuse to overwrite:
    dreamvm_cli()
        .arg("init")
        .arg(root)
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    // `--force` overwrites cleanly:
    dreamvm_cli()
        .args(["init", "--force"])
        .arg(root)
        .assert()
        .success();

    // `dreamvm config check` validates the generated `dreamvm.toml`:
    dreamvm_cli()
        .args(["config", "check"])
        .current_dir(root)
        .assert()
        .success()
        .stdout(predicate::str::contains("ok: dreamvm.toml valid"));
}

#[test]
fn dreamvm_init_that_fails_preparing_the_sdk_can_be_run_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "").unwrap();
    std::fs::create_dir_all(root.join(".cargo")).unwrap();
    std::fs::write(root.join(".cargo/config.toml"), "patch = 1\n").unwrap();

    dreamvm_cli().arg("init").arg(root).assert().failure();
    assert!(
        !root.join("dreamvm.toml").exists(),
        "a failed init must not leave a starter that blocks the retry"
    );

    std::fs::write(root.join(".cargo/config.toml"), "").unwrap();
    dreamvm_cli().arg("init").arg(root).assert().success();
    assert!(root.join("dreamvm.toml").is_file());
    assert!(root.join("Cargo.lock").is_file(), "the lock is seeded");
}

#[test]
fn dreamvm_init_that_fails_updating_gitignore_can_be_run_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("mix.exs"),
        "defmodule Retry.MixProject do\n  def project, do: [app: :retry, version: \"0.1.0\"]\nend\n",
    )
    .unwrap();
    std::fs::create_dir(root.join(".gitignore")).unwrap();

    dreamvm_cli().arg("init").arg(root).assert().failure();
    assert!(
        !root.join("dreamvm.toml").exists(),
        "a failed init must not leave a starter that blocks the retry"
    );

    std::fs::remove_dir(root.join(".gitignore")).unwrap();
    dreamvm_cli().arg("init").arg(root).assert().success();
    assert!(root.join("dreamvm.toml").is_file());
}

/// A starter whose write fails (here, a zero file-size limit) leaves no
/// partial `dreamvm.toml` behind, so an ordinary retry succeeds.
#[cfg(unix)]
#[test]
fn dreamvm_init_that_fails_writing_the_starter_can_be_run_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("mix.exs"),
        "defmodule Retry.MixProject do\n  def project, do: [app: :retry, version: \"0.1.0\"]\nend\n",
    )
    .unwrap();
    // Already ignored, so init writes no `.gitignore` under the limit.
    std::fs::write(
        root.join(".gitignore"),
        "/dreamvm.local.toml\n/.dreamvm/\n/build/\n",
    )
    .unwrap();

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let limited = std::process::Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" init \"$1\""])
        .arg(&bin)
        .arg(root)
        .output()
        .expect("run dreamvm init under a zero file-size limit");
    assert!(
        !limited.status.success(),
        "init under a zero file-size limit must fail: {limited:?}"
    );
    let left: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".gitignore" && name != "mix.exs")
        .collect();
    assert!(left.is_empty(), "a failed init left {left:?}");

    dreamvm_cli().arg("init").arg(root).assert().success();
    assert!(root.join("dreamvm.toml").is_file());
}

#[test]
fn dreamvm_config_effective_resolves_8_rung_provenance_profiles_targets_and_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("dreamvm.toml"),
        r#"
[project]
name = "edge_service"
runtime = "otp"

[vm]
schedulers = 4
dirty_io_schedulers = 12

[logging]
level = "info"
format = "text"

[profiles.prod]
node = { cookie_mode = "fail_if_missing" }
logging = { format = "json" }

[targets.ios.build]
codegen = "aot-only"
allocator = "system"
runtime_features = ["mobile-aot"]
"#,
    )
    .unwrap();
    std::fs::write(root.join("dreamvm.local.toml"), "[vm]\nasync_threads = 6\n").unwrap();

    // Local inspection (`--profile prod --target aarch64-apple-ios`) includes `dreamvm.local.toml`:
    let out = dreamvm_cli()
        .args([
            "config",
            "effective",
            "--profile",
            "prod",
            "--target",
            "aarch64-apple-ios",
            "--json",
        ])
        .current_dir(root)
        .env("DREAMVM_MAX_MEMORY", "512MiB")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(json["profile"], "prod");
    assert_eq!(json["target"], "aarch64-apple-ios");
    assert_eq!(json["settings"]["limits.max_memory"]["value"], 536_870_912);
    assert_eq!(
        json["settings"]["limits.max_memory"]["source"],
        "env:DREAMVM_MAX_MEMORY"
    );
    assert_eq!(json["settings"]["vm.async_threads"]["value"], 6);
    assert_eq!(
        json["settings"]["vm.async_threads"]["source"],
        "local:dreamvm.local.toml"
    );
    assert_eq!(json["settings"]["build.codegen"]["value"], "aot-only");
    assert_eq!(json["settings"]["build.codegen"]["source"], "target:ios");
    assert_eq!(json["settings"]["logging.format"]["value"], "json");
    assert_eq!(json["settings"]["logging.format"]["source"], "profile:prod");
    assert_eq!(json["settings"]["vm.dirty_io_schedulers"]["value"], 12);
    assert_eq!(
        json["settings"]["vm.dirty_io_schedulers"]["source"],
        "base:dreamvm.toml"
    );

    // `--locked` omits `dreamvm.local.toml`:
    let locked_out = dreamvm_cli()
        .args(["config", "effective", "--locked", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(locked_out.status.success());
    let locked_json: serde_json::Value = serde_json::from_slice(&locked_out.stdout).unwrap();
    assert_eq!(
        locked_json["settings"]["vm.async_threads"]["source"],
        "default"
    );

    // Explicit missing `DREAMVM_CONFIG` fails loudly instead of silently falling back:
    dreamvm_cli()
        .args(["config", "check"])
        .current_dir(root)
        .env("DREAMVM_CONFIG", root.join("missing_operator.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("explicit runtime config"));
}

#[test]
fn workstation_commands_discover_upward_handle_standalone_config_and_emit_tls_provenance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    let nested = repo.join("apps/worker/src");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("dreamvm.toml"),
        r#"
[project]
name = "upward_service"
runtime = "otp"

[node.tls]
cert = "certs/node.pem"
key = "certs/node.key"
ca = "certs/ca.pem"
verify = "server"
"#,
    )
    .unwrap();

    // `dreamvm config check` and `dreamvm config effective` walk upward from a subdirectory:
    dreamvm_cli()
        .current_dir(&nested)
        .args(["config", "check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("project=upward_service"));

    let eff_out = dreamvm_cli()
        .current_dir(&nested)
        .args(["config", "effective", "--json"])
        .env("DREAMVM_TLS_CA", "/etc/ssl/override-ca.pem")
        .output()
        .unwrap();
    assert!(
        eff_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&eff_out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&eff_out.stdout).unwrap();
    assert_eq!(json["settings"]["project.name"]["value"], "upward_service");
    assert_eq!(json["settings"]["node.tls.cert"]["value"], "certs/node.pem");
    assert_eq!(
        json["settings"]["node.tls.cert"]["source"],
        "base:dreamvm.toml"
    );
    assert_eq!(
        json["settings"]["node.tls.ca"]["value"],
        "/etc/ssl/override-ca.pem"
    );
    assert_eq!(
        json["settings"]["node.tls.ca"]["source"],
        "env:DREAMVM_TLS_CA"
    );
    assert_eq!(json["settings"]["node.tls.verify"]["value"], "server");
    assert_eq!(
        json["settings"]["node.tls.verify"]["source"],
        "base:dreamvm.toml"
    );

    // Standalone `DREAMVM_CONFIG` works when CWD has no `dreamvm.toml`:
    let empty_cwd = dir.path().join("no_manifest");
    std::fs::create_dir_all(&empty_cwd).unwrap();
    std::fs::create_dir_all(empty_cwd.join(".git")).unwrap();
    let standalone = dir.path().join("standalone_operator.toml");
    std::fs::write(
        &standalone,
        "[project]\nname = \"standalone_ok\"\nruntime = \"otp\"\n",
    )
    .unwrap();

    dreamvm_cli()
        .current_dir(&empty_cwd)
        .env("DREAMVM_CONFIG", &standalone)
        .args(["config", "check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("project=standalone_ok"));

    // Without `dreamvm.toml` (including when an ignored `dream.toml` exists) and without
    // `--manifest` / `DREAMVM_CONFIG`, `dreamvm config effective` exits 2 (`EXIT_USAGE`):
    std::fs::write(
        empty_cwd.join("dream.toml"),
        "[project]\nname = \"ignored\"\n",
    )
    .unwrap();
    dreamvm_cli()
        .current_dir(&empty_cwd)
        .args(["config", "effective"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no dreamvm.toml found"));

    // `[[test.sim]]` scenarios and their provenance appear in `config effective --json` and table:
    let sim_cfg = dir.path().join("sim_settings.toml");
    std::fs::write(
        &sim_cfg,
        "[[test.sim]]\nmodule = \"cluster_sim\"\nfunction = \"run\"\nseeds = 25\nnodes = 3\nschedulers = 2\nmax_turns = 5000\nchaos = \"net,vfs\"\n",
    )
    .unwrap();
    let sim_json_out = dreamvm_cli()
        .current_dir(&empty_cwd)
        .args(["config", "effective", "--json", "--manifest"])
        .arg(&sim_cfg)
        .output()
        .unwrap();
    assert!(sim_json_out.status.success());
    let sim_json: serde_json::Value = serde_json::from_slice(&sim_json_out.stdout).unwrap();
    assert_eq!(
        sim_json["settings"]["test.sim"]["value"][0]["module"],
        "cluster_sim"
    );
    assert_eq!(sim_json["settings"]["test.sim"]["value"][0]["seeds"], 25);
    assert_eq!(
        sim_json["settings"]["test.sim"]["value"][0]["chaos"],
        "net,vfs"
    );
    assert_eq!(
        sim_json["settings"]["test.sim"]["source"],
        "base:dreamvm.toml"
    );

    let sim_cfg_overlay = dreamvm_cli()
        .current_dir(&empty_cwd)
        .args(["config", "effective", "--json", "--config"])
        .arg(&sim_cfg)
        .output()
        .unwrap();
    assert!(sim_cfg_overlay.status.success());
    let sim_overlay_json: serde_json::Value =
        serde_json::from_slice(&sim_cfg_overlay.stdout).unwrap();
    assert!(
        sim_overlay_json["settings"]["test.sim"]["source"]
            .as_str()
            .unwrap()
            .starts_with("runtime-file:")
    );

    let sim_tbl_out = dreamvm_cli()
        .current_dir(&empty_cwd)
        .args(["config", "effective", "--manifest"])
        .arg(&sim_cfg)
        .output()
        .unwrap();
    assert!(sim_tbl_out.status.success());
    let sim_tbl = String::from_utf8_lossy(&sim_tbl_out.stdout);
    assert!(sim_tbl.contains("test.sim"), "table:\n{sim_tbl}");
    assert!(sim_tbl.contains("module=cluster_sim"), "table:\n{sim_tbl}");

    // Explicit `--manifest FILE` and `DREAMVM_MANIFEST=FILE` replace CWD `dreamvm.toml`
    // discovery (so a broken CWD manifest is not read), while `DREAMVM_CONFIG=FILE` layers
    // at Rung 3 on top of CWD `dreamvm.toml` and therefore surfaces the malformed CWD file:
    let dirty_cwd = dir.path().join("dirty_cwd");
    std::fs::create_dir_all(&dirty_cwd).unwrap();
    std::fs::create_dir_all(dirty_cwd.join(".git")).unwrap();
    std::fs::write(dirty_cwd.join("dreamvm.toml"), "broken = [unclosed\n").unwrap();

    dreamvm_cli()
        .current_dir(&dirty_cwd)
        .args(["config", "check", "--manifest"])
        .arg(&standalone)
        .assert()
        .success()
        .stdout(predicate::str::contains("project=standalone_ok"));

    dreamvm_cli()
        .current_dir(&dirty_cwd)
        .env("DREAMVM_MANIFEST", &standalone)
        .args(["config", "check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("project=standalone_ok"));

    dreamvm_cli()
        .current_dir(&dirty_cwd)
        .env("DREAMVM_CONFIG", &standalone)
        .args(["config", "check"])
        .assert()
        .code(2);

    // Explicit `--manifest /path/settings.toml` and `DREAMVM_MANIFEST=/path/settings.toml`
    // invoked inside a valid project subdirectory (`nested` under `repo` where `repo/dreamvm.toml`
    // sets `name = "upward_service"` and `[node.tls]`) replace upward discovery, whereas
    // `DREAMVM_CONFIG=/path/settings.toml` layers Rung 3 overrides on top of `repo/dreamvm.toml`:
    let minimal_settings = dir.path().join("settings.toml");
    std::fs::write(&minimal_settings, "[vm]\nschedulers = 3\n").unwrap();

    let sub_cli_eff = dreamvm_cli()
        .current_dir(&nested)
        .args(["config", "effective", "--json", "--manifest"])
        .arg(&minimal_settings)
        .output()
        .unwrap();
    assert!(sub_cli_eff.status.success());
    let sub_cli_json: serde_json::Value = serde_json::from_slice(&sub_cli_eff.stdout).unwrap();
    assert!(sub_cli_json["settings"]["project.name"]["value"].is_null());
    assert_eq!(
        sub_cli_json["settings"]["project.name"]["source"],
        "default"
    );
    assert!(sub_cli_json["settings"]["node.tls.cert"]["value"].is_null());
    assert_eq!(sub_cli_json["settings"]["vm.schedulers"]["value"], 3);

    let sub_manifest_env_eff = dreamvm_cli()
        .current_dir(&nested)
        .env("DREAMVM_MANIFEST", &minimal_settings)
        .args(["config", "effective", "--json"])
        .output()
        .unwrap();
    assert!(sub_manifest_env_eff.status.success());
    let sub_manifest_env_json: serde_json::Value =
        serde_json::from_slice(&sub_manifest_env_eff.stdout).unwrap();
    assert!(sub_manifest_env_json["settings"]["project.name"]["value"].is_null());
    assert_eq!(
        sub_manifest_env_json["settings"]["project.name"]["source"],
        "default"
    );
    assert!(sub_manifest_env_json["settings"]["node.tls.cert"]["value"].is_null());
    assert_eq!(
        sub_manifest_env_json["settings"]["vm.schedulers"]["value"],
        3
    );

    let sub_env_eff = dreamvm_cli()
        .current_dir(&nested)
        .env("DREAMVM_CONFIG", &minimal_settings)
        .args(["config", "effective", "--json"])
        .output()
        .unwrap();
    assert!(sub_env_eff.status.success());
    let sub_env_json: serde_json::Value = serde_json::from_slice(&sub_env_eff.stdout).unwrap();
    assert_eq!(
        sub_env_json["settings"]["project.name"]["value"],
        "upward_service"
    );
    assert_eq!(
        sub_env_json["settings"]["project.name"]["source"],
        "base:dreamvm.toml"
    );
    assert!(
        sub_env_json["settings"]["node.tls.cert"]["value"]
            .as_str()
            .is_some()
    );
    assert_eq!(sub_env_json["settings"]["vm.schedulers"]["value"], 3);
    assert!(
        sub_env_json["settings"]["vm.schedulers"]["source"]
            .as_str()
            .unwrap()
            .starts_with("runtime-file:")
    );

    // `dreamvm build` discovers `dreamvm.toml` upward from a subdirectory and honors
    // `DREAMVM_CONFIG` when CWD has no `dreamvm.toml`:
    let build_repo = dir.path().join("build_repo");
    let build_sub = build_repo.join("sub/dir");
    std::fs::create_dir_all(&build_sub).unwrap();
    std::fs::create_dir_all(build_repo.join(".git")).unwrap();
    let build_manifest = build_repo.join("dreamvm.toml");
    std::fs::write(
        &build_manifest,
        "[project]\nname = \"upward_build\"\nruntime = \"minimal\"\n\n[[project.applications]]\nname = \"probe_app\"\nversion = \"1.0.0\"\npath = \"anchored_app_dir\"\n",
    )
    .unwrap();

    // From `build_repo/sub/dir`, `dreamvm build` walks up to `build_repo/dreamvm.toml`
    // and anchors `anchored_app_dir` to `build_repo/` (failing on the missing app dir,
    // not on a missing `dreamvm.toml` in `sub/dir`):
    let expected_anchored = build_repo.join("anchored_app_dir");
    dreamvm_cli()
        .current_dir(&build_sub)
        .args(["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            expected_anchored.display().to_string(),
        ));

    // From `empty_cwd` (no `dreamvm.toml`), `DREAMVM_CONFIG` drives `dreamvm build`:
    dreamvm_cli()
        .current_dir(&empty_cwd)
        .env("DREAMVM_CONFIG", &build_manifest)
        .args(["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            expected_anchored.display().to_string(),
        ));
}

#[test]
fn runner_anchors_manifest_relative_code_paths_and_toolchain_roots() {
    let Some(otp_root) = crate::support::otp_root() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let proj = dir.path().join("fact_proj");
    let ebin = proj.join("ebin");
    let sub = proj.join("nested/sub");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::create_dir_all(&sub).unwrap();

    let erl_src = proj.join("subdir_fact.erl");
    std::fs::write(
        &erl_src,
        "-module(subdir_fact).\n-export([fact/1]).\nfact(0) -> 1;\nfact(N) when N > 0 -> N * fact(N - 1).\n",
    )
    .unwrap();
    let status = std::process::Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(&ebin)
        .arg(&erl_src)
        .status()
        .expect("erlc");
    assert!(status.success());

    let rel_otp = proj.join("rel_otp");
    std::fs::create_dir_all(&rel_otp).unwrap();
    for entry in std::fs::read_dir(&otp_root).unwrap().flatten() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(entry.path(), rel_otp.join(entry.file_name())).unwrap();
    }

    let manifest = proj.join("dreamvm.toml");
    std::fs::write(
        &manifest,
        "[project]\nname = \"fact_proj\"\ncode_paths = [\"ebin\"]\n\n[toolchain]\notp_root = \"rel_otp\"\n",
    )
    .unwrap();

    // Invoking `dreamvm run` from a subdirectory with `--manifest /abs/proj/dreamvm.toml`
    // resolves `code_paths = ["ebin"]` and `[toolchain] otp_root = "rel_otp"` relative to `proj`:
    dreamvm_cli()
        .current_dir(&sub)
        .env_remove("DREAMVM_OTP_ROOT")
        .args([
            "run",
            "subdir_fact",
            "subdir_fact:fact/1",
            "5",
            "--manifest",
            manifest.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));

    // An invalid `[toolchain] otp_root` in `dreamvm.toml` fails loudly on `dreamvm run`:
    let bad_manifest = proj.join("bad_toolchain.toml");
    std::fs::write(
        &bad_manifest,
        "[project]\ncode_paths = [\"ebin\"]\n\n[toolchain]\notp_root = \"missing_otp_dir\"\n",
    )
    .unwrap();
    dreamvm_cli()
        .current_dir(&sub)
        .env_remove("DREAMVM_OTP_ROOT")
        .args([
            "run",
            "subdir_fact",
            "subdir_fact:fact/1",
            "5",
            "--manifest",
            bad_manifest.to_str().unwrap(),
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("otp_root"));

    // Per-file anchoring: when invoked from a directory `host_proj` that has its OWN valid
    // `dreamvm.toml`, relative `code_paths = ["ebin"]` and `[toolchain] otp_root = "rel_otp"`
    // inside an external `/abs/fact_proj/custom.toml` resolve against `fact_proj/`, NOT `host_proj/`:
    let host_proj = dir.path().join("host_proj");
    std::fs::create_dir_all(host_proj.join(".git")).unwrap();
    std::fs::write(
        host_proj.join("dreamvm.toml"),
        "[project]\nname = \"host_proj\"\nruntime = \"otp\"\n",
    )
    .unwrap();
    let custom_cfg = proj.join("custom.toml");
    std::fs::write(
        &custom_cfg,
        "[project]\ncode_paths = [\"ebin\"]\n\n[toolchain]\notp_root = \"rel_otp\"\n",
    )
    .unwrap();

    dreamvm_cli()
        .current_dir(&host_proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .args([
            "run",
            "subdir_fact",
            "subdir_fact:fact/1",
            "5",
            "--manifest",
            custom_cfg.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));

    dreamvm_cli()
        .current_dir(&host_proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("DREAMVM_CONFIG", &custom_cfg)
        .args(["run", "subdir_fact", "subdir_fact:fact/1", "5"])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn vm_limits_and_dirty_schedulers_match_config_effective_in_live_vm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let proj = dir.path().join("limits_proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::write(
        proj.join("dreamvm.toml"),
        "[project]\nname = \"limits_proj\"\nruntime = \"otp\"\n",
    )
    .unwrap();

    // Warm the standard boot cache first so we also prove non-default limits/dirty-schedulers
    // bypass any warm default boot snapshot:
    dreamvm_cli()
        .current_dir(&proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("XDG_CACHE_HOME", &cache_dir)
        .args(["erl", "-noshell", "-eval", "halt(0)."])
        .assert()
        .success();

    let env_vars = [
        ("DREAMVM_SCHEDULERS", "4"),
        ("DREAMVM_DIRTY_CPU_SCHEDULERS", "3"),
        ("DREAMVM_DIRTY_IO_SCHEDULERS", "6"),
        ("DREAMVM_ASYNC_THREADS", "5"),
        ("DREAMVM_MAX_PROCESSES", "4096"),
        ("DREAMVM_MAX_ATOMS", "16384"),
        ("DREAMVM_MAX_ETS_TABLES", "2048"),
        ("DREAMVM_MAX_PORTS", "4096"),
    ];

    let mut eff_cmd = dreamvm_cli();
    eff_cmd
        .current_dir(&proj)
        .args(["config", "effective", "--json"]);
    for (k, v) in env_vars {
        eff_cmd.env(k, v);
    }
    let eff_out = eff_cmd.output().unwrap();
    assert!(eff_out.status.success());
    let eff_json: serde_json::Value = serde_json::from_slice(&eff_out.stdout).unwrap();
    assert_eq!(eff_json["settings"]["vm.schedulers"]["value"], 4);
    assert_eq!(eff_json["settings"]["vm.dirty_cpu_schedulers"]["value"], 3);
    assert_eq!(eff_json["settings"]["vm.dirty_io_schedulers"]["value"], 6);
    assert_eq!(eff_json["settings"]["vm.async_threads"]["value"], 5);
    assert_eq!(eff_json["settings"]["limits.max_processes"]["value"], 4096);
    assert_eq!(eff_json["settings"]["limits.max_atoms"]["value"], 16384);
    assert_eq!(eff_json["settings"]["limits.max_ets_tables"]["value"], 2048);
    assert_eq!(eff_json["settings"]["limits.max_ports"]["value"], 4096);

    let eval_expr = "io:format(\"SYS=~p,~p,~p,~p,~p,~p,~p,~p~n\", [\
        erlang:system_info(schedulers),\
        erlang:system_info(dirty_cpu_schedulers),\
        erlang:system_info(dirty_io_schedulers),\
        erlang:system_info(thread_pool_size),\
        erlang:system_info(process_limit),\
        erlang:system_info(atom_limit),\
        erlang:system_info(ets_limit),\
        erlang:system_info(port_limit)\
    ]), halt(0).";

    let mut vm_cmd = dreamvm_cli();
    vm_cmd
        .current_dir(&proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("XDG_CACHE_HOME", &cache_dir)
        .args(["erl", "-noshell", "-eval", eval_expr]);
    for (k, v) in env_vars {
        vm_cmd.env(k, v);
    }
    vm_cmd
        .assert()
        .success()
        .stdout(predicate::str::contains("SYS=4,3,6,5,4096,16384,2048,4096"));

    // Setting DREAMVM_MAX_ATOMS=8192 is genuinely enforced at boot (OTP 29's kernel/stdlib
    // boot requires ~10.5K atoms, so an 8192 cap fails boot rather than silently using 1048576):
    dreamvm_cli()
        .current_dir(&proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("XDG_CACHE_HOME", &cache_dir)
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .env("DREAMVM_MAX_ATOMS", "8192")
        .args(["erl", "-noshell", "-eval", "halt(0)."])
        .assert()
        .failure();

    // CLI emulator flags (+S, +SDcpu, +SDio, +A, +P, +t, +e, +Q) still outrank DREAMVM_* env vars:
    let mut cli_cmd = dreamvm_cli();
    cli_cmd
        .current_dir(&proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("XDG_CACHE_HOME", &cache_dir)
        .args([
            "erl", "+S", "4", "+SDcpu", "2", "+SDio", "8", "+A", "3", "+P", "8192", "+t", "32768",
            "+e", "16384", "+Q", "8192", "-noshell", "-eval", eval_expr,
        ]);
    for (k, v) in env_vars {
        cli_cmd.env(k, v);
    }
    cli_cmd.assert().success().stdout(predicate::str::contains(
        "SYS=4,2,8,3,8192,32768,16384,8192",
    ));
}

#[test]
fn elixir_launcher_fails_fast_on_invalid_manifest_or_env_elixir_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proj = dir.path().join("bad_elixir_proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::write(
        proj.join("dreamvm.toml"),
        "[project]\nname = \"bad_elixir\"\nruntime = \"elixir\"\n\n[toolchain]\nelixir_root = \"missing_elixir\"\n",
    )
    .unwrap();

    // Invalid `[toolchain] elixir_root` must fail fast without falling back to embedded Elixir:
    let out = dreamvm_cli()
        .current_dir(&proj)
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .args(["elixir", "-e", "IO.puts(:fallback_must_not_run)"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "expected failure on missing [toolchain] elixir_root, got {:?}",
        out.status
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("fallback_must_not_run"),
        "must not fall back to embedded Elixir stdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("elixir_root"),
        "stderr must identify invalid elixir_root:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Invalid `DREAMVM_ELIXIR_ROOT` env var must also fail fast without falling back:
    let clean_dir = dir.path().join("clean");
    std::fs::create_dir_all(clean_dir.join(".git")).unwrap();
    let env_out = dreamvm_cli()
        .current_dir(&clean_dir)
        .env("DREAMVM_ELIXIR_ROOT", "missing_env_elixir")
        .args(["elixir", "-e", "IO.puts(:fallback_must_not_run)"])
        .output()
        .unwrap();
    assert!(
        !env_out.status.success(),
        "expected failure on invalid DREAMVM_ELIXIR_ROOT"
    );
    assert!(
        !String::from_utf8_lossy(&env_out.stdout).contains("fallback_must_not_run"),
        "must not fall back to embedded Elixir on invalid DREAMVM_ELIXIR_ROOT"
    );
    assert!(
        String::from_utf8_lossy(&env_out.stderr).contains("DREAMVM_ELIXIR_ROOT"),
        "stderr:\n{}",
        String::from_utf8_lossy(&env_out.stderr)
    );
}

#[test]
fn config_check_and_effective_select_files_like_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proj = dir.path().join("valid_parent");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::write(
        proj.join("dreamvm.toml"),
        "[project]\nname = \"valid_parent\"\nruntime = \"otp\"\n",
    )
    .unwrap();
    let settings = dir.path().join("settings.toml");
    std::fs::write(
        &settings,
        "[project]\nname = \"from_settings\"\nruntime = \"otp\"\n",
    )
    .unwrap();

    // `--manifest` and its `--manifest-path` alias select a file of any name:
    for flag in ["--manifest", "--manifest-path"] {
        dreamvm_cli()
            .current_dir(&proj)
            .args(["config", "check", flag])
            .arg(&settings)
            .assert()
            .success()
            .stdout(predicate::str::contains("ok: settings.toml valid"))
            .stdout(predicate::str::contains("project=from_settings"));
    }

    // A missing explicit file fails with status 2 instead of falling back:
    dreamvm_cli()
        .current_dir(&proj)
        .args(["config", "effective", "--manifest", "missing.toml"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("missing.toml"));
    dreamvm_cli()
        .current_dir(&proj)
        .env("DREAMVM_CONFIG", "missing.toml")
        .args(["config", "check"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("missing.toml"));

    // `--config` overrides `DREAMVM_CONFIG`, and `--manifest` overrides `DREAMVM_MANIFEST`:
    dreamvm_cli()
        .current_dir(&proj)
        .env("DREAMVM_CONFIG", "missing.toml")
        .args(["config", "effective", "--json", "--config"])
        .arg(&settings)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"from_settings\""));
    dreamvm_cli()
        .current_dir(&proj)
        .env("DREAMVM_MANIFEST", "missing.toml")
        .args(["config", "effective", "--json", "--manifest"])
        .arg(&settings)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"from_settings\""));

    // A positional path is no longer accepted:
    dreamvm_cli()
        .current_dir(&proj)
        .args(["config", "check"])
        .arg(&settings)
        .assert()
        .code(2);
}

#[test]
fn toolchain_roots_interpolate_env_vars_in_config_effective_and_runtime() {
    let Some(otp_root) = crate::support::otp_root() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let proj = dir.path().join("interp_proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::write(
        proj.join("dreamvm.toml"),
        "[project]\nname = \"interp_proj\"\n\n[toolchain]\notp_root = \"${DEMO_OTP_DIR}\"\nelixir_root = \"${DEMO_ELIXIR_DIR}\"\n",
    )
    .unwrap();

    let eff_out = dreamvm_cli()
        .current_dir(&proj)
        .env("DEMO_OTP_DIR", &otp_root)
        .env("DEMO_ELIXIR_DIR", "/opt/demo-elixir")
        .args(["config", "effective", "--json"])
        .output()
        .unwrap();
    assert!(eff_out.status.success());
    let eff_json: serde_json::Value = serde_json::from_slice(&eff_out.stdout).unwrap();
    assert_eq!(
        eff_json["settings"]["toolchain.otp_root"]["value"],
        otp_root.display().to_string()
    );
    assert_eq!(
        eff_json["settings"]["toolchain.elixir_root"]["value"],
        "/opt/demo-elixir"
    );

    // Runtime discovery also uses the interpolated `[toolchain] otp_root`:
    std::fs::write(
        proj.join("dreamvm.toml"),
        "[project]\nname = \"interp_proj\"\n\n[toolchain]\notp_root = \"${DEMO_OTP_DIR}\"\n",
    )
    .unwrap();
    let expected_root = std::path::absolute(&otp_root).unwrap_or_else(|_| otp_root.clone());
    dreamvm_cli()
        .current_dir(&proj)
        .env_remove("DREAMVM_OTP_ROOT")
        .env("DEMO_OTP_DIR", &otp_root)
        .args([
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"ROOT=~s~n\", [code:root_dir()]), halt(0).",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "ROOT={}",
            expected_root.display()
        )));
}

#[test]
fn plus_e_and_erl_max_ets_tables_are_sizing_hints_while_dreamvm_max_ets_tables_is_hard_quota() {
    let eval_8500 = "Lim = erlang:system_info(ets_limit), \
        Res = (try lists:foreach(fun(_) -> ets:new(t, [private]) end, lists:seq(1, 8500)), ok \
        catch error:system_limit -> system_limit end), \
        io:format(\"~p~n\", [{Lim, Res}]), halt(0).";

    if let Some(otp_root) = crate::support::otp_root() {
        let erl_bin = otp_root.join("bin").join("erl");
        if erl_bin.is_file() {
            let otp_out = std::process::Command::new(&erl_bin)
                .args(["+e", "8192", "-noshell", "-eval", eval_8500])
                .output()
                .expect("run OTP erl +e 8192");
            assert!(
                otp_out.status.success(),
                "OTP +e 8192 failed: {}",
                String::from_utf8_lossy(&otp_out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&otp_out.stdout).trim(), "{8192,ok}");
        }
    }

    dreamvm_cli()
        .args(["erl", "+e", "8192", "-noshell", "-eval", eval_8500])
        .assert()
        .success()
        .stdout(predicate::str::contains("{8192,ok}"));

    dreamvm_cli()
        .env("ERL_MAX_ETS_TABLES", "8192")
        .args(["erl", "-noshell", "-eval", eval_8500])
        .assert()
        .success()
        .stdout(predicate::str::contains("{8192,ok}"));

    let eval_250 = "Lim = erlang:system_info(ets_limit), \
        Res = (try lists:foreach(fun(_) -> ets:new(t, [private]) end, lists:seq(1, 250)), ok \
        catch error:system_limit -> system_limit end), \
        io:format(\"~p~n\", [{Lim, Res}]), halt(0).";
    dreamvm_cli()
        .env("DREAMVM_MAX_ETS_TABLES", "200")
        .args(["erl", "-noshell", "-eval", eval_250])
        .assert()
        .success()
        .stdout(predicate::str::contains("{200,system_limit}"));
}

#[test]
fn dreamvm_max_memory_enforced_at_boot_and_runtime() {
    dreamvm_cli()
        .env("DREAMVM_MAX_MEMORY", "1")
        .args([
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"should_not_boot~n\"), halt(0).",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("should_not_boot").not())
        .stderr(predicate::str::contains("max_memory"));

    let eval_alloc = "Res = (try binary:copy(<<0>>, 128 * 1024 * 1024), unexpected_ok \
        catch error:system_limit -> caught_system_limit end), \
        io:format(\"~p~n\", [Res]), halt(0).";
    dreamvm_cli()
        .env("DREAMVM_MAX_MEMORY", "96MiB")
        .args(["erl", "-noshell", "-eval", eval_alloc])
        .assert()
        .success()
        .stdout(predicate::str::contains("caught_system_limit"));
}

#[test]
fn empty_dreamvm_otp_root_fails_fast_with_status_two_before_boot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty_otp = dir.path().join("empty_otp");
    std::fs::create_dir_all(&empty_otp).unwrap();

    dreamvm_cli()
        .env("DREAMVM_OTP_ROOT", &empty_otp)
        .args(["erl", "-noshell", "-eval", "halt(0)."])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("DREAMVM_OTP_ROOT"))
        .stderr(predicate::str::contains("kernel"));

    dreamvm_cli()
        .env_remove("DREAMVM_OTP_ROOT")
        .args([
            "erl",
            "--otp-root",
            empty_otp.to_str().unwrap(),
            "-noshell",
            "-eval",
            "halt(0).",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--otp-root"))
        .stderr(predicate::str::contains("kernel"));
}

#[test]
fn explicit_manifest_from_subdir_loads_sibling_local_override_and_check_prints_filename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();

    std::fs::write(
        root.join("dreamvm.toml"),
        "[project]\nname = \"anchor_demo\"\nruntime = \"otp\"\n\n[vm]\nasync_threads = 2\n",
    )
    .unwrap();
    std::fs::write(root.join("dreamvm.local.toml"), "[vm]\nasync_threads = 7\n").unwrap();
    std::fs::write(
        root.join("settings.toml"),
        "[project]\nname = \"custom_settings\"\nruntime = \"otp\"\n",
    )
    .unwrap();

    let eff_out = dreamvm_cli()
        .current_dir(&nested)
        .args([
            "config",
            "effective",
            "--manifest",
            "../dreamvm.toml",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        eff_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&eff_out.stderr)
    );
    let eff_json: serde_json::Value = serde_json::from_slice(&eff_out.stdout).unwrap();
    assert_eq!(eff_json["settings"]["vm.async_threads"]["value"], 7);
    assert_eq!(
        eff_json["settings"]["vm.async_threads"]["source"],
        "local:dreamvm.local.toml"
    );

    dreamvm_cli()
        .current_dir(root)
        .args(["config", "check", "--manifest", "settings.toml"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ok: settings.toml valid"));
}

#[test]
fn dreamvm_run_with_config_applies_resolved_vm_topology_and_limits() {
    let Some(otp_root) = crate::support::otp_root() else {
        return;
    };
    let erlc = otp_root.join("bin").join("erlc");
    if !erlc.is_file() {
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let erl_src = dir.path().join("run_cfg_probe.erl");
    std::fs::write(
        &erl_src,
        "-module(run_cfg_probe).\n\
         -export([report/0]).\n\
         report() ->\n\
             {erlang:system_info(schedulers),\n\
              erlang:system_info(dirty_cpu_schedulers),\n\
              erlang:system_info(dirty_io_schedulers),\n\
              erlang:system_info(thread_pool_size),\n\
              erlang:system_info(port_limit),\n\
              erlang:system_info(ets_limit),\n\
              erlang:system_info(atom_limit),\n\
              erlang:system_info(process_limit)}.\n",
    )
    .unwrap();

    let compile = std::process::Command::new(&erlc)
        .args([
            "-o",
            dir.path().to_str().unwrap(),
            erl_src.to_str().unwrap(),
        ])
        .output()
        .expect("compile run_cfg_probe.erl with erlc");
    assert!(
        compile.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let beam_path = dir.path().join("run_cfg_probe.beam");

    let custom_toml = dir.path().join("custom.toml");
    std::fs::write(
        &custom_toml,
        "[project]\n\
         name = \"run_cfg_probe\"\n\
         runtime = \"otp\"\n\n\
         [vm]\n\
         schedulers = 3\n\
         dirty_cpu_schedulers = 2\n\
         dirty_io_schedulers = 4\n\
         async_threads = 5\n\n\
         [limits]\n\
         max_ports = 2048\n\
         max_ets_tables = 4096\n\
         max_atoms = 32768\n\
         max_processes = 4096\n",
    )
    .unwrap();

    let run_out = dreamvm_cli()
        .current_dir(dir.path())
        .env_remove("DREAMVM_SCHEDULERS")
        .env_remove("DREAMVM_DIRTY_CPU_SCHEDULERS")
        .env_remove("DREAMVM_DIRTY_IO_SCHEDULERS")
        .env_remove("DREAMVM_ASYNC_THREADS")
        .env_remove("DREAMVM_MAX_PORTS")
        .env_remove("DREAMVM_MAX_ETS_TABLES")
        .env_remove("DREAMVM_MAX_ATOMS")
        .env_remove("DREAMVM_MAX_PROCESSES")
        .args([
            "run",
            "--manifest",
            custom_toml.to_str().unwrap(),
            beam_path.to_str().unwrap(),
            "run_cfg_probe:report/0",
        ])
        .output()
        .expect("run dreamvm run --manifest");
    assert!(
        run_out.status.success(),
        "dreamvm run --manifest failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_stdout = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(run_stdout.trim(), "{3,2,4,5,2048,4096,32768,4096}");

    // Verify `dreamvm erl --config` reports the exact same tuple on the same probe.
    let erl_out = dreamvm_cli()
        .current_dir(dir.path())
        .env_remove("DREAMVM_SCHEDULERS")
        .env_remove("DREAMVM_DIRTY_CPU_SCHEDULERS")
        .env_remove("DREAMVM_DIRTY_IO_SCHEDULERS")
        .env_remove("DREAMVM_ASYNC_THREADS")
        .env_remove("DREAMVM_MAX_PORTS")
        .env_remove("DREAMVM_MAX_ETS_TABLES")
        .env_remove("DREAMVM_MAX_ATOMS")
        .env_remove("DREAMVM_MAX_PROCESSES")
        .args([
            "erl",
            "--config",
            custom_toml.to_str().unwrap(),
            "-pa",
            dir.path().to_str().unwrap(),
            "-noshell",
            "-eval",
            "io:format(\"~w~n\", [run_cfg_probe:report()]), halt(0).",
        ])
        .output()
        .expect("run dreamvm erl --config");
    assert!(
        erl_out.status.success(),
        "dreamvm erl --config failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&erl_out.stdout),
        String::from_utf8_lossy(&erl_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&erl_out.stdout).trim(),
        run_stdout.trim()
    );
}

/// `config effective` applies a release's `vm.args` and checks what startup
/// checks: emulator flags, scheduler counts and the `sys.config` file.
#[test]
fn config_effective_validates_release_files_as_startup_does() {
    let dir = tempfile::tempdir().expect("tempdir");
    let version = dir.path().join("releases/1.0.0");
    std::fs::create_dir_all(&version).unwrap();
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(dir.path().join("releases/start_erl.data"), "17.0 1.0.0\n").unwrap();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"rel\"\n",
    )
    .unwrap();
    let write = |vm_args: &str, sys_config: &str| {
        std::fs::write(version.join("vm.args"), vm_args).unwrap();
        std::fs::write(version.join("sys.config"), sys_config).unwrap();
    };
    let run = |args: &[&str]| {
        crate::support::output_bounded(
            std::process::Command::new(crate::support::dream_bin())
                .current_dir(dir.path())
                .env("DREAMVM_RELEASE_ROOT", dir.path())
                // An explicit log level does not excuse a broken `sys.config`.
                .env("DREAMVM_LOG_LEVEL", "error")
                .args(args),
            std::time::Duration::from_secs(10),
        )
    };
    let effective = ["config", "effective", "--json"];
    let check = ["daemon", "--check"];

    write("+P 4096\n+S 4:2\n", "[{kernel, []}].\n");
    let output = run(&effective);
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["settings"]["limits.max_processes"]["value"], 4096);
    assert_eq!(json["settings"]["vm.schedulers"]["value"], 4);
    assert_eq!(json["settings"]["vm.dirty_cpu_schedulers"]["value"], 4);
    assert!(run(&check).status.success());

    for (vm_args, sys_config) in [
        ("+S 2:4\n+S 8:8\n", "[].\n"),
        ("+t 1\n", "[].\n"),
        ("+P bogus\n", "[].\n"),
        ("+P 4096\n", "[{kernel, [}].\n"),
    ] {
        write(vm_args, sys_config);
        for command in [&effective[..], &check] {
            let output = run(command);
            assert!(
                !output.status.success(),
                "{command:?} accepted {vm_args:?} {sys_config:?}: {output:?}"
            );
        }
    }
}
