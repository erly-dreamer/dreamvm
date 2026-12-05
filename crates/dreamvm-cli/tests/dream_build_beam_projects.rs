//! Explicit applications, Mix, rebar3, Gleam, and Rust survive assembly as one
//! source-free executable.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects")
}

fn mix_fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mix_producer")
}

fn application_fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/application_bundle")
}

fn native_fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native_counter")
}

fn mise_output(args: &[&str]) -> String {
    let output = std::process::Command::new("mise")
        .args(args)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "cannot run `mise {}`: {error} (the strict acceptance lane requires mise)",
                args.join(" ")
            )
        });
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

fn pinned_mix() -> PathBuf {
    let path = PathBuf::from(mise_output(&["which", "mix"]));
    assert!(
        path.is_file(),
        "pinned Mix executable is missing: {}",
        path.display()
    );
    path
}

fn pinned_rebar3() -> PathBuf {
    let root = PathBuf::from(mise_output(&["where", "elixir"]));
    let versions = std::fs::read_dir(root.join(".mix/elixir"))
        .expect("the pinned Elixir installation must carry rebar3");
    // Enumeration failures are collected, not discarded: a candidate count of
    // zero or one must not hide entries that could not be read.
    let entries = versions
        .collect::<Result<Vec<_>, _>>()
        .expect("read the pinned Elixir installation entries");
    let candidates = entries
        .into_iter()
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

#[cfg(unix)]
fn host_path_with_beam_tool_traps(workspace: &Path, producer_tools: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt as _;

    // Keep the real host PATH intact for Cargo, linkers, Git, and project
    // scripts. A trap directory ahead of it proves recursive language commands
    // use DREAM: if the private producer directory is missing or ordered
    // incorrectly, the build fails with the trap's status instead of silently
    // borrowing a host BEAM.
    let language_tools = ["erl", "erlc", "escript", "elixir", "mix", "rebar3", "gleam"];
    let traps = workspace.join("beam-tool-traps");
    std::fs::create_dir(&traps).expect("create BEAM tool trap directory");
    for tool in language_tools {
        let path = traps.join(tool);
        std::fs::write(
            &path,
            format!("#!/bin/sh\nprintf 'host {tool} trap reached\\n' >&2\nexit 97\n"),
        )
        .expect("write BEAM tool trap");
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("make BEAM tool trap executable");
    }

    let mut directories = vec![producer_tools.to_path_buf(), traps];
    directories.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    assert!(
        directories
            .iter()
            .any(|directory| directory.join("cargo").is_file()),
        "the producer acceptance test still needs Cargo on its build-only PATH"
    );
    std::env::join_paths(directories).expect("build-only PATH must be representable")
}

#[cfg(unix)]
#[test]
fn gleam_locked_shipment_matches_otp() {
    let workspace = tempdir("gleam-locked-shipment");
    support::copy_tree(&fixture_root().join("gleam"), &workspace, &[]);
    let project = workspace.join("app");
    let lock_before = std::fs::read(project.join("manifest.toml")).unwrap();
    let exported = assert_cmd::Command::new(pinned_gleam())
        .args(["export", "erlang-shipment"])
        .current_dir(&project)
        .timeout(Duration::from_secs(90))
        .output()
        .expect("export locked Gleam shipment");
    assert!(
        exported.status.success(),
        "Gleam export failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&exported.stdout),
        String::from_utf8_lossy(&exported.stderr)
    );
    assert_eq!(
        std::fs::read(project.join("manifest.toml")).unwrap(),
        lock_before
    );

    // Exact values make the differential independent of either VM's printer.
    let eval = r#"{{42,<<"hello from Gleam\n">>},{[8,6],<<72,195,137,76,76,195,150>>,[<<"one">>,<<"two">>],1}} = {dream_gleam_fixture:probe(),dream_gleam_fixture:stdlib_probe()}, logger:set_primary_config(level,critical), {5,0,killed,normal,{abnormal,shutdown},<<"still queued">>} = dream_gleam_fixture:otp_probe(), io:format("gleam_shipment_ok~n"), halt(0)."#;
    let mut stock = assert_cmd::Command::new(mise_output(&["which", "erl"]));
    let mut dream = assert_cmd::Command::new(dream_bin());
    dream.arg("erl");
    for (label, command) in [("OTP", &mut stock), ("DREAM", &mut dream)] {
        command.args(["+S", "2:2", "-noshell"]);
        for application in [
            "dream_gleam_dep",
            "dream_gleam_fixture",
            "gleam_erlang",
            "gleam_otp",
            "gleam_stdlib",
        ] {
            let ebin = project
                .join("build/erlang-shipment")
                .join(application)
                .join("ebin");
            assert!(ebin.is_dir(), "missing shipment application {application}");
            command.arg("-pa").arg(ebin);
        }
        let output = command
            .args(["-eval", eval])
            .current_dir(&workspace)
            .timeout(Duration::from_secs(30))
            .output()
            .expect("run real Gleam shipment");
        assert!(
            output.status.success(),
            "{label} Gleam probe failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.stdout, b"gleam_shipment_ok\n",
            "{label} probe output"
        );
    }
    std::fs::remove_dir_all(workspace).expect("remove Gleam shipment");
}

#[cfg(unix)]
#[test]
#[ignore = "builds one release executable with the pinned BEAM toolchains and Hex cache"]
fn every_application_source_builds_one_executable_without_build_inputs() {
    let workspace = tempdir("beam-projects-build");
    let source = workspace.join("source");
    support::copy_tree(&fixture_root(), &source.join("build-projects"), &[]);
    support::copy_tree(&mix_fixture_root(), &source.join("mix"), &[]);
    support::copy_tree(
        &application_fixture_root(),
        &source.join("applications"),
        &[],
    );
    support::copy_tree(&native_fixture_root(), &source.join("native"), &[]);

    let tools = workspace.join("tools");
    std::fs::create_dir_all(&tools).expect("create tool directory");
    let rebar3 = tools.join("rebar3");
    let gleam = tools.join("gleam");
    let mix = pinned_mix();
    copy_tool(&pinned_rebar3(), &rebar3);
    copy_tool(&pinned_gleam(), &gleam);
    let build_host_path = host_path_with_beam_tool_traps(&workspace, &tools);
    let tool_cache = workspace.join("producer-tool-cache");

    let manifest = workspace.join("dreamvm.toml");
    let output = workspace.join("dist/dreamvm");
    std::fs::write(
        &manifest,
        format!(
            "[project]\nruntime = \"elixir\"\n\n[[project.applications]]\nname = \"dependency_probe\"\nversion = \"2.0.0\"\npath = \"source/applications/dependency_probe-2.0.0\"\n\n[[project.applications]]\nname = \"bundle_probe\"\nversion = \"1.0.0\"\npath = \"source/applications/bundle_probe-1.0.0\"\n\n[[project.beam_projects]]\nkind = \"rebar3\"\nproject = \"source/build-projects/rebar3\"\n\n[[project.beam_projects]]\nkind = \"gleam\"\nproject = \"source/build-projects/gleam/app\"\n\n[[project.beam_projects]]\nkind = \"mix\"\nproject = \"source/mix\"\ntool = {:?}\n\n[rust]\nmanifest = \"source/native/Cargo.toml\"\n\n[build]\nsnapshot = false\n",
            mix.display().to_string(),
        ),
    )
    .expect("write build manifest");

    let mut build = assert_cmd::Command::new(dream_bin());
    build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .env("PATH", build_host_path)
        .env("DREAMVM_BUILD_TOOL_CACHE", &tool_cache)
        .timeout(Duration::from_secs(1800));
    let built = build.output().expect("assemble release executable");
    assert!(
        built.status.success(),
        "BEAM project assembly failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(
        tool_cache.join("tools/rebar3/3.25.1").is_dir(),
        "the omitted rebar3 tool should be pinned in the persistent cache"
    );
    assert!(
        tool_cache.join("tools/gleam/1.19.2").is_dir(),
        "the omitted Gleam tool should be pinned in the persistent cache"
    );

    let clean = tempdir("beam-projects-runtime");
    let binary = clean.join("dreamvm");
    // The user's cache is not beside the binary: the embedded OTP's `inet_gethost`
    // port program is written there, as a derived file a boot can recreate.
    let home = tempdir("beam-projects-home");
    let cache = home.join("cache");
    std::fs::copy(&output, &binary).expect("copy only assembled executable");
    std::fs::remove_dir_all(&workspace).expect("remove every source, tool, and build input");

    let eval = support::wrap_eval_diagnostics(
        "Info=dreamvm:build_info(), Apps=maps:get(applications,Info), Names=[binary_to_list(maps:get(name,A))||A<-Apps], Natives=maps:get(natives,Info), {ok,_}=dreamvm_native:spawn_link(supervised_counter,[],counter), io:format(\"APPS=~s~nNATIVES=~p~nEXPLICIT=~p~nREBAR=~p~nGLEAM=~p~nGLEAM_STDLIB=~p~nMIX=~p~nRUST=~p~nEXTERNAL_TOOLS=~p~n\",[lists:join($,,Names),Natives,bundle_probe:probe(),dream_rebar_fixture:probe(),dream_gleam_fixture:probe(),dream_gleam_fixture:stdlib_probe(),'Elixir.MixProducerProbe':full_probe(),gen_server:call(counter,{increment,7}),{os:find_executable(\"rebar3\"),os:find_executable(\"gleam\")}]), halt(0).",
    );
    let mut runtime = assert_cmd::Command::new(&binary);
    runtime
        .args(["erl", "-noshell", "-eval", &eval])
        .current_dir(&clean)
        .env_clear()
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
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
    for application in [
        "dependency_probe",
        "bundle_probe",
        "dream_rebar_dep",
        "dream_rebar_fixture",
        "dream_gleam_dep",
        "dream_gleam_fixture",
        "gleam_erlang",
        "gleam_otp",
        "gleam_stdlib",
        "mix_producer_dependency",
        "mix_producer_probe",
    ] {
        assert!(
            stdout.contains(application),
            "{application} is absent from build provenance: {stdout}"
        );
    }
    assert!(
        stdout.contains("NATIVES=[#{") && stdout.contains("supervised-counter-native"),
        "native crate provenance is absent: {stdout}"
    );
    assert!(
        stdout.contains("EXPLICIT={bundle_probe,dependency_probe}"),
        "explicit application graph did not run: {stdout}"
    );
    assert!(
        stdout.contains("REBAR={42,<<\"hello from rebar3\\n\">>}"),
        "rebar3 app did not call its dependency and read bundled priv: {stdout}"
    );
    assert!(
        stdout.contains("GLEAM={42,<<\"hello from Gleam\\n\">>}"),
        "Gleam app did not call its dependency and read bundled priv: {stdout}"
    );
    assert!(
        stdout.contains("GLEAM_STDLIB={[8,6],"),
        "Gleam stdlib dependency did not run from the bundle: {stdout}"
    );
    assert!(
        stdout.contains("MIX={mix_producer_probe,<<\"bundled-from-mix\\n\">>,true}"),
        "Mix app did not start its dependency and read bundled priv: {stdout}"
    );
    assert!(
        stdout.contains("RUST={count,7}"),
        "BEAM code did not call the linked Rust gen_server: {stdout}"
    );
    assert!(
        stdout.contains("EXTERNAL_TOOLS={false,false}"),
        "build-time rebar3 or Gleam leaked into the runtime command set: {stdout}"
    );
    assert_eq!(
        std::fs::read_dir(&clean)
            .expect("read clean runtime directory")
            .count(),
        1,
        "clean runtime directory must contain only the assembled executable"
    );
    support::assert_cached_bindir(&home, &cache);
}
