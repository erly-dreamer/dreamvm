//! Source text of a process module, including the child files split out of it.

use std::fs;
use std::path::Path;

/// Read `src/<name>` and, when a directory named after its stem exists
/// (`inbox.rs` and `inbox/`), append every `.rs` file in it in name order. A
/// source guard asserts on the whole module, wherever its items live.
pub fn module_source(name: &str) -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut text = fs::read_to_string(src.join(name))
        .unwrap_or_else(|error| panic!("failed to read process source {name}: {error}"));
    let children = src.join(name.trim_end_matches(".rs"));
    if let Ok(entries) = fs::read_dir(&children) {
        let mut files: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .collect();
        files.sort();
        for file in files {
            text.push('\n');
            text.push_str(&fs::read_to_string(&file).unwrap_or_else(|error| {
                panic!("failed to read process source {}: {error}", file.display())
            }));
        }
    }
    text
}
