//! Enforce the scheduler's owner-aware process-removal seam.

use std::fs;
use std::path::{Path, PathBuf};

/// Method spellings that reach `ProcessTable`'s removals directly.
const DIRECT_EXIT_PATTERNS: &[&str] = &[
    ".table.exit_process(",
    ".table.remove_process_halted(",
    ".process_table_mut().exit_process(",
];

/// Path spellings of the same two walks called as free functions.
///
/// `dreamvm-process` owns the exit and halt walks as owner-generic free
/// functions so `ProcessKernel` can run them over its own resident storage.
/// Once they are exported for that, `dreamvm_process::exit_process(self, ..)`
/// reaches the identical cascade from anywhere in these crates -- with no
/// resource-owner revocation in front of it, and matching none of the method
/// patterns above, because there is no receiver to anchor on.
const FREE_FUNCTION_EXIT_PATTERNS: &[&str] = &[
    "dreamvm_process::exit_process(",
    "dreamvm_process::remove_process_halted(",
];

/// Walk names whose import makes the unqualified free-function call spellable.
///
/// An editor's auto-import writes `use dreamvm_process::exit_process;` and
/// then a bare `exit_process(self, ..)`, which spells the path once and never
/// again. Rejecting the import is what makes the qualified patterns above a
/// seam rather than a speed bump.
const FREE_FUNCTION_EXIT_NAMES: &[&str] = &["exit_process", "remove_process_halted"];

/// Reject direct process-table removals in scheduler-owned runtime layers.
///
/// `ProcessKernel` revokes every VM-scoped resource-owner lease before the
/// common owner walk retires the resident from `ResidentStore`. A direct call
/// from the BEAM scheduler can otherwise leave a retained owner clone active
/// after its pid is gone.
///
/// # Why these three roots, and not every crate that names the walk
///
/// The roots are the layers that hold a `ProcessKernel`, or can reach one:
/// `dreamvm-sched` (7) owns it, and `dreamvm-interp` (7) and
/// `dreamvm-host-runtime` (8) run through its scoped resident callbacks.
/// Revocation is something those layers can perform and might forget, which
/// is exactly what a guard is for.
///
/// A crate that holds only a `&mut ProcessTable` is a different case. It has
/// no registry to revoke against, so "route through the seam" is not advice it
/// can take -- the seam's whole input is a kernel it does not have.
/// `RustProcessHost::drive` and `RustProcessHost::exit` in
/// `dreamvm-rust-process` are the documented instances: low-level adapters for
/// users who intentionally drive a table without `dreamvm-sched`, which finish
/// the table lifecycle directly and say so. Scheduler composition of the same
/// hosts goes through `DriveRustProcess::drive` and the kernel.
///
/// `dreamvm-node` (9) was raised as a candidate root because
/// `DreamNode::exit_local_process` calls `ProcessTable::exit_process` in
/// production source. It is the same table-only case, and it is not a root for
/// three separate reasons, each sufficient:
///
/// 1. It cannot revoke. `dreamvm-node` depends on `dreamvm-resources` only for
///    the distribution vocabulary (`DistEvent`, `DistInbox`, `connect_queue`);
///    `ResourceOwnerRegistry` is installed on the kernel from the VM env and
///    exposed nowhere above it. The coordinator's removal seam is
///    `Scheduler::terminate_process`, which it already uses everywhere it
///    removes a scheduler-owned process (`embed.rs`).
/// 2. Nothing production calls the bypassing method. Every caller of
///    `exit_local_process` -- this crate's own unit tests,
///    `crates/dreamvm-node/tests`, `crates/dreamvm-acceptance/tests` -- builds
///    a standalone `ProcessTable::new_in_domain(..)`. There is no kernel and no
///    registry anywhere on that path, so no lease outlives its pid.
///    The daemon's real distributed exit is two-phase and correct: the
///    scheduler removes through `ProcessKernel::exit_process` (revoke, owner
///    walk, then resident retirement), `ProcessState` parks
///    `pending_dist_link_exits`, and the driver's
///    `flush_pending_dist_link_exits` drains them into
///    `flush_local_link_exit`, which emits reverse `DOP_EXIT` frames and
///    removes nothing.
/// 3. Adding the root was measured, and it makes the check worse. The patterns
///    are receiver-anchored, so widening flags
///    `runtime.rs`'s `.process_table_mut().exit_process(` -- a `#[cfg(test)]`
///    unit test -- and does *not* flag `node.rs`'s
///    `proc_table.exit_process(`, the production line that prompted the
///    question, whose receiver is a local binding. A false positive plus a
///    false negative on the one site at issue.
///
/// # Accepted limit
///
/// Point 3 generalises: a local rebind (`let table = &mut self.table;`) evades
/// the receiver-anchored patterns. That is deliberate. Matching a bare
/// `<ident>.exit_process(` would need `#[cfg(test)]` awareness this text scan
/// does not have, and would immediately fire on `dreamvm-interp`'s in-`src`
/// test module. The guard catches the accident -- an engine reaching for the
/// table because it is in scope -- not an author working around it.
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
        if path.ends_with("process_kernel.rs") || path.ends_with("process_kernel/kernel/exit.rs") {
            continue;
        }
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if let Some(spelling) = removal_bypass_spelling(&source) {
            violations.push((path, spelling));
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
        .map(|(path, spelling)| format!("  {} ({spelling})", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "direct ProcessTable exit bypasses resource-owner revocation:\n{paths}\n\
         route removal through Scheduler::terminate_process, \
         ProcessKernel::exit_process, or ProcessKernel::terminate_process"
    ))
}

