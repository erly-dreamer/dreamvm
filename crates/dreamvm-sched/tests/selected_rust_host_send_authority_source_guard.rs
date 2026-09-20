//! Source guard for the selected Rust-host send ownership boundary.
//!
//! These checks stay standalone while the selected scheduler composition is
//! deliberately stricter than the default graph. They pin the exact keyed
//! owner, complete resident scope, and source-conserving build split without
//! granting a generic taskless or raw-word escape hatch.

use std::fs;
use std::path::PathBuf;

fn source(path: &str) -> String {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(manifest.join(path)).expect("guard source must be readable")
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker:?}"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("source marker {marker:?} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker:?} has an unterminated body")
}

#[test]
fn selected_process_home_send_classifies_aliases_before_source_construction() {
    let tier = source("../dreamvm-host-runtime/src/process_tier.rs");
    let selected = item_body(&tier, "pub(crate) fn send_from_process_home<T>(");
    let selected_path = selected
        .split_once("    #[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("selected send keeps its cfg-default fallback isolated")
        .0;

    let local = selected_path
        .find("Dest::Alias(alias_ref)\n            if alias_ref")
        .expect("selected process-home send has a local-alias arm");
    let identity = selected_path[local..]
        .find(".local_parts(host_op_tx.identity_domain())")
        .map(|offset| local + offset)
        .expect("local alias classification uses the host identity domain");
    let local_dest = selected_path[identity..]
        .find("SendDest::LocalAliasRef { alias_ref }")
        .map(|offset| identity + offset)
        .expect("a local alias retains alias-registry routing");
    let remote_dest = selected_path[local_dest..]
        .find("Dest::Alias(alias_ref) => SendDest::AliasRef { alias_ref }")
        .map(|offset| local_dest + offset)
        .expect("a peer alias retains distribution routing");
    let source = selected_path
        .find("let source = SelectedHostSendSource::from_typed(msg);")
        .expect("one semantic send source is constructed");
    let publish = selected_path[source..]
        .find(".send_selected_host_source(from.clone(), dest, source)")
        .map(|offset| source + offset)
        .expect("the classified alias and exact source enter resident ingress");
    let recover = selected_path[publish..]
        .find("crate::retire_selected_host_send_source(source);")
        .map(|offset| publish + offset)
        .expect("a rejected ingress source is retired with containment");

    assert!(local < identity && identity < local_dest);
    assert!(local_dest < remote_dest && remote_dest < source);
    assert!(source < publish && publish < recover);
    assert_eq!(
        selected_path
            .matches("SelectedHostSendSource::from_typed(msg)")
            .count(),
        1
    );
    assert!(selected_path.contains("Dest::Global(_) | Dest::Via(..)"));
    for forbidden in [
        "alias_ref.clone()",
        "SelectedEncodeRecipe",
        "OffHeapTerm",
        "TermBuilder",
        "from_raw",
        "into_raw",
        "encode_owned_to_term",
    ] {
        assert!(
            !selected_path.contains(forbidden),
            "selected process-home alias send retained {forbidden}"
        );
    }
}

#[test]
fn rust_host_scope_is_exact_keyed_and_receive_trace_gated() {
    let attachments = source("src/host_attachment.rs");
    let resident_store = source("src/resident_store.rs");
    let kernel = source("src/process_kernel.rs");

    let attachment = item_body(
        &attachments,
        "pub(crate) struct RustHostAttachmentRootAuthority",
    );
    assert!(attachment.contains("entry: &'scope HostAttachmentEntry"));
    assert!(!attachment.contains("ExecutionWord"));
    assert!(!attachment.contains("OwnedTerm"));

    let exact_entry = item_body(&attachments, "pub(crate) fn exact_active_root_authority(");
    assert!(exact_entry.contains("self.key_for(pid, directory)?"));
    assert!(exact_entry.contains("Self::entry_matches(entry, pid, key)"));
    assert!(exact_entry.contains("HostAttachmentPhase::Active(_)"));

    let trace_gate = item_body(
        &attachments,
        "pub(crate) fn receive_trace_pending(&self) -> bool",
    );
    assert!(trace_gate.contains("self.entry.pending_receive_trace.is_some()"));

    let lease = item_body(&resident_store, "pub(crate) fn with_rust_host_gc_scope<R>(");
    assert!(lease.contains("impl for<'scope> FnOnce("));
    assert!(lease.contains("ActiveExecution::RustHost(installed)"));
    assert!(lease.contains("if *installed != expected"));
    assert!(lease.contains("ProcessTermScope<'scope>"));

    let action_lease = item_body(
        &resident_store,
        "pub(crate) fn with_rust_host_action_gc_scope<R>(",
    );
    for required in [
        "self.validate_gc_root_authority()?",
        "ActiveExecution::RustHost(installed)",
        "if *installed != expected",
        "Option<CurrentPendingResidentAction<'scope>>",
        ".pending_action",
        ".contains(&address.slot)",
        "RustHostResidentStoreRootAuthority",
    ] {
        assert!(
            action_lease.contains(required),
            "the action-qualified Rust-host scope lost {required}"
        );
    }

    let split = item_body(&kernel, "fn split_rust_host_gc_owner<'scope>(");
    assert!(split.contains("if fibers.contains(pid)"));
    assert!(split.contains(".exact_active_root_authority(pid, directory)"));
    assert!(split.contains("RustHostGcBlock::MissingAttachment"));
    assert!(!split.contains("split_resident_gc_owner"));

    let drain = item_body(&kernel, "pub(crate) fn drain_selected_resident_staging(");
    let rust_host = drain
        .find("ResidentExecutionKind::RustHost =>")
        .expect("the staged drain has a Rust-host branch");
    let fiber = drain[rust_host..]
        .find("ResidentExecutionKind::Fiber =>")
        .map(|offset| rust_host + offset)
        .expect("the rootless Fiber branch follows the Rust-host branch");
    let rust_host = &drain[rust_host..fiber];
    assert!(
        rust_host
            .contains("let Some((directory, key)) = self.host_attachments.active_identity(target)")
    );
    assert!(rust_host.contains("return ResidentStagedDrainOutcome::Parked;"));
    let mut cursor = 0usize;
    for required in [
        "self.split_rust_host_gc_owner(target, directory)",
        ".with_rust_host_action_gc_scope(",
        "RootCountPlan::rust_host(process)",
        "RootScope::split_rust_host(",
        "RustHostRootInventory::new(scope, plan)",
        "install_running_resident_inbox_publication(",
        "prepare_scheduler_resident_inbox_postcommit(",
        "transaction.commit_and_take_owner_claim()",
        "process.restore_arrival_owner_claim(owner)",
    ] {
        let found = rust_host[cursor..]
            .find(required)
            .map(|offset| cursor + offset)
            .unwrap_or_else(|| panic!("the rooted Rust-host drain lost {required}"));
        cursor = found + required.len();
    }
    assert!(rust_host.contains("take_test_selected_resident_action_install_retry()"));
    assert!(rust_host.contains("transaction.restore_and_take_owner_claim()"));
    assert!(!rust_host.contains("prepare_running_rootless_resident_inbox"));

    let fiber = &drain[fiber..];
    assert!(fiber.contains("prepare_running_rootless_resident_inbox"));
    assert!(!fiber.contains("RustHostRootInventory"));
    assert!(!fiber.contains("with_rust_host_action_gc_scope"));
}

#[test]
fn rust_host_build_separates_recoverable_source_from_postcommit_incident() {
    let inventory = source("src/root_inventory.rs");

    let outcome = item_body(&inventory, "pub(crate) enum RustHostOwnedBuildOutcome");
    assert!(outcome.contains("Ready {"));
    assert!(outcome.contains("source: dreamvm_term::OwnedTerm"));
    assert!(outcome.contains("Precommit {"));
    assert!(outcome.contains("owned: Vec<dreamvm_term::OwnedTerm>"));
    assert!(outcome.contains("plan: dreamvm_term::PreparedTermBuildPlan"));
    assert!(outcome.contains("Postcommit {"));
    assert!(outcome.contains("retirement_incident: bool"));

    let build = item_body(&inventory, "pub(crate) fn build_owned_plan(");
    assert!(build.contains("ProcessRecoverableOwnedTermBuildFailure::Install"));
    assert!(build.contains("RustHostOwnedBuildOutcome::Precommit"));
    assert!(build.contains("ProcessRecoverableOwnedTermBuildFailure::Detach"));
    assert!(build.contains("ProcessRecoverableOwnedTermBuildFailure::Publication"));
    assert!(build.contains("RustHostOwnedBuildOutcome::Postcommit"));
    assert!(build.contains("retirement_incident"));
    assert!(!build.contains("mem::forget"));
}

#[test]
fn taskless_and_rust_host_lifecycles_prove_pending_exception_class_absence() {
    let inventory = source("src/root_inventory.rs");
    let zero_contract = item_body(&inventory, "fn categories(&self) -> RootZeroCategorySet");

    let taskless = zero_contract
        .find("ExecutionZeroRoots::Taskless(native_owner)")
        .expect("taskless zero-root arm");
    let rust_host = zero_contract
        .find("ExecutionZeroRoots::RustHost(native_owner)")
        .expect("Rust-host zero-root arm");
    let taskless_arm = &zero_contract[taskless..rust_host];
    assert!(taskless_arm.contains("categories.insert(RootCategory::PendingExceptionClass)"));

    let rust_host_arm = &zero_contract[rust_host..];
    assert!(rust_host_arm.contains("categories.insert(RootCategory::PendingExceptionClass)"));
    assert!(rust_host_arm.contains("native_owner.retain()"));
}

#[test]
fn node_host_op_carries_only_a_send_semantic_reply_source() {
    let host_ops = source("../dreamvm-node-substrate/src/host_op.rs");
    let substrate = source("../dreamvm-node-substrate/src/lib.rs");
    let messaging = source("../dreamvm-messaging/src/selected_reply.rs");
    let nif = source("../dreamvm-nif/src/selected.rs");

    let resident_op = item_body(&host_ops, "pub enum ResidentHostOp");
    assert!(resident_op.contains("ReplySource {"));
    assert!(resident_op.contains("source: SelectedNodeReplySource"));
    assert!(!resident_op.contains("SelectedEncodeRecipe"));
    assert!(!resident_op.contains("PreparedTermBuildPlan"));
    assert!(!resident_op.contains("ExecutionWord"));

    let reply = item_body(
        &substrate,
        "pub fn reply_term<T: dreamvm_messaging::runtime::Encode + Send + 'static>(",
    );
    assert!(reply.contains("into_unscoped_node_reply_source(reply_to, reply)"));
    assert!(reply.contains(".send_reply_source(self.send_from(), target, source)"));
    assert!(!reply.contains("into_unscoped_reply_term"));
    assert!(!reply.contains("SelectedEncodeRecipe"));

    let trusted_reply = item_body(&host_ops, "pub fn send_selected_reply_source(");
    for required in [
        "directory.directory_generation(&subject)",
        "op: ResidentHostOp::ReplySource { target, source }",
        "self.send_recover(wrapped)",
        "ResidentHostOp::ReplySource { target, source }",
    ] {
        assert!(
            trusted_reply.contains(required),
            "trusted reply lane lost exact-generation recovery: {required}"
        );
    }
    assert!(!trusted_reply.contains("Term"));

    let recover = item_body(
        &host_ops,
        "pub(crate) fn send_recover(&self, op: ResidentHostOp)",
    );
    assert_eq!(
        recover
            .matches("ResidentHostOpRejected(Some(Box::new(op)))")
            .count(),
        2,
        "stale and closed ingress must each recover the exact resident operation"
    );
    assert!(recover.contains("let rejected = rejected.into_op()"));
    let publication = recover
        .find("self.sender.send_recover(wrapped).map_err(|rejected|")
        .expect("resident recovery publishes the exact wrapper");
    let recovery = recover[publication..]
        .find("let HostOp::Resident { op, .. } = rejected")
        .map(|offset| publication + offset)
        .expect("closed ingress recovers the exact resident operation");
    assert!(publication < recovery);
    assert!(!recover.contains("drop(op)"));

    let reject = item_body(&host_ops, "pub fn reject_process_gone(self)");
    assert!(reject.contains("Self::ReplySource { source, .. }"));
    assert!(reject.contains("retire_selected_node_reply_source(source)"));

    let source_trait = item_body(&messaging, "trait PrepareSelectedNodeReply: Send");
    assert!(source_trait.contains("fn prepare(&mut self)"));
    assert!(source_trait.contains("fn retire(self: Box<Self>)"));

    let prepare = item_body(
        &messaging,
        "impl<T: Encode + Send + 'static> PrepareSelectedNodeReply",
    );
    assert!(prepare.contains("SelectedEncodeRecipe::try_from_borrowed(source)"));
    assert!(prepare.contains("SelectedNodeReplyPreparation::Retry("));
    assert!(prepare.contains("failure.into_parts()"));
    assert!(prepare.contains("merge_incident(&mut incident, retire_roles_contained(owned_roles))"));
    assert!(prepare.contains("self.source.take()"));

    let retire = item_body(
        &messaging,
        "pub fn retire_with_incident(mut self) -> Option<SelectedNodeReplyPanic>",
    );
    assert!(retire.contains("self.source.take()"));
    assert!(retire.contains("source.retire()"));

    let borrowed = item_body(&nif, "pub fn try_from_borrowed<T: Encode + ?Sized>(");
    assert!(borrowed.contains("value: &T"));
    assert!(borrowed.contains("SelectedEncodeBorrowFailure"));
    assert!(borrowed.contains("catch_unwind(AssertUnwindSafe"));
    assert!(borrowed.contains("&mut owned_roles"));
    assert!(!borrowed.contains("source: value"));
}

#[test]
fn selected_host_op_ingress_stops_at_the_retained_reply_head() {
    let kernel = source("src/process_kernel.rs");
    let run_loop = source("src/run_loop/drain.rs");
    let attachments = source("src/host_attachment.rs");

    let trusted = item_body(&kernel, "pub(crate) fn take_one_trusted_host_op(");
    assert!(trusted.contains("self.selected_host_op_cutoff_active()"));
    assert!(trusted.contains("self.host_op_rx.try_recv().ok()"));
    assert!(!trusted.contains("try_iter"));
    assert!(!trusted.contains("collect"));

    let bounded = item_body(&kernel, "pub(crate) fn take_one_bounded_host_op(");
    assert!(bounded.contains("self.selected_host_op_cutoff_active()"));
    assert!(bounded.contains("self.bounded_rx.try_recv().ok()"));
    assert!(!bounded.contains("try_iter"));

    let accept = item_body(
        &kernel,
        "pub(crate) fn accept_selected_rust_host_reply_source(",
    );
    assert!(accept.contains("PendingSelectedRustHostSend::unprepared_reply"));
    assert!(accept.contains("directory_generation(&subject)"));
    assert!(accept.contains("install_selected_send(&subject, generation, pending)"));
    assert!(accept.contains("pending.retire_with_incident()"));

    let loop_drain = item_body(&run_loop, "pub(super) fn drain_host_ops(&mut self)");
    let trusted_take = loop_drain
        .find("take_one_trusted_host_op")
        .expect("selected drain takes one trusted HostOp");
    let first_cutoff = loop_drain[trusted_take..]
        .find("selected_host_op_cutoff_active")
        .map(|offset| trusted_take + offset)
        .expect("selected drain rechecks the cutoff after applying trusted ingress");
    let bounded_take = loop_drain
        .find("take_one_bounded_host_op")
        .expect("selected drain takes one bounded HostOp");
    assert!(trusted_take < first_cutoff && first_cutoff < bounded_take);
    assert!(loop_drain.contains("#[cfg(feature = \"term-heap-kernel-migration\")]"));

    let install = item_body(&attachments, "pub(crate) fn install_selected_send(");
    assert!(install.contains("if self.selected_operation_pending()"));
    assert!(install.contains("entry.pending_send.is_some()"));
    assert!(install.contains("entry.pending_send = Some(pending)"));

    let identity = item_body(&attachments, "pub(crate) fn selected_send_identity(");
    assert!(identity.contains("entry.pending_send.is_some()"));
    assert!(identity.contains("entry.key.directory_generation()"));
    assert!(!identity.contains("pending_send.take()"));
    assert!(!identity.contains("ExecutionWord"));
    assert!(!identity.contains("OwnedTerm"));

    let drive = item_body(&attachments, "pub(crate) fn drive_selected_with(");
    assert!(drive.contains("if entry.pending_send.is_some()"));
    assert!(drive.contains("continue;"));

    let send_drive = item_body(&kernel, "pub(crate) fn drive_rust_host_selected_send(");
    assert!(send_drive.contains("self.host_attachments.take_selected_send()"));
    assert!(send_drive.contains("pid != *expected_pid"));
    assert!(send_drive.contains("directory != expected_directory"));
    assert!(send_drive.contains("key != expected_key"));
    assert!(send_drive.contains("self.restore_rust_host_selected_send("));
    assert!(send_drive.contains("PendingSelectedRustHostSendState::Preflight"));
    assert!(send_drive.contains("PendingSelectedRustHostSendState::Prepared"));

    let host_pass = item_body(
        &kernel,
        "/// Drive selected Rust hosts through the sole current-resident term scope.",
    );
    let identity = host_pass
        .find("self.selected_rust_host_send_identity()")
        .expect("the host pass observes the exact retained head");
    let settlement = host_pass
        .find("self.drive_rust_host_selected_send(&pid, directory, key)")
        .expect("the host pass advances the exact keyed head");
    let callbacks = host_pass
        .find("host_attachments.drive_selected_with(")
        .expect("the host pass later admits native callbacks");
    assert!(identity < settlement && settlement < callbacks);
    assert!(
        host_pass
            .contains("RustHostSelectedSendDrive::Installed | RustHostSelectedSendDrive::Retry")
    );
    let fatal = host_pass
        .find("rust_host_selected_send_fatal_exit")
        .expect("fatal send settlement becomes a bounded host exit");
    let finish = host_pass
        .find("self.finish_selected_rust_host_fatal(&pid, fatal)")
        .expect("fatal send settlement selects owner exit");
    assert!(fatal < finish && finish < callbacks);

    let runtime = item_body(
        &kernel,
        "fn selected_host_reply_fatal_closes_before_callback_and_releases_cutoff()",
    );
    let accept = runtime
        .find("kernel.accept_selected_rust_host_reply_source(")
        .expect("runtime installs one retained reply head");
    let blocked = runtime
        .find("assert!(kernel.selected_host_op_cutoff_active())")
        .expect("retained reply blocks later ingress");
    let drive = runtime
        .find("kernel.drive_rust_hosts_with(|_, _, _| {})")
        .expect("runtime settles the retained reply before callbacks");
    let released = runtime
        .find("assert!(!kernel.selected_host_op_cutoff_active())")
        .expect("terminal settlement releases the ingress cutoff");
    let callback = runtime
        .find("assert_eq!(callbacks.load(Ordering::SeqCst), 0)")
        .expect("fatal reply never admits the retained callback");
    let retirement = runtime
        .find("assert_eq!(retired_messages.load(Ordering::SeqCst), 1)")
        .expect("fatal reply retires the callback message exactly once");
    assert!(accept < blocked && blocked < drive && drive < released);
    assert!(released < callback && callback < retirement);
    assert!(runtime.contains("assert_eq!(exits.load(Ordering::SeqCst), 1)"));
    assert!(runtime.contains("assert_eq!(drops.load(Ordering::SeqCst), 1)"));
    assert!(runtime.contains("assert!(kernel.resident_pid(&pid).is_none())"));
}

#[test]
fn process_handle_forwards_one_selected_source_to_node_authority() {
    let node = source("../dreamvm-host-runtime/src/node.rs");
    let process_handle = item_body(&node, "impl ProcessHandle");

    for default_signature in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub async fn send(&self, msg: impl Encode)",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn send_blocking(&self, msg: impl Encode)",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub async fn cast(&self, msg: impl Encode)",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn cast_blocking(&self, msg: impl Encode)",
    ] {
        assert!(
            process_handle.contains(default_signature),
            "default ProcessHandle forwarding lost {default_signature}"
        );
    }
    for selected_signature in [
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn send<T>(&self, msg: T)",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn send_blocking<T>(&self, msg: T)",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn cast<T>(&self, msg: T)",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn cast_blocking<T>(&self, msg: T)",
    ] {
        assert!(
            process_handle.contains(selected_signature),
            "selected ProcessHandle forwarding lost {selected_signature}"
        );
    }

    let selected = [
        (
            "pub async fn send<T>(&self, msg: T)",
            "self.node.send(self, msg).await",
        ),
        (
            "pub fn send_blocking<T>(&self, msg: T)",
            "self.node.send_blocking(self, msg)",
        ),
        (
            "pub async fn cast<T>(&self, msg: T)",
            "self.node.cast(self, msg).await",
        ),
        (
            "pub fn cast_blocking<T>(&self, msg: T)",
            "self.node.cast_blocking(self, msg)",
        ),
    ];
    for (signature, forwarding) in selected {
        let method = item_body(process_handle, signature);
        assert!(method.contains("T: Encode + Send + 'static"));
        assert_eq!(method.matches(forwarding).count(), 1);
        for forbidden in [
            "msg.clone()",
            "SelectedHostSendSource",
            "SelectedGenCastEnvelope",
            "SelectedEncodeRecipe",
            "OffHeapTerm",
            "DreamTerm",
            "TermBuilder",
            "encode_owned_to_term",
            "from_raw",
            "as_term",
        ] {
            assert!(
                !method.contains(forbidden),
                "selected ProcessHandle forwarding retained {forbidden}"
            );
        }
    }

    let node_selected = [
        (
            "pub async fn send<T>(&self, to: impl IntoNodeDest, msg: T)",
            "SelectedHostSendSource::from_typed(msg)",
        ),
        (
            "pub fn send_blocking<T>(&self, to: impl IntoNodeDest, msg: T)",
            "SelectedHostSendSource::from_typed(msg)",
        ),
        (
            "pub async fn cast<T>(&self, to: impl IntoNodeDest, msg: T)",
            "SelectedHostSendSource::from_typed(SelectedGenCastEnvelope { request: msg })",
        ),
        (
            "pub fn cast_blocking<T>(&self, to: impl IntoNodeDest, msg: T)",
            "SelectedHostSendSource::from_typed(SelectedGenCastEnvelope { request: msg })",
        ),
    ];
    for (signature, construction) in node_selected {
        let method = item_body(&node, signature);
        assert!(method.contains("T: Encode + Send + 'static"));
        assert_eq!(method.matches(construction).count(), 1);
    }
}

