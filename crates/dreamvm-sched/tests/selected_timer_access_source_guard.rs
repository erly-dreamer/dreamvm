//! Source contract for the selected cross-scheduler timer-access closure.
//!
//! The selected runtime has no `cancel_timer` or `read_timer` process-BIF
//! producer yet. Native process homes access their timer through the resident
//! HostOp lane, and substrate timers route their owner-scoped HostOp directly.
//! The legacy by-home `AccessTimer` control record must therefore remain
//! default-only rather than exposing an inactive selected consumer.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the scheduler crate lives below the workspace root")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace().join(path))
        .unwrap_or_else(|error| panic!("failed to read {path}: {error}"))
}

fn declaration_prefix<'source>(source: &'source str, declaration: &str) -> &'source str {
    let end = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    &source[end.saturating_sub(180)..end]
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1).expect("declaration braces balance");
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_cross_scheduler_surface_has_no_timer_access_record() {
    let resources = source("crates/dreamvm-resources/src/cross_sched.rs");
    assert!(resources.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    /// A cross-scheduler `erlang:cancel_timer/1,2`"
    ));

    assert!(resources.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            Self::AccessTimer"
    ));

    assert!(resources.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            // `AccessTimer`"
    ));
}

#[test]
fn selected_process_routing_has_no_timer_access_producer_or_pid_route() {
    let resident_ops = source("crates/dreamvm-process/src/resident_ops.rs");
    let producer = declaration_prefix(&resident_ops, "pub fn route_sibling_timer_access(");
    assert!(producer.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));

    let pid_route = source("crates/dreamvm-process/src/pid_route.rs");
    let target = declaration_body(&pid_route, "fn pid_target(");
    assert!(target.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        CrossSchedSignal::AccessTimer"
    ));
}

#[test]
fn selected_bif_registry_cannot_create_the_legacy_timer_control() {
    let process = source("crates/dreamvm-bif-erlang/src/process.rs");
    for declaration in [
        "fn access_timer(",
        "fn bif_cancel_timer(",
        "fn bif_cancel_timer_1(",
        "fn bif_read_timer(",
        "fn bif_read_timer_1(",
        "fn trap_on_sibling_timer_ack(",
    ] {
        let prefix = declaration_prefix(&process, declaration);
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected build retained legacy declaration {declaration}"
        );
    }
}

#[test]
fn selected_drain_forwards_only_pid_targeted_control_records() {
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    let forward = declaration_body(&drain, "pub(super) fn is_forwardable_cross_sched(");
    assert!(forward.contains("#[cfg(feature = \"term-heap-kernel-migration\")]"));
    assert!(forward.contains("let _ = signal;\n            true"));

    assert!(drain.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            CrossSchedSignal::AccessTimer"
    ));
}
