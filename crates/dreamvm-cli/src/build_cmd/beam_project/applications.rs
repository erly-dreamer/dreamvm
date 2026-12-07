//! Application-graph discovery and normalization.
//!
//! Turns a producer's build output into ordinary OTP application trees and
//! rejects native assets the DREAM build cannot carry.

use std::path::Path;

use super::exec::{
    PRODUCER_OUTPUT_LIMIT_BYTES, ProducerCommand, ProducerExecution, execute_producer_command,
    producer_command_failure,
};
use super::{
    ApplicationSection, BuildError, MixProducerWorkspace, ProducerPackageCache,
    ProducerPackageManager, ResolvedMixTool, read_bounded_file,
};

pub(super) fn mix_project_has_dependencies(
    tool: &ResolvedMixTool,
    project: &Path,
    workspace: &MixProducerWorkspace,
    timeout_seconds: u64,
    producer_path: &std::ffi::OsStr,
    package_cache: Option<&ProducerPackageCache>,
) -> Result<bool, BuildError> {
    let command = ProducerCommand::mix(tool, project, workspace, &["deps", "--all"])
        .with_package_cache(package_cache, ProducerPackageManager::Mix)
        .with_path(producer_path);
    let output = execute_producer_command(
        &command,
        ProducerExecution::from_timeout_seconds(timeout_seconds),
    )?;
    if !output.status.success() {
        return Err(producer_command_failure(&command, &output));
    }
    if output.stdout.omitted_bytes() > 0 {
        return Err(BuildError::BadProducer(format!(
            "`{}` produced more than {} bytes on stdout; DREAM cannot determine the locked dependency set from truncated output",
            command.label(),
            PRODUCER_OUTPUT_LIMIT_BYTES
        )));
    }
    let stdout = output.stdout.rendered("stdout");
    Ok(mix_deps_output_has_entries(&stdout))
}

pub(super) fn mix_deps_output_has_entries(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|line| line.trim_start().starts_with("* "))
}

pub(super) fn discover_mix_applications(
    build_path: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    discover_application_graph(
        &build_path.join("lib"),
        normalized_root,
        "Mix",
        |_, _| false,
        true,
    )
}

pub(super) fn discover_application_graph(
    root: &Path,
    normalized_root: &Path,
    label: &str,
    ignore: impl Fn(&str, &std::fs::FileType) -> bool,
    include_consolidated: bool,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        BuildError::BadProducer(format!(
            "{label} produced no application graph at {}: {error}",
            root.display()
        ))
    })?;
    let mut roots = entries.collect::<Result<Vec<_>, _>>().map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
    })?;
    roots.sort_by_key(std::fs::DirEntry::file_name);
    let mut applications = Vec::with_capacity(roots.len());
    for entry in roots {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        // Bookkeeping exceptions apply to their expected entry kind only; the
        // same name as another kind falls through to the diagnostic below.
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| ignore(name, &file_type))
        {
            continue;
        }
        if !file_type.is_dir() {
            return Err(BuildError::BadProducer(format!(
                "unexpected non-directory in {label} application graph: {}",
                entry.path().display()
            )));
        }
        applications.push(discover_application(
            &entry.path(),
            normalized_root,
            label,
            include_consolidated,
        )?);
    }
    if applications.is_empty() {
        return Err(BuildError::BadProducer(format!(
            "{label} application graph {} is empty",
            root.display()
        )));
    }
    applications.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    Ok(applications)
}

fn discover_application(
    root: &Path,
    normalized_root: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<ApplicationSection, BuildError> {
    validate_application_layout(root, label, include_consolidated)?;
    let ebin = root.join("ebin");
    if !ebin.is_dir() {
        return Err(BuildError::BadProducer(format!(
            "{label} application {} has no ebin directory",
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
            "{label} application {} must contain exactly one ebin/*.app resource; found {}",
            root.display(),
            app_resources.len()
        )));
    }
    let resource_path = app_resources[0].path();
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_release::app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadProducer(format!("{}: {error}", resource_path.display()))
    })?;
    let version = match resource.vsn {
        Some(erly_release::app_resource::Vsn::Literal(version)) => version,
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
            "{label} output directory {} does not match .app identity {name:?}",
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
            "{label} application {name:?} has no compiled ebin/*.beam output"
        )));
    }
    let normalized = normalized_root.join(&name);
    normalize_application(root, &normalized, label, include_consolidated)?;
    Ok(ApplicationSection {
        name,
        version,
        path: normalized,
    })
}

fn validate_application_layout(
    root: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<(), BuildError> {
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
            && !(include_consolidated && name == "consolidated")
            && name != ".mix"
            && name != "src"
            && name != "include"
            && name != "mix.rebar.config"
        {
            return Err(BuildError::BadProducer(format!(
                "{label} application {} contains unsupported output {}; only complete ebin/ and priv/ trees can be bundled",
                root.display(),
                entry.path().display()
            )));
        }
    }
    reject_unsupported_native_assets(&root.join("ebin"), label, false)?;
    let consolidated = root.join("consolidated");
    if consolidated.exists() {
        reject_unsupported_native_assets(&consolidated, label, false)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        reject_unsupported_native_assets(&canonical_priv, label, true)?;
    }
    Ok(())
}

fn normalize_application(
    root: &Path,
    normalized: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<(), BuildError> {
    let ebin = normalized.join("ebin");
    std::fs::create_dir_all(&ebin).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", ebin.display()))
    })?;
    copy_application_tree(&root.join("ebin"), &ebin, label)?;
    let consolidated = root.join("consolidated");
    if include_consolidated && consolidated.is_dir() {
        copy_mix_consolidated(&consolidated, &ebin)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        copy_application_tree(&canonical_priv, &normalized.join("priv"), label)?;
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

fn copy_application_tree(source: &Path, destination: &Path, label: &str) -> Result<(), BuildError> {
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
                "{label} application contains an internal symbolic link, which cannot be normalized safely: {}",
                entry.path().display()
            )));
        }
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_application_tree(&entry.path(), &target, label)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        if target.exists() {
            return Err(BuildError::BadProducer(format!(
                "{label} application output would create duplicate normalized path {}",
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

pub(in super::super) fn reject_unsupported_native_assets(
    directory: &Path,
    label: &str,
    reject_executables: bool,
) -> Result<(), BuildError> {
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
                "{label} application contains a symbolic link, which is not a normalized bundle input: {}",
                entry.path().display()
            )));
        }
        if file_type.is_dir() {
            reject_unsupported_native_assets(&entry.path(), label, reject_executables)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains an unsupported filesystem entry: {}",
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
        if native_extension || (executable && reject_executables) {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains unsupported native asset or executable port {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}
