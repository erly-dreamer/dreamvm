use super::applications::mix_deps_output_has_entries;
use super::exec::{ProducerExecution, execute_producer_command, producer_command_failure};
use super::tools::{
    PRODUCER_TOOL_CACHE_ENV, RemotePayload, download_remote_tool, extract_remote_tool,
    pinned_tool_version, remote_tool_artifact, resolve_pinned_tool, resolve_pinned_tool_from,
    resolve_tool, select_producer_tool_cache,
};
use super::*;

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

fn assert_canonical_packer_accepts(applications: &[ApplicationSection]) {
    for application in applications {
        let archive = super::super::pack_application(
            &application.name,
            &application.version,
            &application.path,
        )
        .unwrap();
        assert!(!archive.is_empty());
    }
}

#[cfg(unix)]
fn mise_tool(name: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("mise")
        .args(["which", name])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[cfg(unix)]
fn pinned_rebar3() -> Option<PathBuf> {
    let output = std::process::Command::new("mise")
        .args(["where", "elixir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let versions = std::fs::read_dir(root.join(".mix/elixir")).ok()?;
    versions
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("rebar3"))
        .find(|path| path.is_file())
}

fn write_compiled_application(project: &Path, name: &str) {
    let ebin = project.join("_build/prod/lib").join(name).join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join(format!("{name}.app")),
        format!("{{application, {name}, [{{vsn, \"1.0.0\"}}, {{modules, [{name}]}}]}}."),
    )
    .unwrap();
    std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
}

#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, body).unwrap();
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).unwrap();
}

#[test]
fn mix_command_plan_uses_the_selected_environment() {
    let normalized = tempfile::tempdir().unwrap();
    let workspace = MixProducerWorkspace::create_beside(normalized.path(), "staging").unwrap();
    let tool = ResolvedMixTool {
        program: PathBuf::from("/opt/pinned/bin/mix"),
        prefix_args: Vec::new(),
    };
    let command = ProducerCommand::mix(
        &tool,
        Path::new("/srv/ledger"),
        &workspace,
        &["deps.get", "--check-locked"],
    );
    assert_eq!(command.program, Path::new("/opt/pinned/bin/mix"));
    assert_eq!(
        command.args,
        ["deps.get", "--check-locked"].map(std::ffi::OsString::from)
    );
    assert_eq!(command.current_dir, Path::new("/srv/ledger"));
    assert_eq!(
        command.env.get(std::ffi::OsStr::new("MIX_ENV")),
        Some(&std::ffi::OsString::from("staging"))
    );
    assert_eq!(
        command.env.get(std::ffi::OsStr::new("MIX_BUILD_PATH")),
        Some(&workspace.build_path.as_os_str().to_owned())
    );
    assert_eq!(
        command.env.get(std::ffi::OsStr::new("MIX_DEPS_PATH")),
        Some(&workspace.deps_path.as_os_str().to_owned())
    );
    assert_eq!(
        command.env_remove,
        ["MIX_BUILD_ROOT", "DREAMVM_PRELOAD_CDYLIBS"].map(std::ffi::OsString::from)
    );

    let cache_root = tempfile::tempdir().unwrap();
    let cache = ProducerPackageCache {
        root: cache_root.path().to_path_buf(),
    };
    let cached = command
        .clone()
        .with_package_cache(Some(&cache), ProducerPackageManager::Mix);
    assert_eq!(
        cached.env.get(std::ffi::OsStr::new("HEX_HOME")),
        Some(&cache_root.path().join("hex").into_os_string())
    );

    let compile = ProducerCommand::mix(&tool, Path::new("/srv/ledger"), &workspace, &["compile"]);
    assert_eq!(compile.args, ["compile"].map(std::ffi::OsString::from));
    assert!(mix_deps_output_has_entries(
        b"* telemetry 1.4.1 (Hex package)\n"
    ));
    assert!(!mix_deps_output_has_entries(b""));
}

#[test]
fn omitted_mix_tool_routes_through_the_current_dream_executable() {
    let normalized = tempfile::tempdir().unwrap();
    let workspace = MixProducerWorkspace::create_beside(normalized.path(), "prod").unwrap();
    let tool = resolve_mix_tool(
        Path::new("/unused"),
        None,
        &std::env::var_os("PATH").unwrap_or_default(),
    )
    .unwrap();
    let command = ProducerCommand::mix(&tool, Path::new("/srv/ledger"), &workspace, &["compile"]);

    assert_eq!(command.program, std::env::current_exe().unwrap());
    assert_eq!(
        command.args,
        ["mix", "compile"].map(std::ffi::OsString::from)
    );
    assert_eq!(
        tool.invocation(&["deps.get"]),
        format!(
            "{} mix deps.get",
            std::env::current_exe().unwrap().display()
        )
    );

    let explicit = resolve_mix_tool(
        Path::new("/srv/ledger"),
        Some(Path::new("tools/pinned-mix")),
        &std::env::var_os("PATH").unwrap_or_default(),
    )
    .unwrap();
    let command = ProducerCommand::mix(
        &explicit,
        Path::new("/srv/ledger"),
        &workspace,
        &["compile"],
    );
    assert_eq!(command.program, Path::new("/srv/ledger/tools/pinned-mix"));
    assert_eq!(command.args, ["compile"].map(std::ffi::OsString::from));
    assert_eq!(
        explicit.invocation(&["deps.get"]),
        "/srv/ledger/tools/pinned-mix deps.get"
    );
}

