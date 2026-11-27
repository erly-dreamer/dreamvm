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
        .args(["init", "--yes"])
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
        .args(["init", "--yes"])
        .arg(root)
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    // `--force` overwrites cleanly:
    dreamvm_cli()
        .args(["init", "--yes", "--force"])
        .arg(root)
        .assert()
        .success();

    // `dreamvm config check` validates the generated `dreamvm.toml`:
    dreamvm_cli()
        .args(["config", "check"])
        .arg(root)
        .assert()
        .success()
        .stdout(predicate::str::contains("ok: dreamvm.toml valid"));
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
        .arg(root)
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
        .arg(root)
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
        .arg(root)
        .env("DREAMVM_CONFIG", root.join("missing_operator.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("explicit runtime config"));
}
