//! Actual bounded reservation and gate laws; no VM execution is simulated.
use super::{
    HostOp, QuiescenceAck, SelectedBoundedHostOpSender, SelectedHostOpRejected, SelectedIngressGate,
};
use std::cell::RefCell;
use std::future::Future;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(5);

thread_local! {
    static BEFORE_PARK: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
}

// Only cfg(test) calls this hook. Normal-library candidates contain no hook,
// counter, callback or logging on the polling/parking path.
pub(super) fn before_park() {
    BEFORE_PARK.with(|slot| {
        let Some(mut callback) = slot.borrow_mut().take() else {
            return;
        };
        callback();
        *slot.borrow_mut() = Some(callback);
    });
}

struct Hook;
impl Hook {
    fn install(callback: impl FnMut() + 'static) -> Self {
        BEFORE_PARK.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Box::new(callback));
        });
        Self
    }
}
impl Drop for Hook {
    fn drop(&mut self) {
        BEFORE_PARK.with(|slot| *slot.borrow_mut() = None);
    }
}

fn marker() -> (HostOp, QuiescenceAck) {
    let ack = QuiescenceAck::new();
    (HostOp::QuiescenceFence { ack: ack.clone() }, ack)
}
fn exact(op: HostOp, expected: &QuiescenceAck) {
    let HostOp::QuiescenceFence { ack } = op else {
        panic!("original marker");
    };
    assert!(Arc::ptr_eq(&ack.0, &expected.0));
}
fn full_lane() -> (
    SelectedBoundedHostOpSender,
    tokio::sync::mpsc::Receiver<HostOp>,
    SelectedIngressGate,
) {
    let (raw, receiver) = tokio::sync::mpsc::channel(1);
    let gate = SelectedIngressGate::new();
    let sender = SelectedBoundedHostOpSender::new(raw, gate.clone());
    sender.try_send(marker().0).unwrap();
    (sender, receiver, gate)
}

struct Publisher {
    before_park: mpsc::Receiver<()>,
    proceed: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>,
    result: mpsc::Receiver<Result<(), SelectedHostOpRejected>>,
    thread: std::thread::JoinHandle<()>,
}
impl Publisher {
    fn start(sender: SelectedBoundedHostOpSender, op: HostOp) -> Self {
        let (ready, before_park) = mpsc::sync_channel(1);
        let proceed = Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new()));
        let proceed_rx = Arc::clone(&proceed);
        let (result_tx, result) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            let _hook = Hook::install(move || {
                ready.send(()).unwrap();
                // A channel receive may itself use Thread::park and consume
                // the exact unpark token this test is proving. This independent
                // Condvar rendezvous must leave that token untouched.
                let tickets = proceed_rx.0.lock().unwrap();
                let (mut tickets, _) = proceed_rx
                    .1
                    .wait_timeout_while(tickets, DEADLINE, |tickets| *tickets == 0)
                    .unwrap();
                assert!(*tickets > 0, "test releases the pending poll");
                *tickets -= 1;
            });
            result_tx.send(sender.blocking_send(op)).unwrap();
        });
        Self {
            before_park,
            proceed,
            result,
            thread,
        }
    }
    fn ready(&self) {
        self.before_park
            .recv_timeout(DEADLINE)
            .expect("real reservation reached Pending");
    }
    fn release(&self) {
        *self.proceed.0.lock().unwrap() += 1;
        self.proceed.1.notify_one();
    }
    fn finish(self) -> Result<(), SelectedHostOpRejected> {
        let result = self
            .result
            .recv_timeout(DEADLINE)
            .expect("parked publisher settles after its wake");
        self.thread.join().unwrap();
        result
    }
}

#[test]
fn capacity_wake_before_park_publishes_the_exact_operation() {
    let (sender, mut receiver, _gate) = full_lane();
    let (op, expected) = marker();
    let publisher = Publisher::start(sender, op);
    publisher.ready();
    receiver.try_recv().unwrap(); // Assigns capacity before the thread parks.
    publisher.release();
    publisher.finish().unwrap();
    exact(receiver.try_recv().unwrap(), &expected);
    assert!(receiver.try_recv().is_err());
}

#[test]
fn gate_only_close_wakes_all_waiters_while_receiver_remains_alive() {
    let (sender, mut receiver, gate) = full_lane();
    let mut publishers = Vec::new();
    for _ in 0..4 {
        let (op, expected) = marker();
        let publisher = Publisher::start(sender.clone(), op);
        publisher.ready();
        publishers.push((publisher, expected));
    }
    gate.close();
    for (publisher, _) in &publishers {
        publisher.release();
    }
    for (publisher, expected) in publishers {
        exact(publisher.finish().unwrap_err().into_op(), &expected);
    }
    assert!(
        !receiver.is_closed(),
        "gate close does not replace physical receiver authority"
    );
    receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());
    assert!(
        sender.sender.try_reserve().is_ok(),
        "all canceled reservations release capacity"
    );
}

