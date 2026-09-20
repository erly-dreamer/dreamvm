//! Source-level guard for the cross-crate process-BIF authority boundary.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-process must remain under <workspace>/crates")
        .to_path_buf()
}

fn normalized_whitespace(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn process_bif_function_pointer_names_only_resident_ops() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/process_bif.rs"));
    assert!(
        source.contains("residents: &mut ResidentOps<'_>"),
        "ProcessBifFn must carry the call-scoped ResidentOps capability"
    );
    assert!(
        !source.contains("ProcessTable"),
        "the process-BIF registration surface must not name raw process storage"
    );
}

#[test]
fn interpreter_context_exposes_resident_ops_not_a_table() {
    let source = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let start = source
        .find("pub struct ProcessBifCtx<'a> {")
        .expect("ProcessBifCtx declaration must exist");
    let body = source[start..]
        .split_once("\n}")
        .expect("ProcessBifCtx declaration must close")
        .0;
    assert!(body.contains("pub resident_ops: ResidentOps<'a>"));
    assert!(!body.contains("pub table:"));
    assert!(!body.contains(": &'a mut ProcessTable"));
    assert!(!body.contains(": &mut ProcessTable"));
    assert!(!source.contains("ProcessBifCtx::process_table_mut"));
    assert!(!source.contains("ctx.table"));
}

#[test]
fn resident_ops_has_no_raw_storage_escape_surface() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resident_ops.rs"));
    for forbidden in [
        "impl Deref for ResidentOps",
        "impl DerefMut for ResidentOps",
        "pub fn table(",
        "pub fn process_table(",
        "pub fn process_table_mut(",
        "pub fn get(",
        "pub fn get_mut(",
        "pub fn timers_mut(",
        "pub fn pending_spawns_mut(",
        "pub fn iter(",
        "pub fn run_queue(",
        "pub fn home_directory(",
        "pub fn route_directory(",
    ] {
        assert!(
            !source.contains(forbidden),
            "ResidentOps must not expose forbidden raw authority: {forbidden}"
        );
    }
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn migration_upper_term_producer_boundary_is_explicit() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let residents = read(manifest.join("src/resident_ops.rs"));
    let owner = read(manifest.join("src/resident_owner.rs"));

    assert!(residents.contains("an explicit paired scheduler conversion boundary"));
    assert!(owner.contains("an explicit upper\n//! conversion boundary"));
    for required in [
        "fn deliver_send(",
        "fn route_local_delivery(",
        "fn send_msg_token_prio(",
        "fn deliver_external_user(",
        "fn route_or_deliver_introspect_reply(",
        "fn take_monitor_tag(",
        "fn insert_monitor_tag_of(",
    ] {
        assert!(
            owner.contains(required),
            "the paired ResidentOwner conversion boundary changed: {required}"
        );
    }
    for required in [
        "pub fn send(&mut self, target: &Pid, msg: Term)",
        "pub fn deliver_external(&mut self, target: &Pid, msg: Term)",
        "pub fn io_option(&self, pid: &Pid, key: &AtomIndex) -> Option<Term>",
        "pub fn queue_process_dictionary_write(&mut self, pid: &Pid, key: Term, value: Term)",
        "pub fn seq_trace_token(&self, pid: &Pid) -> Option<SeqTraceToken>",
        "pub fn trace_message_enqueued(&mut self, target: &Pid, message: &Term)",
    ] {
        assert!(
            residents.contains(required),
            "the paired ResidentOps conversion boundary changed: {required}"
        );
    }
}

