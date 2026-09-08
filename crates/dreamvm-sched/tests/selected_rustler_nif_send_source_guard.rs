//! Source laws for selected Rustler NIF send ownership and settlement.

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
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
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
fn selected_rustler_send_never_materializes_a_raw_term_source() {
    let rustler = include_str!("../../dreamvm-rustler-shim/src/lib.rs");
    let send = rust_item(
        rustler,
        "pub fn send(self, pid: &LocalPid, message: impl Encoder)",
    );
    assert!(send.contains("CallTerm::Selected(document)"));
    assert!(send.contains("send.nif_send_selected(&pid.0, Arc::clone(document))"));
    assert!(!send.contains("CallTerm::Selected(document) => send.nif_send("));

    let beam = include_str!("../src/beam.rs");
    let selected = rust_item(beam, "fn nif_send_selected(");
    for required in [
        "Arc<dreamvm_bif_traits::NifCallTermDocument>",
        "SelectedEncodeSource::from_owned(msg)",
        "SubstrateQuery::RustlerNifSend",
    ] {
        assert!(
            selected.contains(required),
            "missing selected source law: {required}"
        );
    }
    for forbidden in ["Term::raw", "OffHeapTerm", "into_term"] {
        assert!(
            !selected.contains(forbidden),
            "selected NIF send rebuilt a raw term: {forbidden}"
        );
    }
}

#[test]
fn selected_query_enters_one_parked_caller_transaction() {
    let query = include_str!("../../dreamvm-node-substrate/src/query.rs");
    let variant = rust_item(query, "RustlerNifSend {");
    assert!(variant.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(variant.contains("msg: OffHeapTerm"));
    assert!(variant.contains("#[cfg(feature = \"term-heap-kernel-migration\")]"));
    assert!(variant.contains("msg: dreamvm_nif::SelectedEncodeSource"));

    let kernel = include_str!("../src/process_kernel.rs");
    let admit = rust_item(kernel, "pub(crate) fn admit_rustler_nif_send(");
    for required in [
        "ProcessStatus::TrapWaiting",
        "process.pending_trap.is_some()",
        "task.pending_resident_materialization.is_none()",
        "source.seal()",
        "PendingResidentSend::rustler_nif",
        "with_rescheduled_resident_mut",
        "self.queue_wakeup(caller)",
    ] {
        assert!(
            admit.contains(required),
            "missing admission law: {required}"
        );
    }
    for forbidden in ["execute_nif_send", "OffHeapTerm", "Term::raw"] {
        assert!(
            !admit.contains(forbidden),
            "selected query used a legacy source: {forbidden}"
        );
    }

    let drain = include_str!("../src/run_loop/drain.rs");
    let consume = rust_item(
        drain,
        "fn apply_substrate_query(&mut self, query: SubstrateQuery)",
    );
    assert!(consume.contains(".admit_rustler_nif_send(caller, target, msg, reply)"));
}

#[test]
fn selected_terminal_orders_trace_payload_and_one_shot_reply() {
    let process = include_str!("../../dreamvm-process/src/resident_ops.rs");
    let sources = rust_item(process, "pub fn prepare_owned_resident_nif_send_sources(");
    assert!(sources.contains("seq_trace_event: None"));
    assert!(sources.contains("ResidentOwnedSendPayload::new(source, None)"));
    assert!(!sources.contains("with_prepared_resident_seq_trace_for_send"));

    let task = include_str!("../src/task.rs");
    let reply = rust_item(task, "impl Drop for PendingRustlerNifReply");
    assert!(reply.contains("self.complete(false)"));
    let complete = rust_item(task, "pub(crate) fn complete_rustler_nif(&mut self)");
    assert!(complete.contains("reply.complete(*admitted)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let finish = rust_item(kernel, "fn finish_prepared_selected_send(");
    let trace = finish
        .find("for event in ordinary")
        .expect("ordinary trace publication");
    let payload = finish.find("match payload").expect("payload publication");
    let reply = finish
        .find("rustler.complete_rustler_nif()")
        .expect("Rustler reply terminal");
    assert!(trace < payload && payload < reply);
}
