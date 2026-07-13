//! BEAM-language build project adapters.
//!
//! Adapters compile and normalize project output into ordinary OTP application
//! trees. The parent build command passes those trees to the canonical packer,
//! which owns archive validation, limits, hashing, and encoding.

use std::path::{Path, PathBuf};

use super::{
    ApplicationSection, BeamProjectSection, BuildError, MixProjectSection, read_bounded_file,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProducerCommand {
    program: PathBuf,
    args: Vec<std::ffi::OsString>,
    current_dir: PathBuf,
    env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    env_remove: Vec<std::ffi::OsString>,
}

pub(super) struct ProducedApplications {
    applications: Vec<ApplicationSection>,
    _normalized_roots: Option<tempfile::TempDir>,
}

impl ProducedApplications {
    pub(super) fn applications(&self) -> &[ApplicationSection] {
        &self.applications
    }
}

impl ProducerCommand {
    fn mix(program: PathBuf, project: &Path, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(std::ffi::OsString::from).collect(),
            current_dir: project.to_path_buf(),
            env: [(
                std::ffi::OsString::from("MIX_ENV"),
                std::ffi::OsString::from("prod"),
            )]
            .into_iter()
            .collect(),
            env_remove: vec![std::ffi::OsString::from("MIX_BUILD_PATH")],
        }
    }

    fn label(&self) -> String {
        let args = self
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        format!("{} {args}", self.program.display())
    }
}

pub(super) fn produce(
    projects: &[BeamProjectSection],
    manifest_dir: &Path,
) -> Result<ProducedApplications, BuildError> {
    let normalized_roots = (!projects.is_empty())
        .then(tempfile::tempdir)
        .transpose()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create temporary normalized application roots: {error}"
            ))
        })?;
    let mut applications = Vec::new();
    for (index, producer) in projects.iter().enumerate() {
        match producer {
            BeamProjectSection::Mix(producer) => {
                let staging = normalized_roots
                    .as_ref()
                    .expect("non-empty producer list has staging")
                    .path()
                    .join(index.to_string());
                applications.extend(run_mix_producer(producer, manifest_dir, &staging)?);
            }
        }
    }
    Ok(ProducedApplications {
        applications,
        _normalized_roots: normalized_roots,
    })
}

fn run_mix_producer(
    producer: &MixProjectSection,
    manifest_dir: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_manifest_path(manifest_dir, &producer.project);
    let project = std::fs::canonicalize(&project).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot resolve Mix project {}: {error}",
            project.display()
        ))
    })?;
    if !project.join("mix.exs").is_file() {
        return Err(BuildError::BadProducer(format!(
            "Mix project {} has no mix.exs",
            project.display()
        )));
    }
    let tool = resolve_mix_tool(manifest_dir, &producer.tool);
    let lock_path = project.join("mix.lock");
    let lock_before = read_optional_file(&lock_path).map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", lock_path.display()))
    })?;
    let has_dependencies = mix_project_has_dependencies(&tool, &project)?;
    if lock_before.is_none() && has_dependencies {
        return Err(BuildError::BadProducer(format!(
            "Mix project {} declares dependencies but has no {}; run `mix deps.get`, review the resulting lock, and rebuild",
            project.display(),
            lock_path.display()
        )));
    }

    if has_dependencies {
        let deps = ProducerCommand::mix(tool.clone(), &project, &["deps.get", "--check-locked"]);
        let deps_result = run_producer_command(&deps);
        ensure_lock_unchanged(&lock_path, lock_before.as_deref())?;
        deps_result?;
    }

    let compile = ProducerCommand::mix(tool, &project, &["compile"]);
    let compile_result = run_producer_command(&compile);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref())?;
    compile_result?;

    discover_mix_applications(&project, normalized_root)
}

