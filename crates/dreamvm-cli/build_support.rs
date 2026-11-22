//! Testable support for the `dreamvm-cli` build script's workspace source archive.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};

pub(crate) fn pack_source_workspaces(
    dream_root: &Path,
    erly_root: &Path,
) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        add_source_workspace(&mut zip, dream_root, "dreamvm", opts)?;
        add_source_workspace(&mut zip, erly_root, "erly", opts)?;
        zip.finish()?;
    }
    Ok(buf)
}

fn add_source_workspace<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", root.display());
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "LICENSE",
        "NOTICE",
        "rust-toolchain.toml",
    ] {
        let path = root.join(name);
        if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    for name in ["mise.toml", "licenses", "crates"] {
        let path = root.join(name);
        if path.is_dir() {
            add_source_tree(zip, root, archive_root, &path, opts)?;
        } else if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    Ok(())
}

fn add_source_tree<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    dir: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            if is_crate_development_dir(root, &entry) {
                continue;
            }
            add_source_tree(zip, root, archive_root, &entry, opts)?;
        } else if entry.is_file()
            && !matches!(
                entry.file_name().and_then(|name| name.to_str()),
                Some("erl_crash.dump" | "erl_crash.dump.cbor")
            )
        {
            add_source_file(zip, root, archive_root, &entry, opts)?;
        }
    }
    Ok(())
}

/// The embedded bundle is a compilation source distribution, not a developer
/// checkout. Test suites, benches, examples, and fuzz corpora are intentionally
/// left out; normal crate sources, fixtures, licenses, and build-script inputs
/// remain.
fn is_crate_development_dir(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 3 || parts[0].as_os_str() != "crates" {
        return false;
    }
    matches!(
        parts[2].as_os_str().to_str(),
        Some("tests" | "benches" | "examples" | "fuzz")
    )
}

fn add_source_file<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    file: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", file.display());
    let rel = file
        .strip_prefix(root)
        .expect("source file is under workspace root")
        .to_string_lossy()
        .replace('\\', "/");
    zip.start_file(format!("{archive_root}/{rel}"), opts)?;
    zip.write_all(&std::fs::read(file)?)?;
    Ok(())
}

fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    Ok(entries)
}
