#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use arrival_ingress_tokio_notify::candidate_a::{self, Cell, WakeNotice};
use arrival_ingress_tokio_notify::common::{
    NoticeTransport, Payload, PostFault, PostOutcome, ProtocolError, StageClass, WaitOutcome,
};
use tokio::sync::{Notify, oneshot};

const FAILURE_CAP: Duration = Duration::from_secs(5);

fn fixture(homes: usize) -> (Arc<NoticeTransport<WakeNotice>>, Arc<Cell>) {
    let notifies = (0..homes)
        .map(|_| Arc::new(Notify::new()))
        .collect::<Vec<_>>();
    let transport = NoticeTransport::from_notifies(notifies, 32);
    let cell = Cell::new_with_transport(0, 128, &transport);
    (transport, cell)
}

fn stage(
    cell: &Arc<Cell>,
    transport: &Arc<NoticeTransport<WakeNotice>>,
    sender: u64,
    sequence: u64,
) -> Result<Option<candidate_a::WakeClaim>, ProtocolError> {
    cell.resolve_with_transport(transport)?
        .try_stage(Payload::new(sender, sequence), StageClass::SendPlain)
}

async fn capped<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(FAILURE_CAP, future)
        .await
        .expect("async protocol test exceeded its failure cap")
}

async fn wait_batch(
    transport: &Arc<NoticeTransport<WakeNotice>>,
    home: usize,
) -> VecDeque<WakeNotice> {
    match capped(transport.wait_and_take(home)).await {
        WaitOutcome::Batch(batch) => batch,
        WaitOutcome::Closed => panic!("live notice lane closed while waiting for a batch"),
    }
}