fn resolve_manifest_path(manifest_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn resolve_mix_tool(manifest_dir: &Path, tool: &Path) -> PathBuf {
    if tool.is_absolute() || tool.components().count() == 1 {
        tool.to_path_buf()
    } else {
        manifest_dir.join(tool)
    }
}

fn read_optional_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn ensure_lock_unchanged(path: &Path, before: Option<&[u8]>) -> Result<(), BuildError> {
    let after = read_optional_file(path).map_err(|error| {
        BuildError::BadProducer(format!("cannot re-read {}: {error}", path.display()))
    })?;
    if after.as_deref() != before {
        return Err(BuildError::BadProducer(format!(
            "Mix changed {}; restore the lock, then rebuild",
            path.display()
        )));
    }
    Ok(())
}

fn run_producer_command(command: &ProducerCommand) -> Result<(), BuildError> {
    let output = execute_producer_command(command)?;
    if output.status.success() {
        std::io::Write::write_all(&mut std::io::stdout(), &output.stdout).ok();
        std::io::Write::write_all(&mut std::io::stderr(), &output.stderr).ok();
        return Ok(());
    }
    Err(producer_command_failure(command, &output))
}

fn execute_producer_command(command: &ProducerCommand) -> Result<std::process::Output, BuildError> {
    let mut child = std::process::Command::new(&command.program);
    child
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env);
    for name in &command.env_remove {
        child.env_remove(name);
    }
    child.output().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::NotFound {
            "; install the pinned Elixir/Mix toolchain or set `tool` to its executable"
        } else {
            ""
        };
        BuildError::BadProducer(format!(
            "cannot run `{}` in {}: {error}{hint}",
            command.label(),
            command.current_dir.display()
        ))
    })
}

fn producer_command_failure(
    command: &ProducerCommand,
    output: &std::process::Output,
) -> BuildError {
    BuildError::BadProducer(format!(
        "`{}` failed with {}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn mix_project_has_dependencies(tool: &Path, project: &Path) -> Result<bool, BuildError> {
    let command = ProducerCommand::mix(tool.to_path_buf(), project, &["deps", "--all"]);
    let output = execute_producer_command(&command)?;
    if !output.status.success() {
        return Err(producer_command_failure(&command, &output));
    }
    Ok(mix_deps_output_has_entries(&output.stdout))
}

fn mix_deps_output_has_entries(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|line| line.trim_start().starts_with("* "))
}

fn discover_mix_applications(
    project: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let lib = project.join("_build/prod/lib");
    let entries = std::fs::read_dir(&lib).map_err(|error| {
        BuildError::BadProducer(format!(
            "Mix produced no application graph at {}: {error}",
            lib.display()
        ))
    })?;
    let mut roots = entries.collect::<Result<Vec<_>, _>>().map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", lib.display()))
    })?;
    roots.sort_by_key(std::fs::DirEntry::file_name);
    let mut applications = Vec::with_capacity(roots.len());
    for entry in roots {
        if !entry
            .file_type()
            .map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot inspect {}: {error}",
                    entry.path().display()
                ))
            })?
            .is_dir()
        {
            return Err(BuildError::BadProducer(format!(
                "unexpected non-directory in Mix application graph: {}",
                entry.path().display()
            )));
        }
        applications.push(discover_mix_application(&entry.path(), normalized_root)?);
    }
    if applications.is_empty() {
        return Err(BuildError::BadProducer(format!(
            "Mix application graph {} is empty",
            lib.display()
        )));
    }
    applications.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    Ok(applications)
}