#[cfg(unix)]
#[test]
fn explicit_bare_mix_tool_resolves_before_dream_prepends_its_private_path() {
    let host = tempfile::tempdir().unwrap();
    let mix = host.path().join("mix");
    write_executable(&mix, "#!/bin/sh\nexit 0\n");
    let host_path = std::env::join_paths([host.path()]).unwrap();

    let resolved =
        resolve_mix_tool(Path::new("/unused"), Some(Path::new("mix")), &host_path).unwrap();

    assert_eq!(resolved.program, std::path::absolute(mix).unwrap());
    assert!(resolved.prefix_args.is_empty());
}

#[cfg(unix)]
#[test]
fn bare_producer_tool_must_be_executable() {
    let host = tempfile::tempdir().unwrap();
    std::fs::write(host.path().join("gleam"), b"not executable").unwrap();
    let host_path = std::env::join_paths([host.path()]).unwrap();

    let error = resolve_tool(
        Path::new("/unused"),
        Path::new("gleam"),
        &host_path,
        "Gleam",
    )
    .unwrap_err();

    assert!(error.to_string().contains("build-host PATH"));
}

#[test]
fn producer_tool_cache_uses_xdg_then_home() {
    assert!(
        select_producer_tool_cache(Some(std::ffi::OsStr::new("local-cache")), None, None,)
            .unwrap()
            .is_absolute()
    );
    assert_eq!(
        select_producer_tool_cache(
            None,
            Some(std::ffi::OsStr::new("/var/cache/alice")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap(),
        Path::new("/var/cache/alice/dreamvm/tools")
    );
    assert_eq!(
        select_producer_tool_cache(None, None, Some(std::ffi::OsStr::new("/home/alice")),).unwrap(),
        Path::new("/home/alice/.cache/dreamvm/tools")
    );
    let error = select_producer_tool_cache(None, None, None).unwrap_err();
    assert!(error.contains(PRODUCER_TOOL_CACHE_ENV));
}

#[test]
fn producer_package_cache_is_explicit_and_cli_override_wins() {
    assert_eq!(select_producer_package_cache(None, None).unwrap(), None);

    let environment = std::ffi::OsStr::new("environment-cache");
    let selected = select_producer_package_cache(None, Some(environment))
        .unwrap()
        .unwrap();
    assert!(selected.is_absolute());
    assert!(selected.ends_with("environment-cache"));

    let selected = select_producer_package_cache(Some(Path::new("cli-cache")), Some(environment))
        .unwrap()
        .unwrap();
    assert!(selected.ends_with("cli-cache"));
    assert!(!selected.ends_with("environment-cache"));

    let error = select_producer_package_cache(None, Some(std::ffi::OsStr::new(""))).unwrap_err();
    assert!(error.contains(PRODUCER_PACKAGE_CACHE_ENV));
}

#[cfg(unix)]
#[test]
fn omitted_tool_is_pinned_cached_and_reused_without_the_host_install() {
    let host = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let gleam = host.path().join("gleam");
    write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.19.2'\n");
    let path = std::env::join_paths([host.path()]).unwrap();

    let acquired =
        resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), Some(&gleam), &path).unwrap();
    assert!(acquired.starts_with(cache.path().join("objects/sha256")));
    assert_eq!(
        std::fs::read(&acquired).unwrap(),
        std::fs::read(&gleam).unwrap()
    );

    std::fs::remove_file(&gleam).unwrap();
    let reused = resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), None, &path).unwrap();
    assert_eq!(reused, acquired);
}

#[cfg(unix)]
#[test]
fn corrupted_cached_tool_fails_with_an_offline_recovery_hint() {
    let host = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let gleam = host.path().join("gleam");
    write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.19.2'\n");
    let path = std::env::join_paths([host.path()]).unwrap();
    let acquired =
        resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), Some(&gleam), &path).unwrap();
    std::fs::write(&acquired, b"damaged").unwrap();

    let error = resolve_pinned_tool(&GLEAM_TOOL, cache.path(), None, &path, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("cached entry is unusable"), "{error}");
    assert!(error.contains("SHA-256"), "{error}");
    assert!(error.contains("Install the pinned version"), "{error}");
}