/// Return the bypassing spelling this source uses, if it uses one.
fn removal_bypass_spelling(source: &str) -> Option<String> {
    let direct = DIRECT_EXIT_PATTERNS
        .iter()
        .chain(FREE_FUNCTION_EXIT_PATTERNS)
        .find(|pattern| contains_ignoring_whitespace(source, pattern));
    if let Some(pattern) = direct {
        return Some((*pattern).to_string());
    }
    imported_removal_walk(source).map(|item| format!("imports the walk: {item}"))
}

/// Return the `use` item that imports one of `dreamvm-process`'s removal walks.
///
/// Only `use` items are inspected. These crates mention `exit_process` dozens
/// of times in prose -- OTP cross-references, cascade-ordering notes, the
/// kernel's own method name -- so a bare identifier scan would be noise, while
/// an import is unambiguous.
fn imported_removal_walk(source: &str) -> Option<String> {
    use_items(source).into_iter().find(|item| {
        item.contains("dreamvm_process")
            && FREE_FUNCTION_EXIT_NAMES
                .iter()
                .any(|name| contains_identifier(item, name))
    })
}

/// Collect each `use` item in the source, joined across the lines it spans.
///
/// rustfmt breaks a wide import across lines, so a line-at-a-time scan would
/// miss `use dreamvm_process::{\n    exit_process,\n    ...\n};` -- which is
/// exactly the shape a grouped import grows into.
fn use_items(source: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut open: Option<String> = None;

    for line in source.lines() {
        let trimmed = line.trim();
        match open.as_mut() {
            Some(item) => item.push_str(trimmed),
            None if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") => {
                open = Some(trimmed.to_string());
            }
            None => continue,
        }
        if open.as_ref().is_some_and(|item| item.contains(';')) {
            items.push(open.take().expect("an open item just terminated"));
        }
    }

    items
}

/// Report whether `name` appears in `haystack` as a whole identifier.
fn contains_identifier(haystack: &str, name: &str) -> bool {
    let mut rest = haystack;
    while let Some(offset) = rest.find(name) {
        let (before, after) = rest.split_at(offset);
        let after = &after[name.len()..];
        if !before.chars().next_back().is_some_and(is_identifier_char)
            && !after.chars().next().is_some_and(is_identifier_char)
        {
            return true;
        }
        rest = after;
    }
    false
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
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
    use super::{contains_identifier, contains_ignoring_whitespace, removal_bypass_spelling};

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

    #[test]
    fn qualified_free_function_call_is_a_bypass() {
        assert_eq!(
            removal_bypass_spelling("dreamvm_process::exit_process(self, pid, reason);").as_deref(),
            Some("dreamvm_process::exit_process(")
        );
        assert_eq!(
            removal_bypass_spelling("dreamvm_process::remove_process_halted(self, pid);")
                .as_deref(),
            Some("dreamvm_process::remove_process_halted(")
        );
    }

    #[test]
    fn importing_the_walk_is_a_bypass_even_across_a_wrapped_group() {
        assert!(
            removal_bypass_spelling("use dreamvm_process::exit_process;\nfoo();").is_some(),
            "a plain import spells the path once and hides every later call"
        );
        assert!(
            removal_bypass_spelling(
                "use dreamvm_process::{\n    ExitReason,\n    exit_process,\n};\n"
            )
            .is_some(),
            "rustfmt wraps a grouped import, so the scan must span lines"
        );
        assert!(
            removal_bypass_spelling("use dreamvm_process::exit_process as run_walk;").is_some(),
            "renaming the import does not change what it reaches"
        );
    }

    #[test]
    fn prose_and_neighbouring_names_stay_clean() {
        assert!(
            removal_bypass_spelling(
                "/// The exit cascade (ProcessTable::exit_process) pushes DOWN signals.\n\
                 // OTP: `erts_do_exit_process` -> `erts_port_release`.\n\
                 self.kernel.exit_process(pid, reason);\n"
            )
            .is_none(),
            "these crates mention the walk in prose constantly; only calls are violations"
        );
        assert!(
            removal_bypass_spelling("use dreamvm_process::{ExitReason, ProcessTable};").is_none(),
            "importing the crate's other items is ordinary"
        );
        assert!(
            removal_bypass_spelling("use dreamvm_process::exit_process_effects;").is_none(),
            "a longer name that merely starts with the walk's is a different item"
        );
    }

    /// The patterns anchor on a receiver, which is what bounds the guard's
    /// roots. Both halves of this test are load-bearing for the scope note on
    /// `cmd_check_process_exit_callers`: the scheduler facade's accessor is
    /// caught, a local binding holding the same table is not.
    ///
    /// Widening to a bare `<ident>.exit_process(` is not a free improvement.
    /// It requires `#[cfg(test)]` awareness this scan does not have, because
    /// `dreamvm-interp` and `dreamvm-node` both unit-test the walk from inside
    /// `src`. If this assertion is ever flipped, re-read that note first.
    #[test]
    fn receiver_anchoring_is_the_boundary_and_a_rebind_escapes_it() {
        assert_eq!(
            removal_bypass_spelling("sched.process_table_mut().exit_process(&pid, reason);")
                .as_deref(),
            Some(".process_table_mut().exit_process("),
            "the scheduler facade's accessor is the shape an engine reaches for"
        );
        assert!(
            removal_bypass_spelling("let table = &mut self.table;\ntable.exit_process(&pid, r);")
                .is_none(),
            "an accepted limit, not an oversight: catching this needs cfg(test) awareness"
        );
    }

    #[test]
    fn identifier_match_respects_both_boundaries() {
        assert!(contains_identifier(
            "use a::{b, exit_process};",
            "exit_process"
        ));
        assert!(!contains_identifier("exit_process_effects", "exit_process"));
        assert!(!contains_identifier("queue_exit_process", "exit_process"));
    }
}