fn dispatch_batch(
    batch: VecDeque<WakeNotice>,
    transport: &Arc<NoticeTransport<WakeNotice>>,
) -> usize {
    batch
        .into_iter()
        .map(|notice| Cell::dispatch_notice(notice, transport).1)
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_before_wait_is_recovered_from_the_durable_queue() {
    let (transport, cell) = fixture(1);
    stage(&cell, &transport, 1, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();

    let batch = wait_batch(&transport, 0).await;
    assert_eq!(batch.len(), 1);
    assert_eq!(dispatch_batch(batch, &transport), 1);
    assert!(cell.park_ready());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabled_wait_before_post_observes_the_real_notice() {
    let (transport, cell) = fixture(1);
    let ready = Arc::new(Barrier::new(2));
    let waiter_transport = Arc::clone(&transport);
    let waiter_ready = Arc::clone(&ready);
    let waiter = tokio::spawn(async move {
        waiter_transport
            .wait_and_take_after_ready(0, &waiter_ready)
            .await
    });

    ready.wait();
    stage(&cell, &transport, 2, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();

    let batch = match capped(waiter).await.unwrap() {
        WaitOutcome::Batch(batch) => batch,
        WaitOutcome::Closed => panic!("live notice lane closed"),
    };
    assert_eq!(batch.len(), 1);
    assert_eq!(dispatch_batch(batch, &transport), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_notify_spuriously_wakes_but_does_not_create_typed_work() {
    let (transport, cell) = fixture(1);
    let ready = Arc::new(Barrier::new(2));
    let waiter_transport = Arc::clone(&transport);
    let waiter_ready = Arc::clone(&ready);
    let waiter = tokio::spawn(async move {
        waiter_transport
            .wait_and_take_after_ready(0, &waiter_ready)
            .await
    });

    ready.wait();
    transport.home_notify(0).notify_one();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(!waiter.is_finished());

    stage(&cell, &transport, 3, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();
    let batch = match capped(waiter).await.unwrap() {
        WaitOutcome::Batch(batch) => batch,
        WaitOutcome::Closed => panic!("live notice lane closed"),
    };
    assert_eq!(batch.len(), 1);
    assert_eq!(dispatch_batch(batch, &transport), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn select_cancellation_before_notification_preserves_later_work() {
    let (transport, cell) = fixture(1);
    let ready = Arc::new(Barrier::new(2));
    let waiter_transport = Arc::clone(&transport);
    let waiter_ready = Arc::clone(&ready);
    let (cancel, cancelled) = oneshot::channel::<()>();
    let waiter = tokio::spawn(async move {
        tokio::select! {
            biased;
            result = cancelled => {
                result.expect("cancellation sender remains live");
                None
            }
            outcome = waiter_transport.wait_and_take_after_ready(0, &waiter_ready) => Some(outcome),
        }
    });

    ready.wait();
    cancel.send(()).unwrap();
    assert!(capped(waiter).await.unwrap().is_none());

    stage(&cell, &transport, 4, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();
    let batch = wait_batch(&transport, 0).await;
    assert_eq!(dispatch_batch(batch, &transport), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn select_cancellation_after_notification_leaves_the_queue_durable() {
    let (transport, cell) = fixture(1);
    stage(&cell, &transport, 5, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();
    assert_eq!(transport.pending(), 1);

    let waiter_transport = Arc::clone(&transport);
    let (cancel, cancelled) = oneshot::channel::<()>();
    cancel.send(()).unwrap();
    let selected = tokio::spawn(async move {
        tokio::select! {
            biased;
            result = cancelled => {
                result.expect("cancellation was sent");
                None
            }
            outcome = waiter_transport.wait_and_take(0) => Some(outcome),
        }
    });
    assert!(capped(selected).await.unwrap().is_none());
    assert_eq!(transport.pending(), 1);

    let batch = wait_batch(&transport, 0).await;
    assert_eq!(dispatch_batch(batch, &transport), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_producers_retain_per_sender_fifo_under_one_coalesced_notice() {
    const PER_SENDER: u64 = 32;

    let (transport, cell) = fixture(1);
    let first_claim = stage(&cell, &transport, 11, 0).unwrap().unwrap();
    let start = Arc::new(tokio::sync::Barrier::new(3));

    let producer_one = {
        let cell = Arc::clone(&cell);
        let transport = Arc::clone(&transport);
        let start = Arc::clone(&start);
        tokio::spawn(async move {
            start.wait().await;
            for sequence in 1..PER_SENDER {
                assert!(stage(&cell, &transport, 11, sequence).unwrap().is_none());
                tokio::task::yield_now().await;
            }
        })
    };
    let producer_two = {
        let cell = Arc::clone(&cell);
        let transport = Arc::clone(&transport);
        let start = Arc::clone(&start);
        tokio::spawn(async move {
            start.wait().await;
            for sequence in 0..PER_SENDER {
                assert!(stage(&cell, &transport, 22, sequence).unwrap().is_none());
                tokio::task::yield_now().await;
            }
        })
    };

    start.wait().await;
    capped(producer_one).await.unwrap();
    capped(producer_two).await.unwrap();
    first_claim.post().unwrap();

    let mut notices = wait_batch(&transport, 0).await;
    assert_eq!(notices.len(), 1);
    let owner = cell
        .accept_notice(notices.pop_front().unwrap(), &transport)
        .unwrap();
    let mut batch = owner.begin_batch().unwrap();
    let mut sender_one = Vec::new();
    let mut sender_two = Vec::new();
    while let Some(entry) = batch.next_entry() {
        match entry.payload().sender() {
            11 => sender_one.push(entry.payload().sequence()),
            22 => sender_two.push(entry.payload().sequence()),
            sender => panic!("unexpected sender {sender}"),
        }
        entry.commit();
    }
    assert!(batch.finish().unwrap().is_none());

    assert_eq!(sender_one, (0..PER_SENDER).collect::<Vec<_>>());
    assert_eq!(sender_two, (0..PER_SENDER).collect::<Vec<_>>());
    assert_eq!(cell.counters().initial_notices, 1);
    assert_eq!(transport.enqueued_count(), 1);
    assert!(cell.park_ready());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transferred_post_faults_are_settled_by_wake_claim_drop() {
    for fault in [PostFault::AfterEnqueue, PostFault::AfterNotify] {
        let (transport, cell) = fixture(1);
        let result = stage(&cell, &transport, 6, 0)
            .unwrap()
            .unwrap()
            .post_with_fault(fault);
        assert_eq!(result, Err(ProtocolError::Injected(fault)));

        let batch = wait_batch(&transport, 0).await;
        assert_eq!(batch.len(), 2);
        assert_eq!(dispatch_batch(batch, &transport), 1);
        assert_eq!(cell.counters().reposts, 1);
        assert!(cell.park_ready());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn movement_posts_a_current_home_replacement_for_the_old_prompt() {
    let (transport, cell) = fixture(2);
    stage(&cell, &transport, 7, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();
    cell.begin_move_for_test().unwrap();
    cell.finish_move_for_test(1).unwrap();

    let old = transport.take(0);
    let replacement = wait_batch(&transport, 1).await;
    assert_eq!(old.len(), 1);
    assert_eq!(replacement.len(), 1);
    assert_eq!(dispatch_batch(old, &transport), 0);
    assert_eq!(dispatch_batch(replacement, &transport), 1);
    assert!(cell.park_ready());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_before_post_terminalizes_the_claim_without_a_notice() {
    let (transport, cell) = fixture(1);
    let claim = stage(&cell, &transport, 8, 0).unwrap().unwrap();
    let retired = cell.close().unwrap();
    assert_eq!(retired.len(), 1);
    assert_eq!(claim.post().unwrap(), PostOutcome::Terminal);
    assert_eq!(transport.pending(), 0);
    assert_eq!(cell.snapshot().terminal, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminalize_all_then_shutdown_returns_typed_batches_and_settles_waiter() {
    let (transport, cell) = fixture(2);
    stage(&cell, &transport, 9, 0)
        .unwrap()
        .unwrap()
        .post()
        .unwrap();

    let ready = Arc::new(Barrier::new(2));
    let waiter_transport = Arc::clone(&transport);
    let waiter_ready = Arc::clone(&ready);
    let waiter = tokio::spawn(async move {
        waiter_transport
            .wait_and_take_after_ready(1, &waiter_ready)
            .await
    });
    ready.wait();

    let retired = cell.close().unwrap();
    assert_eq!(retired.len(), 1);
    let mut drained = transport.shutdown();
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].len(), 1);
    assert!(drained[1].is_empty());
    assert!(matches!(capped(waiter).await.unwrap(), WaitOutcome::Closed));

    let typed_notice: WakeNotice = drained[0].pop_front().unwrap();
    assert_eq!(typed_notice.route().home, 0);
    assert_eq!(Cell::dispatch_notice(typed_notice, &transport).1, 0);
}
