//! Testable support for the `dreamvm-cli` build script's workspace source archive.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

const TOP_LEVEL_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "LICENSE",
    "NOTICE",
    "rust-toolchain.toml",
];

const TOP_LEVEL_TREES_OR_FILES: &[&str] = &["mise.toml", "licenses", "crates"];

/// Emit Cargo `rerun-if-changed` directives over the included DREAM and erly
/// inputs while building a deterministic metadata stamp (`script_hash` plus the
/// sorted list of `(archive_path, byte_len, mtime_secs, mtime_nanos)`).
///
/// Returns `Ok(None)` if any included file lacks a readable modification
/// timestamp, forcing a safe repack.
pub(crate) fn emit_source_rerun_and_stamp(
    script_hash: u64,
    dream_root: &Path,
    erly_root: &Path,
) -> std::io::Result<Option<String>> {
    let mut files = Vec::new();
    collect_workspace_inputs(dream_root, "dreamvm", true, &mut files)?;
    collect_workspace_inputs(erly_root, "erly", true, &mut files)?;

    let mut stamp = format!("embedded-source-v1\n{script_hash:016x}\n");
    for (archive_path, file) in files {
        let meta = std::fs::metadata(&file)?;
        let Ok(modified) = meta.modified() else {
            return Ok(None);
        };
        let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) else {
            return Ok(None);
        };
        let _ = writeln!(
            stamp,
            "{archive_path}\t{}\t{}.{:09}",
            meta.len(),
            since_epoch.as_secs(),
            since_epoch.subsec_nanos()
        );
    }
    Ok(Some(stamp))
}

pub(crate) fn pack_source_workspaces(
    dream_root: &Path,
    erly_root: &Path,
) -> std::io::Result<Vec<u8>> {
    let mut files = Vec::new();
    collect_workspace_inputs(dream_root, "dreamvm", false, &mut files)?;
    collect_workspace_inputs(erly_root, "erly", false, &mut files)?;

    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (archive_path, file) in files {
            zip.start_file(archive_path, opts)?;
            zip.write_all(&std::fs::read(file)?)?;
        }
        zip.finish()?;
    }
    Ok(buf)
}

fn collect_workspace_inputs(
    root: &Path,
    archive_root: &str,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    for name in TOP_LEVEL_FILES {
        let path = root.join(name);
        if path.is_file() {
            record_source_file(root, archive_root, &path, emit_rerun, out);
        }
    }
    for name in TOP_LEVEL_TREES_OR_FILES {
        let path = root.join(name);
        if path.is_dir() {
            collect_source_tree(root, archive_root, &path, emit_rerun, out)?;
        } else if path.is_file() {
            record_source_file(root, archive_root, &path, emit_rerun, out);
        }
    }
    Ok(())
}

fn collect_source_tree(
    root: &Path,
    archive_root: &str,
    dir: &Path,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    if emit_rerun {
        println!("cargo:rerun-if-changed={}", dir.display());
    }
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            if is_crate_development_dir(root, &entry) {
                continue;
            }
            collect_source_tree(root, archive_root, &entry, emit_rerun, out)?;
        } else if entry.is_file()
            && !matches!(
                entry.file_name().and_then(|name| name.to_str()),
                Some("erl_crash.dump" | "erl_crash.dump.cbor")
            )
        {
            record_source_file(root, archive_root, &entry, emit_rerun, out);
        }
    }
    Ok(())
}

/// The embedded bundle is a compilation source distribution, not a developer
/// checkout. Test suites, examples, and fuzz corpora are intentionally left
/// out; normal crate sources, declared benches, fixtures, licenses, and
/// build-script inputs remain so every `Cargo.toml` target resolves cleanly.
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
        Some("tests" | "examples" | "fuzz")
    )
}

fn record_source_file(
    root: &Path,
    archive_root: &str,
    file: &Path,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) {
    if emit_rerun {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    let rel = file
        .strip_prefix(root)
        .expect("source file is under workspace root")
        .to_string_lossy()
        .replace('\\', "/");
    out.push((format!("{archive_root}/{rel}"), file.to_path_buf()));
}

fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("fixture parent")).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn source_stamp_tracks_script_hash_and_included_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let dream = temp.path().join("dreamvm");
        let erly = temp.path().join("erly");
        for root in [&dream, &erly] {
            write_fixture(&root.join("Cargo.toml"), b"[workspace]\n");
            write_fixture(
                &root.join("crates/example/src/lib.rs"),
                b"pub fn run() {}\n",
            );
        }

        let first = emit_source_rerun_and_stamp(42, &dream, &erly)
            .unwrap()
            .expect("regular tempfiles expose mtimes");
        let second = emit_source_rerun_and_stamp(42, &dream, &erly)
            .unwrap()
            .unwrap();
        assert_eq!(first, second);
        assert_ne!(
            first,
            emit_source_rerun_and_stamp(43, &dream, &erly)
                .unwrap()
                .unwrap()
        );
        write_fixture(
            &dream.join("crates/example/src/lib.rs"),
            b"pub fn run() { let _ = 1; }\n",
        );
        assert_ne!(
            first,
            emit_source_rerun_and_stamp(42, &dream, &erly)
                .unwrap()
                .unwrap()
        );
    }
}
