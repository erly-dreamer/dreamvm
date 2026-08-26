//! Selected owned I/O and sibling-reply boundary guard.

#[test]
fn selected_common_owned_reply_uses_the_shared_completion_adapter() {
    let erlang = include_str!("../src/lib.rs");
    let resume = include_str!("../../dreamvm-error/src/resume.rs");

    assert!(erlang.contains("dreamvm_error::resume::return_owned(reply)"));
    assert!(!erlang.contains("struct OwnedTrapReply("));
    assert!(!erlang.contains("impl dreamvm_error::ResumeRecipe for OwnedTrapReply {"));

    for required in [
        "enum OwnedCompletionRecipe {",
        "pub fn return_owned(value: OwnedTerm) -> Box<dyn ResumeRecipe + Send>",
        "pub fn raise_owned(exception: OwnedException) -> Box<dyn ResumeRecipe + Send>",
        "Self::Return(value) => context.return_owned_term(value)",
        "Self::Raise(exception) => context.raise_owned_exception(exception)",
    ] {
        assert!(
            resume.contains(required),
            "missing shared owned adapter: {required}"
        );
    }
}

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
