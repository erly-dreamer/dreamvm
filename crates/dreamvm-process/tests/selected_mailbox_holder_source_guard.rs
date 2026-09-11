//! Source guards for the selected resident mailbox publication boundary.

use std::fs;
use std::path::Path;

#[path = "support/rust_source.rs"]
mod rust_source;

fn process_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|error| panic!("failed to read process source {name}: {error}"))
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
fn selected_signal_holder_remains_resident_and_recipe_driven() {
    let inbox = process_source("inbox.rs");
    for declaration in [
        "pub struct ResidentSignalPublicationRecipe",
        "pub struct ResidentSignalPublicationDraft",
        "pub struct PreparedResidentSignalPublication",
        "pub struct PrevalidatedResidentSignalPublication",
    ] {
        assert!(inbox.contains(declaration), "missing {declaration}");
    }
    assert!(inbox.contains("enum PreparedSignalTarget"));
    for arity in ["Zero {", "One {", "Two {"] {
        assert!(inbox.contains(arity), "missing fixed signal target {arity}");
    }

    let signals = process_source("signal_queue.rs");
    let signal = declaration_body(&signals, "pub enum Signal");
    let signal_fields = signal
        .lines()
        .filter(|line| !line.trim_start().starts_with("///"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(signal_fields.contains("ResidentSignalRoot"));
    assert!(!signal_fields.contains("OwnedTerm"));
    assert!(!signal_fields.contains("OwnedMessageEnvelope"));
    assert!(!signal_fields.contains("OwnedSeqTraceToken"));
    let signals_code = rust_source::code(&signals);
    let visitor_marker = "pub(crate) fn visit_execution_roots_mut<'roots>(";
    let visitor = rust_source::item(&signals, visitor_marker);
    assert_eq!(signals_code.matches(visitor_marker).count(), 1);
    assert!(
        visitor
            .contains("mut visit: impl FnMut(SignalExecutionRootKind, &'roots mut ExecutionWord)")
    );
    assert!(rust_source::has_immediate_prefix(
        &signals,
        visitor_marker,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    "
    ));
}

#[test]
fn reservation_is_safe_exact_and_borrow_free() {
    let inbox = process_source("inbox.rs");
    for declaration in [
        "struct InboxPublicationBrand",
        "struct InboxPublicationSnapshot",
        "struct InboxPublicationFinalState",
        "struct InboxPublicationRollback",
    ] {
        assert!(inbox.contains(declaration), "missing {declaration}");
    }
    for law in [
        "issued_epoch: AtomicU64",
        "active_epoch: AtomicU64",
        "epoch.checked_add(1)",
        "expected_final_state != Some(final_state)",
        "impl Drop for InboxPublicationReservation",
        "compare_exchange(",
    ] {
        assert!(inbox.contains(law), "missing reservation law {law}");
    }

    let reservation = declaration_body(&inbox, "struct InboxPublicationReservation");
    for required in [
        "brand: Arc<InboxPublicationBrand>",
        "epoch: NonZeroU64",
        "rollback: Option<InboxPublicationRollback>",
    ] {
        assert!(
            reservation.contains(required),
            "reservation lacks {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OwnedTerm", "Term", "*const", "*mut", "&'"] {
        assert!(
            !reservation.contains(forbidden),
            "reservation retains forbidden state {forbidden}"
        );
    }
}

#[test]
fn postcommit_publication_is_borrow_bound_and_infallible() {
    let inbox = process_source("inbox.rs");
    let session = declaration_body(
        &inbox,
        "pub struct PreparedSchedulerResidentInboxPostcommitPublication<'inbox>",
    );
    assert!(session.contains("inbox: &'inbox mut Inbox"));
    assert!(session.contains("publication: SchedulerResidentInboxPostcommitPublication"));

    let publish = declaration_body(&inbox, "fn publish_scheduler_resident_inbox_postcommit(");
    for forbidden in [
        ".expect(",
        "assert!(",
        "assert_eq!(",
        "debug_assert",
        ".insert(",
        "compare_exchange",
        "try_reserve",
        "Result<",
    ] {
        assert!(
            !publish.contains(forbidden),
            "postcommit publication regained a fallible tail: {forbidden}"
        );
    }
    assert!(publish.contains("self.priority_messages.push_back(entry)"));
    assert!(publish.contains("self.entries.push_back(entry)"));

    let process = process_source("process.rs");
    assert!(process.contains("pub fn prepare_scheduler_resident_inbox_postcommit("));
    assert!(!process.contains("pub fn publish_scheduler_resident_inbox_postcommit("));
}

#[test]
fn scheduler_built_message_reserves_exact_shape_before_install() {
    let inbox = process_source("inbox.rs");
    let reservation = declaration_body(&inbox, "pub struct InboxMessageInsertionReservation");
    assert!(reservation.contains("credit: ResidentInboxPublicationCredit"));
    assert!(reservation.contains("token: InboxMessageTokenPurpose"));
    assert!(reservation.contains("root_count: usize"));
    for forbidden in ["Term", "OffHeapTerm", "ExecutionWord", "Vec<"] {
        assert!(!reservation.contains(forbidden));
    }

    let reserve = declaration_body(&inbox, "pub fn reserve_message_insertion(");
    assert!(reserve.contains(
        "self.reserve_message_insertion_with_monitor(token, None, priority, root_count)"
    ));
    let exact_reserve = declaration_body(&inbox, "fn reserve_message_insertion_with_monitor(");
    assert!(exact_reserve.contains(".publication_identity"));
    assert!(exact_reserve.contains(".reserve()"));
    assert!(exact_reserve.contains("try_reserve(1)"));
    assert!(exact_reserve.contains("after_message(priority, after.0)"));
    assert!(exact_reserve.contains("reservation: reservation.seal(snapshot)"));

    let publish = declaration_body(&inbox, "pub fn publish_reserved_messages(");
    assert!(publish.contains("reservation.credit.reservation.finish()"));
    assert!(publish.contains("push_back(entry)"));
    assert!(!publish.contains("try_reserve"));
}
