//! Source laws for selected off-VM fire-and-forget sends.

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::__private::{BuiltTerm, RegionSetTermBuildRejection};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{Encode, SelectedEncodeContext};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{SelectedHostSendPreparation, SelectedHostSendSource};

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
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected off-VM send step: {marker}"))
}

#[test]
fn selected_ingress_carries_one_source_without_a_detached_term() {
    let host_op = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let operation = declaration_body(host_op, "pub enum HostOp");
    let selected = operation
        .find("OffVmSendSource")
        .expect("selected HostOp variant remains present");
    let default = operation
        .find("OffVmSend {")
        .expect("default compatibility variant remains present");
    assert!(
        operation[default.saturating_sub(80)..default]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    let selected_variant = &operation[selected..];
    assert!(selected_variant.contains("source: SelectedHostSendSource"));
    assert!(!selected_variant[..selected_variant.find("},").unwrap()].contains("OffHeapTerm"));

    let eval = include_str!("../../dreamvm-node-substrate/src/eval.rs");
    for declaration in [
        "pub async fn send(\n        &self,\n        dest: SendDest,\n        source:",
        "pub fn send_blocking(\n        &self,\n        dest: SendDest,\n        source:",
        "pub fn try_send(\n        &self,\n        dest: SendDest,\n        source:",
    ] {
        let body = declaration_body(eval, declaration);
        assert!(body.contains("HostOp::OffVmSendSource"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("transfer_off_heap_term_to_vm"));
    }
}

#[test]
fn node_send_and_cast_retain_typed_sources_until_scheduler_settlement() {
    let node = include_str!("../../dreamvm-host-runtime/src/node.rs");
    for declaration in ["async fn send_source(", "fn send_source_blocking("] {
        let body = declaration_body(node, declaration);
        assert!(body.contains("SelectedHostSendSource"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("encode_owned_to_term"));
    }
    let cast = declaration_body(
        node,
        "impl<T: Encode> Encode for SelectedGenCastEnvelope<T>",
    );
    assert!(cast.contains("context.atom(Atom::known(\"$gen_cast\"))"));
    assert!(cast.contains("self.request.encode_selected(context)"));
    assert!(cast.contains("context.tuple(&[cast, request])"));
}

#[test]
fn node_detached_reply_retains_one_scoped_source_until_scheduler_settlement() {
    let node = include_str!("../../dreamvm-host-runtime/src/node.rs");
    let host_op = include_str!("../../dreamvm-node-substrate/src/host_op.rs");

    for default_signature in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub async fn reply(\n        &self,\n        reply_to: ReplyTo,\n        value: impl Encode,",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn reply_blocking(\n        &self,\n        reply_to: ReplyTo,\n        value: impl Encode,",
    ] {
        assert!(
            node.contains(default_signature),
            "default detached reply lost {default_signature}"
        );
    }

    for selected_signature in [
        "pub async fn reply<T>(&self, reply_to: ReplyTo, value: T)",
        "pub fn reply_blocking<T>(",
    ] {
        let body = declaration_body(node, selected_signature);
        assert!(body.contains("T: Encode + Send + 'static"));
        assert!(body.contains("into_scoped_node_reply_source("));
        assert!(body.contains("SelectedNodeReplySourceFailure"));
        assert!(body.contains("drop((capability, value))"));
        assert!(body.contains("DetachedReplyError::Scope(error)"));
        assert_eq!(
            body.matches("SelectedHostSendSource::from_reply_source(source)")
                .count(),
            1
        );
        for forbidden in [
            "into_scoped_reply_parts",
            "SelectedEncodeRecipe",
            "OffHeapTerm",
            "Term::",
            ".clone()",
            "from_raw",
            "as_term",
        ] {
            assert!(
                !body.contains(forbidden),
                "selected detached reply retained {forbidden}"
            );
        }
    }
    assert_eq!(
        node.matches("SelectedHostSendSource::from_reply_source(source)")
            .count(),
        2,
        "only the async and blocking detached reply terminals wrap this source"
    );

    let source_kind = declaration_body(host_op, "enum SelectedHostSendSourceKind");
    assert!(source_kind.contains("Reply(SelectedNodeReplySource)"));
    assert!(!source_kind.contains("OffHeapTerm"));
    assert!(!source_kind.contains("SelectedEncodeRecipe"));

    let constructor = declaration_body(
        host_op,
        "pub fn from_reply_source(source: SelectedNodeReplySource)",
    );
    assert!(constructor.contains("SelectedHostSendSourceKind::Reply(source)"));
    assert!(!constructor.contains("prepare()"));
    assert!(!constructor.contains("clone()"));

    let send_source = declaration_body(host_op, "impl SelectedHostSendSource");
    let prepare = declaration_body(send_source, "pub fn prepare(&mut self)");
    let reply = prepare
        .find("SelectedHostSendSourceKind::Reply(source)")
        .expect("reply source has one direct preparation arm");
    let reply_arm = &prepare[reply..];
    assert!(reply_arm.contains("source.prepare()"));
    assert!(reply_arm.contains("SelectedNodeReplyPreparation::Retry(_)"));
    assert!(reply_arm.contains("recipe.into_parts()"));

    let retire = declaration_body(send_source, "pub fn retire_with_incident(self)");
    assert!(
        retire
            .contains("SelectedHostSendSourceKind::Reply(source) => source.retire_with_incident()")
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
struct RetrySelectedReply {
    attempts: Arc<AtomicUsize>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Encode for RetrySelectedReply {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        context.signed(97)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_reply_source<T: Encode + Send + 'static>(
    value: T,
) -> dreamvm_messaging::SelectedNodeReplySource {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
        domain.mint_pid(79, 0).expect("valid selected caller pid"),
        domain
            .mint_ref_words(&[2, 3, 5, 7, 11])
            .expect("valid selected reply reference"),
        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("selected_reply_tag")),
        false,
    );
    capability
        .into_unscoped_node_reply_source(value)
        .map(|(_, source)| source)
        .unwrap_or_else(|_| panic!("an unscoped capability retains one reply source"))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_host_reply_carrier_retries_the_exact_source() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut source =
        SelectedHostSendSource::from_reply_source(selected_reply_source(RetrySelectedReply {
            attempts: Arc::clone(&attempts),
        }));

    assert!(matches!(
        source.prepare(),
        SelectedHostSendPreparation::Retry
    ));
    let SelectedHostSendPreparation::Ready {
        owned,
        plan: _,
        retirement_incident,
    } = source.prepare()
    else {
        panic!("the retained reply source prepares on retry")
    };
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(owned.len(), 1);
    assert_eq!(
        owned[0].as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("selected_reply_tag")
    );
    assert!(!retirement_incident);
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CountSelectedReplyDrop(Arc<AtomicUsize>);

#[cfg(feature = "term-heap-kernel-migration")]
impl Encode for CountSelectedReplyDrop {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.signed(101)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for CountSelectedReplyDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_host_reply_carrier_retires_the_unprepared_source_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let source = SelectedHostSendSource::from_reply_source(selected_reply_source(
        CountSelectedReplyDrop(Arc::clone(&drops)),
    ));

    assert!(source.retire_with_incident().is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn one_fifo_head_advances_without_replaying_completed_stages() {
    let kernel = include_str!("../src/process_kernel.rs");
    let pending = declaration_body(kernel, "enum PendingSelectedOffVmSendState");
    for state in ["Semantic", "Build", "Owned"] {
        assert!(pending.contains(state));
    }
    assert!(!pending.contains("OffHeapTerm"));
    assert!(!pending.contains("ExecutionWord"));

    let drive = declaration_body(kernel, "pub(crate) fn drive_selected_off_vm_send(");
    let take = position(drive, "pending_selected_off_vm_send.take()");
    let prepare = position(drive, "source.prepare()");
    let build = position(drive, "build_off_vm_owned_plan_recoverable(");
    let settle = position(drive, "settle_selected_off_vm_send(");
    assert!(take < prepare && prepare < build && build < settle);
    assert!(drive.contains("SelectedHostSendPreparation::Retry"));
    assert!(drive.contains("OffVmRecoverableOwnedTermBuildFailure::Retry"));

    let cutoff = declaration_body(kernel, "pub(crate) fn selected_host_op_cutoff_active(");
    assert!(cutoff.contains("pending_selected_off_vm_send.is_some()"));
    let drain = include_str!("../src/run_loop/drain.rs");
    let host_ops = declaration_body(drain, "pub(super) fn drain_host_ops(");
    let drive_at = position(host_ops, "drive_selected_off_vm_send()");
    let trusted_at = position(host_ops, "take_one_trusted_host_op()");
    let bounded_at = position(host_ops, "take_one_bounded_host_op()");
    assert!(drive_at < trusted_at && drive_at < bounded_at);
}

#[test]
fn local_drop_and_remote_outbox_share_the_owned_terminal() {
    let kernel = include_str!("../src/process_kernel.rs");
    let settle = declaration_body(kernel, "fn settle_selected_off_vm_send(");
    for destination in [
        "SendDest::LocalPid",
        "SendDest::LocalName",
        "SendDest::LocalAliasRef",
        "SendDest::RemotePid",
        "SendDest::RemoteName",
        "SendDest::AliasRef",
    ] {
        assert!(
            settle.contains(destination),
            "missing destination: {destination}"
        );
    }

    let local = declaration_body(kernel, "fn settle_selected_off_vm_local_send(");
    assert!(local.contains("publish_selected_message_envelope"));
    assert!(local.contains("PendingSelectedOffVmSendState::Owned(message)"));
    let remote = declaration_body(kernel, "fn settle_selected_off_vm_remote_send(");
    let reserve = position(remote, "prepare_owned_dist_send(");
    let publish = position(remote, "commit_owned_dist_send(");
    assert!(reserve < publish);
    assert!(remote.contains("PendingSelectedOffVmSendState::Owned(message)"));

    let drain = include_str!("../src/run_loop/drain.rs");
    assert!(drain.contains("HostOp::OffVmSendSource { from, dest, source }"));
    let legacy = drain
        .find("fn apply_off_vm_send(")
        .expect("default detached consumer remains present");
    assert!(
        drain[legacy.saturating_sub(80)..legacy]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
}
