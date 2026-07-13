//! rebar3 and Gleam projects survive assembly as one source-free executable.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects")
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("create fixture directory");
    for entry in std::fs::read_dir(source).expect("read fixture directory") {
        let entry = entry.expect("read fixture entry");
        let target = destination.join(entry.file_name());
        if entry.file_type().expect("inspect fixture entry").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy fixture file");
        }
    }
}

fn mise_output(args: &[&str]) -> String {
    let output = std::process::Command::new("mise")
        .args(args)
        .output()
        .expect("the strict acceptance lane requires mise");
    assert!(
        output.status.success(),
        "`mise {}` failed:\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("mise output must be UTF-8")
        .trim()
        .to_string()
}

fn pinned_gleam() -> PathBuf {
    let path = PathBuf::from(mise_output(&["which", "gleam"]));
    assert!(
        path.is_file(),
        "pinned Gleam executable is missing: {}",
        path.display()
    );
    path
}

fn pinned_rebar3() -> PathBuf {
    let root = PathBuf::from(mise_output(&["where", "elixir"]));
    let versions = std::fs::read_dir(root.join(".mix/elixir"))
        .expect("the pinned Elixir installation must carry rebar3");
    let candidates = versions
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("rebar3"))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    assert_eq!(
        candidates.len(),
        1,
        "expected one rebar3 escript in the pinned Elixir installation, found {candidates:?}"
    );
    candidates.into_iter().next().unwrap()
}

fn copy_tool(source: &Path, destination: &Path) {
    std::fs::copy(source, destination).expect("copy pinned build tool");
    let permissions = std::fs::metadata(source)
        .expect("inspect pinned build tool")
        .permissions();
    std::fs::set_permissions(destination, permissions).expect("preserve build tool permissions");
}

#[test]
#[ignore = "builds one release executable with the pinned rebar3 and Gleam toolchains"]
fn assembled_rebar3_and_gleam_graphs_run_without_build_inputs() {
    let workspace = tempdir("beam-projects-build");
    let source = workspace.join("source");
    copy_tree(&fixture_root(), &source);

    let tools = workspace.join("tools");
    std::fs::create_dir_all(&tools).expect("create tool directory");
    let rebar3 = tools.join("rebar3");
    let gleam = tools.join("gleam");
    copy_tool(&pinned_rebar3(), &rebar3);
    copy_tool(&pinned_gleam(), &gleam);

    let manifest = workspace.join("dream.build.toml");
    let output = workspace.join("dist/dreamvm");
    std::fs::write(
        &manifest,
        format!(
            "[runtime]\nprofile = \"otp\"\n\n[[beam_projects]]\nkind = \"rebar3\"\nproject = \"source/rebar3\"\ntool = {:?}\n\n[[beam_projects]]\nkind = \"gleam\"\nproject = \"source/gleam/app\"\ntool = {:?}\n",
            rebar3.display().to_string(),
            gleam.display().to_string(),
        ),
    )
    .expect("write build manifest");

    let mut build = assert_cmd::Command::new(dream_bin());
    build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .timeout(Duration::from_secs(1800));
    let built = build.output().expect("assemble release executable");
    assert!(
        built.status.success(),
        "BEAM project assembly failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );

    let clean = tempdir("beam-projects-runtime");
    let binary = clean.join("dreamvm");
    std::fs::copy(&output, &binary).expect("copy only assembled executable");
    std::fs::remove_dir_all(&workspace).expect("remove every source, tool, and build input");

    let eval = "Info=dreamvm:build_info(), Apps=maps:get(applications,Info), Names=[binary_to_list(maps:get(name,A))||A<-Apps], io:format(\"APPS=~s~nREBAR=~p~nGLEAM=~p~n\",[lists:join($,,Names),dream_rebar_fixture:probe(),dream_gleam_fixture:probe()]), halt(0).";
    let mut runtime = assert_cmd::Command::new(&binary);
    runtime
        .args(["erl", "-noshell", "-eval", eval])
        .current_dir(&clean)
        .env_clear()
        .env("PATH", &clean)
        .env("HOME", &clean)
        .env("ERL_LIBS", "")
        .timeout(Duration::from_secs(120));
    let runtime = runtime.output().expect("run source-free executable");
    assert!(
        runtime.status.success(),
        "source-free executable failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&runtime.stdout),
        String::from_utf8_lossy(&runtime.stderr)
    );
    let stdout = String::from_utf8_lossy(&runtime.stdout);
    assert!(
        stdout.contains(
            "APPS=dream_rebar_dep,dream_rebar_fixture,dream_gleam_dep,dream_gleam_fixture"
        ),
        "build-info application order changed: {stdout}"
    );
    assert!(
        stdout.contains("REBAR={42,<<\"hello from rebar3\\n\">>}"),
        "rebar3 app did not call its dependency and read bundled priv: {stdout}"
    );
    assert!(
        stdout.contains("GLEAM={42,<<\"hello from Gleam\\n\">>}"),
        "Gleam app did not call its dependency and read bundled priv: {stdout}"
    );
    assert_eq!(
        std::fs::read_dir(&clean)
            .expect("read clean runtime directory")
            .count(),
        1,
        "clean runtime directory must contain only the assembled executable"
    );
}