#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn migration_resident_inbox_terminal_is_one_mandatory_straight_line() {
    let root = workspace_root();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let inbox = read(manifest.join("src/inbox.rs"));
    let process = read(manifest.join("src/process.rs"));
    let residents = read(manifest.join("src/resident_ops.rs"));
    let scheduler = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));

    assert!(!inbox.contains("*const Inbox"));
    assert!(!inbox.contains("std::ptr::from_ref(self)"));
    assert!(!inbox.contains("InstalledResidentInboxPublication"));
    assert!(!inbox.contains("InstalledResidentSignalPublication"));
    for required in [
        "struct InboxPublicationIdentity",
        "struct InboxPublicationBrand",
        "issued_epoch: AtomicU64",
        "active_epoch: AtomicU64",
        "epoch.checked_add(1)",
        "struct InboxPublicationSnapshot",
        "struct InboxPublicationFinalState",
        "struct InboxPublicationRollback",
        "entries_capacity: usize",
        "priority_messages_capacity: usize",
        "high_prio_capacity: usize",
        "save_ptr: usize",
        "priority_save_ptr: usize",
        "message_counts: u64",
        "signal_count: usize",
        "signal_floor: usize",
        "removals: u64",
    ] {
        assert!(
            inbox.contains(required),
            "the safe exact inbox credit lost required state: {required}"
        );
    }
    assert!(inbox.contains("pub struct SchedulerResidentInboxPostcommitPublication"));
    assert!(!inbox.contains("impl Clone for SchedulerResidentInboxPostcommitPublication"));
    assert!(!inbox.contains("impl Drop for SchedulerResidentInboxPostcommitPublication"));
    assert!(inbox.contains("enum PreparedSignalTarget"));
    for required in ["Zero {", "One {", "Two {"] {
        assert!(
            inbox.contains(required),
            "the fixed signal target lost an exact arity: {required}"
        );
    }
    let publication = function_body(&inbox, "fn publish_scheduler_resident_inbox_postcommit(");
    for forbidden in [
        ".expect(",
        "assert!(",
        "assert_eq!(",
        "debug_assert",
        ".insert(",
        "compare_exchange",
    ] {
        assert!(
            !publication.contains(forbidden),
            "postcommit inbox publication regained a fallible tail: {forbidden}"
        );
    }
    assert!(publication.contains("self.priority_messages.push_back(entry)"));
    assert!(publication.contains("self.entries.push_back(entry)"));
    assert!(inbox.contains("self.brand.active_epoch.store(0, Ordering::Release)"));
    assert!(residents.contains("pub fn prepare_exact_current_resident_message("));
    assert!(residents.contains("pub fn prepare_exact_current_resident_signal("));
    assert!(!residents.contains("publish_exact_current_resident_message"));
    assert!(!residents.contains("publish_exact_current_resident_signal"));

    assert!(inbox.contains("pub fn into_identity_staged_entry("));
    let consumer = function_body(&scheduler, "pub(crate) fn drain_selected_resident_staging(");
    let rust_host = consumer
        .split_once("ResidentExecutionKind::RustHost =>")
        .expect("the RustHost rooted holder branch remains explicit")
        .1
        .split_once("ResidentExecutionKind::Fiber =>")
        .expect("the RustHost rooted branch precedes the Fiber branch")
        .0;
    for required in [
        "with_rust_host_action_gc_scope(",
        "RootCountPlan::rust_host(process)",
        "RootScope::split_rust_host(",
        "RustHostRootInventory::new(scope, plan)",
        "install_running_resident_inbox_publication(",
    ] {
        assert!(
            rust_host.contains(required),
            "the rooted RustHost consumer lost its exact authority step: {required}"
        );
    }
    let native = consumer
        .split_once("ResidentExecutionKind::Fiber =>")
        .expect("the Fiber rootless holder branch remains explicit")
        .1;
    for required in [
        "prepare_running_rootless_resident_inbox(front)",
        "ResidentRootlessStagedFrontPreparation::Prepared",
        "publish_running_rootless_resident_inbox(publication)",
        "retire_selected_introspect_request_and_take_owner()",
        "retire_selected_system_task_request_and_take_owner()",
        "front.restore_and_take_owner_claim()",
        "restore_arrival_owner_claim(owner)",
        "front.seal_admission_and_retire()",
        "publication.seal_admission_and_retire()",
        "contain_failed_resident_staged_front(",
    ] {
        assert!(
            native.contains(required),
            "the guarded resident consumer lost a terminal step: {required}"
        );
    }
    for forbidden in [
        "RootCountPlan",
        "RunningRootInventory",
        "install_and_publish_running_resident_inbox",
        "with_active_beam",
        "with_taskless_gc_scope",
        "ProcessTermScope",
        "ResidentSignalRoot",
        "owner_minted_resident_abnormal",
        "ProcessLiveness",
        "IsProcessAlive",
    ] {
        assert!(
            !native.contains(forbidden),
            "rooted authority escaped into the native rootless branch: {forbidden}"
        );
    }
    assert_eq!(
        scheduler
            .matches("selected.replace_reason(containment.reason);")
            .count(),
        1,
        "fatal staged-prefix containment replaces the already-inventoried owner-exit reason once"
    );
    assert!(!consumer.contains("ResidentStagedDrainTransaction::Retry"));
    assert!(!consumer.contains("ResidentStagedDrainOutcome::Retry"));
    assert!(process.contains("pub fn prepare_running_rootless_resident_inbox<'drain>("));
    assert!(process.contains("pub fn publish_running_rootless_resident_inbox<'drain>("));
    assert_eq!(
        process
            .matches("pub fn prepare_scheduler_resident_inbox_postcommit(")
            .count(),
        1,
        "the process owner exposes only the purpose-specific terminal"
    );
}