#[cfg(unix)]
#[test]
fn offline_acquisition_rejects_a_host_tool_that_does_not_match_the_pin() {
    let host = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let gleam = host.path().join("gleam");
    write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.15.0'\n");
    let path = std::env::join_paths([host.path()]).unwrap();

    let error = resolve_pinned_tool(&GLEAM_TOOL, cache.path(), Some(&gleam), &path, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("pinned version 1.19.2"), "{error}");
    assert!(error.contains("gleam 1.15.0"), "{error}");
    // Nothing is published; only the empty directory the candidate was staged in remains.
    let entries: Vec<_> = std::fs::read_dir(cache.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, [std::ffi::OsString::from("staging")]);
    assert!(
        std::fs::read_dir(cache.path().join("staging"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn producer_tool_versions_come_from_the_repository_pins() {
    assert_eq!(pinned_tool_version("rebar").as_deref(), Some("3.25.1"));
    assert_eq!(pinned_tool_version("gleam").as_deref(), Some("1.19.2"));
}

#[test]
fn pinned_tool_downloads_name_an_official_checked_asset() {
    let rebar = remote_tool_artifact(&REBAR3_TOOL, "3.25.1");
    if std::env::consts::OS == "windows" {
        assert!(rebar.is_err());
    } else {
        let rebar = rebar.unwrap();
        assert_eq!(rebar.payload, RemotePayload::Executable);
        assert!(rebar.url.starts_with("https://github.com/erlang/rebar3/"));
        assert_eq!(rebar.sha256.len(), 64);
    }

    let gleam = remote_tool_artifact(&GLEAM_TOOL, "1.19.2");
    if matches!(std::env::consts::ARCH, "x86_64" | "aarch64")
        && matches!(std::env::consts::OS, "linux" | "macos" | "windows")
    {
        let gleam = gleam.unwrap();
        assert!(
            gleam
                .url
                .starts_with("https://github.com/gleam-lang/gleam/")
        );
        assert_eq!(gleam.sha256.len(), 64);
    } else {
        assert!(gleam.is_err());
    }
}

#[test]
fn gleam_tarball_extraction_reads_only_the_named_regular_file() {
    use std::io::Write as _;

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    {
        let mut archive = tar::Builder::new(&mut encoder);
        let bytes = b"gleam compiler";
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, "gleam", bytes.as_slice())
            .unwrap();
        archive.finish().unwrap();
    }
    encoder.flush().unwrap();
    let tarball = encoder.finish().unwrap();

    assert_eq!(
        extract_remote_tool(&GLEAM_TOOL, RemotePayload::TarGz, &tarball).unwrap(),
        b"gleam compiler"
    );
}

#[test]
fn gleam_zip_extraction_reads_only_the_named_regular_file() {
    use std::io::Write as _;

    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file(
            format!("gleam{}", std::env::consts::EXE_SUFFIX),
            zip::write::FileOptions::default(),
        )
        .unwrap();
    archive.write_all(b"gleam compiler").unwrap();
    let archive = archive.finish().unwrap().into_inner();

    assert_eq!(
        extract_remote_tool(&GLEAM_TOOL, RemotePayload::Zip, &archive).unwrap(),
        b"gleam compiler"
    );
}

#[test]
fn remote_tool_download_has_a_bounded_http_body() {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntool")
            .unwrap();
    });

    assert_eq!(
        download_remote_tool(&format!("http://{address}/tool")).unwrap(),
        b"tool"
    );
    server.join().unwrap();
}

#[test]
fn rebar3_and_gleam_command_plans_are_structured() {
    let cache_root = tempfile::tempdir().unwrap();
    let cache = ProducerPackageCache {
        root: cache_root.path().to_path_buf(),
    };
    let rebar = ProducerCommand::rebar3(
        PathBuf::from("/opt/rebar3"),
        Path::new("/srv/ledger"),
        "default",
    );
    assert_eq!(rebar.args, ["compile"].map(std::ffi::OsString::from));
    assert_eq!(rebar.current_dir, Path::new("/srv/ledger"));
    assert!(rebar.env.is_empty());
    assert_eq!(
        rebar.env_remove,
        [std::ffi::OsString::from("REBAR_BASE_DIR")]
    );
    let cached_rebar = rebar
        .clone()
        .with_package_cache(Some(&cache), ProducerPackageManager::Rebar3);
    assert_eq!(
        cached_rebar
            .env
            .get(std::ffi::OsStr::new("REBAR_CACHE_DIR")),
        Some(&cache_root.path().join("rebar3").into_os_string())
    );

    let prod = ProducerCommand::rebar3(PathBuf::from("rebar3"), Path::new("/srv/ledger"), "prod");
    assert_eq!(
        prod.args,
        ["as", "prod", "compile"].map(std::ffi::OsString::from)
    );

    let gleam = ProducerCommand::gleam(PathBuf::from("/opt/gleam"), Path::new("/srv/rules"));
    assert_eq!(
        gleam.args,
        ["export", "erlang-shipment"].map(std::ffi::OsString::from)
    );
    assert_eq!(gleam.current_dir, Path::new("/srv/rules"));
    assert!(gleam.env.is_empty());
    let cached_gleam = gleam.with_package_cache(Some(&cache), ProducerPackageManager::Gleam);
    assert_eq!(
        cached_gleam.env.get(std::ffi::OsStr::new("XDG_CACHE_HOME")),
        Some(&cache_root.path().as_os_str().to_owned())
    );
}

#[cfg(unix)]
#[test]
fn rebar3_clean_copy_produces_an_ordered_application_graph_with_priv() {
    let Some(tool) = pinned_rebar3() else {
        eprintln!("skip: pinned rebar3 from the mise Elixir install is unavailable");
        return;
    };
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects/rebar3");
    let project = tempfile::tempdir().unwrap();
    copy_tree(&source, project.path());
    let lock_before = std::fs::read(project.path().join("rebar.lock")).unwrap();
    let normalized = tempfile::tempdir().unwrap();

    let applications = run_rebar3_producer(
        &Rebar3ProjectSection {
            project: project.path().to_path_buf(),
            tool: Some(tool),
            profile: "default".to_string(),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap();

    assert_eq!(
        applications
            .iter()
            .map(|application| application.name.as_str())
            .collect::<Vec<_>>(),
        ["dream_rebar_dep", "dream_rebar_fixture"]
    );
    assert_canonical_packer_accepts(&applications);
    assert!(
        normalized
            .path()
            .join("dream_rebar_fixture/priv/message.txt")
            .is_file()
    );
    assert_eq!(
        std::fs::read(project.path().join("rebar.lock")).unwrap(),
        lock_before
    );
}

#[cfg(unix)]
#[test]
fn gleam_clean_copy_exports_locked_dependencies_and_priv() {
    let Some(tool) = mise_tool("gleam") else {
        eprintln!("skip: pinned Gleam tool is unavailable");
        return;
    };
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects/gleam");
    let fixture = tempfile::tempdir().unwrap();
    copy_tree(&source, fixture.path());
    let project = fixture.path().join("app");
    let lock_before = std::fs::read(project.join("manifest.toml")).unwrap();
    let normalized = tempfile::tempdir().unwrap();

    let applications = run_gleam_producer(
        &GleamProjectSection {
            project: project.clone(),
            tool: Some(tool),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap();

    assert_eq!(
        applications
            .iter()
            .map(|application| application.name.as_str())
            .collect::<Vec<_>>(),
        [
            "dream_gleam_dep",
            "dream_gleam_fixture",
            "gleam_erlang",
            "gleam_otp",
            "gleam_stdlib"
        ]
    );
    assert_canonical_packer_accepts(&applications);
    assert!(
        normalized
            .path()
            .join("dream_gleam_fixture/priv/message.txt")
            .is_file()
    );
    assert_eq!(
        std::fs::read(project.join("manifest.toml")).unwrap(),
        lock_before
    );
}

#[test]
fn mix_discovery_is_deterministic_and_uses_app_identity() {
    let project = tempfile::tempdir().unwrap();
    let normalized = tempfile::tempdir().unwrap();
    for (name, version) in [("zebra", "2.0.0"), ("ant", "1.0.0")] {
        let ebin = project
            .path()
            .join("_build/prod/lib")
            .join(name)
            .join("ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(
            ebin.join(format!("{name}.app")),
            format!("{{application, {name}, [{{vsn, \"{version}\"}}, {{modules, [{name}]}}]}}."),
        )
        .unwrap();
        std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
    }
    let consolidated = project.path().join("_build/prod/lib/ant/consolidated");
    std::fs::create_dir_all(&consolidated).unwrap();
    std::fs::write(consolidated.join("Elixir.Protocol.beam"), b"FOR1protocol").unwrap();
    let applications =
        discover_mix_applications(&project.path().join("_build/prod"), normalized.path()).unwrap();
    assert_eq!(
        applications
            .iter()
            .map(|application| (application.name.as_str(), application.version.as_str()))
            .collect::<Vec<_>>(),
        vec![("ant", "1.0.0"), ("zebra", "2.0.0")]
    );
    assert!(
        normalized
            .path()
            .join("ant/ebin/Elixir.Protocol.beam")
            .is_file()
    );
}

#[cfg(unix)]
#[test]
fn mix_producer_isolates_build_dependencies_and_package_objects() {
    let project = tempfile::tempdir().unwrap();
    let normalized = tempfile::tempdir().unwrap();
    let package_root = tempfile::tempdir().unwrap();
    let package_cache = ProducerPackageCache {
        root: package_root.path().to_path_buf(),
    };
    std::fs::write(
        project.path().join("mix.exs"),
        "defmodule Probe.MixProject do\nend\n",
    )
    .unwrap();
    write_compiled_application(project.path(), "ambient_state");
    std::fs::create_dir_all(project.path().join("deps/ambient_state")).unwrap();

    let mix = project.path().join("mix-fixture");
    write_executable(
        &mix,
        r#"#!/bin/sh
if [ "$1 $2" = "deps --all" ]; then
  exit 0
fi
if [ "$1" = "compile" ]; then
  if [ -z "$MIX_BUILD_PATH" ] || [ -z "$MIX_DEPS_PATH" ]; then
    printf 'DREAM did not provide isolated Mix paths\n' >&2
    exit 41
  fi
  if [ -z "$HEX_HOME" ]; then
    printf 'DREAM did not provide an isolated Hex package cache\n' >&2
    exit 43
  fi
  case "$MIX_BUILD_PATH:$MIX_DEPS_PATH" in
    *"$PWD"*)
      printf 'Mix paths point into the source project\n' >&2
      exit 42
      ;;
  esac
  mkdir -p "$MIX_BUILD_PATH/lib/probe/ebin"
  printf '{application, probe, [{vsn, "1.0.0"}, {modules, [probe]}]}.' > "$MIX_BUILD_PATH/lib/probe/ebin/probe.app"
  printf FOR1fixture > "$MIX_BUILD_PATH/lib/probe/ebin/probe.beam"
fi
"#,
    );

    let applications = run_mix_producer(
        &MixProjectSection {
            mix_env: "prod".to_owned(),
            project: project.path().to_path_buf(),
            tool: Some(mix),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        Some(&package_cache),
        None,
    )
    .unwrap();

    assert_eq!(
        applications
            .iter()
            .map(|application| application.name.as_str())
            .collect::<Vec<_>>(),
        ["probe"]
    );
    assert!(
        project
            .path()
            .join("_build/prod/lib/ambient_state")
            .is_dir()
    );
    assert!(project.path().join("deps/ambient_state").is_dir());
}

#[cfg(unix)]
#[test]
fn mix_producer_accepts_a_reviewed_lock_without_git_metadata() {
    let project = tempfile::tempdir().unwrap();
    let normalized = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("mix.exs"),
        "defmodule Probe.MixProject do\nend\n",
    )
    .unwrap();
    std::fs::write(project.path().join("mix.lock"), "%{}\n").unwrap();
    write_compiled_application(project.path(), "probe");
    let mix = project.path().join("mix-fixture");
    write_executable(
        &mix,
        r#"#!/bin/sh
if [ "$1 $2" = "deps --all" ]; then
  echo '* telemetry'
elif [ "$1" = "compile" ]; then
  mkdir -p "$MIX_BUILD_PATH/lib/probe/ebin"
  printf '{application, probe, [{vsn, "1.0.0"}, {modules, [probe]}]}.' > "$MIX_BUILD_PATH/lib/probe/ebin/probe.app"
  printf FOR1fixture > "$MIX_BUILD_PATH/lib/probe/ebin/probe.beam"
fi
"#,
    );

    let applications = run_mix_producer(
        &MixProjectSection {
            mix_env: "prod".to_owned(),
            project: project.path().to_path_buf(),
            tool: Some(mix),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap();

    assert_eq!(applications[0].name, "probe");
    assert_eq!(
        std::fs::read(project.path().join("mix.lock")).unwrap(),
        b"%{}\n"
    );
}

#[cfg(unix)]
#[test]
fn failed_dependency_inspection_is_not_hidden_by_partial_output() {
    let project = tempfile::tempdir().unwrap();
    let mix = project.path().join("mix-fixture");
    write_executable(&mix, "#!/bin/sh\necho '* partial dependency'\nexit 17\n");

    let tool = ResolvedMixTool {
        program: mix,
        prefix_args: Vec::new(),
    };
    let normalized = tempfile::tempdir().unwrap();
    let workspace = MixProducerWorkspace::create_beside(normalized.path(), "prod").unwrap();
    let error = mix_project_has_dependencies(
        &tool,
        project.path(),
        &workspace,
        crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
    )
    .unwrap_err();

    assert!(error.to_string().contains("failed with"));
    assert!(error.to_string().contains("partial dependency"));
}

#[cfg(unix)]
#[test]
fn failed_dependency_inspection_still_reports_a_changed_lock() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("mix.exs"), "# fixture\n").unwrap();
    std::fs::write(project.path().join("mix.lock"), "%{}\n").unwrap();
    let mix = project.path().join("mix-fixture");
    write_executable(
        &mix,
        "#!/bin/sh\nprintf '%%{rewritten: true}\\n' > mix.lock\necho 'inspection witness' >&2\nexit 17\n",
    );
    let normalized = tempfile::tempdir().unwrap();

    let error = run_mix_producer(
        &MixProjectSection {
            mix_env: "prod".to_owned(),
            project: project.path().to_path_buf(),
            tool: Some(mix),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("inspection witness"), "{error}");
    assert!(
        error.contains("while the command above ran, the Mix changed"),
        "{error}"
    );
}

/// Bookkeeping names are ignored only as their expected entry kind: Gleam's
/// entrypoint scripts as files, rebar3's `.rebar3` as a directory.
#[test]
fn graph_bookkeeping_exceptions_are_scoped_to_their_entry_kind() {
    let discover = |lib: &Path, label: &str, ignore: fn(&str, &std::fs::FileType) -> bool| {
        let normalized = tempfile::tempdir().unwrap();
        discover_application_graph(lib, normalized.path(), label, ignore, false)
    };
    let shipment = tempfile::tempdir().unwrap();
    write_compiled_application(shipment.path(), "probe");
    let lib = shipment.path().join("_build/prod/lib");
    std::fs::write(lib.join("entrypoint.sh"), "#!/bin/sh\n").unwrap();
    let applications = discover(&lib, "Gleam", gleam_bookkeeping).unwrap();
    assert_eq!(applications.len(), 1);

    // The same names as the wrong kind reach the type diagnostic.
    std::fs::remove_file(lib.join("entrypoint.sh")).unwrap();
    std::fs::create_dir(lib.join("entrypoint.sh")).unwrap();
    let error = discover(&lib, "Gleam", gleam_bookkeeping)
        .unwrap_err()
        .to_string();
    assert!(error.contains("entrypoint.sh"), "{error}");

    let rebar = tempfile::tempdir().unwrap();
    write_compiled_application(rebar.path(), "probe");
    let lib = rebar.path().join("_build/prod/lib");
    std::fs::create_dir(lib.join(".rebar3")).unwrap();
    discover(&lib, "rebar3", rebar3_bookkeeping).unwrap();
    std::fs::remove_dir(lib.join(".rebar3")).unwrap();
    std::fs::write(lib.join(".rebar3"), "not a directory").unwrap();
    let error = discover(&lib, "rebar3", rebar3_bookkeeping)
        .unwrap_err()
        .to_string();
    assert!(error.contains(".rebar3"), "{error}");
}

#[cfg(unix)]
#[test]
fn missing_mix_lock_names_the_resolved_recovery_command() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("mix.exs"), "# fixture\n").unwrap();
    let mix = project.path().join("private-mix");
    write_executable(&mix, "#!/bin/sh\nprintf '* local_dependency 1.0.0\\n'\n");
    let normalized = tempfile::tempdir().unwrap();

    let error = run_mix_producer(
        &MixProjectSection {
            mix_env: "prod".to_owned(),
            project: project.path().to_path_buf(),
            tool: Some(mix.clone()),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap_err()
    .to_string();

    assert!(
        error.contains(&format!("run `{} deps.get`", mix.display())),
        "{error}"
    );
    assert!(!error.contains("run `mix deps.get`"), "{error}");
}

#[test]
fn missing_gleam_manifest_names_the_resolved_recovery_command() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("gleam.toml"), "name = \"probe\"\n").unwrap();
    let gleam = project.path().join("private-gleam");
    let normalized = tempfile::tempdir().unwrap();

    let error = run_gleam_producer(
        &GleamProjectSection {
            project: project.path().to_path_buf(),
            tool: Some(gleam.clone()),
            timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
        },
        Path::new("/unused"),
        normalized.path(),
        &std::env::var_os("PATH").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        None,
        None,
    )
    .unwrap_err()
    .to_string();

    assert!(
        error.contains(&format!("run `{} deps download`", gleam.display())),
        "{error}"
    );
    assert!(!error.contains("run `gleam deps download`"), "{error}");
}

#[test]
fn missing_producer_tool_error_points_to_the_manifest_override() {
    let fixture = tempfile::tempdir().unwrap();
    let command = ProducerCommand {
        program: fixture.path().join("missing-mix"),
        args: vec![std::ffi::OsString::from("compile")],
        current_dir: fixture.path().to_path_buf(),
        env: Default::default(),
        env_remove: Vec::new(),
    };

    let error = execute_producer_command(
        &command,
        ProducerExecution::new(std::time::Duration::from_secs(1), 1024),
    )
    .unwrap_err();
    let error = error.to_string();
    assert!(error.contains("cannot run"), "{error}");
    assert!(error.contains("[[project.beam_projects]]"), "{error}");
    assert!(error.contains("`tool`"), "{error}");
}

#[cfg(unix)]
#[test]
fn producer_deadline_stops_the_child_and_its_process_group() {
    let fixture = tempfile::tempdir().unwrap();
    let tool = fixture.path().join("slow-producer");
    let descendant_marker = fixture.path().join("descendant-survived");
    write_executable(
        &tool,
        "#!/bin/sh\n(sleep 1; printf survived > \"$1\") &\nprintf before-timeout\nprintf error-before-timeout >&2\nsleep 30\n",
    );
    let command = ProducerCommand {
        program: tool,
        args: vec![descendant_marker.as_os_str().to_owned()],
        current_dir: fixture.path().to_path_buf(),
        env: Default::default(),
        env_remove: Vec::new(),
    };

    let started = std::time::Instant::now();
    let error = execute_producer_command(
        &command,
        ProducerExecution::new(std::time::Duration::from_millis(100), 1024),
    )
    .unwrap_err();

    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert!(
        error.to_string().contains("timed out after 100 ms"),
        "{error}"
    );
    assert!(error.to_string().contains("before-timeout"));
    assert!(error.to_string().contains("error-before-timeout"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(
        !descendant_marker.exists(),
        "the timed-out producer left a descendant running"
    );
}

#[cfg(unix)]
#[test]
fn noisy_producer_keeps_bounded_head_and_tail_diagnostics() {
    let fixture = tempfile::tempdir().unwrap();
    let tool = fixture.path().join("noisy-producer");
    write_executable(
        &tool,
        "#!/bin/sh\nprintf stdout-head-\ni=0; while [ $i -lt 200 ]; do printf x; i=$((i + 1)); done\nprintf '%s' '-stdout-tail'\nprintf stderr-head- >&2\ni=0; while [ $i -lt 200 ]; do printf y >&2; i=$((i + 1)); done\nprintf '%s' '-stderr-tail' >&2\nexit 17\n",
    );
    let command = ProducerCommand {
        program: tool,
        args: Vec::new(),
        current_dir: fixture.path().to_path_buf(),
        env: Default::default(),
        env_remove: Vec::new(),
    };

    let output = execute_producer_command(
        &command,
        ProducerExecution::new(std::time::Duration::from_secs(2), 64),
    )
    .unwrap();
    assert!(output.stdout.retained_len() <= 64);
    assert!(output.stderr.retained_len() <= 64);

    let error = producer_command_failure(&command, &output).to_string();
    assert!(error.contains("stdout-head"), "{error}");
    assert!(error.contains("stdout-tail"), "{error}");
    assert!(error.contains("stderr-head"), "{error}");
    assert!(error.contains("stderr-tail"), "{error}");
    assert!(error.contains("bytes omitted"), "{error}");
    assert!(error.contains("64-byte capture limit"), "{error}");
}

#[test]
fn mix_discovery_rejects_incomplete_and_native_outputs() {
    let project = tempfile::tempdir().unwrap();
    let normalized = tempfile::tempdir().unwrap();
    let root = project.path().join("_build/prod/lib/probe");
    std::fs::create_dir_all(root.join("ebin")).unwrap();
    std::fs::write(
        root.join("ebin/probe.app"),
        b"{application, probe, [{vsn, \"1\"}, {modules, [probe]}]}.",
    )
    .unwrap();
    let build_path = project.path().join("_build/prod");
    let incomplete = discover_mix_applications(&build_path, normalized.path()).unwrap_err();
    assert!(incomplete.to_string().contains("no compiled ebin/*.beam"));

    std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();
    std::fs::create_dir_all(root.join("priv")).unwrap();
    std::fs::write(root.join("priv/probe.so"), b"native").unwrap();
    let native = discover_mix_applications(&build_path, normalized.path()).unwrap_err();
    assert!(native.to_string().contains("unsupported native asset"));
}

#[cfg(unix)]
#[test]
fn mix_discovery_rejects_an_executable_port_behind_a_priv_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let project = tempfile::tempdir().unwrap();
    let normalized = tempfile::tempdir().unwrap();
    let root = project.path().join("_build/prod/lib/probe");
    std::fs::create_dir_all(root.join("ebin")).unwrap();
    std::fs::write(
        root.join("ebin/probe.app"),
        b"{application, probe, [{vsn, \"1\"}, {modules, [probe]}]}.",
    )
    .unwrap();
    std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();

    let priv_target = project.path().join("priv-target");
    std::fs::create_dir_all(&priv_target).unwrap();
    let executable = priv_target.join("worker");
    std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
    let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&executable, permissions).unwrap();
    symlink(&priv_target, root.join("priv")).unwrap();

    let error = discover_mix_applications(&project.path().join("_build/prod"), normalized.path())
        .unwrap_err();
    assert!(error.to_string().contains("unsupported native asset"));
    assert!(error.to_string().contains("worker"));
    assert_eq!(
        std::fs::read_dir(normalized.path()).unwrap().count(),
        0,
        "a refused application must not leave normalized output behind"
    );
}

#[test]
fn mix_lock_snapshot_detects_mutation() {
    let project = tempfile::tempdir().unwrap();
    let lock = project.path().join("mix.lock");
    std::fs::write(&lock, b"%{}\n").unwrap();
    let before = std::fs::read(&lock).unwrap();
    ensure_lock_unchanged(&lock, Some(&before), "Mix", Ok(())).unwrap();
    std::fs::write(&lock, b"%{changed: true}\n").unwrap();
    let error = ensure_lock_unchanged(&lock, Some(&before), "Mix", Ok(())).unwrap_err();
    assert!(error.to_string().contains("restore the lock"));
}

/// A producer that both failed and disturbed its lock reports the captured
/// command failure first: a changed lock and a failed re-read are appended to
/// it, never promoted above the command's own output.
#[test]
fn a_changed_lock_keeps_the_producer_failure_as_the_primary_error() {
    let project = tempfile::tempdir().unwrap();
    let lock = project.path().join("mix.lock");
    std::fs::write(&lock, b"%{}\n").unwrap();
    let before = std::fs::read(&lock).unwrap();
    let producer_error =
        BuildError::BadProducer("`mix compile` failed with 2\nstdout:\nboom".into());
    std::fs::write(&lock, b"%{changed: true}\n").unwrap();
    let error = ensure_lock_unchanged::<()>(&lock, Some(&before), "Mix", Err(producer_error))
        .unwrap_err()
        .to_string();
    assert!(error.contains("`mix compile` failed with 2"), "{error}");
    assert!(error.contains("stdout:\nboom"), "{error}");
    assert!(
        error.contains("while the command above ran, the Mix changed"),
        "{error}"
    );
    assert!(error.contains("restore the lock"), "{error}");

    // A rebar3 producer that failed (`producer witness` on stderr, exit 23)
    // while its lock became unreadable (the file was replaced by a directory)
    // still reports the command failure first, with the re-read appended.
    let dir_lock = project.path().join("rebar.lock");
    std::fs::create_dir(&dir_lock).unwrap();
    let producer_error = BuildError::BadProducer(
        "`rebar3 compile` failed with 23\nstderr:\nproducer witness".into(),
    );
    let error = ensure_lock_unchanged::<()>(&dir_lock, None, "rebar3", Err(producer_error))
        .unwrap_err()
        .to_string();
    assert!(error.contains("failed with 23"), "{error}");
    assert!(error.contains("producer witness"), "{error}");
    assert!(error.contains("cannot re-read"), "{error}");
    assert!(error.contains("Is a directory"), "{error}");
    let producer_seen = error.find("producer witness").expect("producer failure");
    let reread_seen = error.find("cannot re-read").expect("re-read failure");
    assert!(
        producer_seen < reread_seen,
        "the producer failure must stay primary: {error}"
    );

    // A successful producer over an unreadable lock reports only the re-read.
    let error = ensure_lock_unchanged(&dir_lock, None, "rebar3", Ok(()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot re-read"), "{error}");
    assert!(error.contains("Is a directory"), "{error}");

    // An unchanged lock propagates the producer failure verbatim.
    std::fs::write(&lock, b"%{}\n").unwrap();
    let producer_error = BuildError::BadProducer("`mix compile` failed with 2".into());
    let error = ensure_lock_unchanged::<()>(&lock, Some(&before), "Mix", Err(producer_error))
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        BuildError::BadProducer("`mix compile` failed with 2".into()).to_string()
    );
}

/// A marker whose path cannot be inspected (here: a regular file named as one
/// of its parent components) is diagnosed as an inspection failure rather
/// than reported as missing.
#[cfg(unix)]
#[test]
fn an_uninspectable_project_marker_is_not_reported_as_missing() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("proj");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("blocker"), b"").unwrap();

    let missing = resolve_project(root.path(), Path::new("proj"), "Mix", "gone.exs")
        .unwrap_err()
        .to_string();
    assert!(missing.contains("has no gone.exs"), "{missing}");

    let uninspectable =
        resolve_project(root.path(), Path::new("proj"), "Mix", "blocker/marker.exs")
            .unwrap_err()
            .to_string();
    assert!(uninspectable.contains("cannot inspect"), "{uninspectable}");
    assert!(!uninspectable.contains("has no"), "{uninspectable}");
}

/// A lock over the snapshot bound fails its read with a clear size message
/// instead of being slurped whole for comparison.
#[test]
fn an_oversize_lock_refuses_its_snapshot_read() {
    let project = tempfile::tempdir().unwrap();
    let lock = project.path().join("mix.lock");
    let oversize = vec![b'%'; 16 * 1024 * 1024 + 1];
    std::fs::write(&lock, &oversize).unwrap();
    let error = read_lock(&lock, "Mix").unwrap_err().to_string();
    assert!(error.contains("lock snapshot limit"), "{error}");
    assert!(error.contains("mix.lock"), "{error}");
}