#[test]
fn already_closed_gate_refuses_a_late_waiter_without_parking() {
    let (sender, mut receiver, gate) = full_lane();
    gate.close();
    let _hook = Hook::install(|| panic!("durably closed gate cannot park"));
    let (op, expected) = marker();
    exact(sender.blocking_send(op).unwrap_err().into_op(), &expected);
    receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());
}

#[test]
fn physical_receiver_drop_wakes_the_original_reservation() {
    let (sender, receiver, _gate) = full_lane();
    let (op, expected) = marker();
    let publisher = Publisher::start(sender, op);
    publisher.ready();
    drop(receiver);
    publisher.release();
    exact(publisher.finish().unwrap_err().into_op(), &expected);
}

#[test]
fn simultaneous_capacity_and_gate_close_returns_source_and_capacity() {
    let (sender, mut receiver, gate) = full_lane();
    let (op, expected) = marker();
    let publisher = Publisher::start(sender.clone(), op);
    publisher.ready();
    receiver.try_recv().unwrap(); // Capacity and closure are ready together.
    gate.close();
    publisher.release();
    exact(publisher.finish().unwrap_err().into_op(), &expected);
    assert!(receiver.try_recv().is_err());
    assert!(sender.sender.try_reserve().is_ok());
}

#[test]
fn spurious_wake_retains_fifo_place_ahead_of_a_later_async_reservation() {
    let (sender, mut receiver, _gate) = full_lane();
    let (first_op, first_ack) = marker();
    let publisher = Publisher::start(sender.clone(), first_op);
    publisher.ready();
    let mut second = std::pin::pin!(sender.reserve());
    let mut context = Context::from_waker(Waker::noop());
    assert!(second.as_mut().poll(&mut context).is_pending());
    publisher.thread.thread().unpark();
    publisher.release();
    publisher.ready(); // Same first reservation has observed a spurious wake.
    receiver.try_recv().unwrap();
    assert!(
        second.as_mut().poll(&mut context).is_pending(),
        "first waiter keeps its original FIFO place"
    );
    publisher.release();
    publisher.finish().unwrap();
    exact(receiver.try_recv().unwrap(), &first_ack);
    let Poll::Ready(Ok(permit)) = second.as_mut().poll(&mut context) else {
        panic!("second waiter receives the next capacity");
    };
    let (op, expected) = marker();
    permit.send(op).unwrap();
    exact(receiver.try_recv().unwrap(), &expected);
}

#[test]
fn poisoned_gate_preserves_recovery_and_close_wake() {
    let (sender, mut receiver, gate) = full_lane();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || gate.with_open(|| panic!("poison original gate"))
        ))
        .is_err()
    );
    assert_eq!(gate.with_open(|| true), Some(true));
    let (op, expected) = marker();
    let publisher = Publisher::start(sender.clone(), op);
    publisher.ready();
    gate.close();
    publisher.release();
    exact(publisher.finish().unwrap_err().into_op(), &expected);
    assert_eq!(gate.with_open(|| true), None);
    receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());
}

struct SourceDrop(Arc<std::sync::atomic::AtomicUsize>);
impl dreamvm_nif::Encode for SourceDrop {
    fn encode_selected<'build>(
        &self,
        _context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        panic!("waiting or refusing ingress must not encode the retained source")
    }
}
impl Drop for SourceDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
fn owned_source(counter: Arc<std::sync::atomic::AtomicUsize>) -> HostOp {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let from = domain.mint_pid(1, 0).unwrap();
    HostOp::OffVmSendSource {
        from: from.clone(),
        dest: super::SendDest::LocalPid(from),
        source: super::SelectedHostSendSource::from_typed(SourceDrop(counter)),
    }
}

#[test]
fn pending_wait_unwind_cancels_reservation_and_retires_owned_source_once() {
    let (sender, mut receiver, _gate) = full_lane();
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _hook = Hook::install(|| panic!("unwind after actual waiter registration"));
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sender.blocking_send(owned_source(Arc::clone(&counter)))
        }))
        .is_err()
    );
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 1);
    receiver.try_recv().unwrap();
    assert!(sender.sender.try_reserve().is_ok());
}

#[test]
fn dropping_gate_refusal_retires_original_owned_source_once() {
    let (sender, mut receiver, gate) = full_lane();
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    gate.close();
    let refused = sender
        .blocking_send(owned_source(Arc::clone(&counter)))
        .unwrap_err();
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(refused);
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 1);
    receiver.try_recv().unwrap();
    assert!(receiver.try_recv().is_err());
}