#[test]
fn migration_mailbox_roots_and_io_replies_keep_one_typed_owner_surface() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let inbox = read(manifest.join("src/inbox.rs"));
    let process = read(manifest.join("src/process.rs"));
    let residents = read(manifest.join("src/resident_ops.rs"));
    let signals = read(manifest.join("src/signal_queue.rs"));
    let owner = read(manifest.join("src/resident_owner.rs"));
    let table = read(manifest.join("src/table.rs"));
    let inbox_code = rust_source::code(&inbox);
    let signals_code = rust_source::code(&signals);

    let inner_entry = function_body(&inbox, "pub enum InboxEntry");
    for required in [
        "term: ExecutionWord",
        "token: ResidentInboxMsgToken",
        "off_heap: bool",
    ] {
        assert!(
            inner_entry.contains(required),
            "the inner mailbox must retain its feature-selected root shape: {required}"
        );
    }
    assert_eq!(
        inner_entry.matches("off_heap: bool").count(),
        1,
        "only the legacy mailbox entry may retain an off-heap residency arm"
    );
    assert!(
        inner_entry.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        off_heap: bool"
        )
    );

    let staged_entry = rust_source::item(&inbox, "pub enum StagedEntry");
    assert!(staged_entry.contains("ResidentMessage(ResidentStagedMessage)"));
    assert!(!staged_entry.contains("ExecutionWord"));
    let staged_message = rust_source::item(&inbox, "pub struct ResidentStagedMessage");
    for required in [
        "source: ResidentStagedMessageSource",
        "token: ResidentStagedSeqTrace",
        "priority: bool",
    ] {
        assert!(
            staged_message.contains(required),
            "one opaque staged message must couple every role: {required}"
        );
    }
    let staged_source = rust_source::item(&inbox, "enum ResidentStagedMessageSource");
    assert!(staged_source.contains("ExactCurrent(dreamvm_term::RegionSetDetachedMailboxCohort)"));
    assert!(staged_source.contains("Owned(Vec<dreamvm_term::OwnedTerm>)"));

    assert!(!inbox.contains("ResidentMessageTokenPlan"));
    assert!(!inbox.contains("detach_exact_source"));
    let heap_detach = function_body(&residents, "fn detach_exact_current_message(");
    assert!(heap_detach.contains("process.with_prepared_resident_seq_trace_for_send("));
    let token_transaction = function_body(
        &process,
        "pub(crate) fn with_prepared_resident_seq_trace_for_send",
    );
    assert!(token_transaction.contains("let output = use_token(Some(&prepared))?;"));
    assert!(token_transaction.contains("self.rare_mut().seq_trace_clock = clock;"));
    assert!(token_transaction.contains("self.flags.seq_trace_token = Some(prepared);"));
    assert!(
        token_transaction
            .find("let output = use_token(Some(&prepared))?;")
            .expect("fallible detach must remain")
            < token_transaction
                .find("self.rare_mut().seq_trace_clock = clock;")
                .expect("clock commit must remain"),
        "the seq-trace clock must commit only after detachment succeeds"
    );
    assert_eq!(
        heap_detach
            .matches("self.detach_message_root_batch(")
            .count(),
        1
    );
    assert!(residents.contains("pub fn detach_exact_current_user_message("));
    assert!(residents.contains("pub fn detach_exact_current_preserving_message("));
    assert!(residents.contains("pub fn detach_exact_current_resetting_message("));
    assert!(!heap_detach.contains("MsgToken"));
    assert!(!inbox.contains("fn stage_resident_signal_recipe("));
    assert!(
        !owner.contains("fn stage_resident_signal_recipe(")
            && !owner.contains("fn stage_resident_identity_signal("),
        "the stable owner cannot expose an erasing direct-stage authority"
    );
    assert!(
        !table.contains("stage_nonresident_signal_recipe(")
            && !table.contains("stage_nonresident_identity_signal("),
        "the process table cannot retain an inactive direct-stage shadow"
    );
    assert!(rust_source::has_immediate_prefix(
        &inbox,
        "pub(crate) fn stage_relationship_signal(",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    "
    ));
    let relationship = rust_source::item(&inbox, "fn stage_relationship_signal(");
    assert!(relationship.contains("StagedSignal::detach(signal)"));
    assert_eq!(
        inbox_code.matches("fn stage_relationship_signal(").count(),
        1,
        "the default relationship helper has no selected shadow"
    );

    let prepared = rust_source::item(&inbox, "pub struct PreparedResidentInboxPublication");
    assert!(prepared.contains("source: ResidentStagedMessageSource"));
    assert!(!prepared.contains("RegionSetDetachedMailboxCohort"));
    assert!(!inbox.contains("pub fn with_unpublished_roots"));
    assert!(!inbox.contains("pub fn new(\n        credit: ResidentInboxPublicationCredit"));

    let signal_recipe = function_body(&inbox, "pub struct ResidentSignalPublicationRecipe");
    assert!(signal_recipe.contains("roots: Option<ResidentSignalOwnedRoots>"));
    assert!(!signal_recipe.contains("ExecutionWord"));
    let signal_roots = function_body(&inbox, "enum ResidentSignalOwnedRoots");
    assert!(signal_roots.contains("Cohort(OwnedTermCohort)"));
    assert!(signal_roots.contains("ExitReasonAndTrace {"));
    assert!(signal_roots.contains("reason: OwnedTerm"));
    assert!(signal_roots.contains("label: OwnedTerm"));
    let signal_draft = function_body(&inbox, "pub struct ResidentSignalPublicationDraft");
    assert!(signal_draft.contains("roots: Option<ResidentSignalOwnedRoots>"));
    assert!(signal_draft.contains("kind: ResidentSignalRecipeKind"));
    let signal_rejection = function_body(&inbox, "pub enum ResidentSignalRecipeRejection");
    assert!(signal_rejection.contains("draft: ResidentSignalPublicationDraft"));
    assert!(!signal_rejection.contains("roots: OwnedTermCohort"));
    let signal_prepared = function_body(&inbox, "pub struct PreparedResidentSignalPublication");
    assert!(signal_prepared.contains("roots: Option<ResidentSignalOwnedRoots>"));
    assert!(signal_prepared.contains("target: PreparedSignalTarget"));
    assert!(!signal_prepared.contains("[ExecutionWord; 2]"));
    assert_eq!(
        signals_code
            .matches("ResidentSignalRoot::unpublished(")
            .count(),
        0,
        "the root mint remains private to the process signal planner"
    );
    assert_eq!(
        inbox_code
            .matches("ResidentSignalRoot::unpublished(")
            .count(),
        11,
        "the fixed purpose constructors and exact in-module census fixtures are the only root minters"
    );
    let one_root_install = rust_source::item(&inbox, "impl PreparedOneRootSignal");
    assert_eq!(
        one_root_install
            .matches("ResidentSignalRoot::unpublished(")
            .count(),
        5,
        "every one-root signal purpose mints its installed role once"
    );
    let two_root_install = rust_source::item(&inbox, "impl PreparedTwoRootSignal");
    assert_eq!(
        two_root_install
            .matches("ResidentSignalRoot::unpublished(")
            .count(),
        4,
        "every two-root signal purpose mints its installed roles once"
    );
    let down_install = two_root_install
        .split_once("Self::DownTagAndReason { ref_id, object } => Signal::Down {")
        .and_then(|(_, suffix)| suffix.split_once("Self::ExitReasonAndTrace"))
        .map(|(body, _)| body)
        .expect("bounded DownTagAndReason install arm");
    assert_eq!(down_install.matches("unpublished(first)").count(), 1);
    assert_eq!(down_install.matches("unpublished(second)").count(), 1);
    assert!(
        down_install.find("unpublished(first)").expect("tag role")
            < down_install
                .find("unpublished(second)")
                .expect("reason role"),
        "the Down tag role must precede its reason role"
    );
    assert!(!inbox.contains("pub fn resident_signal_roots"));
    assert!(!inbox.contains("pub fn resident_signal_roots_mut"));
    assert!(!inbox.contains("pub fn with_resident_signal_roots"));

    assert_eq!(
        process
            .matches("pub type IoReplyCell = Arc<Mutex<Option<ResidentIoReply>>>;")
            .count(),
        1
    );
    assert_eq!(process.matches("pub struct ResidentIoReply {").count(), 1);
    let process_code = rust_source::code(&process);
    let count_roots = rust_source::item(
        &process,
        "pub fn execution_root_counts(&self) -> ProcessExecutionRootCounts",
    );
    assert!(count_roots.contains("let mut counts = ProcessExecutionRootCounts::zero();"));
    let visit_roots = rust_source::item(&process, "pub fn visit_execution_roots_mut<'roots>(");
    assert_eq!(
        process_code
            .matches("pub fn visit_execution_roots_mut<'roots>(")
            .count(),
        1
    );
    assert!(normalized_whitespace(&visit_roots).starts_with(
        "pub fn visit_execution_roots_mut<'roots>( &'roots mut self, mut visit: impl FnMut(ProcessExecutionRootKind, &'roots mut ExecutionWord), ) -> ProcessSelectedExecutionRootCensus"
    ));
    let expected = visit_roots
        .find("let expected = self.execution_root_counts();")
        .expect("immutable root census");
    let traversal = visit_roots
        .find("let inbox_authority = inbox.visit_roots_mut(")
        .expect("mutable root traversal");
    let reconciliation = visit_roots
        .find("expected, visited,")
        .expect("root census reconciliation");
    assert!(expected < traversal && traversal < reconciliation);

    let residents_code = rust_source::code(&residents);
    let take = rust_source::item(&residents, "pub fn take_io_reply_waiter(");
    let register = rust_source::item(&residents, "pub fn register_io_reply_waiter(");
    assert_eq!(
        residents_code
            .matches("pub fn take_io_reply_waiter(")
            .count(),
        1
    );
    assert!(normalized_whitespace(&take).starts_with(
        "pub fn take_io_reply_waiter( &mut self, pid: &Pid, monitor_ref: &DreamRef, ) -> Option<IoReplyCell>"
    ));
    assert_eq!(
        residents_code
            .matches("pub fn register_io_reply_waiter(")
            .count(),
        1
    );
    assert!(normalized_whitespace(&register).starts_with(
        "pub fn register_io_reply_waiter( &mut self, pid: &Pid, reply_ref: DreamRef, slot: IoReplyCell, ) -> bool"
    ));
    assert!(take.contains("take_io_reply_waiter_for_resident_down"));
    assert!(!take.contains("Arc<Mutex") && !register.contains("Arc<Mutex"));
}