#[test]
fn resident_host_send_conserves_one_semantic_source_through_every_terminal() {
    let manifest = source("../dreamvm-node-substrate/Cargo.toml");
    let host_ops = source("../dreamvm-node-substrate/src/host_op.rs");
    let substrate = source("../dreamvm-node-substrate/src/lib.rs");
    let runtime = source("../dreamvm-host-runtime/src/raw_gen_server.rs");
    let attachments = source("src/host_attachment.rs");
    let kernel = source("src/process_kernel.rs");
    let drain = source("src/run_loop/drain.rs");
    let multi_peer = source("../dreamvm-node/tests/multi_peer_pool.rs");
    let wire_identity = source("../dreamvm-node/tests/local_pid_wire_identity.rs");

    let selected_feature = manifest
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .expect("selected node-substrate feature")
        .split(']')
        .next()
        .expect("selected feature closes");
    assert!(selected_feature.contains("dreamvm-etf/term-heap-kernel-migration"));

    let source_type = item_body(&host_ops, "pub struct SelectedHostSendSource");
    assert!(source_type.contains("source: SelectedHostSendSourceKind"));
    let source_kind = item_body(&host_ops, "enum SelectedHostSendSourceKind");
    assert!(source_kind.contains("Etf(dreamvm_etf::SelectedEtfTermBuildRecipe)"));
    assert!(source_kind.contains("Typed(SelectedNodeMessageSource)"));
    for forbidden in [
        "dreamvm_term::Term",
        "OffHeapTerm",
        "OwnedTerm",
        "PreparedTermBuildPlan",
    ] {
        assert!(
            !source_type.contains(forbidden),
            "semantic source retains forbidden {forbidden} authority"
        );
    }
    let compile = item_body(&host_ops, "impl SelectedHostSendSource");
    assert!(compile.contains("SelectedEtfTermBuildRecipe::from_structurally_validated"));
    assert!(compile.contains("SELECTED_HOST_SEND_MAX_TERMS"));
    assert!(compile.contains("SELECTED_HOST_SEND_MAX_SCALAR_BYTES"));

    let sender = item_body(&host_ops, "pub fn send_selected_host_source(");
    let generation = sender
        .find("directory.directory_generation(&subject)")
        .expect("sender snapshots the resident generation");
    let publication = sender
        .find("ResidentHostOp::SendSource { dest, source }")
        .expect("sender publishes the semantic source");
    assert!(generation < publication);
    assert!(sender.contains("map_err(|rejected|"));
    assert!(sender.contains("ResidentHostOp::SendSource { source, .. }"));

    let substrate_impl = item_body(&substrate, "impl NodeSubstrate for DreamSubstrateTx");
    let substrate_send = item_body(
        substrate_impl,
        "fn send(&mut self, target: SendTarget, message: EtfTerm)",
    );
    let selected_start = substrate_send
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]\n        {")
        .expect("NodeSubstrate send has one selected ownership arm");
    let default_start = substrate_send[selected_start..]
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .map(|offset| selected_start + offset)
        .expect("NodeSubstrate send preserves its default arm");
    let selected_send = &substrate_send[selected_start..default_start];
    assert!(selected_send.contains("self.push_selected_send(dest, &message)"));
    assert!(!selected_send.contains("message.clone()"));
    assert!(!selected_send.contains("to_dream"));
    assert!(!selected_send.contains("OffHeapTerm"));
    let selected_push = item_body(&substrate, "fn push_selected_send(");
    assert!(selected_push.contains("SelectedHostSendSource::from_etf"));
    assert!(selected_push.contains(".send_host_source(self.send_from(), dest, source)"));
    assert!(selected_push.contains("drop(source)"));

    let raw_callback = item_body(&runtime, "fn queue_selected_send(");
    assert!(raw_callback.contains("SelectedHostSendSource::from_etf"));
    assert!(
        raw_callback.contains("send_selected_host_source(self.service_pid.clone(), dest, source)")
    );
    assert!(raw_callback.contains("drop(source)"));

    let source_owner = item_body(&attachments, "enum PendingSelectedRustHostSendSource");
    assert!(source_owner.contains("Reply(dreamvm_messaging::SelectedNodeReplySource)"));
    assert!(source_owner.contains("Host(dreamvm_node_substrate::SelectedHostSendSource)"));
    let pending = item_body(&attachments, "enum PendingSelectedRustHostSendState");
    assert!(pending.contains("target: crate::task::PendingResidentSendTarget"));
    assert!(pending.contains("source: PendingSelectedRustHostSendSource"));
    let host_head = item_body(&attachments, "pub(crate) fn unprepared_host(");
    assert!(host_head.contains("PendingSelectedRustHostSendSource::Host(source)"));
    let retry_law = item_body(
        &attachments,
        "fn pending_host_send_retry_restores_the_same_semantic_source_head()",
    );
    assert!(retry_law.contains("SelectedHostSendSource::from_etf"));
    assert!(retry_law.contains("take_selected_send()"));
    assert!(retry_law.contains("restore_selected_send"));
    assert!(retry_law.contains("assert_eq!(callbacks.load(Ordering::SeqCst), 0)"));
    assert!(retry_law.contains("pending.retire_with_incident().is_none()"));

    let accept = item_body(
        &kernel,
        "pub(crate) fn accept_selected_rust_host_send_source(",
    );
    assert!(accept.contains("directory_generation(&subject)"));
    assert!(accept.contains("!self.contains_resident(&subject)"));
    for terminal in [
        "PendingResidentSendTarget::Pid(pid)",
        "PendingResidentSendTarget::Registered { name, target }",
        "PendingResidentSendTarget::RemoteRegistered",
        "PendingResidentSendTarget::Alias(alias_ref)",
    ] {
        assert!(
            accept.contains(terminal),
            "missing destination terminal {terminal}"
        );
    }
    assert!(accept.contains("PendingSelectedRustHostSend::unprepared_host(target, source)"));
    assert!(accept.contains("install_selected_send(&subject, generation, pending)"));

    let drive_send = item_body(&kernel, "pub(crate) fn drive_rust_host_selected_send(");
    assert!(drive_send.contains("PendingSelectedRustHostSendSource::Host(mut host)"));
    assert!(drive_send.contains("SelectedHostSendPreparation::Ready {"));
    assert!(drive_send.contains("owned,"));
    assert!(drive_send.contains("plan,"));
    assert!(drive_send.contains("SelectedHostSendPreparation::Retry"));
    assert!(drive_send.contains("PendingSelectedRustHostSendSource::Host("));
    assert!(drive_send.contains("host,"));
    assert!(drive_send.contains("PendingSelectedRustHostSendState::Prepared(pending)"));
    assert!(drive_send.contains("RustHostResidentSendSettlement::Retry(pending)"));

    let host_ingress = item_body(&drain, "fn apply_host_op(&mut self, op: HostOp)");
    assert!(host_ingress.contains("ResidentHostOp::SendSource { dest, source }"));
    assert!(host_ingress.contains("accept_selected_rust_host_send_source"));

    for harness in [multi_peer, wire_identity] {
        assert!(harness.contains("admit_root_rust_host("));
        assert!(harness.contains("DreamSubstrateTx::with_self_pid("));
        assert!(harness.contains("resident substrate"));
        assert!(!harness.contains("HostOp::Send"));
    }
}

