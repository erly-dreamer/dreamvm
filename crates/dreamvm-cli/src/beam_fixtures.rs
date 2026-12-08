//! Precompiled companion modules from the native Cargo dependency graph.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use cargo_metadata::{DependencyKind, Metadata, Package};

pub(crate) type BeamFixtures = BTreeMap<String, Vec<u8>>;

/// Read fixtures from the leaf selected by a dev wrapper's resolved graph.
pub(crate) fn for_leaf(
    metadata: serde_json::Value,
    manifest: &Path,
) -> Result<BeamFixtures, String> {
    let metadata: Metadata = serde_json::from_value(metadata)
        .map_err(|error| format!("cannot read resolved Cargo packages: {error}"))?;
    let canonical_manifest = manifest.canonicalize();
    let root = metadata
        .packages
        .iter()
        .find(|package| {
            let path = package.manifest_path.as_std_path();
            match (&canonical_manifest, path.canonicalize()) {
                (Ok(manifest), Ok(path)) => *manifest == path,
                _ => manifest == path,
            }
        })
        .ok_or_else(|| format!("Cargo did not resolve {}", manifest.display()))?;
    discover(&metadata, root)
}

/// Read fixtures from the native package and its resolved runtime dependencies.
pub(crate) fn discover(metadata: &Metadata, root: &Package) -> Result<BeamFixtures, String> {
    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or("Cargo did not resolve dependencies")?;
    let nodes: BTreeMap<_, _> = resolve.nodes.iter().map(|node| (&node.id, node)).collect();
    let packages: BTreeMap<_, _> = metadata.packages.iter().map(|pkg| (&pkg.id, pkg)).collect();
    let mut fixtures = BeamFixtures::new();
    let mut pending = vec![&root.id];
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let node = nodes
            .get(id)
            .ok_or_else(|| format!("Cargo resolve graph is missing dependency node {id}"))?;
        pending.extend(node.deps.iter().filter_map(|dep| {
            dep.dep_kinds
                .iter()
                .any(|kind| kind.kind == DependencyKind::Normal)
                .then_some(&dep.pkg)
        }));
        let package = packages
            .get(id)
            .ok_or_else(|| format!("Cargo metadata is missing package {id}"))?;
        let Some(paths) = package.metadata.pointer("/dreamvm/beam_fixtures") else {
            continue;
        };
        let manifest = &package.manifest_path;
        let paths = paths.as_array().ok_or_else(|| {
            format!("{manifest}: package.metadata.dreamvm.beam_fixtures must be an array of paths")
        })?;
        let dir = manifest
            .as_std_path()
            .parent()
            .and_then(|path| path.canonicalize().ok())
            .ok_or_else(|| format!("{manifest}: cannot resolve BEAM fixture directory"))?;
        for path in paths {
            let invalid = || {
                format!(
                    "{manifest}: invalid beam_fixtures path {path}; expected a relative .beam path within the package"
                )
            };
            let raw = path.as_str().ok_or_else(invalid)?;
            let path = Path::new(raw);
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(invalid)?;
            if raw.contains(['\\', ':', '\0'])
                || path
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
                || matches!(name.strip_suffix(".beam"), None | Some("" | "." | ".."))
            {
                return Err(invalid());
            }
            let file = dir.join(path).canonicalize().map_err(|error| {
                format!(
                    "{manifest}: cannot resolve BEAM fixture {}: {error}",
                    path.display()
                )
            })?;
            if !file.starts_with(&dir) || !file.is_file() {
                return Err(invalid());
            }
            let bytes = crate::build_cmd::read_bounded_file(
                &file,
                dreamvm_build::MAX_BEAM_BYTES as u64,
                "BEAM file limit",
            )
            .map_err(|error| {
                format!(
                    "{manifest}: cannot read BEAM fixture {}: {error}",
                    path.display()
                )
            })?;
            match fixtures.entry(name.to_owned()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(bytes);
                }
                std::collections::btree_map::Entry::Occupied(entry) if *entry.get() != bytes => {
                    return Err(format!(
                        "{manifest}: conflicting BEAM fixtures named {name:?}"
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(fixtures)
}

/// Write fixtures into a staged ebin without overwriting existing modules.
pub(crate) fn write_to_ebin(fixtures: &BeamFixtures, ebin: &Path) -> Result<(), String> {
    use std::io::Write as _;

    for (name, bytes) in fixtures {
        let path = ebin.join(name);
        std::fs::File::create_new(&path)
            .and_then(|mut file| file.write_all(bytes))
            .map_err(|error| format!("cannot write BEAM fixture {}: {error}", path.display()))?;
    }
    Ok(())
}