#[test]
fn migration_signal_and_cold_holders_have_no_raw_or_off_heap_fallback() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let inbox = read(manifest.join("src/inbox.rs"));
    let process = read(manifest.join("src/process.rs"));
    let signals = read(manifest.join("src/signal_queue.rs"));
    let process_code = rust_source::code(&process);

    let signal = function_body(&signals, "pub enum Signal");
    for required in [
        "reason: ResidentSignalRoot",
        "request_id: ResidentSignalRoot",
        "msg: ResidentSignalRoot",
        "trace_token: Option<ResidentSeqTraceToken>",
        "token: ResidentInboxMsgToken",
    ] {
        assert!(
            signal.contains(required),
            "accepted migration signals must retain opaque resident roles: {required}"
        );
    }
    assert!(!signal.contains("reason: ExecutionWord"));
    assert!(!signal.contains("request_id: ExecutionWord"));
    assert!(!signal.contains("msg: ExecutionWord"));

    let resident_root = function_body(&signals, "pub struct ResidentSignalRoot");
    assert_eq!(resident_root.matches("word: ExecutionWord").count(), 1);
    assert!(!resident_root.contains("pub word:"));
    assert!(!signals.contains("pub fn from_installed"));

    let staged_signal = function_body(&inbox, "enum StagedSignalKind");
    assert!(staged_signal.contains("Resident(ResidentSignalPublicationRecipe)"));
    assert!(!staged_signal.contains("DetachedTerm"));
    assert!(!staged_signal.contains("ExecutionWord"));
    assert_eq!(
        inbox.matches("DetachedTerm").count(),
        1,
        "only the purpose-bound introspection result may enter inbox staging detached"
    );
    let introspect = function_body(&inbox, "pub(crate) fn select_introspect_result(");
    assert!(inbox.contains(
        "pub(crate) fn select_introspect_result(&mut self, result: dreamvm_term::DetachedTerm)"
    ));
    assert!(introspect.contains("fence.select_result(result)"));
    assert!(!introspect.contains("StagedSignalKind::Resident"));
    assert!(
        inbox.contains(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn from_identity_signal"
        )
    );
    assert!(
        inbox.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn into_signal"
        )
    );
    assert!(!inbox.contains("pub fn from_identity_signal"));

    let public_surface = read(manifest.join("src/lib.rs"));
    assert!(public_surface.contains(
        "pub use process::{MailboxAwaitResolution, MailboxAwaitState, MsgToken, SeqTraceToken};"
    ));
    assert_eq!(
        public_surface
            .matches("pub use process::{MailboxAwaitResolution")
            .count(),
        1,
        "legacy token and mailbox-await projections must stay behind one cfg-gated export"
    );

    for required in [
        "pub type IoReplyCell = Arc<Mutex<Option<ResidentIoReply>>>;",
        "pub struct ResidentIoReply {",
        "pub type IntrospectReplyCell = Arc<Mutex<Option<OwnedTerm>>>;",
        "replies: Vec<(usize, OwnedTerm)>",
        "server_down: Vec<(usize, OwnedTerm)>",
        "args: Vec<OwnedTerm>",
        "closure: OwnedTerm",
        "tuple: OwnedTerm",
        "pub request_id: ResidentSignalRoot",
    ] {
        assert!(
            process_code.contains(required),
            "cold process holders must use typed migration ownership: {required}"
        );
    }
    assert!(
        !process_code.contains("dreamvm_error::OwnedException"),
        "the retired process-owned fiber exception holder must stay deleted"
    );
    assert!(
        !process_code.contains("args: OwnedTermCohort"),
        "zero-arity spawn intents must not acquire a non-empty cohort representation"
    );
}