fn discover_mix_application(
    root: &Path,
    normalized_root: &Path,
) -> Result<ApplicationSection, BuildError> {
    validate_mix_application_layout(root)?;
    let ebin = root.join("ebin");
    if !ebin.is_dir() {
        return Err(BuildError::BadProducer(format!(
            "Mix application {} has no ebin directory",
            root.display()
        )));
    }
    let mut app_resources = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?;
    app_resources.retain(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "app")
    });
    app_resources.sort_by_key(std::fs::DirEntry::file_name);
    if app_resources.len() != 1 {
        return Err(BuildError::BadProducer(format!(
            "Mix application {} must contain exactly one ebin/*.app resource; found {}",
            root.display(),
            app_resources.len()
        )));
    }
    let resource_path = app_resources[0].path();
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadProducer(format!("{}: {error}", resource_path.display()))
    })?;
    let version = match resource.vsn {
        Some(erly_app_resource::Vsn::Literal(version)) => version,
        _ => {
            return Err(BuildError::BadProducer(format!(
                "{} must contain a literal version",
                resource_path.display()
            )));
        }
    };
    let name = resource.name.as_str().to_string();
    if root.file_name().and_then(|value| value.to_str()) != Some(name.as_str()) {
        return Err(BuildError::BadProducer(format!(
            "Mix output directory {} does not match .app identity {name:?}",
            root.display()
        )));
    }
    let has_beam = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "beam")
        });
    if !has_beam {
        return Err(BuildError::BadProducer(format!(
            "Mix application {name:?} has no compiled ebin/*.beam output"
        )));
    }
    let normalized = normalized_root.join(&name);
    normalize_mix_application(root, &normalized)?;
    Ok(ApplicationSection {
        name,
        version,
        path: normalized,
    })
}

fn validate_mix_application_layout(root: &Path) -> Result<(), BuildError> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
        })?;
        let name = entry.file_name();
        if name != "ebin"
            && name != "priv"
            && name != "consolidated"
            && name != ".mix"
            && name != "src"
            && name != "include"
            && name != "mix.rebar.config"
        {
            return Err(BuildError::BadProducer(format!(
                "Mix application {} contains unsupported output {}; only complete ebin/ and priv/ trees can be bundled",
                root.display(),
                entry.path().display()
            )));
        }
    }
    reject_unsupported_native_assets(root, &root.join("ebin"))?;
    let consolidated = root.join("consolidated");
    if consolidated.exists() {
        reject_unsupported_native_assets(root, &consolidated)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        reject_unsupported_native_assets(&canonical_priv, &canonical_priv)?;
    }
    Ok(())
}

fn normalize_mix_application(root: &Path, normalized: &Path) -> Result<(), BuildError> {
    let ebin = normalized.join("ebin");
    std::fs::create_dir_all(&ebin).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", ebin.display()))
    })?;
    copy_mix_tree(&root.join("ebin"), &ebin)?;
    let consolidated = root.join("consolidated");
    if consolidated.is_dir() {
        copy_mix_consolidated(&consolidated, &ebin)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        copy_mix_tree(&canonical_priv, &normalized.join("priv"))?;
    }
    Ok(())
}

fn copy_mix_consolidated(source: &Path, ebin: &Path) -> Result<(), BuildError> {
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|value| value.to_str()) != Some("beam")
        {
            return Err(BuildError::BadProducer(format!(
                "Mix consolidated output must contain only .beam files: {}",
                entry.path().display()
            )));
        }
        let destination = ebin.join(entry.file_name());
        if destination.exists() {
            return Err(BuildError::BadProducer(format!(
                "Mix application output would create duplicate normalized path {}",
                destination.display()
            )));
        }
        std::fs::copy(entry.path(), &destination).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize consolidated module {} to {}: {error}",
                entry.path().display(),
                destination.display()
            ))
        })?;
    }
    Ok(())
}

fn copy_mix_tree(source: &Path, destination: &Path) -> Result<(), BuildError> {
    std::fs::create_dir_all(destination).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", destination.display()))
    })?;
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an internal symbolic link, which cannot be normalized safely: {}",
                entry.path().display()
            )));
        }
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_mix_tree(&entry.path(), &target)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        if target.exists() {
            return Err(BuildError::BadProducer(format!(
                "Mix application output would create duplicate normalized path {}",
                target.display()
            )));
        }
        std::fs::copy(entry.path(), &target).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize {} to {}: {error}",
                entry.path().display(),
                target.display()
            ))
        })?;
    }
    Ok(())
}

