use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};
use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
use erly_etf::Term;
use erly_inspect::fprof::tokio::_internals::bootstrap_gleader_on_rpc;
use erly_inspect::fprof::tokio::FprofTokioClientError;

#[tokio::test]
async fn bootstrap_times_out_when_peer_never_replies() {
    // Adapter that records the whereis send but never produces a reply: the
    // drive loop's `rpc.poll` stays `Pending` on every iteration.
    let (mut adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut rpc = mock_rpc();

    let budget = Duration::from_millis(50);
    let start = std::time::Instant::now();

    // Wrap the whole bootstrap in an outer guard far larger than the inner
    // bound so a regression (lost bound -> infinite loop) fails the test
    // instead of hanging the suite.
    let outer = tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, budget),
    )
    .await
    .expect("bootstrap must observe its own bound and return, not hang");
    let elapsed = start.elapsed();

    match outer {
        Err(FprofTokioClientError::RpcTimeout { call }) => {
            assert!(
                call.contains("whereis"),
                "timeout should name the bootstrap call, got {call:?}"
            );
        }
        other => panic!("expected RpcTimeout from bounded bootstrap, got {other:?}"),
    }
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(4),
        "expected configured 50ms budget to govern bootstrap timeout (got {elapsed:?})"
    );
    // The timeout path must retire the correlation it abandons: the
    // borrowed `Rpc` outlives the bootstrap and owns no poller that
    // could clean the entry up later.
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "an abandoned bootstrap correlation must be cancelled before \
         the borrowed Rpc is handed back"
    );
}

#[derive(Debug)]
struct StalledSendError;

impl std::fmt::Display for StalledSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("send stalled")
    }
}

impl std::error::Error for StalledSendError {}

/// Adapter whose initial submission never completes: models a peer (or
/// transport) that stalls the send itself rather than the reply drive.
struct SendStallsForever {
    sent: Arc<Mutex<Vec<DistMessage>>>,
}

impl AsyncAdapter for SendStallsForever {
    type Error = StalledSendError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.sent.lock().unwrap().push(msg);
        std::future::pending::<()>().await;
        Ok(())
    }

    fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        Err(EnqueueError::Fatal(StalledSendError))
    }

    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        tokio::task::yield_now().await;
        Ok(vec![])
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

/// The configured budget governs the whole bootstrap operation, not just
/// the reply drive: an adapter that stalls the initial send must hit the
/// same `RpcTimeout` at the same budget instead of hanging past it.
#[tokio::test]
async fn bootstrap_bounds_the_initial_send_too() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut adapter = SendStallsForever { sent: sent.clone() };
    let mut rpc = mock_rpc();

    let budget = Duration::from_millis(50);
    let start = std::time::Instant::now();

    let outer = tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, budget),
    )
    .await
    .expect("bootstrap must observe its own bound even when the send stalls, not hang");
    let elapsed = start.elapsed();

    match outer {
        Err(FprofTokioClientError::RpcTimeout { call }) => {
            assert!(
                call.contains("whereis"),
                "timeout should name the bootstrap call, got {call:?}"
            );
        }
        other => panic!("expected RpcTimeout from a stalled send, got {other:?}"),
    }
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(4),
        "expected configured 50ms budget to govern the send phase (got {elapsed:?})"
    );
    // The submission reached the adapter before the bound fired.
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "the stalled-send correlation must be cancelled on the error path"
    );
}

/// Dropping the bootstrap future mid-drive must retire the pending
/// correlation through the RAII drop guard: an outer bound firing while
/// the bootstrap's own bound is still far out drops the future before it
/// can run any post-drive cancellation, and the borrowed `Rpc` is handed
/// back with nothing left to resurrect.
#[tokio::test]
async fn bootstrap_future_drop_retires_the_pending_entry() {
    // Adapter that records the whereis send but never produces a reply.
    let (mut adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut rpc = mock_rpc();

    let outer = tokio::time::timeout(
        Duration::from_millis(20),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, Duration::from_secs(30)),
    )
    .await;
    assert!(
        outer.is_err(),
        "the outer bound must fire while the bootstrap is parked mid-drive"
    );
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "a bootstrap future dropped mid-drive must not leak its pending entry"
    );
}

/// An adapter that returns a ready event on every poll until a short
/// wall-clock cutoff, then errors: the events are unrelated alias replies
/// whose aliases never match the bootstrap's pending correlation, so
/// they model a busy peer stream that keeps handing the drive loop work
/// without ever resolving the call. The cutoff bounds the adapter
/// itself: a drive loop that monopolizes the task (no yield between
/// polls) hits the cutoff fast and fails with `Adapter` in ~300ms,
/// instead of starving the runtime's timer driver indefinitely.
struct ReadyEventSpamAdapter {
    deadline: std::time::Instant,
}

impl ReadyEventSpamAdapter {
    fn new() -> Self {
        Self {
            deadline: std::time::Instant::now() + Duration::from_millis(300),
        }
    }
}

impl AsyncAdapter for ReadyEventSpamAdapter {
    type Error = StalledSendError;

