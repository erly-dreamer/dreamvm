//! Retained native terms cross the off-VM ingress boundary without re-encoding.

// Host bodies prove Send and Sync through the canonical Fragment and resident
// effect graph, matching the owning runtime crate's compiler recursion budget.
#![recursion_limit = "256"]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    Node, NodeDestError, ProcessHandle, ProcessSpec, ReferenceMintError, SchedulerRuntime,
    SendError,
};
#[cfg(feature = "beam")]
use dreamvm_host_runtime::{ThreadTierPool, runtime_assembly};
use dreamvm_messaging::Delivery;
use dreamvm_nif::{
    Bytes, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
use dreamvm_resources::Resource;
use dreamvm_sched::Scheduler;
use dreamvm_term::MagicPayload;
use dreamvm_term::Ref as DreamRef;
use erly_symbols::Atom;
#[cfg(feature = "beam")]
use erly_symbols::Ref as ErlRef;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom")
}

fn scheduler(node: Option<&str>) -> Scheduler {
    #[cfg(feature = "beam")]
    {
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), node)
    }
    #[cfg(not(feature = "beam"))]
    {
        assert!(node.is_none(), "native-only tests cannot name a node");
        Scheduler::new()
    }
}

fn runtime() -> SchedulerRuntime {
    SchedulerRuntime::spawn(scheduler(None)).expect("scheduler runtime starts")
}

fn receiver(
    node: &Node,
    count: usize,
) -> (ProcessHandle, std::sync::mpsc::Receiver<Vec<OwnedTerm>>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let process = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let mut messages = Vec::with_capacity(count);
            for _ in 0..count {
                match ctx.recv::<()>().await {
                    Some(Delivery::Foreign(message)) => messages.push(message),
                    other => panic!("expected retained info message, got {other:?}"),
                }
            }
            tx.send(messages).expect("return retained messages");
            Ok(())
        }))
        .expect("spawn retained-term receiver");
    (process, rx)
}

fn recv_messages(rx: std::sync::mpsc::Receiver<Vec<OwnedTerm>>, count: usize) -> Vec<OwnedTerm> {
    let messages = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("receiver returns retained messages");
    assert_eq!(messages.len(), count);
    messages
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve decode cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode retained payload"),
        };
    }
}

fn retain_encoded<T: Encode + Send + 'static>(node: &Node, value: T) -> OwnedTerm {
    let (process, rx) = receiver(node, 1);
    node.send_blocking(&process, value)
        .expect("encode through the destination owner");
    let mut messages = recv_messages(rx, 1);
    drop(
        process
            .wait_timeout_blocking(Duration::from_secs(3))
            .expect("encoding process releases its roots"),
    );
    messages.pop().expect("one canonical owner")
}

fn wait_for_drop(counter: &AtomicUsize, expected: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while counter.load(Ordering::SeqCst) != expected {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what} drop count {expected}, observed {}",
            counter.load(Ordering::SeqCst)
        );
        std::thread::yield_now();
    }
}

struct RetainedBytes {
    bytes: Vec<u8>,
    drops: Arc<AtomicUsize>,
    reference: dreamvm_term::Ref,
}

impl dreamvm_term::NativeResourceAllocationManifest for RetainedBytes {
    fn reference(&self) -> &dreamvm_term::Ref {
        &self.reference
    }

    fn orig_size_bytes(&self) -> usize {
        self.bytes.len()
    }

    fn value_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for RetainedBytes {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn retained_binary_source(
    bytes: Vec<u8>,
    drops: Arc<AtomicUsize>,
) -> Arc<dreamvm_bif_traits::NifCallTermDocument> {
    let owner = Arc::new(RetainedBytes {
        bytes,
        drops,
        reference: dreamvm_term::Ref::external(
            erly_symbols::Ref::new(atom("nonode@nohost"), 0, &[101, 0, 0])
                .expect("test native resource reference"),
        ),
    });
    let allocation = dreamvm_term::NativeResourceAllocationLease::from_manifest(Arc::clone(&owner));
    let lease = dreamvm_term::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<RetainedBytes>()
            .expect("test native resource allocation")
            .bytes
    });
    Arc::new(dreamvm_bif_traits::NifCallTermDocument::NativeResourceBinary(lease))
}