fn reject_unsupported_native_assets(root: &Path, directory: &Path) -> Result<(), BuildError> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
    })? {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains a symbolic link, which is not a normalized bundle input: {}",
                entry.path().display()
            )));
        }
        if file_type.is_dir() {
            reject_unsupported_native_assets(root, &entry.path())?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        let extension = entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let native_extension = matches!(
            extension.as_str(),
            "so" | "dylib" | "dll" | "exe" | "a" | "o"
        );
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            entry
                .metadata()
                .map_err(|error| {
                    BuildError::BadProducer(format!(
                        "cannot inspect {}: {error}",
                        entry.path().display()
                    ))
                })?
                .permissions()
                .mode()
                & 0o111
                != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let relative = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(&entry.path())
            .to_path_buf();
        if native_extension || (executable && relative.starts_with("priv")) {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains unsupported native asset or executable port {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn mix_command_plan_is_structured_and_forces_production() {
        let command = ProducerCommand::mix(
            PathBuf::from("/opt/pinned/bin/mix"),
            Path::new("/srv/ledger"),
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
            Some(&std::ffi::OsString::from("prod"))
        );
        assert_eq!(
            command.env_remove,
            vec![std::ffi::OsString::from("MIX_BUILD_PATH")]
        );

        let compile =
            ProducerCommand::mix(PathBuf::from("mix"), Path::new("/srv/ledger"), &["compile"]);
        assert_eq!(compile.args, ["compile"].map(std::ffi::OsString::from));
        assert!(mix_deps_output_has_entries(
            b"* telemetry 1.4.1 (Hex package)\n"
        ));
        assert!(!mix_deps_output_has_entries(b""));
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
                format!(
                    "{{application, {name}, [{{vsn, \"{version}\"}}, {{modules, [{name}]}}]}}."
                ),
            )
            .unwrap();
            std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
        }
        let consolidated = project.path().join("_build/prod/lib/ant/consolidated");
        std::fs::create_dir_all(&consolidated).unwrap();
        std::fs::write(consolidated.join("Elixir.Protocol.beam"), b"FOR1protocol").unwrap();
        let applications = discover_mix_applications(project.path(), normalized.path()).unwrap();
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
            "#!/bin/sh\nif [ \"$1 $2\" = \"deps --all\" ]; then echo '* telemetry'; fi\n",
        );

        let applications = run_mix_producer(
            &MixProjectSection {
                project: project.path().to_path_buf(),
                tool: mix,
            },
            Path::new("/unused"),
            normalized.path(),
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

        let error = mix_project_has_dependencies(&mix, project.path()).unwrap_err();

        assert!(error.to_string().contains("failed with"));
        assert!(error.to_string().contains("partial dependency"));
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
        let incomplete = discover_mix_applications(project.path(), normalized.path()).unwrap_err();
        assert!(incomplete.to_string().contains("no compiled ebin/*.beam"));

        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();
        std::fs::create_dir_all(root.join("priv")).unwrap();
        std::fs::write(root.join("priv/probe.so"), b"native").unwrap();
        let native = discover_mix_applications(project.path(), normalized.path()).unwrap_err();
        assert!(native.to_string().contains("unsupported native asset"));
    }

    #[test]
    fn mix_lock_snapshot_detects_mutation() {
        let project = tempfile::tempdir().unwrap();
        let lock = project.path().join("mix.lock");
        std::fs::write(&lock, b"%{}\n").unwrap();
        let before = std::fs::read(&lock).unwrap();
        ensure_lock_unchanged(&lock, Some(&before)).unwrap();
        std::fs::write(&lock, b"%{changed: true}\n").unwrap();
        let error = ensure_lock_unchanged(&lock, Some(&before)).unwrap_err();
        assert!(error.to_string().contains("restore the lock"));
    }
}