#[test]
fn resident_ops_uses_one_private_allocation_free_backend_shape() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resident_ops.rs"));
    for required in [
        "trait ResidentBackend: ResidentSemanticBackend",
        "impl ResidentBackend for ProcessTable",
        "impl<C> ResidentBackend for CallbackBackend<'_, '_, C>",
        "backend: &'a mut dyn ResidentBackend",
        "run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R",
        "fn validate_current(",
        "Self::validate_current(backend, current);",
        "Self::validate_current(table, current);",
    ] {
        assert!(
            source.contains(required),
            "ResidentOps must retain its private scoped backend contract: {required}"
        );
    }
    for forbidden in [
        "self.table",
        "Box<dyn ResidentBackend",
        "Arc<dyn ResidentBackend",
        "enum ResidentBackend",
        "ResidentBackendKind",
        "unsafe {",
    ] {
        assert!(
            !source.contains(forbidden),
            "ResidentOps must not add backend storage, selection, or erasure: {forbidden}"
        );
    }
}

#[test]
fn native_host_driving_uses_only_semantic_resident_operations() {
    let host = read(workspace_root().join("crates/dreamvm-rust-process/src/host.rs"));
    assert!(host.contains("fn drive(&mut self, residents: &mut ResidentOps<'_>)"));
    assert!(!host.contains("fn drive(&mut self, table: &mut ProcessTable) -> DriveOutcome"));

    let take = function_body(&host, "fn take_native_message_with_residents(");
    assert!(take.contains("residents.take_native_mailbox_message(pid)?"));
    assert!(!take.contains("ProcessTable"));
    assert!(!take.contains("ResidentOps::bind"));
    assert!(host.contains("residents.take_native_mailbox_message_owned(pid)"));
    assert!(!host.contains("take_native_mailbox_message_owned(lease, pid)"));

    // Resident authority for a host drive belongs to the kernel, which owns the
    // resident storage. The attachment store owns opaque payloads and their
    // order, so it must not name or recover resident storage at all.
    let scheduler = read(workspace_root().join("crates/dreamvm-sched/src/process_kernel.rs"));
    let scheduler_drive = function_body(&scheduler, "pub(crate) fn drive_rust_hosts_with(");
    assert_eq!(
        scheduler_drive
            .matches("ResidentOps::with_callbacks")
            .count(),
        1,
        "the kernel must scope resident authority once per host drive"
    );
    assert!(!scheduler_drive.contains("ResidentOps::bind("));
    assert!(scheduler_drive.contains("|residents| host.drive(residents)"));
    let selected_scheduler_drive = scheduler
        .split_once("/// Drive selected Rust hosts through the sole current-resident term scope.")
        .expect("the selected native host drive remains explicit")
        .1
        .split_once("\n    /// Drive the nonresident file-device service")
        .expect("the selected native host drive remains bounded")
        .0;
    for required in [
        "with_exact_resident",
        "ProcessTermContext::new(&mut heap_scope)",
        "with_callbacks_with_current_heap",
        "|residents| host.drive(residents)",
        "prepare_selected_receive_event",
        "release_trace_blocked_owner_exit",
    ] {
        assert!(
            selected_scheduler_drive.contains(required),
            "the selected native host join lost {required}"
        );
    }
    for forbidden in ["ProcessTable", "ExecutionWord", "MsgToken"] {
        assert!(
            !selected_scheduler_drive.contains(forbidden),
            "the selected native host join regained {forbidden}"
        );
    }

    let attachments = read(workspace_root().join("crates/dreamvm-sched/src/host_attachment.rs"));
    let drive = function_body(&attachments, "pub(crate) fn drive_with(");
    assert!(
        !drive.contains("ResidentOps") && !drive.contains("ProcessTable"),
        "the attachment owner must not name or bind resident storage"
    );
    assert!(drive.contains("drive(&host_pid, host.as_mut())"));
    assert!(!drive.contains("host.drive("));
    assert!(attachments.contains("pub(crate) fn drive_selected_with("));
    assert!(attachments.contains("SelectedHostServiceWork::Settle(trace)"));
}

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("expected function signature: {signature}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("function body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1).expect("function braces must balance");
                if depth == 0 {
                    return &source[body_start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("function body must close: {signature}");
}

#[test]
fn scheduler_emulator_logger_uses_semantic_resident_operations() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let resolver = function_body(&source, "fn resolve_system_logger_destination(");
    assert!(
        resolver.contains("with_resident_ops"),
        "the destination resolver must enter resident storage through ResidentOps"
    );
    assert!(
        !resolver.contains("self.kernel.table") && !resolver.contains("ResidentOps::bind"),
        "the destination resolver must not name resident storage or bind it itself"
    );

    for signature in [
        "fn resolve_system_logger(&mut self)",
        "fn emit_uncaught_error_report(",
    ] {
        let body = function_body(&source, signature);
        assert!(
            body.contains("resolve_system_logger_destination"),
            "{signature} must delegate captured destination resolution"
        );
        assert!(
            !body.contains("self.kernel.table") && !body.contains("ResidentOps::bind"),
            "{signature} must not bypass the sole semantic resolver"
        );
    }
}

#[test]
fn scheduler_live_crashdump_uses_owned_semantic_snapshots() {
    let crashdump = read(workspace_root().join("crates/dreamvm-sched/src/crashdump.rs"));
    let drain = function_body(&crashdump, "fn drain_crashdump_requests(&mut self)");
    assert!(drain.contains("self.local_crashdump_snapshot()"));
    assert!(!drain.contains("self.kernel.table"));

    let snapshot = function_body(&crashdump, "fn local_crashdump_snapshot(&mut self)");
    assert_eq!(
        snapshot.matches("with_resident_ops").count(),
        1,
        "one cooperative contribution must enter resident authority once"
    );
    assert!(snapshot.contains("residents.resident_pids()"));
    assert!(snapshot.contains("residents.process_snapshots()"));
    assert!(
        !snapshot.contains("self.kernel.table") && !snapshot.contains("ResidentOps::bind"),
        "the live snapshot must not name resident storage or bind it itself"
    );

    let current_functions = function_body(&crashdump, "fn crashdump_current_functions(");
    assert!(crashdump.contains("resident_pids: &[Pid]"));
    assert!(current_functions.contains("resident_pids"));
    assert!(!current_functions.contains("self.kernel.table"));
    assert!(!current_functions.contains("ResidentOps::bind"));
}

