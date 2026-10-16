//! Where the workspace lives, shared by every xtask command.

use std::path::{Path, PathBuf};

/// The workspace root, found by walking up from xtask's `CARGO_MANIFEST_DIR`.
pub(crate) fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .map(PathBuf::from)
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
}

/// Every `.rs` file under `dir` whose text satisfies `matches`, sorted.
///
/// Build output (`target`) and hidden directories are skipped. This is the
/// std-only stand-in for shelling out to `rg -l`: a gate that needs a file
/// prefilter should not need a ripgrep binary on `PATH`.
pub(crate) fn rust_files_where(
    dir: &Path,
    matches: impl Fn(&str) -> bool,
) -> Result<Vec<PathBuf>, String> {
    fn walk(
        dir: &Path,
        matches: &dyn Fn(&str) -> bool,
        found: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let entries =
            std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("cannot read an entry of {}: {e}", dir.display()))?
                .path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    walk(&path, matches, found)?;
                }
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && std::fs::read_to_string(&path).is_ok_and(|text| matches(&text))
            {
                found.push(path);
            }
        }
        Ok(())
    }

    let mut found = Vec::new();
    walk(dir, &matches, &mut found)?;
    found.sort();
    Ok(found)
}