#[test]
fn rust_host_owned_send_detach_is_process_owned_bounded_and_one_shot() {
    let process = source("../dreamvm-process/src/process.rs");
    let resident = source("../dreamvm-process/src/resident_ops.rs");
    let inventory = source("src/root_inventory.rs");
    let attachments = source("src/host_attachment.rs");
    let kernel = source("src/process_kernel.rs");

    let cold = item_body(&process, "struct ProcessRareState");
    assert!(cold.contains("resident_send_detach_generation: u64"));
    assert!(cold.contains("ResidentSendSourceDetachRequest"));
    assert!(cold.contains("ResidentSendSourceDetachSession"));
    let slot = item_body(&process, "pub fn prepare_resident_send_source_detach_slot(");
    assert!(slot.contains("checked_add(1)"));
    assert!(slot.contains("resident_send_detach.is_some()"));
    let cancel = item_body(&process, "pub fn cancel_resident_send_source_detach(");
    assert!(cancel.contains("self.take_resident_send_source_detach(request).is_ok()"));
    let roots = item_body(&process, "pub fn visit_execution_roots_mut<'roots>(");
    assert!(roots.contains("rare.resident_send_detach.as_mut()"));
    assert!(roots.contains("ProcessExecutionRootKind::ResidentProcessSendDetach"));

    let owned = item_body(&resident, "pub fn start_owned_resident_send_source_detach(");
    assert!(owned.contains("ResidentSendDetachPayload::Owned(source)"));
    assert!(owned.contains("roots = [label, label]"));
    assert!(owned.contains("prepared_token"));
    let finish = item_body(
        &resident,
        "pub fn finish_exact_resident_send_source_detach(",
    );
    assert!(finish.contains("ResidentSendDetachPayload::Owned(source) => source"));
    assert!(finish.contains("commit_resident_seq_trace_for_bounded_send"));

    assert!(
        inventory.contains(
            "ResidentProcessSendDetach => (MutableSlots, \"resident_process_send_detach\")"
        )
    );
    let advance = item_body(
        &inventory,
        "pub(crate) fn advance_owned_send_source_detach(",
    );
    let refresh = advance
        .find("refresh_exact_resident_send_source_detach_after_collection(")
        .expect("RustHost detach refreshes after collection");
    let progress = advance
        .find("advance_exact_resident_send_source_detach(term_lease, detach)")
        .expect("RustHost detach advances only after refresh");
    let take = advance
        .find("take_resident_send_source_detach(request)")
        .expect("ready RustHost detach takes its exact slot");
    let finish = advance
        .find("finish_exact_resident_send_source_detach(")
        .expect("ready RustHost detach finishes its exact cohort");
    assert!(refresh < progress && progress < take && take < finish);
    for required in [
        "ResidentSendSourceDetachProgress::NeedCapacity",
        "reserve_exact_resident_send_source_detach_capacity(detach, need)",
        "ResidentSendSourceDetachProgress::NeedResidentSemanticRoot",
        "prepare_exact_resident_send_source_detach_semantic_root(",
        "fulfill_exact_resident_send_source_detach_semantic_root(",
        "RustHostResidentSendDetachOutcome::Retry",
        "RustHostResidentSendDetachOutcome::Ready",
    ] {
        assert!(
            advance.contains(required),
            "RustHost detach omits {required}"
        );
    }

    let pending = item_body(&attachments, "enum PendingSelectedRustHostSendState");
    assert!(pending.contains("Detaching {"));
    assert!(pending.contains("request: dreamvm_process::ResidentSendSourceDetachRequest"));
    let prepare = item_body(&kernel, "fn prepare_rust_host_selected_send_source(");
    assert!(prepare.contains("PendingSelectedRustHostSendState::Detaching"));
    assert!(prepare.contains("start_owned_send_source_detach("));
    assert!(prepare.contains("advance_owned_send_source_detach("));
    assert!(prepare.contains("failure.is_allocation_retry()"));
    assert!(prepare.contains("resident_send_source_detach_installed(request)"));
    assert!(
        prepare
            .matches("cancel_resident_send_source_detach(request)")
            .count()
            >= 3
    );
    assert!(!prepare.contains("prepare_owned_send_sources("));

    let drive = item_body(&kernel, "pub(crate) fn drive_rust_host_selected_send(");
    assert!(drive.contains("PendingSelectedRustHostSendState::Detaching { .. }"));
    let restore = item_body(&kernel, "fn restore_rust_host_selected_send(");
    assert!(restore.contains("let detach_request = pending.detach_request()"));
    assert!(restore.contains("cancel_resident_send_source_detach(request)"));

    let nif = item_body(&kernel, "pub(crate) fn settle_running_selected_send(");
    assert!(nif.contains("prepare_owned_resident_nif_send_sources("));
    assert!(!nif.contains("start_owned_send_source_detach("));
}
