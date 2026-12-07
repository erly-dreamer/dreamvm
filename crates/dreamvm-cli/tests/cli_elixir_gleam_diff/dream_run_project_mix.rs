//! `dreamvm run` in a Mix project: arguments after `--` reach the entry
//! verbatim as binaries, the launch keeps the selected `MIX_ENV`, and invalid
//! run options are usage errors before anything starts.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::support;

const MIX_EXS: &str = "defmodule RunProbe.MixProject do\n  use Mix.Project\n\n  \
def project, do: [app: :run_probe, version: \"0.1.0\", elixir: \"~> 1.20\", deps: []]\n\n  \
def application, do: []\nend\n";

const PROBE_EX: &str = "defmodule RunProbe do\n  \
def main(args), do: IO.inspect({Mix.env(), args}, label: \"probe\")\nend\n";

fn mix_project() -> support::TempDir {
    let project = support::tempdir("run-project-mix");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    std::fs::create_dir(project.join("lib")).expect("create lib");
    std::fs::write(project.join("mix.exs"), MIX_EXS).expect("write mix.exs");
    std::fs::write(project.join("lib/run_probe.ex"), PROBE_EX).expect("write module");
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nname = \"run_probe\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\
         entry = \"Elixir.RunProbe:main/1\"\n",
    )
    .expect("write dreamvm.toml");
    project
}

fn dreamvm_run(project: &Path, args: &[&str]) -> std::process::Output {
    let mut run = Command::new(support::dream_bin());
    run.arg("run")
        .args(args)
        .current_dir(project)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("MIX_ENV");
    // Measured at about 1.3 s in a debug build; two calls fit the 180 s cap.
    support::output_bounded(&mut run, Duration::from_secs(60))
}

