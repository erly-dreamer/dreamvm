//! A Mix production graph is compiled, normalized, and embedded through the
//! same application packer used by explicit `[[applications]]` entries.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mix_producer")
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
#[ignore = "assembles a release executable and requires the mix.lock-pinned Hex archive"]
fn assembled_binary_runs_a_locked_mix_application_graph_without_build_inputs() {
    let workspace = tempdir("mix-producer-build");
    let project = workspace.join("source");
    copy_tree(&fixture_root(), &project);
    let manifest = workspace.join("dream.build.toml");
    let output = workspace.join("dist/dreamvm");
    std::fs::write(
        &manifest,
        "[runtime]\nprofile = \"elixir\"\n\n[[beam_projects]]\nkind = \"mix\"\nproject = \"source\"\n",
    )
    .unwrap();
    let lock_before = std::fs::read(project.join("mix.lock")).unwrap();

    let mut build = assert_cmd::Command::new(dream_bin());
    build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .timeout(Duration::from_secs(1800));
    let built = build.output().unwrap();
    assert!(
        built.status.success(),
        "Mix producer build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(
        std::fs::read(project.join("mix.lock")).unwrap(),
        lock_before,
        "the producer must not rewrite the native Mix lock"
    );

    let clean = tempdir("mix-producer-runtime");
    let binary = clean.join("dreamvm");
    std::fs::copy(&output, &binary).unwrap();
    std::fs::remove_dir_all(&project).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    std::fs::remove_dir_all(workspace.join("dist")).unwrap();

    let mut runtime = assert_cmd::Command::new(&binary);
    runtime
        .args([
            "erl",
            "-noshell",
            "-eval",
            "Info=dreamvm:build_info(), Apps=maps:get(applications,Info), ok=application:load(mix_producer_probe), Priv=code:priv_dir(mix_producer_probe), {ok,Message}=file:read_file(Priv++\"/message.txt\"), io:format(\"APPS=~p~nRESULT=~p~nPRIV=~s\",[[maps:get(name,A)||A<-Apps],'Elixir.MixProducerProbe':probe(),Message]), halt(0).",
        ])
        .current_dir(&clean)
        .env_clear()
        .env("PATH", &clean)
        .env("HOME", &clean)
        .env("ERL_LIBS", "")
        .timeout(Duration::from_secs(120));
    let runtime = runtime.output().unwrap();
    assert!(
        runtime.status.success(),
        "clean copied binary failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&runtime.stdout),
        String::from_utf8_lossy(&runtime.stderr)
    );
    let stdout = String::from_utf8_lossy(&runtime.stdout);
    assert!(
        stdout.contains("RESULT={mix_producer_probe,true}"),
        "project application did not call its bundled telemetry dependency: {stdout}"
    );
    assert!(stdout.contains("PRIV=bundled-from-mix"), "{stdout}");
    assert!(
        stdout.contains("mix_producer_probe") && stdout.contains("telemetry"),
        "resolved Mix graph was not preserved in build provenance: {stdout}"
    );
    assert_eq!(std::fs::read_dir(&clean).unwrap().count(), 1);
}
