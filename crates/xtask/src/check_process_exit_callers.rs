//! Enforce the scheduler's owner-aware process-removal seam.

use std::fs;
use std::path::{Path, PathBuf};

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
        let compact: String = source.chars().filter(|ch| !ch.is_whitespace()).collect();
        if compact.contains(".table.exit_process(")
            || compact.contains(".table.remove_process_halted(")
            || compact.contains(".process_table_mut().exit_process(")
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
