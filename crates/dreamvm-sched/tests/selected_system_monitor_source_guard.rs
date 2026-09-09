//! Structural laws for selected system-monitor notification ownership.
//!
//! The selected scheduler retains monitor events as rootless semantic sources
//! until exact-generation host ingress can prepare and publish them in the
//! monitor process. These guards pin the event shapes, source recovery, and
//! the real BEAM fixtures that exercise every migrated notification kind.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_events_encode_the_exact_monitor_tuple_and_property_order() {
    let helpers = source("crates/dreamvm-sched/src/run_loop/helpers.rs");
    let event = rust_item(&helpers, "pub(super) enum SelectedSystemMonitorEvent");
    for variant in ["LargeHeap", "LongGc", "LongSchedule", "LongMessageQueue"] {
        assert!(event.contains(variant), "missing selected event {variant}");
    }

    let heap = rust_item(&helpers, "fn encode_heap_properties<'build>(");
    let keys = [
        "heap_size",
        "old_heap_size",
        "stack_size",
        "mbuf_size",
        "heap_block_size",
        "old_heap_block_size",
    ];
    let mut cursor = 0usize;
    for key in keys {
        let next = heap[cursor..]
            .find(&format!("\"{key}\""))
            .unwrap_or_else(|| panic!("heap property {key} is missing"));
        cursor += next;
    }

    let encode = rust_item(&helpers, "impl Encode for SelectedSystemMonitorEvent");
    for tag in [
        "large_heap",
        "long_gc",
        "long_schedule",
        "long_message_queue",
    ] {
        assert!(encode.contains(tag), "missing selected monitor tag {tag}");
    }
    assert!(encode.contains("Self::encode_property(context, \"timeout\""));
    assert!(encode.contains("Self::encode_property(context, \"in\""));
    assert!(encode.contains("Self::encode_property(context, \"out\""));
    assert!(encode.contains("context.tuple(&[monitor, process, kind, properties])"));
}

#[test]
fn monitor_ingress_is_generation_bound_and_recovers_the_exact_source() {
    let helpers = source("crates/dreamvm-sched/src/run_loop/helpers.rs");
    let queue = rust_item(
        &helpers,
        "pub(super) fn queue_selected_system_monitor_event(",
    );
    for required in [
        "SelectedHostSendSource::from_typed(event)",
        "send_selected_host_source(",
        "monitor.clone(),",
        "SendDest::LocalPid(monitor.clone())",
        "Err(source)",
        "source.retire_with_incident()",
    ] {
        assert!(queue.contains(required), "monitor ingress lost {required}");
    }
    for forbidden in ["Term::", "OffHeapTerm", "PreparedTermBuildPlan"] {
        assert!(
            !queue.contains(forbidden),
            "monitor ingress regained forbidden carrier {forbidden}"
        );
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let accept = rust_item(
        &kernel,
        "pub(crate) fn accept_selected_rust_host_send_source(",
    );
    assert!(accept.contains("directory_generation(&subject)"));
    assert!(accept.contains("install_selected_send(&subject, generation, pending)"));

    let drive = rust_item(&kernel, "pub(crate) fn drive_rust_host_selected_send(");
    assert!(drive.contains("SelectedHostSendPreparation::Retry"));
    assert!(drive.contains("restore_rust_host_selected_send"));
    assert!(drive.contains("RustHostResidentSendSettlement::Retry"));
}

#[test]
fn every_selected_producer_has_real_beam_runtime_evidence() {
    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    for variant in ["LargeHeap", "LongGc", "LongSchedule", "LongMessageQueue"] {
        assert_eq!(
            run_loop
                .matches(&format!("SelectedSystemMonitorEvent::{variant}"))
                .count(),
            1,
            "selected producer {variant} must have one scheduler site"
        );
    }
    assert_eq!(
        run_loop
            .matches("queue_selected_system_monitor_event(")
            .count(),
        4
    );

    let runtime = source("crates/dreamvm-sched/tests/system_monitor_hooks.rs");
    for fixture in [
        "system_monitor_large_heap",
        "system_monitor_long_gc",
        "system_monitor_long_schedule",
        "system_monitor_long_message_queue",
    ] {
        assert!(
            runtime.contains(&format!("run_fixture(\"{fixture}\")")),
            "selected producer lost real fixture {fixture}"
        );
    }
}
