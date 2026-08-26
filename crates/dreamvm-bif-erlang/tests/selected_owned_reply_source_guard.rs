//! Selected owned I/O and sibling-reply boundary guard.

#[test]
fn selected_io_replies_use_closed_owners_and_destination_builds() {
    let io = include_str!("../src/io_format.rs");
    let process = include_str!("../src/process.rs");

    for required in [
        "slot: dreamvm_process::IoReplyCell",
        "let (_positive_integer, reply) = reply.into_parts();",
        "struct OwnedGeometryReply {",
        "context.return_owned_term_build(self.reply",
        "type IoReplyFuture = dreamvm_error::TrapFuture;",
        "slot: dreamvm_process::IntrospectReplyCell",
        "struct OwnedSiblingAck {",
        "context.return_owned_term(self.ack)",
    ] {
        assert!(
            io.contains(required) || process.contains(required),
            "missing selected owned-reply law: {required}"
        );
    }

    assert!(!io.contains("struct IoReplyPassthrough {\n    slot: Arc<Mutex<Option<"));
    assert!(!io.contains("struct IoReplyGeometry {\n    slot: Arc<Mutex<Option<"));
    assert!(
        !process.contains(
            "fn sibling_ack_trap(\n    slot: Arc<Mutex<Option<dreamvm_term::OffHeapTerm>>>"
        )
    );
}

#[test]
fn selected_o_request_remains_on_the_exact_argument_cohort_frontier() {
    let io = include_str!("../src/io_format.rs");
    let docs = include_str!("../../../docs/crates/dreamvm-bif-erlang.md");

    let future = io
        .split("impl std::future::Future for IoReplyORequest")
        .next()
        .expect("ORequest future declaration exists");
    assert!(future.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n"));
    assert!(docs.contains("process-pole argument cohort"));
    assert!(!io.contains("impl dreamvm_error::ResumeRecipe for OwnedORequest"));
}
