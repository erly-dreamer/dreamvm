//! Known-issue reproducer for an Elixir function that combines application
//! startup and virtual `priv` I/O from an embedded Mix application archive.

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
#[ignore = "known issue: archived Elixir application startup + virtual priv I/O stalls"]
fn archived_elixir_function_can_start_dependencies_and_read_priv() {
    let workspace = tempdir("mix-elixir-virtual-io-regression");
    let project = workspace.join("source");
    copy_tree(&fixture_root(), &project);
    let manifest = workspace.join("dream.build.toml");
    let output = workspace.join("dreamvm");
    std::fs::write(
        &manifest,
        "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\nproject = \"source\"\n",
    )
    .unwrap();

    let mut build = assert_cmd::Command::new(dream_bin());
    let built = build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .timeout(Duration::from_secs(1800))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "producer build failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    std::fs::remove_dir_all(&project).unwrap();

    let mut runtime = assert_cmd::Command::new(&output);
    let run = runtime
        .args([
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~p~n\",['Elixir.MixProducerProbe':full_probe()]),halt(0).",
        ])
        .current_dir(&workspace)
        .timeout(Duration::from_secs(15))
        .output()
        .unwrap();
    assert!(
        run.status.success() && String::from_utf8_lossy(&run.stdout).contains("mix_producer_probe"),
        "archived Elixir full_probe did not complete:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}
