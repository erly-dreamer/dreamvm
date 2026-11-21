//! A Mix production graph is compiled, normalized, and embedded through the
//! same application packer used by explicit `[[applications]]` entries.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mix_producer")
}

fn write_ambient_mix_state(project: &Path) {
    let ebin = project.join("_build/prod/lib/ambient_state/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join("ambient_state.app"),
        b"{application, ambient_state, [{vsn, \"0.0.0\"}, {modules, [ambient_state]}]}.",
    )
    .unwrap();
    std::fs::write(ebin.join("ambient_state.beam"), b"FOR1ambient").unwrap();
    std::fs::create_dir_all(project.join("deps/ambient_state")).unwrap();
}

#[test]
#[ignore = "assembles a release executable with a locked Mix application graph"]
fn assembled_binary_runs_a_locked_mix_application_graph_without_build_inputs() {
    let workspace = tempdir("mix-producer-build");
    let project = workspace.join("source");
    support::copy_tree(&fixture_root(), &project, &[]);
    write_ambient_mix_state(&project);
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
    // The user's cache is not beside the binary: the embedded OTP's `inet_gethost`
    // port program is written there, as a derived file a boot can recreate.
    let home = tempdir("mix-producer-home");
    let cache = home.join("cache");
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
            &support::wrap_eval_diagnostics(
                "Info=dreamvm:build_info(), Apps=maps:get(applications,Info), io:format(\"APPS=~p~nRESULT=~p~n\",[[maps:get(name,A)||A<-Apps],'Elixir.MixProducerProbe':full_probe()]), halt(0)."
            ),
        ])
        .current_dir(&clean)
        .env_clear()
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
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
        stdout.contains("RESULT={mix_producer_probe,<<")
            && stdout.contains("bundled-from-mix")
            && stdout.contains(",true}"),
        "project application did not start its dependency and read bundled priv data: {stdout}"
    );
    assert!(
        stdout.contains("mix_producer_probe") && stdout.contains("mix_producer_dependency"),
        "resolved Mix graph was not preserved in build provenance: {stdout}"
    );
    assert!(
        !stdout.contains("ambient_state"),
        "assembly read stale project-local Mix output: {stdout}"
    );
    assert_eq!(std::fs::read_dir(&clean).unwrap().count(), 1);
    let bindirs: Vec<_> = std::fs::read_dir(cache.join("dreamvm/erts-bin"))
        .expect("the embedded inet_gethost bindir is under XDG_CACHE_HOME")
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(bindirs.len(), 1, "one digest-named bindir: {bindirs:?}");
    assert!(bindirs[0].join("inet_gethost").is_file());
    assert!(
        !home.join(".cache").exists(),
        "XDG_CACHE_HOME replaces $HOME/.cache"
    );
}