#[test]
fn scheduler_live_break_process_lists_use_one_owned_semantic_capture() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/break_info.rs"));
    assert!(source.contains("pub fn render_break_info(&mut self, kind: BreakInfoKind)"));
    assert!(source.contains("fn render_break_proc_info(&mut self)"));

    let renderer = function_body(
        &source,
        "pub(crate) fn render_break_process_entries(&mut self)",
    );
    assert_eq!(
        renderer.matches("with_resident_ops").count(),
        1,
        "one live process-list contribution must enter resident authority once"
    );
    for expected in [
        ".resident_pids()",
        ".resident_pid(&pid)",
        "residents.process_snapshots()",
    ] {
        assert!(
            renderer.contains(expected),
            "the live process-list capture must retain {expected}"
        );
    }
    assert!(
        !renderer.contains("self.kernel.table")
            && !renderer.contains("process_table")
            && !renderer.contains("ResidentOps::bind"),
        "live process-list rendering must not name resident storage or bind it itself"
    );
    let owned_capture_end = renderer
        .find("process_snapshots\n            .into_iter()")
        .expect("owned resident capture must finish before process rendering");
    let render_start = renderer
        .find("self.render_one_process")
        .expect("process rendering must retain Store task current functions");
    assert!(owned_capture_end < render_start);

    let one_process = function_body(&source, "fn render_one_process(");
    assert_eq!(one_process.matches("with_beam_task").count(), 1);
    assert!(!one_process.contains("self.kernel.table"));
    assert!(!one_process.contains("with_resident_ops"));
    assert!(!one_process.contains("self.pool"));

    let drain = read(workspace_root().join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    for (start, end, semantic_call) in [
        (
            "SubstrateQuery::BreakInfo {\n                kind: BreakInfoKind::ProcInfo,",
            "SubstrateQuery::BreakInfo {\n                kind: BreakInfoKind::SystemInfo,",
            "self.render_break_info(kind)",
        ),
        (
            "SubstrateQuery::ProcessKillerList { reply } =>",
            "SubstrateQuery::ProcessListPart { aggregation } =>",
            "self.render_break_process_entries()",
        ),
        (
            "SubstrateQuery::ProcessListPart { aggregation } =>",
            "SubstrateQuery::SystemInfoPart { aggregation } =>",
            "self.render_break_process_entries()",
        ),
    ] {
        let start = drain
            .find(start)
            .unwrap_or_else(|| panic!("live break consumer must remain: {start}"));
        let end = drain[start..]
            .find(end)
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("following break arm must remain: {end}"));
        let arm = &drain[start..end];
        assert!(arm.contains(semantic_call));
        assert!(!arm.contains("self.kernel.table"));
        assert!(!arm.contains("process_table"));
    }
}

#[test]
fn scheduler_wedge_diagnostic_uses_one_owned_semantic_capture() {
    let scheduler = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    let snapshot = function_body(&scheduler, "pub fn render_process_snapshot(&mut self)");
    assert_eq!(
        snapshot.matches("with_resident_ops").count(),
        1,
        "one terminal diagnostic must enter resident authority once"
    );
    for expected in [
        ".resident_pids()",
        "residents.resident_pid(&listed_pid)",
        "residents.name_of_pid(pid)",
        "residents.process_summary(&listed_pid)",
        "residents.resident_info(&listed_pid)",
    ] {
        assert!(
            snapshot.contains(expected),
            "the terminal diagnostic must retain {expected}"
        );
    }
    assert!(snapshot.contains("(\"<gone>\".to_string(), 0, Vec::new(), None)"));
    assert!(snapshot.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                    let (status, mailbox_len, messages, initial_call) ="
    ));
    assert!(snapshot.contains("summary.as_ref().map_or_else("));
    assert!(snapshot.contains("wedge_status_name(snapshot.status).to_owned()"));
    assert!(snapshot.contains("Vec::<String>::new()"));
    assert!(
        !snapshot.contains("self.kernel.table") && !snapshot.contains("ResidentOps::bind"),
        "owned wedge rendering must not name resident storage or bind it itself"
    );
    assert!(!snapshot.contains("self.kernel.services"));
    let owned_capture_end = snapshot
        .find("snapshots.sort_by_key")
        .expect("owned resident capture must finish before deterministic sorting");
    let first_task_read = snapshot
        .find("self.kernel.with_beam_task")
        .expect("wedge rendering must retain Store task diagnostics");
    assert!(
        owned_capture_end < first_task_read,
        "resident authority must end before Store task rendering begins"
    );
    assert!(!snapshot[..owned_capture_end].contains("with_beam_task"));
    assert!(!snapshot.contains("self.pool"));

    let boot = read(workspace_root().join("crates/dreamvm-sched/src/controllers/boot_executor.rs"));
    assert!(boot.contains("fn drive_until_exit(\n    scheduler: &mut Scheduler,"));
    assert!(boot.contains("Scheduler::render_process_snapshot(scheduler)"));
    assert!(!boot.contains("scheduler.render_process_snapshot()"));

    let probe = read(workspace_root().join("crates/dreamvm/tests/tcp_client_active_probe.rs"));
    assert!(probe.contains("fn drive_to_exit(\n    sched: &mut Scheduler,"));
    assert!(probe.contains("Scheduler::render_process_snapshot(sched)"));
    assert!(!probe.contains("sched.render_process_snapshot()"));
}