    async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
        Ok(())
    }

    fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        Ok(())
    }

    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        if std::time::Instant::now() >= self.deadline {
            return Err(StalledSendError);
        }
        let node = erly_symbols::Atom::from_utf8(b"spam@host").expect("static atom");
        let alias = erly_symbols::Ref::new(node.clone(), 1, &[7, 7, 7]).expect("valid ref");
        let tag = Term::List {
            elements: vec![Term::Atom(
                erly_symbols::Atom::from_utf8(b"alias").expect("x"),
            )],
            tail: Box::new(Term::Nil),
        };
        let event = DistEvent::Message(Box::new(DistMessage::AliasSend {
            from: erly_symbols::Pid::new(node, 9, 0, 1),
            alias,
            message: Term::Tuple(vec![
                tag,
                Term::Atom(erly_symbols::Atom::from_utf8(b"junk").expect("x")),
            ]),
            trace_token: None,
        }));
        Ok(vec![event])
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

/// Under an adapter that continuously returns ready (but unrelated)
/// events, the bootstrap bound must still fire promptly: the drive loop
/// yields to the runtime when a poll leaves the correlation pending, so
/// a ready-event firehose cannot starve the timer driver past the
/// bound. The 10ms budget must win the race against the adapter's 300ms
/// cutoff: a yielding loop observes `RpcTimeout` naming the bootstrap
/// call, while a non-yielding loop (the pre-fix behavior) never advances
/// the timer and instead fails fast with the adapter's cutoff `Adapter`
/// error. The elapsed time confirms the inner bound governed.
#[tokio::test]
async fn bootstrap_times_out_promptly_under_ready_event_spam() {
    let mut adapter = ReadyEventSpamAdapter::new();
    let mut rpc = mock_rpc();

    let budget = Duration::from_millis(10);
    let start = std::time::Instant::now();
    let outer = tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, budget),
    )
    .await;
    let elapsed = start.elapsed();

    match outer {
        Ok(Err(FprofTokioClientError::RpcTimeout { call })) => {
            assert!(
                call.contains("whereis"),
                "the bootstrap's own bound must fire, naming its call: {call:?}"
            );
        }
        Ok(Err(FprofTokioClientError::Adapter(_))) => panic!(
            "the drive loop hit the adapter's 300ms cutoff: the yield between \
             polls is missing, so the 10ms bootstrap bound was starved"
        ),
        other => panic!(
            "expected the 10ms bootstrap bound to fire under ready-event spam, got {other:?}"
        ),
    }
    assert!(
        elapsed < Duration::from_secs(2),
        "the 10ms bound must fire promptly under a ready-event firehose (took {elapsed:?})"
    );
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "the timed-out correlation must be cancelled before the Rpc is handed back"
    );
}

/// A reply delivered in the same poll batch as the `Closed` event is
/// retained by `Rpc` across the disconnect; the bootstrap must honor it
/// instead of reporting `NodeDown` (reply-wins, matching the shared
/// async driver's contract and the eprof sibling).
#[tokio::test]
async fn bootstrap_honors_reply_delivered_before_close() {
    use dreamvm_test_support::otp_harness::mock::extract_alias;
    use erly_dist::NodeDownReason;
    use erly_symbols::{Atom, Pid};

    /// Delivers the scripted reply and a `Closed` event in one poll
    /// batch: a peer reply that races the disconnect on the wire.
    struct ReplyThenClose {
        sent: Arc<Mutex<Vec<DistMessage>>>,
        reply: Term,
        batch_emitted: bool,
    }

    #[derive(Debug)]
    struct PollError;
    impl std::fmt::Display for PollError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("poll error")
        }
    }
    impl std::error::Error for PollError {}

    impl AsyncAdapter for ReplyThenClose {
        type Error = PollError;

        async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
            self.sent.lock().unwrap().push(msg);
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            self.sent.lock().unwrap().push(msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            0
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            if self.batch_emitted {
                return Ok(vec![]);
            }
            self.batch_emitted = true;
            let sent = self.sent.lock().unwrap();
            let Some(msg) = sent.first() else {
                return Ok(vec![]);
            };
            let Some((alias, from)) = extract_alias(msg) else {
                return Ok(vec![]);
            };
            let tag = Term::List {
                elements: vec![Term::Atom(Atom::from_utf8(b"alias").expect("static atom"))],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            let message = Term::Tuple(vec![tag, self.reply.clone()]);
            drop(sent);
            Ok(vec![
                DistEvent::Message(Box::new(DistMessage::AliasSend {
                    from,
                    alias,
                    message,
                    trace_token: None,
                })),
                DistEvent::Closed {
                    reason: NodeDownReason::ConnectionClosed,
                },
            ])
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    let reply_pid = Term::Pid(Pid::new(
        Atom::from_utf8(b"nonode@nohost").expect("static atom"),
        9,
        0,
        1,
    ));
    let mut adapter = ReplyThenClose {
        sent: Arc::new(Mutex::new(Vec::new())),
        reply: reply_pid.clone(),
        batch_emitted: false,
    };
    let mut rpc = mock_rpc();

    bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, Duration::from_secs(5))
        .await
        .expect("a reply delivered before the close must be honored, not NodeDown");
}