#[test]
fn run_forwards_arguments_to_a_mix_entry_in_the_selected_environment() {
    let project = mix_project();
    let output = dreamvm_run(&project, &["--release", "--", "--port", "4000"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm run failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(r#"probe: {:prod, ["--port", "4000"]}"#),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("found quoted atom"),
        "the generated entry call quotes atoms Elixir accepts bare:\n{stderr}"
    );
}

#[test]
fn run_compiles_and_runs_mix_in_the_environment_of_the_selected_profile() {
    let project = mix_project();
    let output = dreamvm_run(&project, &["--profile", "test"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("probe: {:test, []}"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        project.join("_build/test/lib/run_probe/ebin").is_dir(),
        "the test profile must compile into _build/test\nstderr:\n{stderr}"
    );
}

#[test]
fn run_rejects_invalid_project_run_options() {
    let project = mix_project();
    for (flag, value) in [("--slice-reductions", "bogus"), ("--log-level", "loud")] {
        let output = dreamvm_run(&project, &[flag, value]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{flag}: {stderr}");
        assert!(stderr.contains(flag), "{flag}: {stderr}");
    }
}

#[test]
fn build_stages_the_rust_binary_that_owns_main_beside_a_managed_mix_project() {
    let project = support::tempdir("build-rust-outer-mix");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    std::fs::create_dir_all(project.join("src")).expect("create src");
    std::fs::create_dir_all(project.join("beam/lib")).expect("create beam/lib");
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"outer_shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        project.join("build.rs"),
        "fn main() {\n\
         \x20   println!(\"cargo:rerun-if-env-changed=DREAMVM_BEAM_LIB_DIRS\");\n\
         \x20   let dirs = std::env::var_os(\"DREAMVM_BEAM_LIB_DIRS\").unwrap_or_default();\n\
         \x20   let apps = std::env::split_paths(&dirs)\n\
         \x20       .filter_map(|dir| std::fs::read_dir(dir).ok())\n\
         \x20       .flatten()\n\
         \x20       .flatten()\n\
         \x20       .filter(|app| app.path().join(\"ebin\").is_dir())\n\
         \x20       .map(|app| app.file_name().to_string_lossy().into_owned())\n\
         \x20       .collect::<Vec<_>>()\n\
         \x20       .join(\",\");\n\
         \x20   println!(\"cargo:rustc-env=PRODUCED_APPS={apps}\");\n\
         }\n",
    )
    .expect("write build.rs");
    std::fs::write(
        project.join("src/main.rs"),
        "fn main() { println!(\"outer shop binary with {}\", env!(\"PRODUCED_APPS\")); }\n",
    )
    .expect("write main.rs");
    std::fs::write(project.join("beam/mix.exs"), MIX_EXS).expect("write mix.exs");
    std::fs::write(project.join("beam/lib/run_probe.ex"), PROBE_EX).expect("write module");
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nname = \"outer_shop\"\nruntime = \"elixir\"\n\
         beam = { kind = \"mix\", project = \"beam\" }\n",
    )
    .expect("write dreamvm.toml");

    let mut build = Command::new(support::dream_bin());
    build
        .arg("build")
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", project.join("target"));
    // Measured at about 1 s in a debug build with a warm Cargo cache.
    let output = support::output_bounded(&mut build, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "dreamvm build failed:\n{stderr}");

    let mut staged = Command::new(project.join("build/outer_shop"));
    let ran = support::output_bounded(&mut staged, Duration::from_secs(10));
    let printed = String::from_utf8_lossy(&ran.stdout);
    assert!(
        printed.starts_with("outer shop binary with ") && printed.contains("run_probe"),
        "the staged executable is not the project's own binary built with the produced \
         Mix application:\n{printed}\nbuild stderr:\n{stderr}"
    );
}

#[test]
fn run_forwards_arguments_to_a_mix_run_script_entry_verbatim() {
    let project = mix_project();
    std::fs::write(
        project.join("argv.exs"),
        "IO.inspect(System.argv(), label: \"argv\")\n",
    )
    .expect("write script");
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nname = \"run_probe\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\
         entry = \"mix run argv.exs\"\n",
    )
    .expect("write dreamvm.toml");
    let output = dreamvm_run(&project, &["--", "--port", "4000"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm run failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(r#"argv: ["--port", "4000"]"#),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn run_keeps_companion_modules_loaded_through_mix_code_path_pruning() {
    let project = mix_project();
    std::fs::create_dir_all(project.join("native/src")).expect("create native crate");
    std::fs::write(
        project.join("native/Cargo.toml"),
        "[package]\nname = \"probe_bifs\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        project.join("native/src/lib.rs"),
        "#[bif(module = \"probe_bif\", arity = 2)]\nfn sum(_ctx: u8, _args: u8) {}\n",
    )
    .expect("write lib.rs");
    // A remote call the Elixir compiler checks against the loaded module.
    std::fs::write(
        project.join("lib/run_probe.ex"),
        "defmodule RunProbe do\n  \
def main(_args), do: IO.inspect(:code.which(:probe_bif), label: \"which\")\n  \
def sum(a, b), do: :probe_bif.sum(a, b)\nend\n",
    )
    .expect("write module");
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nname = \"run_probe\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n\
         entry = \"Elixir.RunProbe:main/1\"\n\n[rust]\nmanifest = \"native/Cargo.toml\"\n\
         companion_modules = [\"probe_bif\"]\n",
    )
    .expect("write dreamvm.toml");
    let output = dreamvm_run(&project, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm run failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(".dreamvm/companions/gen-") && stdout.contains("/ebin/probe_bif.beam"),
        "Mix pruned the companion module from the code path\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("probe_bif"),
        "the Elixir compiler did not see the companion module:\n{stderr}"
    );
}

#[test]
fn check_passes_a_plain_mix_project_with_consolidated_protocols() {
    let project = mix_project();
    let mut check = Command::new(support::dream_bin());
    check
        .arg("check")
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("MIX_ENV");
    let output = support::output_bounded(&mut check, Duration::from_secs(60));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        project
            .join("_build/dev/lib/run_probe/consolidated")
            .is_dir()
            || project.join("_build/dev/consolidated").is_dir(),
        "Mix did not consolidate protocols, so this test checks nothing:\n{stderr}"
    );
    assert!(
        output.status.success(),
        "dreamvm check failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// A prebuilt `probe` application whose spec names one type only the pinned
/// Elixir library defines and one that exists nowhere.
fn spec_probe_project(otp_root: &Path, elixir_root: &Path) -> support::TempDir {
    let project = support::tempdir("build-verify-specs");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    let ebin = project.join("apps/probe/ebin");
    std::fs::create_dir_all(&ebin).expect("create ebin");
    let erl = project.join("probe.erl");
    std::fs::write(
        &erl,
        "-module(probe).\n-export([f/1]).\n\
         -spec f('Elixir.Inspect.Opts':t()) -> unknown_mod:t().\nf(X) -> X.\n",
    )
    .expect("write probe.erl");
    let mut erlc = Command::new(otp_root.join("bin/erlc"));
    erlc.arg("+debug_info").arg("-o").arg(&ebin).arg(&erl);
    assert!(
        support::output_bounded(&mut erlc, Duration::from_secs(30))
            .status
            .success()
    );
    std::fs::write(
        ebin.join("probe.app"),
        "{application, probe, [{vsn, \"0.1.0\"}, {modules, [probe]}, {applications, [kernel, stdlib]}]}.\n",
    )
    .expect("write probe.app");
    std::fs::create_dir_all(project.join("src")).expect("create src");
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"spec_shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(
        project.join("dreamvm.toml"),
        format!(
            "[project]\nname = \"spec_shop\"\nruntime = \"otp\"\n\n\
             [[project.applications]]\nname = \"probe\"\npath = \"apps/probe\"\n\n\
             [toolchain]\nelixir_root = {:?}\n",
            elixir_root.display().to_string()
        ),
    )
    .expect("write dreamvm.toml");
    project
}

#[test]
fn build_verify_specs_checks_a_rust_outer_project_with_the_manifest_elixir_before_publishing() {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        return;
    };
    let project = spec_probe_project(&otp_root, &elixir_root);
    let mut build = Command::new(support::dream_bin());
    build
        .args(["build", "--verify-specs"])
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        // No `elixir` on PATH: only `[toolchain] elixir_root` names the library.
        .env("PATH", "/usr/bin:/bin")
        .env("CARGO_TARGET_DIR", project.join("target"));
    let output = support::output_bounded(&mut build, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "the unknown remote type must fail:\n{stderr}"
    );
    assert!(stderr.contains("unknown_mod:t/0"), "{stderr}");
    assert!(!stderr.contains("Elixir.Inspect.Opts"), "{stderr}");
    assert!(
        !project.join("build/spec_shop").exists(),
        "a build that fails its spec check must not publish"
    );
}

#[test]
fn build_compiles_mix_with_the_companion_modules_already_loaded() {
    let project = support::tempdir("build-mix-companions");
    std::fs::create_dir(project.join(".git")).expect("mark repository root");
    std::fs::create_dir_all(project.join("src")).expect("create src");
    std::fs::create_dir_all(project.join("beam/lib")).expect("create beam/lib");
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"bif_shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    // Read by companion discovery, never compiled.
    std::fs::write(
        project.join("src/bifs.rs"),
        "#[bif(module = \"probe_bif\", arity = 2)]\nfn sum(_ctx: u8, _args: u8) {}\n",
    )
    .expect("write bifs.rs");
    // A release compile that treats the undefined-module warning as an error.
    std::fs::write(
        project.join("beam/mix.exs"),
        "defmodule BifShop.MixProject do\n  use Mix.Project\n\n  \
         def project, do: [app: :bif_shop, version: \"0.1.0\", elixir: \"~> 1.20\", deps: [], \
         elixirc_options: [warnings_as_errors: true]]\n\n  \
         def application, do: []\nend\n",
    )
    .expect("write mix.exs");
    std::fs::write(
        project.join("beam/lib/bif_shop.ex"),
        "defmodule BifShop do\n  def sum(a, b), do: :probe_bif.sum(a, b)\nend\n",
    )
    .expect("write module");
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nname = \"bif_shop\"\nruntime = \"elixir\"\n\
         beam = { kind = \"mix\", project = \"beam\" }\n\n\
         [rust]\nmanifest = \"Cargo.toml\"\ncompanion_modules = [\"probe_bif\"]\n",
    )
    .expect("write dreamvm.toml");

    let target = support::tempdir("build-mix-companions-target");
    let mut build = Command::new(support::dream_bin());
    build
        .arg("build")
        .current_dir(&*project)
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", &*target);
    let output = support::output_bounded(&mut build, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "dreamvm build failed:\n{stderr}");
    assert!(!stderr.contains("probe_bif.sum/2 is undefined"), "{stderr}");
}