#[test]
fn selected_port_break_data_uses_the_owned_context_formatter() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/break_info.rs"));
    let projection = function_body(&source, "fn render_selected_port_data(");
    assert!(projection.contains("dreamvm_etf::owned_to_etf(data).ok()?"));
    assert!(projection.contains("render_selected_port_data_etf(term, local_node, atom_table)"));
    assert!(!projection.contains("dreamvm_term::Term"));

    let formatting = function_body(&source, "fn render_selected_port_data_etf(");
    for expected in [
        "erly_io_lib::format_with_node_channels(\"~p\", &[term], |node|",
        "if node == local_node",
        "Some(0)",
        "atom_table.existing(node).map(|atom| atom.index())",
        ".ok()",
    ] {
        assert!(
            formatting.contains(expected),
            "selected port-data formatting must retain {expected}"
        );
    }
    assert!(!formatting.contains("unwrap"));
    assert!(!formatting.contains("panic!"));

    let consumer = function_body(&source, "pub(crate) fn render_break_port_entries(&self)");
    for expected in [
        "table.get_port_data_owned(&id)",
        "SelectedPortDataSnapshot::Value(data)",
        "&& let Some(rendered)",
        "writeln!(info, \"Port Data: {rendered}\")",
        "entries.push(BreakInfoEntry",
    ] {
        assert!(
            consumer.contains(expected),
            "selected port-data consumer must retain {expected}"
        );
    }
    assert!(
        consumer.find("&& let Some(rendered)").unwrap()
            < consumer.find("entries.push(BreakInfoEntry").unwrap(),
        "an omitted optional data line must not omit the enclosing port entry"
    );
}

#[test]
fn graceful_shutdown_uses_one_owned_exit_watch() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    let pending = function_body(&source, "pub fn graceful_shutdown_pending(&mut self)");
    assert_eq!(
        pending.matches("with_resident_ops").count(),
        1,
        "the shutdown poll must enter resident authority once"
    );
    assert!(pending.contains("residents.resident_exit_watch()"));
    assert!(pending.contains("exit_watch.all_absent(&application_masters)"));

    let controller = pending
        .find("self.has_application_controller_shutdown_path()")
        .expect("application-controller precedence must remain explicit");
    let snapshot = pending
        .find("self.running_application_masters()")
        .expect("the ac_tab snapshot must remain");
    let bind = pending
        .find("with_resident_ops")
        .expect("the semantic resident entry must remain");
    assert!(controller < snapshot && snapshot < bind);

    let raw_pending = pending.to_owned();
    for forbidden in [
        "self.kernel.table",
        "ResidentOps::bind",
        ".contains(",
        ".is_alive(",
        ".is_alive_observed(",
        ".resident_pid(",
        "process_table",
    ] {
        assert!(
            !raw_pending.contains(forbidden),
            "shutdown liveness must not regain raw authority: {forbidden}"
        );
    }
}

#[test]
fn scheduler_quiescent_crashdump_keeps_the_stopped_snapshot_explicit() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    assert!(source.contains("quiescent on the calling thread"));
    assert!(!source.contains("pub fn fill_crashdump(&self"));

    let body = function_body(&source, "pub fn fill_quiescent_crashdump(&self");
    // Two owned reads through the owner, taken while the scheduler is stopped
    // on this thread. Naming the owner rather than its storage is what lets the
    // resident-store cutover leave this path alone; the guard is that it stays
    // a snapshot, not that it stays a table.
    assert!(body.contains("self.kernel.resident_pids()"));
    // The receiver is on its own line once rustfmt wraps the chain, so match
    // the method rather than the whole path.
    assert!(body.contains(".resident_snapshot()"));
    assert!(body.contains("self.crashdump_current_functions(&resident_pids)"));
    assert!(!body.contains("ResidentOps::bind"));
}

#[test]
fn substrate_process_summary_uses_one_owned_semantic_snapshot() {
    for relative in [
        "crates/dreamvm-sched/src/run_loop/drain.rs",
        "crates/dreamvm-sched/src/process_kernel.rs",
    ] {
        let source = read(workspace_root().join(relative));
        let start = source
            .find("SubstrateQuery::ProcessSummary { pid, reply } =>")
            .unwrap_or_else(|| panic!("{relative} must handle ProcessSummary"));
        let end = source[start..]
            .find("SubstrateQuery::Memory")
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("{relative} must keep the following Memory arm"));
        let arm = &source[start..end];
        assert_eq!(
            arm.matches("with_resident_ops").count(),
            1,
            "{relative} must enter resident authority once"
        );
        assert!(arm.contains(".process_summary(&pid)"));
        assert!(!arm.contains("local_pid_key"));
        assert!(!arm.contains(".table.process_summary"));
        assert!(!arm.contains("ResidentOps::bind"));
    }
}

#[test]
fn substrate_liveness_uses_one_lazy_semantic_observation() {
    for (relative, branch) in [
        (
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            ".is_none()\n                    || self",
        ),
        (
            "crates/dreamvm-sched/src/process_kernel.rs",
            ".is_some()\n                        && self",
        ),
    ] {
        let source = read(workspace_root().join(relative));
        let start = source
            .find("SubstrateQuery::IsProcessAlive { pid, reply } =>")
            .unwrap_or_else(|| panic!("{relative} must handle IsProcessAlive"));
        let end = source[start..]
            .find("SubstrateQuery::CanonicalLocalPid")
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("{relative} must keep the following identity arm"));
        let arm = &source[start..end];
        assert_eq!(
            arm.matches("with_resident_ops").count(),
            1,
            "{relative} must enter lifecycle observation once for a local pid"
        );
        assert!(arm.contains(branch));
        assert!(arm.contains(".is_alive(&pid)"));
        assert!(
            arm.find("with_resident_ops")
                .expect("semantic entry remains")
                > arm.find(branch).expect("local-only lazy branch remains"),
            "{relative} must not enter ResidentOps for its nonlocal branch"
        );
        assert!(
            !arm.contains(".table.")
                && !arm.contains("process_table")
                && !arm.contains("ResidentOps::bind"),
            "{relative} must not reacquire raw table liveness authority"
        );
    }
}