fn retained_binary(node: &Node, bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> OwnedTerm {
    retain_encoded(node, retained_binary_source(bytes, drops))
}

struct ResourceProbe {
    value: usize,
    drops: Arc<AtomicUsize>,
}

impl Drop for ResourceProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

struct MagicProbe {
    value: usize,
    drops: Arc<AtomicUsize>,
}

impl Drop for MagicProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn public_retained_handles_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Node>();
    assert_send_sync::<ProcessHandle>();
    assert_send_sync::<OwnedTerm>();
    assert_send_sync::<DreamRef>();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn make_ref_is_unique_vm_owned_encodable_and_terminal_aware() {
    let vm = runtime();
    let node = vm.node().clone();
    let (process, rx) = receiver(&node, 2);

    let first = node.make_ref().expect("mint first reference");
    let second = node.make_ref().expect("mint second reference");
    assert_ne!(first, second);
    assert!(first.is_internal());
    assert!(second.is_internal());

    node.send(&process, first.clone())
        .await
        .expect("send fresh reference asynchronously");
    process
        .send_blocking(second.clone())
        .expect("send fresh reference from a blocking caller");

    let messages = recv_messages(rx, 2);
    assert_eq!(decode_owned::<DreamRef>(messages[0].clone()), first);
    assert_eq!(decode_owned::<DreamRef>(messages[1].clone()), second);

    drop(vm);
    assert_eq!(node.make_ref(), Err(ReferenceMintError::VmStopped));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_and_blocking_owned_sends_preserve_large_and_deep_terms() {
    let vm = runtime();
    let node = vm.node().clone();
    let (process, rx) = receiver(&node, 4);

    let deep = retain_encoded(&node, (0_i64..4_096).rev().collect::<Vec<_>>());
    let binary = retain_encoded(&node, Bytes::from(vec![0xA5; 64 * 1024]));
    let expected_deep = decode_owned::<Vec<i64>>(deep.clone());
    let expected_binary = decode_owned::<Bytes>(binary.clone());

    process
        .send_owned(deep.clone())
        .await
        .expect("async retained send");
    process
        .send_owned_blocking(binary.clone())
        .expect("blocking retained send");
    node.send_owned(&process, deep)
        .await
        .expect("node async retained send");
    node.send_owned_blocking(&process, binary)
        .expect("node blocking retained send");

    let messages = recv_messages(rx, 4);
    assert_eq!(decode_owned::<Vec<i64>>(messages[0].clone()), expected_deep);
    assert_eq!(
        &*decode_owned::<Bytes>(messages[1].clone()),
        &*expected_binary
    );
    assert_eq!(decode_owned::<Vec<i64>>(messages[2].clone()), expected_deep);
    assert_eq!(
        &*decode_owned::<Bytes>(messages[3].clone()),
        &*expected_binary
    );
}

#[test]
fn same_vm_send_retains_native_binary_allocation_and_magic_payload() {
    let vm = runtime();
    let node = vm.node().clone();
    let (process, rx) = receiver(&node, 3);

    let resource_drops = Arc::new(AtomicUsize::new(0));
    let resource = Resource::new_unregistered(ResourceProbe {
        value: 41,
        drops: Arc::clone(&resource_drops),
    });
    let resource_message = retain_encoded(&node, resource.clone());
    drop(resource);

    let binary_drops = Arc::new(AtomicUsize::new(0));
    let binary_message = retained_binary(&node, vec![0xBC; 4_096], Arc::clone(&binary_drops));

    let magic_drops = Arc::new(AtomicUsize::new(0));
    let reference = node.make_ref().expect("mint magic identity");
    let magic_owner = Arc::new(MagicProbe {
        value: 73,
        drops: Arc::clone(&magic_drops),
    });
    let magic_observer = Arc::downgrade(&magic_owner);
    let magic_message = retain_encoded(
        &node,
        Arc::new(dreamvm_bif_traits::NifCallTermDocument::MagicReference {
            identity: reference,
            payload: MagicPayload::new(Arc::clone(&magic_owner)),
        }),
    );
    drop(magic_owner);

    process
        .send_owned_blocking(resource_message)
        .expect("send resource");
    process
        .send_owned_blocking(binary_message)
        .expect("send retained binary");
    process
        .send_owned_blocking(magic_message)
        .expect("send magic payload");

    let mut messages = recv_messages(rx, 3);
    let received_resource = decode_owned::<Resource<ResourceProbe>>(messages[0].clone());
    assert_eq!(
        received_resource
            .with_value(|probe| probe.value)
            .expect("resource remains open"),
        41
    );
    assert_eq!(&*decode_owned::<Bytes>(messages[1].clone()), &[0xBC; 4_096]);
    assert_eq!(magic_observer.upgrade().map(|probe| probe.value), Some(73));
    assert!(decode_owned::<DreamRef>(messages[2].clone()).is_internal());
    assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(binary_drops.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 0);

    drop(received_resource);
    messages.clear();
    wait_for_drop(&magic_drops, 1, "scheduler-retained magic payload");
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(binary_drops.load(Ordering::SeqCst), 1);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_vm_send_admits_portable_values_and_rejects_local_authority() {
    let vm_a = runtime();
    let vm_b = runtime();
    let node_a = vm_a.node().clone();
    let node_b = vm_b.node().clone();
    let (receiver_b, rx) = receiver(&node_b, 1);

    node_b
        .send(&receiver_b, ("portable".to_owned(), 7_u64))
        .await
        .expect("portable semantic value enters the receiving VM");
    assert_eq!(
        decode_owned::<(String, u64)>(recv_messages(rx, 1).pop().unwrap()),
        ("portable".to_owned(), 7)
    );

    let local_reference = node_a.make_ref().expect("source reference");
    let local_reference = retain_encoded(&node_a, local_reference);
    assert!(matches!(
        node_b
            .send_owned(&receiver_b, local_reference.clone())
            .await,
        Err(SendError::Transfer)
    ));
    assert!(matches!(
        node_b.send_owned(&receiver_b, local_reference).await,
        Err(SendError::Transfer)
    ));

    let (receiver_a, _) = receiver(&node_a, 0);
    assert!(matches!(
        node_b
            .send_owned(&receiver_a, retain_encoded(&node_a, 99_u64))
            .await,
        Err(SendError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
}

#[cfg(feature = "beam")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn distributed_source_identity_externalizes_once_and_external_stays_external() {
    let vm_a = SchedulerRuntime::spawn(scheduler(Some("retained_a@127.0.0.1")))
        .expect("source runtime starts");
    let vm_b = SchedulerRuntime::spawn(scheduler(Some("retained_b@127.0.0.1")))
        .expect("destination runtime starts");
    let node_a = vm_a.node().clone();
    let node_b = vm_b.node().clone();
    let (receiver_b, rx) = receiver(&node_b, 2);

    let internal = node_a.make_ref().expect("source reference");
    let expected = internal.to_erly();
    node_b
        .send(&receiver_b, internal)
        .await
        .expect("distributed source externalizes");

    let external = DreamRef::external(
        ErlRef::new(atom("peer@retained.test"), 9, &[31, 0, 0]).expect("external reference"),
    );
    let expected_external = external.to_erly();
    node_b
        .send(&receiver_b, external)
        .await
        .expect("external identity remains portable");

    let messages = recv_messages(rx, 2);
    let moved = decode_owned::<DreamRef>(messages[0].clone());
    assert!(!moved.is_internal());
    assert_eq!(moved.to_erly(), expected);
    let unchanged = decode_owned::<DreamRef>(messages[1].clone());
    assert!(!unchanged.is_internal());
    assert_eq!(unchanged.to_erly(), expected_external);
}

#[cfg(feature = "beam")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_drops_the_consumed_owner_once() {
    let mut sched = scheduler(None);
    let ingress = sched.host_op_bounded_sender();
    let saturated = runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    );
    let cancelled_drops = Arc::new(AtomicUsize::new(0));
    let observer = sched.test_admit_resident(dreamvm_process::SpawnOpts::default());
    saturated
        .send_blocking(
            saturated
                .try_assume_pid_scope(observer.to_erly())
                .expect("scope the exact observer minted by this VM"),
            retained_binary_source(vec![1; 128], Arc::clone(&cancelled_drops)),
        )
        .expect("encode cancellation owner in the tested VM");
    let preparation_deadline = Instant::now() + Duration::from_secs(3);
    let cancelled = loop {
        assert!(
            Instant::now() < preparation_deadline,
            "cancellation owner preparation completes"
        );
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(&observer) {
            Ok(Some(owner)) => break owner,
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => std::thread::yield_now(),
            Err(error) => panic!("prepared cancellation mailbox remains available: {error:?}"),
        }
    };
    sched.terminate_process(&observer, dreamvm_process::ExitReason::Normal);
    while sched.test_contains_resident(&observer) {
        assert!(
            Instant::now() < preparation_deadline,
            "cancellation observer physically closes before ingress saturation"
        );
        let _ = sched.run_one();
        std::thread::yield_now();
    }
    loop {
        match ingress.try_send(dreamvm_node_substrate::HostOp::Unregister {
            name: atom("saturate"),
        }) {
            Ok(()) => {}
            Err(error) if error.is_full() => break,
            Err(_) => {
                panic!("ingress closed before saturation")
            }
        }
    }
    assert!(
        tokio::time::timeout(
            Duration::from_millis(20),
            saturated.send_owned(atom("nowhere"), cancelled),
        )
        .await
        .is_err()
    );
    assert_eq!(cancelled_drops.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_vm_drops_the_consumed_owner_once() {
    let vm = runtime();
    let stopped_node = vm.node().clone();
    let stopped_drops = Arc::new(AtomicUsize::new(0));
    let stopped = retained_binary(&stopped_node, vec![2; 128], Arc::clone(&stopped_drops));
    drop(vm);
    assert!(matches!(
        stopped_node.send_owned(atom("nowhere"), stopped).await,
        Err(SendError::VmStopped)
    ));
    assert_eq!(stopped_drops.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_pid_send_still_reports_queue_success() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            Ok(())
        }))
        .expect("spawn short-lived process");
    drop(process.wait().await.expect("observe process exit"));
    process
        .send_owned(retain_encoded(vm.node(), "dropped".to_owned()))
        .await
        .expect("BEAM send to a dead pid succeeds");
}
