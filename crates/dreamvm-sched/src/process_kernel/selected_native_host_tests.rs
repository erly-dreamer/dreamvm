use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_fiber::{FiberBuild, FiberFuture, selected_normal_completion};
use dreamvm_nif::{Encode, SelectedEncodeContext};
use dreamvm_process::SpawnOpts;
use dreamvm_term::{BuiltTerm, OwnedTermVisitEvent, OwnedTermVisitor, RegionSetTermBuildRejection};

use super::*;

struct IdleHost(DreamPid);

impl dreamvm_rust_process::DriveRustProcess for IdleHost {
    fn pid(&self) -> &DreamPid {
        &self.0
    }

    fn type_name(&self) -> &'static str {
        "selected-native-host-send-test"
    }

    fn drive(
        &mut self,
        _: &mut dreamvm_process::ResidentOps<'_>,
    ) -> dreamvm_rust_process::DriveOutcome {
        unreachable!("this test drives the host operation, not its callback")
    }

    fn has_pending_selected_message(&self) -> bool {
        false
    }

    fn exit_owned(&mut self, _: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
        dreamvm_rust_process::ExitDisposition::Immediate
    }

    fn is_closed(&self) -> bool {
        false
    }
}

struct RetryOnce {
    attempts: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl Encode for RetryOnce {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        context.signed(57)
    }
}

impl Drop for RetryOnce {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn drive_host_source(kernel: &mut ProcessKernel) {
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            return;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(
        kernel.pending_selected_off_vm_send.is_none(),
        "one bounded retry and three owner stages settle the host source"
    );
}

fn take_native_fiber_message_bounded(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> Result<Option<OwnedTerm>, dreamvm_process::ResidentNativeMailboxTakeFailure> {
    for attempt in 0..64 {
        match kernel.take_selected_native_fiber_message(pid) {
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. })
                if attempt < 63 => {}
            result => return result,
        }
    }
    unreachable!("the final bounded take returns its original outcome")
}

#[derive(Default)]
struct ReplyShape(Vec<&'static str>);

impl OwnedTermVisitor for ReplyShape {
    type Error = ();

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let label = match event {
            OwnedTermVisitEvent::BeginTuple { arity: 2 } => "tuple",
            OwnedTermVisitEvent::Atom(atom) if atom.as_str() == "native_reply_tag" => "tag",
            OwnedTermVisitEvent::Small(83) => "value",
            OwnedTermVisitEvent::End => "end",
            _ => return Err(()),
        };
        self.0.push(label);
        Ok(())
    }
}

#[test]
fn selected_native_host_send_retries_then_reply_delivers_to_real_resident() {
    let mut kernel = ProcessKernel::new();
    kernel
        .claim_resident_home()
        .expect("the fixture owns its Store home");
    let sender = kernel.spawn_resident(SpawnOpts::default());
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&sender)
        .expect("the host has a live generation");
    let prepared = kernel
        .host_attachments
        .prepare_active(Box::new(IdleHost(sender.clone())), generation)
        .expect("the host attachment has capacity");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&sender)
        .expect("the Store stays coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    let target_fiber = FiberFuture::from_body(
        FiberBuild {
            label: "selected-native-host-send-target".to_owned(),
            stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        |_| selected_normal_completion(),
    )
    .expect("the target fiber has a stack");
    let target = kernel.spawn_fiber(target_fiber, SpawnOpts::default());
    let attempts = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    kernel.apply_host_op(HostOp::Resident {
        subject: sender.clone(),
        generation,
        op: dreamvm_node_substrate::ResidentHostOp::SendSource {
            dest: SendDest::LocalPid(target.clone()),
            source: SelectedHostSendSource::from_typed(RetryOnce {
                attempts: Arc::clone(&attempts),
                drops: Arc::clone(&drops),
            }),
        },
    });
    assert!(kernel.drive_selected_off_vm_send());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0, "retry retains the source");
    drive_host_source(&mut kernel);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "publication retires one source"
    );
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(
            &target,
            crate::process_kernel::ResidentStagedDrainIntent::Service,
        ),
        crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
    ));
    let sent = take_native_fiber_message_bounded(&mut kernel, &target)
        .expect("the selected mailbox detaches")
        .expect("the host send reaches the target");
    assert_eq!(sent.as_portable_small(), Some(57));

    let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
        target.clone(),
        kernel.state().mint_ref(),
        OwnedTerm::portable_atom(erly_symbols::Atom::known("native_reply_tag")),
        false,
    );
    let (target_route, source) = capability
        .into_unscoped_node_reply_source(83_i64)
        .unwrap_or_else(|_| panic!("a local reply retains its source"));
    kernel.apply_host_op(HostOp::Resident {
        subject: sender,
        generation,
        op: dreamvm_node_substrate::ResidentHostOp::ReplySource {
            target: target_route,
            source,
        },
    });
    drive_host_source(&mut kernel);
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(
            &target,
            crate::process_kernel::ResidentStagedDrainIntent::Service,
        ),
        crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
    ));
    let reply = take_native_fiber_message_bounded(&mut kernel, &target)
        .expect("the reply mailbox detaches")
        .expect("the host reply reaches the target");
    let mut shape = ReplyShape::default();
    assert!(reply.visit_consuming(&mut shape).is_ok());
    assert_eq!(shape.0, ["tuple", "tag", "value", "end"]);
}
