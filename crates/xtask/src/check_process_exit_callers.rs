//! Enforce the scheduler's owner-aware process-removal seam.

use std::fs;
use std::path::{Path, PathBuf};

const DIRECT_EXIT_PATTERNS: &[&str] = &[
    ".table.exit_process(",
    ".table.remove_process_halted(",
    ".process_table_mut().exit_process(",
];

/// Reject direct process-table removals in scheduler-owned runtime layers.
///
/// `ProcessKernel` revokes every VM-scoped resource-owner lease immediately
/// before delegating to `ProcessTable`. A direct call from the BEAM scheduler
/// can otherwise leave a retained owner clone active after its pid is gone.
pub(crate) fn cmd_check_process_exit_callers() -> Result<(), String> {
    let mut rust_files = Vec::new();
    for root in [
        "crates/dreamvm-sched/src",
        "crates/dreamvm-host-runtime/src",
        "crates/dreamvm-interp/src",
    ] {
        collect_rust_files(Path::new(root), &mut rust_files)?;
    }

    let mut violations = Vec::new();
    for path in rust_files {
        if path.ends_with("process_kernel.rs") {
            continue;
        }
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if DIRECT_EXIT_PATTERNS
            .iter()
            .any(|pattern| contains_ignoring_whitespace(&source, pattern))
        {
            violations.push(path);
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-process-exit-callers: ok (scheduler-owned runtime removals use lifecycle seams)"
        );
        return Ok(());
    }

    let paths = violations
        .into_iter()
        .map(|path| format!("  {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "direct ProcessTable exit bypasses resource-owner revocation:\n{paths}\n\
         route removal through Scheduler::terminate_process, \
         ProcessKernel::exit_process, or ProcessKernel::remove_process_halted"
    ))
}

fn contains_ignoring_whitespace(source: &str, pattern: &str) -> bool {
    let Some(first) = pattern.chars().next() else {
        return true;
    };
    let pattern_tail = &pattern[first.len_utf8()..];
    let mut source_chars = source.chars().filter(|ch| !ch.is_whitespace());

    while let Some(ch) = source_chars.next() {
        if ch != first {
            continue;
        }
        let mut candidate = source_chars.clone();
        if pattern_tail
            .chars()
            .all(|expected| candidate.next() == Some(expected))
        {
            return true;
        }
    }

    false
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|error| format!("read directory {}: {error}", dir.display()))?
    {
        let entry = entry.map_err(|error| format!("read {} entry: {error}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::contains_ignoring_whitespace;

    #[test]
    fn whitespace_insensitive_matcher_preserves_compacted_source_behavior() {
        assert!(contains_ignoring_whitespace(
            "kernel\n  . table\u{2003}.exit_process \t(",
            ".table.exit_process("
        ));
        assert!(!contains_ignoring_whitespace(
            "kernel.table.other.exit_process(",
            ".table.exit_process("
        ));
        assert!(contains_ignoring_whitespace("anything", ""));
    }
}