#[test]
fn raw_process_table_summary_is_not_cross_crate_authority() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/table.rs"));
    assert!(source.contains("pub(crate) fn process_summary("));
    assert!(!source.contains("pub fn process_summary("));
}

#[test]
fn native_boot_validation_uses_one_owned_resident_snapshot() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-host-runtime/src/native_validation.rs"));
    let capture = function_body(&source, "fn validation_caller(scheduler: &mut Scheduler)");
    assert_eq!(
        capture
            .matches("scheduler.native_registration_validation_caller()")
            .count(),
        1,
        "boot validation must use the scheduler-owned resident snapshot once"
    );
    assert!(
        !capture.contains("ResidentOps") && !capture.contains("process_table"),
        "host runtime must not bind or recover raw resident storage"
    );

    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let scheduler_capture = function_body(
        &scheduler,
        "pub fn native_registration_validation_caller(&mut self)",
    );
    assert_eq!(scheduler_capture.matches("with_resident_ops").count(), 1);
    assert!(scheduler_capture.contains("residents.resident_pids().into_iter().next()"));
    assert!(
        !scheduler_capture.contains("process_table")
            && !scheduler_capture.contains("ResidentOps::bind"),
        "the scheduler capability must not expose raw process-table authority"
    );

    let validation = function_body(&source, "pub fn validate_native_registrations(");
    assert!(validation.contains("let caller = validation_caller(scheduler);"));
    assert!(!validation.contains("process_table"));
    let capture_end = validation
        .find("let caller = validation_caller(scheduler);")
        .expect("validation must capture one owned caller");
    let atoms_start = validation
        .find("let atoms = scheduler.arc_atom_table();")
        .expect("atom state must follow resident capture");
    let ets_start = validation
        .find("let ets = scheduler.ets_registry()")
        .expect("ETS state must follow resident capture");
    assert!(capture_end < atoms_start && atoms_start < ets_start);
    assert!(!source.contains("process_table().iter_pids().next()"));
    assert!(!source.contains("ResidentOps::bind"));
}

/// Strip every `#[cfg(test)]` block from `source`.
///
/// Test modules are interleaved with production code in the scheduler's larger
/// files, so a guard that counts an occurrence has to know which side of the
/// line it is on. The scan is deliberately literal: it finds a `#[cfg(test)]`
/// attribute, then removes from there to the end of the item that follows,
/// tracked by brace depth.
fn production_only(source: &str) -> String {
    let mut kept = String::with_capacity(source.len());
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim_start() != "#[cfg(test)]" {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        // Skip the attributed item. A brace-less item (a field, a `use`) ends
        // at its first line.
        let mut depth = 0isize;
        let mut opened = false;
        for skipped in lines.by_ref() {
            let opens = isize::try_from(skipped.matches('{').count()).expect("line fits");
            let closes = isize::try_from(skipped.matches('}').count()).expect("line fits");
            if !opened && opens == 0 && !skipped.trim().is_empty() {
                // A brace-less attributed item: a field, a `use`, a constant.
                break;
            }
            opened |= opens > 0;
            depth += opens - closes;
            if opened && depth <= 0 {
                break;
            }
        }
    }
    kept
}

/// The scheduler enters `ResidentOps` at exactly the sanctioned scoped owners.
///
/// Every boundary consumer -- drain, cross-scheduler routing, introspection
/// replies, diagnostic rendering, shutdown liveness -- goes through the
/// owner's own scoped accessor, so the storage is named once per owner rather
/// than at each of the forty-odd consumers. That is what makes the resident
/// store's cutover one body per owner instead of a rewrite of every consumer,
/// and it is why the count is asserted rather than merely bounded.
#[test]
fn the_scheduler_scopes_resident_authority_only_at_its_owners() {
    let root = workspace_root();
    for (
        relative,
        expected_with,
        expected_current_heap,
        expected_bind,
        expected_bind_current_heap,
    ) in [
        // Kernel boundaries scope their concrete callback contexts through
        // with_callbacks. The selected native-host path refines one of those
        // scopes with the exact current heap. Interpreter dispatch borrows its
        // backend through the active run scope, so no production kernel item
        // binds a callback backend directly.
        // Selected file-device receive, BEAM execution, off-slot resident
        // service, and Rust-host drive each refine one exact-current heap.
        ("crates/dreamvm-sched/src/process_kernel.rs", 7, 4, 0, 0),
        // The run loop has one default binding and two selected exact-current
        // bindings for the BEAM and native-call process slots.
        ("crates/dreamvm-sched/src/run_loop/mod.rs", 0, 0, 1, 2),
        ("crates/dreamvm-sched/src/run_loop/drain.rs", 0, 0, 0, 0),
        ("crates/dreamvm-sched/src/run_loop/helpers.rs", 0, 0, 0, 0),
        ("crates/dreamvm-sched/src/beam.rs", 0, 0, 0, 0),
        ("crates/dreamvm-sched/src/break_info.rs", 0, 0, 0, 0),
        ("crates/dreamvm-sched/src/crashdump.rs", 0, 0, 0, 0),
        ("crates/dreamvm-sched/src/host_attachment.rs", 0, 0, 0, 0),
    ] {
        let production = production_only(&read(root.join(relative)));
        assert_eq!(
            production.matches("ResidentOps::with_callbacks(").count(),
            expected_with,
            "{relative} has an unexpected callback scope count"
        );
        assert_eq!(
            production
                .matches("ResidentOps::with_callbacks_with_current_heap(")
                .count(),
            expected_current_heap,
            "{relative} has an unexpected exact-current heap callback scope count"
        );
        assert_eq!(
            production.matches("ResidentOps::bind_callbacks(").count(),
            expected_bind,
            "{relative} has an unexpected default callback backend count"
        );
        assert_eq!(
            production
                .matches("ResidentOps::bind_callbacks_with_current_heap(")
                .count(),
            expected_bind_current_heap,
            "{relative} has an unexpected selected callback backend count"
        );
        assert!(!production.contains("ResidentOps::bind("));
    }
}
