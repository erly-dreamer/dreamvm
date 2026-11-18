use super::*;

#[cfg(feature = "getopts-requested-kernel")]
#[test]
fn requested_option_snapshot_matches_full_reader_on_real_socket_families() {
    let mut all = KernelOptMask::default();
    for name in [
        "recbuf",
        "sndbuf",
        "nodelay",
        "keepalive",
        "reuseaddr",
        "linger",
        "tos",
        "priority",
        "reuseport",
        "broadcast",
        "dontroute",
        "ttl",
        "recvtos",
        "recvttl",
        "keepidle",
        "keepintvl",
        "keepcnt",
        "ipv6_v6only",
        "recvtclass",
        "tclass",
        "multicast_if",
        "multicast_ttl",
        "multicast_loop",
    ] {
        all.include_name(name);
    }
    for (domain, kind) in [
        (socket2::Domain::IPV4, socket2::Type::STREAM),
        (socket2::Domain::IPV4, socket2::Type::DGRAM),
        (socket2::Domain::IPV6, socket2::Type::DGRAM),
        (socket2::Domain::UNIX, socket2::Type::DGRAM),
    ] {
        let socket = socket2::Socket::new(domain, kind, None).unwrap();
        let full = read_kernel_opts(&socket);
        assert_eq!(read_requested_kernel_opts(&socket, all), full);
        let mut recbuf = KernelOptMask::default();
        recbuf.include_name("recbuf");
        let single = read_requested_kernel_opts(&socket, recbuf);
        assert_eq!(single.recbuf, full.recbuf);
        assert!(single.sndbuf.is_none());
        assert!(single.reuseaddr.is_none());
        assert_eq!(single.multicast_if, MulticastInterface::Unavailable);
    }
}

#[cfg(feature = "getopts-requested-kernel")]
#[test]
fn retained_requested_snapshot_does_not_resample_after_descriptor_changes() {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_reuse_address(false).unwrap();
    let mut mask = KernelOptMask::default();
    mask.include_name("reuseaddr");
    let saved = read_requested_kernel_opts(&socket, mask);
    socket.set_reuse_address(true).unwrap();
    assert_eq!(saved.reuseaddr, Some(false));
    assert_eq!(
        read_requested_kernel_opts(&socket, mask).reuseaddr,
        Some(true)
    );
    drop(socket);
    assert_eq!(saved.reuseaddr, Some(false));
}

#[test]
fn tcp_terminal_errno_normalization_matches_operation_and_shutdown_state() {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};

    assert_eq!(
        normalized_terminal(IoDirection::Read, ConnectionReset, false, false),
        Some(NormalizedTerminal::Reset)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Write, ConnectionReset, false, false),
        Some(NormalizedTerminal::Reset)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Write, BrokenPipe, false, false),
        Some(NormalizedTerminal::Reset)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Write, BrokenPipe, true, false),
        Some(NormalizedTerminal::ExplicitWriteShutdown)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Read, BrokenPipe, false, false),
        None
    );
    assert_eq!(
        normalized_terminal(IoDirection::Read, ConnectionAborted, false, true),
        Some(NormalizedTerminal::Reset)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Write, ConnectionAborted, false, true),
        Some(NormalizedTerminal::Reset)
    );
    assert_eq!(
        normalized_terminal(IoDirection::Read, ConnectionAborted, false, false),
        None
    );
}

/// Build a send future the way a trap admits it: attributed to a process.
fn attributed_send(
    inner: &SocketInner,
    data: Vec<u8>,
) -> impl Future<Output = std::io::Result<()>> + Send + 'static + use<> {
    let pid = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(1, 0)
        .expect("pid");
    dreamvm_resources::async_bif::set_current_pid(pid);
    let sending = socket_send(inner, data);
    dreamvm_resources::async_bif::clear_current_pid();
    sending
}

#[tokio::test]
async fn a_send_that_fits_the_kernel_buffer_finishes_on_its_first_poll() {
    let (inner, _peer) = loopback_pair_inner().await;
    let mut sending = Box::pin(attributed_send(&inner, vec![1; 1024]));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        matches!(sending.as_mut().poll(&mut context), Poll::Ready(Ok(()))),
        "an immediate send needs no spawned task"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_timeout_close_ends_a_write_blocked_on_a_silent_peer() {
    use tokio::io::AsyncReadExt;
    let (inner, mut peer) = loopback_pair_inner().await;
    let total = 256 * 1024 * 1024;
    let sending = attributed_send(&inner, vec![0xAA; total]);
    let timed_out = tokio::time::timeout(std::time::Duration::from_millis(200), sending).await;
    assert!(timed_out.is_err(), "the peer is not reading");
    socket_close_discarding(&inner);

    // `inner` stays alive, as a registry entry would: only the abort can
    // hand the peer its EOF, and it must do so without the whole payload.
    let mut received = 0usize;
    let mut chunk = vec![0u8; 1 << 20];
    let eof = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match peer.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => received += n,
            }
        }
    })
    .await;
    assert!(eof.is_ok(), "the peer never saw the close");
    assert!(received < total, "the discarded output was still delivered");
    drop(inner);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sender_that_dies_waiting_for_the_writer_lock_sends_nothing() {
    use tokio::io::AsyncReadExt;
    let (inner, mut peer) = loopback_pair_inner().await;
    let first = tokio::spawn(attributed_send(&inner, vec![0xAA; 16 * 1024 * 1024]));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let second = tokio::spawn(attributed_send(&inner, vec![0xBB; 16]));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // The second sender's process dies while queued behind the first.
    second.abort();
    let _ = second.await;

    let mut seen = Vec::new();
    let mut chunk = vec![0u8; 1 << 20];
    while let Ok(Ok(n)) =
        tokio::time::timeout(std::time::Duration::from_millis(500), peer.read(&mut chunk)).await
    {
        if n == 0 {
            break;
        }
        seen.extend_from_slice(&chunk[..n]);
    }
    first.await.expect("first sender").expect("first send");
    assert_eq!(seen.len(), 16 * 1024 * 1024, "only the first write is sent");
    assert!(!seen.contains(&0xBB));
}

async fn loopback_pair_inner() -> (SocketInner, tokio::net::TcpStream) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind terminal-state loopback");
    let address = listener.local_addr().expect("loopback address");
    let connect = tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
    let (server, _) = listener.accept().await.expect("accept terminal-state peer");
    let client = connect
        .await
        .expect("join connector")
        .expect("connect peer");
    (
        SocketState::new(
            AcceptedStream::Tcp(server),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state")
        .clone_inner(),
        client,
    )
}

async fn loopback_inner() -> SocketInner {
    loopback_pair_inner().await.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_reader_frames_after_complete_option_callback() {
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketMessage};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    for already_armed in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind option callback peer");
        let address = listener.local_addr().expect("peer address");
        let connect = tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
        let (server, _) = listener
            .accept()
            .await
            .expect("accept option callback peer");
        let mut peer = connect
            .await
            .expect("join connector")
            .expect("connect peer");
        let state = SocketState::new(
            AcceptedStream::Tcp(server),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state");
        let inner = state.clone_inner();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry = dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        );
        let mut sender = Some(tx);
        if already_armed {
            inner.arm_budget(ActiveMode::Once);
            spawn_socket_reader(
                inner.clone(),
                sender.take().expect("one reader"),
                registry.waker(),
                &tokio::runtime::Handle::current(),
            );
            peer.write_all(b"before")
                .await
                .expect("initial ready bytes");
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(5)).expect("initial list frame"),
                SocketMessage::FramedList(bytes) if bytes == b"before"
            ));
        }
        let initial_reads = inner.stats.snapshot()[1];
        peer.write_all(b"ready")
            .await
            .expect("ready callback bytes");
        let (armed_tx, armed_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let callback = std::thread::spawn(move || {
            let _callback = state.inner().option_callback.lock().expect("callback gate");
            // The encoded callback can arm before applying its later mode.
            state.inner().arm_budget(ActiveMode::Once);
            armed_tx.send(()).expect("publish active prefix");
            let _ = finish_rx.recv();
            state.update_soft_opts(|options| options.binary_mode = 1);
        });
        armed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("callback active prefix");
        if let Some(sender) = sender.take() {
            spawn_socket_reader(
                inner.clone(),
                sender,
                registry.waker(),
                &tokio::runtime::Handle::current(),
            );
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while inner.read_half.lock().await.is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("original reader owns the ready socket before callback completion");
        assert!(
            matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "framing cannot publish through an unfinished option callback"
        );
        finish_tx
            .send(())
            .expect("complete original option callback");
        callback.join().expect("join option callback");
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).expect("binary frame after callback"),
            SocketMessage::Data(bytes) if bytes == b"ready"
        ));
        assert_eq!(inner.stats.snapshot()[1], initial_reads + 1);
        assert_eq!(inner.active_budget.load(Ordering::SeqCst), 0);
        inner.closed.store(true, Ordering::Release);
        inner.shutdown.notify_waiters();
    }
}

#[tokio::test]
async fn passive_send_reset_installs_one_delayed_recv_result() {
    for (show, expected) in [
        (false, std::io::ErrorKind::UnexpectedEof),
        (true, std::io::ErrorKind::ConnectionReset),
    ] {
        let inner = loopback_inner().await;
        inner.soft_opts.lock().unwrap().show_econnreset = show;
        let (current, terminal) = inner.finish_io_error(
            IoDirection::Write,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "synthetic reset"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(current.kind(), expected);
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            expected
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }
}

#[tokio::test]
async fn peer_eof_exit_on_close_true_is_closed_once_then_enotconn() {
    let inner = loopback_inner().await;

    assert_eq!(
        inner
            .finish_peer_eof(PeerEofDelivery::PassiveCurrent)
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
    assert_eq!(
        inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn peer_eof_exit_on_close_false_keeps_closed_reads_and_open_writes() {
    let inner = loopback_inner().await;
    inner
        .exit_on_close
        .store(0, std::sync::atomic::Ordering::Relaxed);

    assert_eq!(
        inner
            .finish_peer_eof(PeerEofDelivery::PassiveCurrent)
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    for _ in 0..2 {
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert!(inner.preflight_io(IoDirection::Write).is_ok());
    }
    assert_eq!(
        inner
            .io_terminal
            .lock()
            .expect("terminal state")
            .delayed_write,
        Some(TerminalReason::Closed),
        "open graceful writes must not consume the dormant close"
    );
}

#[tokio::test]
async fn packet_too_large_exit_on_close_true_is_emsgsize_then_enotconn() {
    let inner = loopback_inner().await;

    let current = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
    #[cfg(unix)]
    assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
    #[cfg(not(unix))]
    assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
    assert_eq!(
        inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn packet_too_large_exit_on_close_false_parks_reads_and_keeps_writes_live() {
    use tokio::io::AsyncReadExt as _;

    let (inner, mut peer) = loopback_pair_inner().await;
    inner
        .exit_on_close
        .store(0, std::sync::atomic::Ordering::Relaxed);

    let current = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
    #[cfg(unix)]
    assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
    #[cfg(not(unix))]
    assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
    let _ = inner.read_half.lock().await.take();
    assert!(inner.preflight_io(IoDirection::Read).is_ok());
    assert!(inner.preflight_io(IoDirection::Write).is_ok());
    let mut later_read = Box::pin(passive_read_half(&inner));
    tokio::select! {
        biased;
        _ = &mut later_read => panic!("disabled packet read completed instead of awaiting its timeout"),
        () = tokio::task::yield_now() => {}
    }

    socket_send(&inner, b"x".to_vec())
        .await
        .expect("packet failure must leave the write direction live");
    let mut byte = [0_u8; 1];
    peer.read_exact(&mut byte)
        .await
        .expect("peer receives data after a read-only packet failure");
    assert_eq!(&byte, b"x");

    socket_close(&inner);
    let error = match later_read.await {
        Ok(_) => panic!("explicit close returned read ownership"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn active_packet_too_large_retains_one_error_then_closed_notice() {
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketMessage};

    let inner = loopback_inner().await;
    inner.arm_budget(ActiveMode::True);
    let (tx, rx) = std::sync::mpsc::channel();

    let current = inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
    #[cfg(unix)]
    assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
    #[cfg(not(unix))]
    assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
    assert!(publish_active_terminal(&inner, &tx));
    assert!(matches!(
        rx.try_recv().expect("active packet terminal"),
        SocketMessage::ErrorThenClosed(reason) if reason == "emsgsize"
    ));
    assert!(!publish_active_terminal(&inner, &tx));
    assert!(matches!(
        rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn explicit_close_signal_ignores_packet_terminal_wakeups() {
    let inner = loopback_inner().await;
    let mut signal = Box::pin(socket_closed_signal(&inner));
    tokio::select! {
        biased;
        () = &mut signal => panic!("an open socket completed its close signal"),
        () = tokio::task::yield_now() => {}
    }

    inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
    tokio::select! {
        biased;
        () = &mut signal => panic!("a terminal-only wake completed the close signal"),
        () = tokio::task::yield_now() => {}
    }

    socket_close(&inner);
    tokio::time::timeout(std::time::Duration::from_millis(500), signal)
        .await
        .expect("explicit close completes the close signal");
}

#[tokio::test]
async fn exhausted_active_once_and_multi_delay_peer_eof_for_passive_recv() {
    use dreamvm_resources::socket_delivery::ActiveMode;

    for mode in [ActiveMode::Once, ActiveMode::Multi(2)] {
        let inner = loopback_inner().await;
        inner.arm_budget(mode);
        inner
            .active_budget
            .store(0, std::sync::atomic::Ordering::SeqCst);

        inner.finish_peer_eof(PeerEofDelivery::ActiveReader);
        assert_eq!(inner.claim_active_terminal_notice(), None);
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }
}

#[tokio::test]
async fn passive_recv_waits_for_exhausted_reader_handoff_or_terminal() {
    use tokio::io::AsyncWriteExt;

    let (inner, mut peer) = loopback_pair_inner().await;
    let owned = inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate active reader ownership");
    let mut recv = Box::pin(socket_recv(&inner, 0));
    tokio::select! {
        biased;
        result = &mut recv => panic!("passive recv returned before handoff: {result:?}"),
        () = tokio::task::yield_now() => {}
    }

    *inner.read_half.lock().await = Some(owned);
    inner.read_handoff.notify_waiters();
    peer.write_all(b"after-handoff")
        .await
        .expect("write after reader handoff");
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_millis(500), recv)
            .await
            .expect("passive recv resumes after handoff")
            .expect("handoff must not become enotconn"),
        b"after-handoff"
    );

    let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
    terminal_inner.soft_opts.lock().unwrap().show_econnreset = true;
    let _owned = terminal_inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate terminal reader ownership");
    let mut terminal_recv = Box::pin(socket_recv(&terminal_inner, 0));
    tokio::select! {
        biased;
        result = &mut terminal_recv => {
            panic!("passive recv returned before reader terminal: {result:?}")
        }
        () = tokio::task::yield_now() => {}
    }

    let (_, transitioned) = terminal_inner.finish_io_error(
        IoDirection::Read,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reader reset"),
        IoErrorDelivery::ActiveReader,
    );
    assert!(transitioned);
    assert_eq!(
        terminal_recv.await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset,
        "the waiting recv must consume the durable terminal, not enotconn"
    );
}

#[tokio::test]
async fn framed_recv_waits_for_exhausted_reader_handoff_or_terminal() {
    use tokio::io::AsyncWriteExt;

    let (inner, mut peer) = loopback_pair_inner().await;
    let owned = inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate framed active-reader ownership");
    let mut recv = Box::pin(socket_recv_framed(&inner, FrameMode::Line));
    tokio::select! {
        biased;
        result = &mut recv => panic!("framed recv returned before handoff: {result:?}"),
        () = tokio::task::yield_now() => {}
    }

    *inner.read_half.lock().await = Some(owned);
    inner.read_handoff.notify_waiters();
    peer.write_all(b"line-after-handoff\n")
        .await
        .expect("write line after reader handoff");
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_millis(500), recv)
            .await
            .expect("framed recv resumes after handoff")
            .expect("framed handoff must not become enotconn"),
        b"line-after-handoff\n"
    );

    let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
    terminal_inner.soft_opts.lock().unwrap().show_econnreset = true;
    let _owned = terminal_inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate framed terminal reader ownership");
    let mut terminal_recv = Box::pin(socket_recv_framed(&terminal_inner, FrameMode::Line));
    tokio::select! {
        biased;
        result = &mut terminal_recv => {
            panic!("framed recv returned before reader terminal: {result:?}")
        }
        () = tokio::task::yield_now() => {}
    }

    let (_, transitioned) = terminal_inner.finish_io_error(
        IoDirection::Read,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "framed reader reset"),
        IoErrorDelivery::ActiveReader,
    );
    assert!(transitioned);
    assert_eq!(
        terminal_recv.await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset,
        "framed recv must consume the durable terminal, not enotconn"
    );
}

#[tokio::test]
async fn http_recv_waits_for_exhausted_reader_handoff_or_terminal() {
    use crate::http_parser::{HttpParsed, HttpUri};
    use tokio::io::AsyncWriteExt;

    let (inner, mut peer) = loopback_pair_inner().await;
    let owned = inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate HTTP active-reader ownership");
    let mut recv = Box::pin(socket_recv_http(&inner));
    tokio::select! {
        biased;
        result = &mut recv => panic!("HTTP recv returned before handoff: {result:?}"),
        () = tokio::task::yield_now() => {}
    }

    *inner.read_half.lock().await = Some(owned);
    inner.read_handoff.notify_waiters();
    peer.write_all(b"GET / HTTP/1.1\r\n")
        .await
        .expect("write HTTP line after reader handoff");
    let parsed = tokio::time::timeout(std::time::Duration::from_millis(500), recv)
        .await
        .expect("HTTP recv resumes after handoff")
        .expect("HTTP handoff must not become enotconn");
    assert!(matches!(
        parsed,
        HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::AbsPath(path),
            version,
        } if path == b"/" && version.major == 1 && version.minor == 1
    ));

    let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
    terminal_inner.soft_opts.lock().unwrap().show_econnreset = true;
    let _owned = terminal_inner
        .read_half
        .lock()
        .await
        .take()
        .expect("simulate HTTP terminal reader ownership");
    let mut terminal_recv = Box::pin(socket_recv_http(&terminal_inner));
    tokio::select! {
        biased;
        result = &mut terminal_recv => {
            panic!("HTTP recv returned before reader terminal: {result:?}")
        }
        () = tokio::task::yield_now() => {}
    }

    let (_, transitioned) = terminal_inner.finish_io_error(
        IoDirection::Read,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "HTTP reader reset"),
        IoErrorDelivery::ActiveReader,
    );
    assert!(transitioned);
    assert_eq!(
        terminal_recv.await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset,
        "HTTP recv must consume the durable terminal, not enotconn"
    );
}

#[tokio::test]
async fn exhausted_reader_reactivation_drains_buffer_without_new_network_data() {
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketDeliveryRegistry, SocketMessage};

    let (inner, _peer) = loopback_pair_inner().await;
    inner.soft_opts.lock().unwrap().packet = PacketMode::Named("line".to_string());
    inner.recv_buf.lock().await.extend_from_slice(b"one\ntwo\n");

    let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
    let (tx, rx) = std::sync::mpsc::channel();
    inner.arm_budget(ActiveMode::Once);
    spawn_socket_reader(
        inner.clone(),
        tx,
        registry.waker(),
        &tokio::runtime::Handle::current(),
    );

    let next_message = || async {
        loop {
            match rx.try_recv() {
                Ok(message) => break message,
                Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    panic!("active reader delivery disconnected")
                }
            }
        }
    };
    let first = tokio::time::timeout(std::time::Duration::from_millis(500), next_message())
        .await
        .expect("first active-once delivery");
    assert!(matches!(first, SocketMessage::FramedList(bytes) if bytes == b"one\n"));

    tokio::time::timeout(std::time::Duration::from_millis(500), async {
        loop {
            if inner.read_half.lock().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("exhausted reader returns the read half");

    inner.arm_budget(ActiveMode::Once);
    let second = tokio::time::timeout(std::time::Duration::from_millis(500), next_message())
        .await
        .expect("reactivation drains buffered remainder");
    assert!(matches!(second, SocketMessage::FramedList(bytes) if bytes == b"two\n"));

    socket_close(&inner);
}

#[tokio::test]
async fn exact_recv_keeps_partial_bytes_when_its_timeout_fires() {
    use tokio::io::AsyncWriteExt;

    let (inner, mut peer) = loopback_pair_inner().await;
    peer.write_all(&[1, 2, 3]).await.unwrap();
    let timed_out = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        socket_recv(&inner, 5),
    )
    .await;
    assert!(timed_out.is_err(), "only three of five bytes have arrived");

    peer.write_all(&[4, 5]).await.unwrap();
    let resumed = tokio::time::timeout(std::time::Duration::from_secs(5), socket_recv(&inner, 5))
        .await
        .expect("the first three bytes are still buffered");
    assert_eq!(resumed.unwrap(), [1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn any_length_recv_returns_bytes_an_exact_recv_left_buffered_first() {
    use tokio::io::AsyncWriteExt;

    let (inner, mut peer) = loopback_pair_inner().await;
    peer.write_all(&[1, 2, 3]).await.unwrap();
    let timed_out = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        socket_recv(&inner, 5),
    )
    .await;
    assert!(timed_out.is_err());

    peer.write_all(&[4, 5]).await.unwrap();
    let first = socket_recv(&inner, 0).await.unwrap();
    assert_eq!(first, [1, 2, 3], "buffered bytes precede newer kernel data");
    assert_eq!(socket_recv(&inner, 0).await.unwrap(), [4, 5]);
}

#[tokio::test]
async fn bytes_read_by_a_reader_are_kept_while_a_passive_recv_waits_for_the_half() {
    // An active reader owns the read half (taken out of its slot) when a
    // passive framed receive starts waiting for the handoff.
    let (inner, _peer) = loopback_pair_inner().await;
    let half = inner.read_half.lock().await.take();
    let waiting = {
        let inner = inner.clone();
        tokio::spawn(async move { socket_recv_framed(&inner, FrameMode::Line).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let (tx, _rx) = std::sync::mpsc::channel();
    drain_active_frames_locked(&inner, b"ab", &tx).await;
    assert_eq!(
        &*inner
            .recv_buf
            .try_lock()
            .expect("buffer is free for the reader"),
        b"ab",
        "bytes the reader already took from the kernel must not be dropped"
    );

    waiting.abort();
    drop(half);
}

#[tokio::test]
async fn drain_waits_for_a_contended_buffer_and_keeps_the_framing() {
    use dreamvm_resources::socket_delivery::ActiveMode;

    let inner = loopback_inner().await;
    inner.soft_opts.lock().unwrap().packet = PacketMode::Named("line".to_string());
    inner.arm_budget(ActiveMode::True);
    let (tx, rx) = std::sync::mpsc::channel();

    // The buffered-frame fast path holds the lock for a synchronous span.
    let held = inner.recv_buf.lock().await;
    let mut drain = Box::pin(drain_active_frames_locked(&inner, b"one\ntwo\n", &tx));
    let pending = tokio::time::timeout(std::time::Duration::from_millis(50), &mut drain).await;
    assert!(pending.is_err(), "the drain waits instead of giving up");
    assert!(
        rx.try_recv().is_err(),
        "nothing is shipped unframed meanwhile"
    );

    drop(held);
    let outcome = drain.await;
    assert!(outcome.alive && outcome.delivered);
    assert_eq!(rx.try_iter().count(), 2, "both lines arrive as two frames");
}

#[tokio::test]
async fn close_ends_a_send_parked_on_a_full_buffer() {
    let (inner, _peer_that_never_reads) = loopback_pair_inner().await;
    let send = tokio::spawn(socket_send(&inner, vec![0u8; 256 << 20]));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!send.is_finished(), "the peer is not reading");

    socket_close(&inner);
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("close wakes the parked send")
        .unwrap();
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

// Linux reports a full AF_UNIX datagram queue as EAGAIN; macOS says ENOBUFS.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[tokio::test]
async fn datagram_send_to_a_full_receiver_answers_eagain_instead_of_parking() {
    let dir = std::env::temp_dir().join(format!("dream-udp-eagain-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("receiver.sock");
    let _stalled_receiver = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
    let sender = DatagramSocket::Unix(tokio::net::UnixDatagram::unbound().unwrap());
    let destination = Endpoint::Unix(path.as_os_str().as_encoded_bytes().to_vec());

    let datagram = [0u8; 1000];
    let outcome = (0..100_000).find_map(|_| sender.send_to(&datagram, &destination).err());
    std::fs::remove_dir_all(&dir).unwrap();

    let error = outcome.expect("the receiver queue fills long before 100000 datagrams");
    assert_eq!(error.raw_os_error(), Some(libc::EAGAIN));
}

#[tokio::test]
async fn passive_read_shapes_share_the_peer_eof_transition() {
    let raw = loopback_inner().await;
    assert_eq!(
        socket_recv(&raw, 0).await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        socket_recv(&raw, 0).await.unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );

    let exact = loopback_inner().await;
    assert_eq!(
        socket_recv(&exact, 1).await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        socket_recv(&exact, 1).await.unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );

    let framed = loopback_inner().await;
    assert_eq!(
        socket_recv_framed(&framed, FrameMode::Line)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        socket_recv_framed(&framed, FrameMode::Line)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotConnected
    );

    let http = loopback_inner().await;
    assert_eq!(
        socket_recv_http(&http).await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        socket_recv_http(&http).await.unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_stored_before_reader_arms_is_delivered_once() {
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketDeliveryRegistry, SocketMessage};
    use std::time::Duration;

    let inner = loopback_inner().await;
    inner.soft_opts.lock().unwrap().show_econnreset = true;
    inner.arm_budget(ActiveMode::True);
    let (_, terminal) = inner.finish_io_error(
        IoDirection::Write,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset before reader"),
        IoErrorDelivery::PassiveCurrent,
    );
    assert!(terminal);

    let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
    let (tx, rx) = std::sync::mpsc::channel();
    spawn_socket_reader(
        inner,
        tx,
        registry.waker(),
        &tokio::runtime::Handle::current(),
    );

    let (first, duplicate) = tokio::task::spawn_blocking(move || {
        (
            rx.recv_timeout(Duration::from_millis(500)),
            rx.recv_timeout(Duration::from_millis(50)),
        )
    })
    .await
    .expect("join active notice receiver");
    assert!(matches!(
        first.expect("durable terminal notice"),
        SocketMessage::ErrorThenClosed(reason) if reason == "econnreset"
    ));
    assert!(duplicate.is_err(), "terminal notice must be published once");
}

#[tokio::test]
async fn hidden_and_shown_read_resets_preserve_opposite_write_law() {
    for (show, first_write) in [
        (false, std::io::ErrorKind::UnexpectedEof),
        (true, std::io::ErrorKind::NotConnected),
    ] {
        let inner = loopback_inner().await;
        inner.soft_opts.lock().unwrap().show_econnreset = show;
        let (_, terminal) = inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            first_write
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }
}

#[tokio::test]
async fn exhausted_active_once_and_multi_delay_one_reset_then_closed() {
    use dreamvm_resources::socket_delivery::ActiveMode;

    for mode in [ActiveMode::Once, ActiveMode::Multi(2)] {
        for (show, first_read) in [
            (false, std::io::ErrorKind::UnexpectedEof),
            (true, std::io::ErrorKind::ConnectionReset),
        ] {
            let inner = loopback_inner().await;
            inner
                .exit_on_close
                .store(0, std::sync::atomic::Ordering::Relaxed);
            inner.soft_opts.lock().unwrap().show_econnreset = show;
            inner.arm_budget(mode);
            inner
                .active_budget
                .store(0, std::sync::atomic::Ordering::SeqCst);

            let (_, terminal) = inner.finish_io_error(
                IoDirection::Read,
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "exhausted reset"),
                IoErrorDelivery::ActiveReader,
            );
            assert!(terminal);
            assert_eq!(inner.claim_active_terminal_notice(), None);
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                first_read
            );
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            assert!(inner.preflight_io(IoDirection::Write).is_ok());
        }
    }
}

#[tokio::test]
async fn active_reset_notice_is_claimed_exactly_once() {
    let inner = loopback_inner().await;
    inner.soft_opts.lock().unwrap().show_econnreset = true;
    inner.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::True);

    let left = inner.clone();
    let right = inner.clone();
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let left_barrier = Arc::clone(&barrier);
    let left_task = tokio::spawn(async move {
        left_barrier.wait().await;
        left.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
            IoErrorDelivery::ActiveReader,
        )
    });
    let right_barrier = Arc::clone(&barrier);
    let right_task = tokio::spawn(async move {
        right_barrier.wait().await;
        right.finish_io_error(
            IoDirection::Write,
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "write pipe"),
            IoErrorDelivery::PassiveCurrent,
        )
    });
    barrier.wait().await;
    let _ = left_task.await.expect("join read terminal transition");
    let _ = right_task.await.expect("join write terminal transition");

    assert_eq!(
        inner.claim_active_terminal_notice(),
        Some(TerminalReason::ConnectionReset)
    );
    assert_eq!(inner.claim_active_terminal_notice(), None);
}

#[tokio::test]
async fn exit_on_close_false_read_reset_is_delivered_once_then_closed() {
    for (show, current_kind) in [
        (false, std::io::ErrorKind::UnexpectedEof),
        (true, std::io::ErrorKind::ConnectionReset),
    ] {
        let inner = loopback_inner().await;
        inner
            .exit_on_close
            .store(0, std::sync::atomic::Ordering::Relaxed);
        inner.soft_opts.lock().unwrap().show_econnreset = show;
        let (current, terminal) = inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(current.kind(), current_kind);
        for _ in 0..2 {
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            assert!(inner.preflight_io(IoDirection::Write).is_ok());
        }
    }
}

#[tokio::test]
async fn hidden_exit_on_close_false_reset_defers_opposite_close_until_write_fails() {
    let inner = loopback_inner().await;
    inner
        .exit_on_close
        .store(0, std::sync::atomic::Ordering::Relaxed);

    let (read, terminal) = inner.finish_io_error(
        IoDirection::Read,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "hidden read reset"),
        IoErrorDelivery::PassiveCurrent,
    );
    assert!(terminal);
    assert_eq!(read.kind(), std::io::ErrorKind::UnexpectedEof);
    assert!(
        inner.preflight_io(IoDirection::Write).is_ok(),
        "the open write half must reach its syscall"
    );

    let (first_send, terminal) = inner.finish_io_error(
        IoDirection::Write,
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "peer no longer reads"),
        IoErrorDelivery::PassiveCurrent,
    );
    assert!(terminal);
    assert_eq!(first_send.kind(), std::io::ErrorKind::UnexpectedEof);
    assert_eq!(
        inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn immediate_successful_write_shutdown_keeps_epipe_reset_gated() {
    let inner = loopback_inner().await;
    inner.soft_opts.lock().unwrap().show_econnreset = true;
    socket_shutdown(&inner, std::net::Shutdown::Write).expect("shutdown write");
    assert!(
        !inner
            .io_terminal
            .lock()
            .expect("terminal state")
            .shutdown_wr_done,
        "an immediate successful shutdown is not OTP's queued async completion"
    );

    let (current, terminal) = inner.finish_io_error(
        IoDirection::Write,
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "local write shutdown"),
        IoErrorDelivery::PassiveCurrent,
    );
    assert!(terminal);
    assert_eq!(current.kind(), std::io::ErrorKind::ConnectionReset);
}

#[cfg(target_os = "linux")]
#[test]
fn named_priority_reaches_the_host_and_survives_tos_changes() {
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .expect("bind UDP priority probe");

    socket_set_priority(&socket, 3).expect("set unprivileged SO_PRIORITY");
    assert_eq!(read_priority_opt(&socket), Some(3));

    socket_set_tos(&socket, 8);
    assert_eq!(read_priority_opt(&socket), Some(3));

    assert!(socket_set_priority(&socket, -1).is_err());
    assert_eq!(read_priority_opt(&socket), Some(3));
}

/// End-to-end active-mode delivery wakeup seam: a real loopback `{active,
/// once}` reader task fires the registry waker after a buffered read, so a
/// parked scheduler is woken deterministically rather than waiting out its
/// idle re-poll.
///
/// This is the integration half of the ssh-kex lane fix (the socket-free seam
/// proof lives in `dreamvm-sched`): it drives `spawn_socket_reader` over a
/// real loopback socket, hands it a `SocketDeliveryWaker` whose registered
/// callback pokes a local `Notify`, writes the "peer" bytes, and asserts the
/// `Notify` fires promptly. Before the fix the reader fired no waker, so this
/// `notified()` future never resolved within the window.
///
/// Failing-first contract: the await is bounded at 500 ms (generous vs the
/// few-ms loopback round-trip); a missing reader-side wake leaves it
/// unresolved and the `timeout` errors. Not wall-clock-exact: any prompt wake
/// passes; only the absence of a wake (the bug) fails.
#[tokio::test]
async fn active_once_reader_fires_delivery_waker_on_buffered_read() {
    use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};

    // Real loopback TCP pair.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
    let (server, _) = listener.accept().await.expect("accept loopback");
    let mut client = connect.await.expect("join connect").expect("connect");

    // A registry with a scheduler-style waker callback that pokes a Notify --
    // the same shape `Scheduler::register_socket_delivery_waker` installs.
    let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
    let notify = Arc::new(tokio::sync::Notify::new());
    let notify_for_waker = Arc::clone(&notify);
    registry.register_waker(Arc::new(move || notify_for_waker.notify_one()));

    // Arm the reader over the server side, {active, once}, with the registry's
    // fan-out waker -- exactly the `inet:setopts({active, once})` wiring.
    let state = SocketState::new(
        AcceptedStream::Tcp(server),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .expect("socket state");
    let inner = state.clone_inner();
    // Seed the {active, once} framing budget the real arm path sets, so the
    // reader delivers (rather than holding raw) the first packet.
    inner.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::Once);
    let (tx, _rx) = std::sync::mpsc::channel();
    let handle = tokio::runtime::Handle::current();
    spawn_socket_reader(inner, tx, registry.waker(), &handle);

    // Arm the notified() future, then let the peer send. The reader's
    // buffered read must fire the waker -> notify resolves.
    let notify_clone = Arc::clone(&notify);
    let waiter = tokio::spawn(async move { notify_clone.notified().await });
    tokio::task::yield_now().await;
    client
        .write_all(b"hello-ssh-kex")
        .await
        .expect("peer write");

    tokio::time::timeout(Duration::from_millis(500), waiter)
        .await
        .expect("reader must fire the delivery waker within 500 ms of a buffered read")
        .expect("waiter task must not panic");
}

#[tokio::test]
async fn socket_statistics_history_and_pending_guard_preserve_driver_quantities() {
    let stats = Arc::new(SocketStats::new(Arc::new(
        dreamvm_resources::io_accounting::IoAccounting::new(),
    )));
    stats.record_recv(10);
    stats.record_recv(30);
    stats.record_recv(20);
    stats.record_send(10);
    stats.record_send(30);
    assert_eq!(stats.snapshot(), [60, 3, 30, 20, 3, 40, 2, 30, 20, 0]);
    stats.record_recv(0);
    stats.record_send(0);
    assert_eq!(stats.snapshot()[1], 4);
    assert_eq!(stats.snapshot()[6], 3);
    let mut first =
        PendingSocketSend::admit_accounting(Arc::clone(&stats), 100).expect("first buffer");
    let second =
        PendingSocketSend::admit_accounting(Arc::clone(&stats), 200).expect("queued buffer");
    assert_eq!(stats.snapshot()[9], 300);
    first.written(40);
    drop(first);
    assert_eq!(
        stats.pending_send.load(std::sync::atomic::Ordering::SeqCst),
        200
    );
    drop(second);
    assert_eq!(
        stats.pending_send.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let registry = Arc::new(
        dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ),
    );
    let owner = registry.identity_domain().mint_pid(1, 0).expect("owner");
    let port = registry.identity_domain().mint_port(1).expect("port");
    let notices = || {
        (0..2)
            .map(|_| {
                registry
                    .prepare_empty_out_notice(owner.clone(), port.clone())
                    .expect("notice capacity")
            })
            .collect()
    };
    let mut output =
        PendingSocketSend::admit_accounting(Arc::clone(&stats), 8).expect("ordinary output");
    let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
        .expect("association capacity");
    let (quantity, unused) = prepared.commit();
    assert_eq!(quantity, 8);
    assert!(unused.is_none());
    output.written(3);
    assert!(registry.drain().is_empty());
    output.written(5);
    let delivered = registry.drain();
    assert_eq!(delivered.len(), 2);
    assert!(delivered.iter().all(|delivery| matches!(
        delivery.message,
        dreamvm_resources::socket_delivery::SocketMessage::EmptyOutQueue
    )));
    drop(output);
    assert!(registry.drain().is_empty());
    let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
        .expect("zero associations");
    let (quantity, unused) = prepared.commit();
    assert_eq!(quantity, 0);
    drop(unused.expect("zero snapshot preserves unused original credits"));
    assert!(registry.drain().is_empty());
    let output =
        PendingSocketSend::admit_accounting(Arc::clone(&stats), 7).expect("cancelled output");
    let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
        .expect("cancellation associations");
    assert_eq!(prepared.commit().0, 7);
    drop(output);
    assert_eq!(registry.drain().len(), 2);
    assert_eq!(stats.pending_output_bytes(), 0);
    let failure = registry
        .prepare_driver_failure_notice(owner.clone(), port.clone(), 1)
        .expect("original failure capacity");
    failure.commit_driver_failure(Some(erly_symbols::Atom::known("econnreset")), true, true);
    assert!(
        registry
            .drain_where_with_driver_home(|_| true.into(), Some(0))
            .is_empty(),
        "ordinary recipient membership cannot steal another driver's Home"
    );
    let failure = registry.drain_where_with_driver_home(|_| false.into(), Some(1));
    assert_eq!(
        failure.len(),
        1,
        "original Home service survives recipient absence"
    );
    assert!(matches!(&failure[0].message,
        dreamvm_resources::socket_delivery::SocketMessage::DriverFailure {
            home: 1, error: Some(reason), emit_closed: true, close_port: true,
        } if reason.as_str() == "econnreset"));
    assert!(
        registry
            .drain_where_with_driver_home(|_| true.into(), Some(1))
            .is_empty()
    );

    // The real descriptor remains writable until the original scalar queue
    // reaches zero. Its original typed weak Resource, not an inner clone,
    // owns deferred-source qualification.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind shutdown peer");
    let address = listener.local_addr().expect("shutdown peer address");
    let connect = tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
    let (stream, _) = listener.accept().await.expect("accept shutdown source");
    let mut peer = connect
        .await
        .expect("join shutdown peer")
        .expect("connect shutdown peer");
    let resource = dreamvm_resources::Resource::new_unregistered(
        SocketState::new(
            AcceptedStream::Tcp(stream),
            Some(owner.clone()),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state"),
    );
    let inner = resource
        .with_value(SocketState::clone_inner)
        .expect("original socket value");
    let shutdown_stats = Arc::clone(&inner.stats);
    let mut output = PendingSocketSend::admit_accounting(Arc::clone(&shutdown_stats), 2)
        .expect("retained original output");
    let notice = registry
        .prepare_driver_failure_notice(owner.clone(), port.clone(), 1)
        .expect("shutdown failure credit");
    socket_shutdown_driver_or_defer(
        &inner,
        std::net::Shutdown::Write,
        PreparedDeferredShutdown::new(resource.downgrade(), std::net::Shutdown::Write, notice),
    )
    .expect("pending shutdown accepted");
    let subscription = registry
        .prepare_empty_out_notice(owner, port)
        .expect("zero subscription credit");
    assert_eq!(
        PreparedOutputSubscriptions::try_new(Arc::clone(&shutdown_stats), vec![subscription])
            .expect("original subscription batch")
            .commit()
            .0,
        2
    );
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let terminal = Arc::clone(&inner.io_terminal);
    registry.register_waker(Arc::new(move || {
        assert!(
            !terminal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown_wr_done,
            "output-empty publication precedes deferred shutdown syscall"
        );
        wake_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    output.written(1);
    assert!(registry.drain().is_empty());
    assert!(
        !inner
            .io_terminal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown_wr_done
    );
    let mut byte = [0];
    use tokio::io::AsyncReadExt;
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), peer.read(&mut byte))
            .await
            .is_err(),
        "partial drain must not half-close the real descriptor"
    );
    output.written(1);
    assert!(
        inner
            .io_terminal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown_wr_done
    );
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_millis(500), peer.read(&mut byte))
            .await
            .expect("deferred half-close reaches real peer")
            .expect("peer EOF"),
        0
    );
    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
    let delivered = registry.drain();
    assert_eq!(delivered.len(), 1);
    assert!(matches!(
        delivered[0].message,
        dreamvm_resources::socket_delivery::SocketMessage::EmptyOutQueue
    ));
    drop(output);
    assert_eq!(
        wakes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "completed output retires without replay"
    );
    assert!(
        registry
            .drain_where_with_driver_home(|_| true.into(), Some(1))
            .is_empty(),
        "successful deferred syscall cancels its original failure credit"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_completion_uses_captured_vm_accounting_off_thread() {
    use tokio::net::{TcpListener, TcpStream};

    let accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
    let unrelated = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local address");
    let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
    let (server, _) = listener.accept().await.expect("accept");
    let client = connect.await.expect("join connect").expect("connect");

    let domain = dreamvm_term::VmIdentityDomain::new();
    let journal = dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
        tokio::sync::Notify::new(),
    ));
    let client_source = dreamvm_resources::port_profile::PortActivitySource::new(
        domain.mint_port(1).expect("client port"),
        Arc::clone(&journal),
    );
    let server_source = dreamvm_resources::port_profile::PortActivitySource::new(
        domain.mint_port(2).expect("server port"),
        journal,
    );
    // The same genuine listener accepts a command before reporting its
    // nonconnected driver state. A never-polled future publishes nothing.
    let listener_source = dreamvm_resources::port_profile::PortActivitySource::new(
        domain.mint_port(3).expect("listener port"),
        dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
            tokio::sync::Notify::new(),
        )),
    );
    let listener = ListenerState::new(
        ListenerKind::Tcp(Arc::new(listener)),
        Endpoint::Inet(addr),
        None,
        SoftOpts::default(),
        Arc::clone(&accounting),
    )
    .with_classic_activity(listener_source.clone());
    let refused = listener_send_port_command(&listener, 31);
    drop(refused);
    assert_eq!(listener_source.io_snapshot().output, 0);
    let error = listener_send_port_command(&listener, 31)
        .await
        .expect_err("listener send is not connected");
    assert_eq!(error.raw_os_error(), Some(libc::ENOTCONN));
    assert_eq!(listener_source.io_snapshot().output, 31);

    let client = SocketState::new(AcceptedStream::Tcp(client), None, Arc::clone(&accounting))
        .expect("socket state")
        .with_classic_activity(client_source.clone())
        .clone_inner();
    let server = SocketState::new(AcceptedStream::Tcp(server), None, Arc::clone(&accounting))
        .expect("socket state")
        .with_classic_activity(server_source.clone())
        .clone_inner();
    let payload = vec![0x5a; 2048];
    let command_bytes = payload.len() + 28;
    let mut framed = (payload.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(&payload);
    let expected = framed.len() as u64;

    // A refused host trap drops this future without polling it. Neither
    // construction nor that cancellation may publish driver accounting.
    let refused = socket_send_port_command(&client, framed.clone(), command_bytes);
    assert_eq!(client.stats.snapshot(), [0; 10]);
    assert_eq!(accounting.totals(), (0, 0));
    drop(refused);
    assert_eq!(client.stats.snapshot(), [0; 10]);
    assert_eq!(accounting.totals(), (0, 0));

    assert_eq!(client_source.io_snapshot().output, 0);
    tokio::spawn(async move {
        socket_send_port_command(&client, framed.clone(), command_bytes)
            .await
            .expect("send succeeds");
        assert_eq!(
            socket_recv(&server, framed.len())
                .await
                .expect("recv succeeds"),
            framed
        );
        // Exercise the production active framing callback on the same
        // real descriptor. Term messages do not use driver_output;
        // byte-output messages count their body, not a packet prefix.
        let (tx, rx) = std::sync::mpsc::channel();
        server.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::True);
        assert!(
            drain_active_frames_locked(&server, b"term", &tx)
                .await
                .alive
        );
        assert!(matches!(
            rx.recv().expect("term event"),
            dreamvm_resources::socket_delivery::SocketMessage::FramedList(_)
        ));
        assert_eq!(server_source.io_snapshot().input, 0);
        server.soft_opts.lock().unwrap().deliver_term = 0;
        assert!(
            drain_active_frames_locked(&server, b"port", &tx)
                .await
                .alive
        );
        assert!(matches!(
            rx.recv().expect("port event"),
            dreamvm_resources::socket_delivery::SocketMessage::PortData { .. }
        ));
        assert_eq!(server_source.io_snapshot().input, 4);
    })
    .await
    .expect("worker task succeeds");

    assert_eq!(client_source.io_snapshot().output, command_bytes as u64);
    // OTP's tcp_deliver counts every complete packet with inet_input_count, term
    // delivery included, so the two 4-byte active frames add to the passive
    // receive. Only the port-profile source above separates driver_output.
    assert_eq!(accounting.totals(), (expected + 8, expected));
    assert_eq!(unrelated.totals(), (0, 0));
}

#[tokio::test]
async fn active_once_publication_preserves_the_consumers_rearm() {
    use dreamvm_resources::socket_delivery::ActiveMode;
    use std::sync::atomic::Ordering;

    for packet in ["raw", "line", "http"] {
        let inner = loopback_inner().await;
        inner.soft_opts.lock().unwrap().packet = PacketMode::Named(packet.to_string());
        inner.arm_budget(ActiveMode::Once);
        let (tx, rx) = std::sync::mpsc::channel();
        let original = inner.clone();
        ACTIVE_FRAME_PUBLISHED.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                rx.try_recv()
                    .expect("the consumer receives the published frame");
                assert_eq!(
                    original.active_budget.load(Ordering::SeqCst),
                    0,
                    "the spent credit precedes visible active-once mail"
                );
                original.arm_budget(ActiveMode::Once);
            }));
        });
        let bytes: &[u8] = match packet {
            "raw" => b"request",
            "line" => b"request\nnext\n",
            _ => b"GET / HTTP/1.1\r\nHost: localhost\r\n",
        };
        let outcome = drain_active_frames_locked(&inner, bytes, &tx).await;
        assert!(outcome.alive && outcome.delivered);
        assert_eq!(
            inner.active_budget.load(Ordering::SeqCst),
            1,
            "reader completion cannot overwrite the consumer's next credit"
        );
    }
}

#[tokio::test]
async fn active_numeric_publication_preserves_new_mode_and_buffered_frames() {
    use dreamvm_resources::socket_delivery::ActiveMode;
    use std::sync::atomic::Ordering;

    for mode in [
        ActiveMode::Passive,
        ActiveMode::Once,
        ActiveMode::Multi(4),
        ActiveMode::True,
    ] {
        let inner = loopback_inner().await;
        inner.soft_opts.lock().unwrap().packet = PacketMode::Named("line".to_string());
        inner.arm_budget(ActiveMode::Multi(2));
        let (tx, rx) = std::sync::mpsc::channel();
        let rx = std::rc::Rc::new(rx);
        let consumer = std::rc::Rc::clone(&rx);
        let original = inner.clone();
        ACTIVE_FRAME_PUBLISHED.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                consumer.try_recv().expect("first published frame");
                assert_eq!(original.active_budget.load(Ordering::SeqCst), 1);
                original.arm_budget(mode);
            }));
        });
        assert!(
            drain_active_frames_locked(&inner, b"first\nsecond\n", &tx)
                .await
                .alive
        );
        let expected = if mode == ActiveMode::Once {
            0
        } else {
            active_budget_for(mode)
        };
        assert_eq!(inner.active_budget.load(Ordering::SeqCst), expected);
        if mode == ActiveMode::Once {
            assert!(
                rx.try_recv().is_ok(),
                "the newly granted credit serves the next frame"
            );
            assert!(inner.recv_buf.lock().await.is_empty());
        } else {
            assert!(rx.try_recv().is_err());
            assert_eq!(&*inner.recv_buf.lock().await, b"second\n");
            if mode != ActiveMode::Passive {
                assert!(drain_active_frames_locked(&inner, &[], &tx).await.delivered);
                assert!(rx.try_recv().is_ok());
                assert_eq!(
                    inner.active_budget.load(Ordering::SeqCst),
                    if mode == ActiveMode::True { -1 } else { 3 }
                );
            }
        }
    }
}

#[tokio::test]
async fn failed_active_publication_closes_the_reader_without_replaying_bytes() {
    use dreamvm_resources::socket_delivery::ActiveMode;
    use std::sync::atomic::Ordering;

    for packet in ["raw", "line", "http"] {
        let inner = loopback_inner().await;
        inner.soft_opts.lock().unwrap().packet = PacketMode::Named(packet.to_string());
        inner.arm_budget(ActiveMode::Once);
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        let bytes: &[u8] = match packet {
            "raw" => b"request",
            "line" => b"request\n",
            _ => b"GET / HTTP/1.1\r\n",
        };
        assert!(!drain_active_frames_locked(&inner, bytes, &tx).await.alive);
        assert_eq!(inner.active_budget.load(Ordering::SeqCst), 0);
        assert!(inner.recv_buf.lock().await.is_empty());
    }
}

/// Fast path: a passive socket with a complete `{packet, 4}` frame
/// already buffered yields the frame synchronously; a partial frame, an
/// active socket, and `{packet, http}` all decline (`None` -> trap as usual).
#[tokio::test]
async fn try_buffered_frame_extracts_only_passive_complete_frames() {
    use std::sync::atomic::Ordering;
    use tokio::net::{TcpListener, TcpStream};

    // Real loopback pair; a fresh SocketState is passive (active_budget == 0).
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
    let (server, _) = listener.accept().await.expect("accept");
    let _client = connect.await.expect("join").expect("connect");
    let inner = SocketState::new(
        AcceptedStream::Tcp(server),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .expect("socket state")
    .clone_inner();

    // Pre-buffer one complete {packet,4} frame ("abc") + a partial next prefix.
    {
        let mut buf = inner.recv_buf.lock().await;
        buf.extend_from_slice(&[0, 0, 0, 3, b'a', b'b', b'c', 0, 0]);
    }

    // Passive + complete frame -> Some(payload); the partial remainder stays.
    assert_eq!(
        try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
        Some(b"abc".to_vec()),
        "a passive socket with a buffered frame returns it synchronously"
    );
    // Only the 2-byte partial prefix remains -> next call declines.
    assert_eq!(
        try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
        None,
        "a partial frame is not extractable -> trap for more bytes"
    );

    // Refill a complete frame (clear the 2-byte partial remainder first so it
    // does not concatenate into a different length prefix), then flip to
    // ACTIVE: the reader owns delivery, so the fast path must decline even
    // though a frame is buffered.
    {
        let mut buf = inner.recv_buf.lock().await;
        buf.clear();
        buf.extend_from_slice(&[0, 0, 0, 2, b'h', b'i']);
    }
    inner.active_budget.store(1, Ordering::SeqCst);
    assert_eq!(
        try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
        None,
        "an active socket must not race its reader task"
    );
    // Back to passive: the buffered frame is served again.
    inner.active_budget.store(0, Ordering::SeqCst);
    assert_eq!(
        try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
        Some(b"hi".to_vec())
    );

    // Http is excluded (its payload is a parsed tuple, not raw frame bytes).
    {
        let mut buf = inner.recv_buf.lock().await;
        buf.extend_from_slice(b"GET / HTTP/1.1\r\n");
    }
    assert_eq!(
        try_buffered_frame(&inner, &FrameMode::Http { binary: false }),
        None,
        "http frames are built on the trap path, not the fast path"
    );
}

/// `{packet, line}`: one full line per extraction, delimiter included; a
/// buffer holding two lines yields both, then a trailing partial line stays
/// buffered (returns `None` until more bytes arrive).
#[test]
fn try_extract_frame_line_splits_and_retains_partial() {
    let mut buf = b"hello\nworld\ntail".to_vec();
    let f1 = try_extract_frame(&mut buf, &FrameMode::Line, b'\n').expect("first line");
    assert_eq!(f1, b"hello\n");
    let f2 = try_extract_frame(&mut buf, &FrameMode::Line, b'\n').expect("second line");
    assert_eq!(f2, b"world\n");
    // The trailing "tail" has no newline -- not yet a frame.
    assert!(try_extract_frame(&mut buf, &FrameMode::Line, b'\n').is_none());
    assert_eq!(buf, b"tail");
}

/// `{packet, 2}`: strips the 2-byte big-endian length, returns exactly the
/// payload, and retains any bytes past the frame.
#[test]
fn try_extract_frame_len_prefix_strips_and_retains() {
    // len=2 "AB" then a second frame's incomplete prefix byte.
    let mut buf = vec![0u8, 2, b'A', b'B', 0];
    let f = try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').expect("payload");
    assert_eq!(f, b"AB");
    // Only one prefix byte of the next frame remains -- not extractable yet.
    assert!(try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').is_none());
    assert_eq!(buf, vec![0u8]);
}

/// A length prefix whose payload has not fully arrived yields `None` and
/// leaves the buffer untouched.
#[test]
fn try_extract_frame_len_prefix_incomplete_payload_is_none() {
    // Claims 5 bytes, only 3 present.
    let mut buf = vec![0u8, 5, b'a', b'b', b'c'];
    assert!(try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').is_none());
    assert_eq!(buf, vec![0u8, 5, b'a', b'b', b'c']);
}

/// A 1-byte-prefixed empty payload (`<<0>>`) is a valid zero-length frame.
#[test]
fn try_extract_frame_len_prefix_zero_length_frame() {
    let mut buf = vec![0u8, b'x'];
    let f = try_extract_frame(&mut buf, &FrameMode::LenPrefix(1), b'\n').expect("empty frame");
    assert_eq!(f, b"");
    assert_eq!(buf, b"x");
}

/// Mode mapping: raw and unframed named modes return `None`; framed modes
/// map to their `FrameMode`.
#[test]
fn from_packet_mode_maps_only_framed_modes() {
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::DriverWord(-1)),
        Some(FrameMode::Invalid)
    ));
    assert_eq!(
        try_extract_frame_limited(&mut Vec::new(), &FrameMode::Invalid, b'\n', 0),
        Ok(None)
    );
    assert!(matches!(
        try_extract_frame_limited(&mut vec![0], &FrameMode::Invalid, b'\n', 0),
        Err(FrameError::PacketTooLarge)
    ));
    assert!(FrameMode::from_packet_mode(&PacketMode::Size(0)).is_none());
    assert!(FrameMode::from_packet_mode(&PacketMode::Named("raw".into())).is_none());
    // Unsupported prefix widths (e.g. 3) are not framed.
    assert!(FrameMode::from_packet_mode(&PacketMode::Size(3)).is_none());
    // The length-prefixed binary framings now map to their FrameMode.
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("sunrm".into())),
        Some(FrameMode::Sunrm)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("tpkt".into())),
        Some(FrameMode::Tpkt)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("asn1".into())),
        Some(FrameMode::Asn1)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("cdr".into())),
        Some(FrameMode::Cdr)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("fcgi".into())),
        Some(FrameMode::Fcgi)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("line".into())),
        Some(FrameMode::Line)
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Size(2)),
        Some(FrameMode::LenPrefix(2))
    ));
    // http / http_bin map to the HTTP framer with the right binary flag.
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("http".into())),
        Some(FrameMode::Http { binary: false })
    ));
    assert!(matches!(
        FrameMode::from_packet_mode(&PacketMode::Named("http_bin".into())),
        Some(FrameMode::Http { binary: true })
    ));
}

// -----------------------------------------------------------------------
// Length-prefixed framing decoders (item 2). The expected frame bytes are
// captured from OTP 29.0.5 `gen_tcp:recv` (the differential oracle); see
// the probe escript in the PR notes. Each decoder must return the WHOLE
// frame the equivalent passive `recv` returns, byte-for-byte.
// -----------------------------------------------------------------------

/// `{packet, sunrm}`: 4-byte BE header (top bit = last-fragment marker,
/// low 31 bits = length). The delivered frame INCLUDES the 4-byte header
/// ("return as is"); the marker bit is not coalesced (each record is one
/// frame). OTP capture: `<<"800000024142">>` for header 0x80000002 + "AB".
#[test]
fn sunrm_includes_header_and_does_not_coalesce() {
    // Record 1: marker SET, len 2, "AB". Record 2: marker CLEAR, len 3, "CDE".
    let mut buf = vec![0x80, 0, 0, 2, b'A', b'B', 0x00, 0, 0, 3, b'C', b'D', b'E'];
    let f1 = try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').expect("first record");
    assert_eq!(f1, vec![0x80, 0, 0, 2, b'A', b'B']);
    let f2 = try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').expect("second record");
    // Marker-clear record is STILL delivered as its own frame (OTP does not
    // coalesce fragments at the framing layer).
    assert_eq!(f2, vec![0x00, 0, 0, 3, b'C', b'D', b'E']);
    assert!(buf.is_empty());
}

/// `{packet, sunrm}`: an incomplete record (header present, body short)
/// yields `None` and leaves the buffer untouched.
#[test]
fn sunrm_incomplete_is_none() {
    let mut buf = vec![0x80, 0, 0, 4, b'a', b'b'];
    assert!(try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').is_none());
    assert_eq!(buf, vec![0x80, 0, 0, 4, b'a', b'b']);
}

/// `{packet, tpkt}`: header `03 00 LenHi LenLo`, Len includes the header.
/// The whole packet (header + body) is returned. OTP capture:
/// `<<"03000008504B5431">>` = `03 00 00 08` + "PKT1".
#[test]
fn tpkt_returns_whole_packet_including_header() {
    // Packet 1: total len 8 = header(4) + "PKT1". Packet 2: total 6 + "XY".
    let mut buf = vec![3, 0, 0, 8, b'P', b'K', b'T', b'1', 3, 0, 0, 6, b'X', b'Y'];
    let f1 = try_extract_frame(&mut buf, &FrameMode::Tpkt, b'\n').expect("packet 1");
    assert_eq!(f1, vec![3, 0, 0, 8, b'P', b'K', b'T', b'1']);
    let f2 = try_extract_frame(&mut buf, &FrameMode::Tpkt, b'\n').expect("packet 2");
    assert_eq!(f2, vec![3, 0, 0, 6, b'X', b'Y']);
    assert!(buf.is_empty());
}

/// `{packet, asn1}`: short-form length TLV. OTP capture: `<<"3003010203">>`
/// = tag 0x30, length 0x03, content 01 02 03 -- whole TLV returned.
#[test]
fn asn1_short_form_returns_whole_tlv() {
    let mut buf = vec![0x30, 0x03, 1, 2, 3, /* trailing */ 0x99];
    let f = try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').expect("tlv");
    assert_eq!(f, vec![0x30, 0x03, 1, 2, 3]);
    assert_eq!(buf, vec![0x99]);
}

/// `{packet, asn1}`: long-form length (0x81 NN). OTP capture begins
/// `3081 80 07..` = tag 0x30, length-of-length 1 byte (0x81), length 0x80
/// (128), 128 content bytes -- total 131 bytes.
#[test]
fn asn1_long_form_length() {
    let mut buf = vec![0x30, 0x81, 128];
    buf.extend(std::iter::repeat_n(7u8, 128));
    let total = buf.len();
    let f = try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').expect("long-form tlv");
    assert_eq!(f.len(), total);
    assert_eq!(&f[0..3], &[0x30, 0x81, 128]);
    assert!(buf.is_empty());
}

/// `{packet, asn1}`: incomplete content is `None`, buffer untouched.
#[test]
fn asn1_incomplete_is_none() {
    let mut buf = vec![0x30, 0x05, 1, 2]; // claims 5, only 2 present
    assert!(try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').is_none());
    assert_eq!(buf, vec![0x30, 0x05, 1, 2]);
}

/// `{packet, cdr}`: 12-byte GIOP header + body. OTP capture:
/// `<<"47494F50010000000000000847494F50424F4459">>` =
/// "GIOP" + 01 00 00 00 + message_size 0x00000008 (big-endian, flags 0) +
/// "GIOPBODY" (8 bytes). Whole message returned.
#[test]
fn cdr_returns_header_plus_body_big_endian() {
    let mut buf = b"GIOP".to_vec();
    buf.extend_from_slice(&[1, 0, 0, 0]); // major, minor, flags(BE), msgtype
    buf.extend_from_slice(&[0, 0, 0, 8]); // message_size = 8, big-endian
    buf.extend_from_slice(b"GIOPBODY"); // 8-byte body
    let total = buf.len();
    let f = try_extract_frame(&mut buf, &FrameMode::Cdr, b'\n').expect("giop message");
    assert_eq!(f.len(), total);
    assert_eq!(&f[0..4], b"GIOP");
    assert_eq!(&f[12..], b"GIOPBODY");
    assert!(buf.is_empty());
}

/// `{packet, cdr}`: little-endian message_size (flags bit 0 set).
#[test]
fn cdr_little_endian_message_size() {
    let mut buf = b"GIOP".to_vec();
    buf.extend_from_slice(&[1, 2, 0x01, 0]); // flags=0x01 -> little-endian
    buf.extend_from_slice(&[8, 0, 0, 0]); // message_size = 8, little-endian
    buf.extend_from_slice(b"LEBODY12");
    let f = try_extract_frame(&mut buf, &FrameMode::Cdr, b'\n').expect("le giop");
    assert_eq!(f.len(), 12 + 8);
}

/// `{packet, fcgi}`: 8-byte header + content, padding STRIPPED. OTP capture:
/// `<<"0101000100070300434F4E54454E54">>` = header(8) + "CONTENT"(7); the
/// header declares contentLength 7, paddingLength 3, but the 3 padding bytes
/// are NOT in the delivered frame.
#[test]
fn fcgi_strips_padding_keeps_header_and_content() {
    let mut buf = vec![1, 1, 0, 1, 0, 7, 3, 0]; // ver,type,reqId,clen=7,pad=3,reserved
    buf.extend_from_slice(b"CONTENT"); // 7 content bytes
    buf.extend_from_slice(&[0, 0, 0]); // 3 padding bytes (stripped on delivery)
    let f = try_extract_frame(&mut buf, &FrameMode::Fcgi, b'\n').expect("fcgi record");
    // 8-byte header + 7 content bytes, padding gone.
    assert_eq!(
        f,
        vec![
            1, 1, 0, 1, 0, 7, 3, 0, b'C', b'O', b'N', b'T', b'E', b'N', b'T'
        ]
    );
    // The whole record (incl padding) was consumed off the buffer.
    assert!(buf.is_empty());
}

/// `{packet, fcgi}`: incomplete record (content+padding not fully arrived)
/// yields `None` and leaves the buffer untouched.
#[test]
fn fcgi_incomplete_is_none() {
    let mut buf = vec![1, 1, 0, 1, 0, 7, 3, 0, b'C', b'O']; // only 2 of 7+3
    assert!(try_extract_frame(&mut buf, &FrameMode::Fcgi, b'\n').is_none());
    assert_eq!(buf.len(), 10);
}

/// OTP's packet parser takes its `error` branch for a complete header that
/// can never become valid; the receive fails with `emsgsize` instead of
/// waiting for bytes that cannot form a frame.
#[test]
fn complete_but_invalid_headers_are_rejected_not_awaited() {
    let cases = [
        (FrameMode::Tpkt, vec![4, 0, 0, 8, b'P', b'K', b'T', b'1']),
        (FrameMode::Cdr, b"GIOX\x01\0\0\0\0\0\0\0".to_vec()),
        (FrameMode::Fcgi, vec![2, 1, 0, 1, 0, 0, 0, 0]),
        (FrameMode::Asn1, vec![0x30, 0x85, 1, 2, 3, 4, 5]),
    ];
    for (mode, header) in cases {
        let mut buf = header.clone();
        assert_eq!(
            try_extract_frame_limited(&mut buf, &mode, b'\n', 0),
            Err(FrameError::PacketTooLarge),
            "{mode:?}"
        );
    }
    // OTP's `tlen < hlen` wrap-around protection: a declared length that
    // overflows the signed header-plus-body total is an error, not "more".
    for (mode, header) in [
        (FrameMode::Tpkt, vec![3, 0, 0, 2]),
        (FrameMode::LenPrefix(4), vec![0x7f, 0xff, 0xff, 0xfc]),
        (FrameMode::Sunrm, vec![0x7f, 0xff, 0xff, 0xfc]),
        (FrameMode::Sunrm, vec![0xff, 0xff, 0xff, 0xfc]),
        (FrameMode::Cdr, b"GIOP\x01\0\0\0\x7f\xff\xff\xf4".to_vec()),
        (FrameMode::Asn1, vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff]),
    ] {
        let mut buf = header;
        assert_eq!(
            try_extract_frame_limited(&mut buf, &mode, b'\n', 0),
            Err(FrameError::PacketTooLarge),
            "{mode:?}"
        );
    }
    let mut largest_valid = vec![0x7f, 0xff, 0xff, 0xfb];
    assert_eq!(
        try_extract_frame_limited(&mut largest_valid, &FrameMode::LenPrefix(4), b'\n', 0),
        Ok(None)
    );
    // An ASN.1 length-of-length over 4 is still "more" until its bytes arrive.
    let mut short = vec![0x30, 0x85, 1, 2];
    assert_eq!(
        try_extract_frame_limited(&mut short, &FrameMode::Asn1, b'\n', 0),
        Ok(None)
    );
    // Truncated headers wait for the rest.
    let mut partial = vec![4, 0, 0];
    assert_eq!(
        try_extract_frame_limited(&mut partial, &FrameMode::Tpkt, b'\n', 0),
        Ok(None)
    );
}

#[test]
fn packet_size_rejects_declared_bodies_before_payload_arrives() {
    let cases = [
        (FrameMode::LenPrefix(2), vec![0, 4]),
        (FrameMode::Sunrm, vec![0, 0, 0, 4]),
        (FrameMode::Tpkt, vec![3, 0, 0, 8]),
        (FrameMode::Asn1, vec![0x30, 4]),
        (
            FrameMode::Cdr,
            vec![b'G', b'I', b'O', b'P', 1, 0, 0, 0, 0, 0, 0, 4],
        ),
        (FrameMode::Fcgi, vec![1, 1, 0, 1, 0, 3, 1, 0]),
    ];

    for (mode, bytes) in cases {
        let mut buf = bytes.clone();
        assert_eq!(
            try_extract_frame_limited(&mut buf, &mode, b'\n', 3),
            Err(FrameError::PacketTooLarge),
            "framing mode must reject a four-byte body from its header"
        );
        assert_eq!(buf, bytes, "size inspection must not consume input");
    }
}

#[test]
fn packet_size_line_and_http_boundaries_match_otp() {
    let mut exact_without_delimiter = b"abc".to_vec();
    assert_eq!(
        try_extract_frame_limited(&mut exact_without_delimiter, &FrameMode::Line, b'\n', 3,),
        Ok(None),
        "line mode waits when exactly packet_size bytes lack a delimiter"
    );

    let mut line_too_long = b"abc\n".to_vec();
    assert_eq!(
        try_extract_frame_limited(&mut line_too_long, &FrameMode::Line, b'\n', 3),
        Err(FrameError::PacketTooLarge)
    );

    let mut http_at_limit = b"abc".to_vec();
    assert_eq!(
        try_extract_frame_limited(
            &mut http_at_limit,
            &FrameMode::Http { binary: true },
            b'\n',
            3,
        ),
        Err(FrameError::PacketTooLarge),
        "HTTP uses OTP's stricter n >= packet_size incomplete-line check"
    );
}

#[test]
fn zero_packet_size_remains_unlimited() {
    let mut buf = vec![0, 4, b'a', b'b', b'c', b'd'];
    assert_eq!(
        try_extract_frame_limited(&mut buf, &FrameMode::LenPrefix(2), b'\n', 0),
        Ok(Some(b"abcd".to_vec()))
    );
}

#[tokio::test]
async fn fresh_send_checks_current_role_before_output_admission() {
    for role in [
        TcpRole::Open,
        TcpRole::Listening,
        TcpRole::Accepting,
        TcpRole::MultiAccepting,
        TcpRole::Connecting,
    ] {
        let (inner, _peer) = loopback_pair_inner().await;
        *inner.role.lock().unwrap() = role;
        for data in [Vec::new(), b"not connected output".to_vec()] {
            let result = attributed_send(&inner, data).await;
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ENOTCONN));
            assert_eq!(
                inner
                    .stats
                    .send_cnt
                    .load(std::sync::atomic::Ordering::Relaxed),
                0
            );
            assert_eq!(inner.stats.pending_output_bytes(), 0);
        }
    }
}

#[tokio::test]
async fn queued_output_role_parks_the_original_ready_writer_until_connected() {
    use tokio::io::{AsyncReadExt, AsyncWrite};
    let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let inner = SocketState::new(
        AcceptedStream::Unix(sender),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .unwrap()
    .clone_inner();
    inner
        .socket_fd
        .descriptor()
        .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
        .unwrap();
    let mut writer = inner.write_half.lock().await;
    let half = writer.as_mut().unwrap();
    let bytes = [7; 4096];
    let mut filled = 0;
    loop {
        match half.try_write(&bytes) {
            Ok(n) => {
                assert!(n > 0);
                filled += n;
                assert!(filled <= 1 << 20);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            result => panic!("bounded physical fill: {result:?}"),
        }
    }
    *inner.role.lock().unwrap() = TcpRole::Open;
    let mut drained = vec![0; filled];
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        peer.read_exact(&mut drained),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(drained.iter().all(|byte| *byte == 7));
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"x")),
        )
        .await
        .is_err(),
        "old writable readiness must not send through the current Open role"
    );
    *inner.role.lock().unwrap() = TcpRole::Connected;
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"x")),
        )
        .await
        .unwrap()
        .unwrap(),
        1
    );
    let mut result = [0];
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        peer.read_exact(&mut result),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, *b"x");
}

#[tokio::test]
async fn original_output_backlog_keeps_selection_across_writer_handoff() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    let (old, mut old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (next, mut next_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (current, mut current_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let socket = SocketDescriptor::new(old.as_raw_fd(), (5, 1)).unwrap();
    let inner = SocketState::new(
        AcceptedStream::External(socket),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .unwrap()
    .clone_inner();
    inner
        .socket_fd
        .descriptor()
        .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
        .unwrap();
    let mut writer = inner.write_half.lock().await;
    let half = writer.as_mut().unwrap();
    let bytes = [6; 4096];
    let mut filled = 0;
    loop {
        match half.try_write(&bytes) {
            Ok(n) => {
                assert!(n > 0);
                filled += n;
                assert!(filled <= 1 << 20);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            result => panic!("bounded original fill: {result:?}"),
        }
    }
    let mut first = PendingSocketSend::admit(&inner, 1).unwrap();
    let mut second = PendingSocketSend::admit(&inner, 1).unwrap();
    inner.socket_fd.replace(next.as_raw_fd(), (5, 1)).unwrap();
    old_peer
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut drained = vec![0; filled];
    old_peer.read_exact(&mut drained).unwrap();
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            std::future::poll_fn(|cx| half.poll_queued_write(cx, b"a")),
        )
        .await
        .unwrap()
        .unwrap(),
        1
    );
    first.written(1);
    assert_eq!(inner.stats.pending_output_bytes(), 1);
    // The external donor can consume its readiness independently. A cached
    // notification is not evidence that this original event is still ready.
    let mut refilled = 0;
    let mut donor = &old;
    loop {
        match donor.write(&bytes) {
            Ok(n) => {
                assert!(n > 0);
                refilled += n;
                assert!(refilled <= 1 << 20);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            result => panic!("bounded donor refill: {result:?}"),
        }
    }
    inner
        .socket_fd
        .replace(current.as_raw_fd(), (5, 1))
        .unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            std::future::poll_fn(|cx| half.poll_queued_write(cx, b"b")),
        )
        .await
        .is_err(),
        "the remaining original backlog must not select a fresh current event"
    );
    let mut drained = vec![0; refilled];
    old_peer.read_exact(&mut drained).unwrap();
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            std::future::poll_fn(|cx| half.poll_queued_write(cx, b"b")),
        )
        .await
        .unwrap()
        .unwrap(),
        1
    );
    second.written(1);
    assert_eq!(inner.stats.pending_output_bytes(), 0);
    drop(writer);
    attributed_send(&inner, b"c".to_vec()).await.unwrap();
    next_peer
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    current_peer
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut first_bytes = [0];
    next_peer.read_exact(&mut first_bytes).unwrap();
    assert_eq!(&first_bytes, b"a");
    let mut later_bytes = [0; 2];
    current_peer.read_exact(&mut later_bytes).unwrap();
    assert_eq!(&later_bytes, b"bc");
    assert_eq!(
        inner
            .stats
            .send_cnt
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );
}

#[tokio::test]
async fn native_output_wait_survives_ordinary_cancel_and_settles_before_handoff() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use tokio::io::AsyncWrite;
    for transfer in [false, true] {
        let (old, mut old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (current, mut current_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (replacement, mut replacement_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = SocketDescriptor::new(old.as_raw_fd(), (5, 1)).unwrap();
        let inner = SocketState::new(
            AcceptedStream::External(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .clone_inner();
        inner
            .socket_fd
            .descriptor()
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let bytes = [4; 4096];
        let mut filled = 0;
        let mut donor = &old;
        loop {
            match donor.write(&bytes) {
                Ok(n) => {
                    assert!(n > 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                result => panic!("bounded native fill: {result:?}"),
            }
        }
        let mut writer = inner.write_half.lock().await;
        let half = writer.as_mut().unwrap();
        let native = NativeWriteSelection::new(&inner);
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(
                Pin::new(&mut *half).poll_write(cx, b"native").is_pending(),
            ))
            .await
        );
        let waiting = PendingSocketSend::admit(&inner, 1).unwrap();
        drop(waiting);
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        inner
            .socket_fd
            .replace(current.as_raw_fd(), (5, 1))
            .unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"native")),
            )
            .await
            .is_err(),
            "cancelled ordinary waiter cannot withdraw the native event"
        );
        old_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut drained = vec![0; filled];
        old_peer.read_exact(&mut drained).unwrap();
        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"n")),
            )
            .await
            .unwrap()
            .unwrap(),
            1
        );
        filled = 0;
        loop {
            match donor.write(&bytes) {
                Ok(n) => {
                    assert!(n > 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                result => panic!("bounded native refill: {result:?}"),
            }
        }
        inner
            .socket_fd
            .replace(replacement.as_raw_fd(), (5, 1))
            .unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"p")),
            )
            .await
            .is_err(),
            "successful native progress retains the original event until retirement"
        );
        let mut queued = transfer.then(|| PendingSocketSend::admit(&inner, 1).unwrap());
        drop(native);
        if let Some(queued) = queued.as_mut() {
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    std::future::poll_fn(|cx| half.poll_queued_write(cx, b"b")),
                )
                .await
                .is_err(),
                "native retirement transfers the same selected event"
            );
            old_peer
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut drained = vec![0; filled];
            old_peer.read_exact(&mut drained).unwrap();
            assert_eq!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    std::future::poll_fn(|cx| half.poll_queued_write(cx, b"b")),
                )
                .await
                .unwrap()
                .unwrap(),
                1
            );
            queued.written(1);
        }
        drop(writer);
        attributed_send(&inner, b"c".to_vec()).await.unwrap();
        current_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut native_byte = [0];
        current_peer.read_exact(&mut native_byte).unwrap();
        assert_eq!(&native_byte, b"n");
        replacement_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut result = vec![0; if transfer { 2 } else { 1 }];
        replacement_peer.read_exact(&mut result).unwrap();
        assert_eq!(
            result,
            if transfer {
                b"bc".to_vec()
            } else {
                b"c".to_vec()
            }
        );
        assert_eq!(inner.stats.pending_output_bytes(), 0);
    }
}

#[tokio::test]
async fn revoked_output_releases_blocked_writers_without_debiting_new_output() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    for blocked_on_mutex in [false, true] {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let inner = SocketState::new(
            AcceptedStream::Unix(sender),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .clone_inner();
        inner
            .socket_fd
            .descriptor()
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let clear = PreparedSocketOutputClear::prepare(&inner);
        let mut writer = Some(Arc::clone(&inner.write_half).lock_owned().await);
        let mut filled = 0;
        loop {
            match writer
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .try_write(&[7; 4096])
            {
                Ok(n) => {
                    assert!(n > 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                result => panic!("bounded physical fill: {result:?}"),
            }
        }
        if !blocked_on_mutex {
            drop(writer.take());
        }
        let mut old = Box::pin(socket_send(&inner, b"old".to_vec()));
        assert!(std::future::poll_fn(|cx| Poll::Ready(old.as_mut().poll(cx).is_pending())).await);
        assert_eq!(inner.stats.pending_output_bytes(), 3);
        clear.clear();
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        let mut new = Box::pin(socket_send(&inner, b"new".to_vec()));
        assert!(std::future::poll_fn(|cx| Poll::Ready(new.as_mut().poll(cx).is_pending())).await);
        assert_eq!(inner.stats.pending_output_bytes(), 3);
        tokio::time::timeout(Duration::from_secs(3), old)
            .await
            .unwrap()
            .unwrap();
        // The mutex remains held in this arm: cancellation must wake its waiter
        // without first requiring ownership of the write half.
        assert_eq!(inner.stats.pending_output_bytes(), 3);
        drop(writer.take());
        let mut prefix = vec![0; filled];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut prefix))
            .await
            .unwrap()
            .unwrap();
        assert!(prefix.iter().all(|byte| *byte == 7));
        tokio::time::timeout(Duration::from_secs(3), new)
            .await
            .unwrap()
            .unwrap();
        let mut result = [0; 3];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut result))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&result, b"new");
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        assert_eq!(&inner.stats.snapshot()[5..7], &[6, 2]);
        assert!(inner.write_half.lock().await.is_some());
        assert!(
            peer.try_read(&mut result)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}

#[tokio::test]
async fn revoked_output_fences_ready_io_and_stale_completion() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let inner = SocketState::new(
        AcceptedStream::Unix(sender),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .unwrap()
    .clone_inner();
    let mut old = PendingSocketSend::admit(&inner, 3).unwrap();
    PreparedSocketOutputClear::prepare(&inner).clear();
    let mut new = PendingSocketSend::admit(&inner, 3).unwrap();
    let mut writer = inner.write_half.lock().await;
    let half = writer.as_mut().unwrap();
    assert!(old.try_write(half, b"old").is_none());
    assert!(
        std::future::poll_fn(|cx| old.poll_write(cx, half, b"old"))
            .await
            .is_none()
    );
    assert!(!old.written(3));
    drop(old);
    assert_eq!(inner.stats.pending_output_bytes(), 3);
    assert_eq!(new.try_write(half, b"new").unwrap().unwrap(), 3);
    assert!(new.written(3));
    let mut bytes = [0; 3];
    tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&bytes, b"new");
    assert_eq!(inner.stats.pending_output_bytes(), 0);
}

#[tokio::test]
async fn revoked_output_publishes_empty_once_and_retains_deferred_shutdown() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let registry = Arc::new(
        dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ),
    );
    let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
    let port = registry.identity_domain().mint_port(1).unwrap();
    let resource = dreamvm_resources::Resource::new_unregistered(
        SocketState::new(
            AcceptedStream::Unix(sender),
            Some(owner.clone()),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap(),
    );
    let inner = resource.with_value(SocketState::clone_inner).unwrap();
    let old = PendingSocketSend::admit(&inner, 3).unwrap();
    let notice = registry
        .prepare_driver_failure_notice(owner.clone(), port.clone(), 1)
        .unwrap();
    socket_shutdown_driver_or_defer(
        &inner,
        std::net::Shutdown::Write,
        PreparedDeferredShutdown::new(resource.downgrade(), std::net::Shutdown::Write, notice),
    )
    .unwrap();
    let empty = || {
        registry
            .prepare_empty_out_notice(owner.clone(), port.clone())
            .unwrap()
    };
    assert_eq!(
        PreparedOutputSubscriptions::try_new(inner.stats.clone(), vec![empty()])
            .unwrap()
            .commit()
            .0,
        3
    );
    let stale_clear = PreparedSocketOutputClear::prepare(&inner);
    PreparedSocketOutputClear::prepare(&inner).clear();
    let delivered = registry.drain();
    assert_eq!(delivered.len(), 1);
    assert!(matches!(
        delivered[0].message,
        dreamvm_resources::socket_delivery::SocketMessage::EmptyOutQueue
    ));
    let mut byte = [0];
    assert!(
        peer.try_read(&mut byte)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    );
    assert!(
        inner
            .stats
            .history
            .lock()
            .unwrap()
            .deferred_shutdown
            .is_some()
    );
    let mut new = PendingSocketSend::admit(&inner, 1).unwrap();
    assert_eq!(
        PreparedOutputSubscriptions::try_new(inner.stats.clone(), vec![empty()])
            .unwrap()
            .commit()
            .0,
        1
    );
    stale_clear.clear();
    assert_eq!(inner.stats.pending_output_bytes(), 1);
    assert!(registry.drain().is_empty());
    assert!(
        inner
            .stats
            .history
            .lock()
            .unwrap()
            .deferred_shutdown
            .is_some()
    );
    drop(old);
    assert_eq!(inner.stats.pending_output_bytes(), 1);
    assert!(registry.drain().is_empty());
    assert!(
        inner
            .stats
            .history
            .lock()
            .unwrap()
            .deferred_shutdown
            .is_some()
    );
    let writer = inner.write_half.lock().await;
    assert_eq!(
        new.try_write(writer.as_ref().unwrap(), b"n")
            .unwrap()
            .unwrap(),
        1
    );
    new.written(1);
    assert_eq!(registry.drain().len(), 1);
    assert!(
        inner
            .stats
            .history
            .lock()
            .unwrap()
            .deferred_shutdown
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut byte))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&byte, b"n");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), peer.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn revoked_output_cannot_apply_old_descriptor_error_to_replacement() {
    use std::os::fd::AsRawFd;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    let (old_socket, old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (current_socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let mut peer = tokio::net::UnixStream::from_std(peer).unwrap();
    let socket = SocketDescriptor::new(old_socket.as_raw_fd(), (5, 1)).unwrap();
    let inner = SocketState::new(
        AcceptedStream::External(socket),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .unwrap()
    .clone_inner();
    let old = PendingSocketSend::admit(&inner, 3).unwrap();
    let clear = PreparedSocketOutputClear::prepare(&inner);
    let mut writer = inner.write_half.lock().await;
    drop(old_peer);
    let error = old
        .try_write(writer.as_ref().unwrap(), b"old")
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    // The old syscall has returned, but its caller has not settled that error.
    // Revoke and admit replacement output at this exact unlocked frontier.
    inner
        .socket_fd
        .replace(current_socket.as_raw_fd(), (5, 1))
        .unwrap();
    clear.clear();
    let mut new = PendingSocketSend::admit(&inner, 3).unwrap();
    assert!(old.failed(&inner, error).is_ok());
    assert!(old.discard_half(&mut writer).is_ok());
    assert!(
        writer.is_some(),
        "stale discard cannot take the reusable half"
    );
    assert_eq!(inner.stats.pending_output_bytes(), 3);
    drop(old);
    assert_eq!(
        new.try_write(writer.as_ref().unwrap(), b"new")
            .unwrap()
            .unwrap(),
        3
    );
    assert!(new.written(3));
    let mut bytes = [0; 3];
    tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&bytes, b"new");
    assert!(!inner.io_terminal.lock().unwrap().write_closed);
}

#[tokio::test]
async fn revoked_output_cannot_consume_replacement_delayed_error() {
    let (sender, _peer) = tokio::net::UnixStream::pair().unwrap();
    let inner = SocketState::new(
        AcceptedStream::Unix(sender),
        None,
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    )
    .unwrap()
    .clone_inner();
    let old = PendingSocketSend::admit(&inner, 3).unwrap();
    PreparedSocketOutputClear::prepare(&inner).clear();
    let new = PendingSocketSend::admit(&inner, 3).unwrap();
    inner.finish_io_error(
        IoDirection::Read,
        std::io::ErrorKind::ConnectionReset.into(),
        IoErrorDelivery::PassiveCurrent,
    );
    assert_eq!(
        inner.io_terminal.lock().unwrap().delayed_write,
        Some(TerminalReason::Closed)
    );
    assert!(!old.preflight(&inner).unwrap());
    assert_eq!(
        inner.io_terminal.lock().unwrap().delayed_write,
        Some(TerminalReason::Closed)
    );
    assert_eq!(
        new.preflight(&inner).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert!(inner.io_terminal.lock().unwrap().delayed_write.is_none());
    assert_eq!(
        new.preflight(&inner).unwrap_err().kind(),
        std::io::ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn classic_close_flushes_only_with_original_write_interest() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    for (selected, linger_zero) in [(false, false), (true, false), (true, true)] {
        let (mut donor, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        socket_set_linger(&donor, linger_zero, 0);
        let socket = SocketDescriptor::new(donor.as_raw_fd(), (5, 1)).unwrap();
        let inner = SocketState::new(
            AcceptedStream::External(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .clone_inner();
        inner.tcp_callback.set_linger_zero(linger_zero);
        if selected {
            let mut filled = 0;
            loop {
                match inner.socket_fd.try_write(&[7; 4096]) {
                    Ok(n) => {
                        assert!(n > 0);
                        filled += n;
                        assert!(filled <= 1 << 20);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    result => panic!("bounded physical fill: {result:?}"),
                }
            }
        }
        let pending = PendingSocketSend::admit(&inner, 3).unwrap();
        socket_close_classic(&inner, false);
        let flush = selected && !linger_zero;
        assert_eq!(pending.cohort.is_revoked(), !flush);
        assert_eq!(
            inner.stats.pending_output_bytes(),
            if flush { 3 } else { 0 }
        );
        drop(pending);
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        // Closing the wrapper neither closes nor shuts down its donor.
        peer.write_all(b"d").unwrap();
        donor
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut byte = [0];
        donor.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"d");
    }
}

#[tokio::test]
async fn canonical_owned_close_uses_driver_linger_and_native_close_keeps_kernel_policy() {
    for (canonical, kernel_zero, driver_zero, force_discard) in [
        (true, true, false, false),
        (true, false, true, false),
        (false, true, false, false),
        (true, false, false, true),
    ] {
        let (sender, _peer) = tokio::net::UnixStream::pair().unwrap();
        socket_set_linger(&sender, kernel_zero, 0);
        let inner = SocketState::new(
            AcceptedStream::Unix(sender),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .clone_inner();
        assert!(!inner.socket_fd.prebound());
        assert_eq!(inner.socket_fd.abortive(), kernel_zero);
        inner.tcp_callback.set_linger_zero(driver_zero);
        let mut filled = 0;
        loop {
            match inner.socket_fd.try_write(&[7; 4096]) {
                Ok(n) => {
                    assert!(n > 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                result => panic!("bounded physical fill: {result:?}"),
            }
        }
        let pending = PendingSocketSend::admit(&inner, 3).unwrap();
        if canonical {
            socket_close_classic(&inner, force_discard);
        } else {
            socket_close(&inner);
        }
        assert_eq!(
            pending.cohort.is_revoked(),
            canonical && (driver_zero || force_discard)
        );
        assert_eq!(
            inner
                .discard_output
                .load(std::sync::atomic::Ordering::Acquire),
            !canonical && kernel_zero,
        );
        assert!(inner.closed.load(std::sync::atomic::Ordering::Acquire));
        drop(pending);
        assert_eq!(inner.stats.pending_output_bytes(), 0);
    }
}

#[tokio::test]
async fn closing_output_wakes_home_after_final_write_cancel_or_clear() {
    for disposition in ["write", "cancel", "clear"] {
        let (sender, _peer) = tokio::net::UnixStream::pair().unwrap();
        let inner = SocketState::new(
            AcceptedStream::Unix(sender),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .clone_inner();
        // Author the actual selected output interest before canonical close.
        let mut filled = 0;
        loop {
            match inner.socket_fd.try_write(&[7; 4096]) {
                Ok(n) => {
                    assert!(n > 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                result => panic!("bounded physical fill: {result:?}"),
            }
        }
        let mut pending = PendingSocketSend::admit(&inner, 3).unwrap();
        let notify = Arc::new(tokio::sync::Notify::new());
        assert!(!retain_output_flush_notify(&inner, &notify));
        socket_close_classic(&inner, false);
        assert!(retain_output_flush_notify(&inner, &notify));
        assert!(pending.written(1));
        assert!(
            tokio::time::timeout(std::time::Duration::ZERO, notify.notified())
                .await
                .is_err()
        );
        match disposition {
            "write" => {
                assert!(pending.written(2));
                drop(pending);
            }
            "cancel" => drop(pending),
            "clear" => {
                PreparedSocketOutputClear::prepare(&inner).clear();
                drop(pending);
            }
            _ => unreachable!(),
        }
        tokio::time::timeout(std::time::Duration::from_secs(3), notify.notified())
            .await
            .unwrap();
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        assert!(!retain_output_flush_notify(&inner, &notify));
        assert!(
            tokio::time::timeout(std::time::Duration::ZERO, notify.notified())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn canonical_close_keeps_same_resource_until_output_retirement() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let owner = domain.mint_pid(1, 0).unwrap();
    let (sender, _peer) = tokio::net::UnixStream::pair().unwrap();
    let resource = dreamvm_resources::Resource::new_unregistered(
        SocketState::new(
            crate::resource::AcceptedStream::Unix(sender),
            Some(owner),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap(),
    );
    let inner = resource.with_value(SocketState::clone_inner).unwrap();
    loop {
        match inner.socket_fd.try_write(&[7; 4096]) {
            Ok(n) => assert!(n > 0),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            result => panic!("original physical output: {result:?}"),
        }
    }
    let pending = crate::resource::PendingSocketSend::admit(&inner, 3).unwrap();
    let canonical = closing_resource(&resource, &domain);
    let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
    canonical.close_with_reason(&normal, &normal).unwrap();
    assert!(resource.with_value(|_| ()).is_ok());
    assert!(canonical.output_flush_pending());
    let notify = Arc::new(tokio::sync::Notify::new());
    assert!(canonical.retain_output_flush(&notify));
    drop(pending);
    tokio::time::timeout(std::time::Duration::from_secs(3), notify.notified())
        .await
        .unwrap();
    assert!(!canonical.output_flush_pending());
    canonical.finish_output_flush();
    assert!(resource.with_value(|_| ()).is_err());
    assert!(canonical.as_resource_ref().is_closed());
}

fn closing_resource(
    resource: &dreamvm_resources::Resource<SocketState>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> crate::ClassicPortResource {
    struct ClosingMembership;
    impl dreamvm_resources::port_membership::SelectedPortMembership for ClosingMembership {
        fn is_live(&self, _: u64) -> bool {
            false
        }
        fn linked_ports(&self, _: &dreamvm_term::Pid) -> Result<Vec<dreamvm_term::Port>, ()> {
            Ok(Vec::new())
        }
    }
    crate::ClassicPortResource::from_resource_ref(
        &resource.as_resource_ref(),
        crate::ClassicBirthRegistry::Tcp(Arc::new(crate::tcp::TcpRegistry::new())),
        domain.mint_port(1).unwrap(),
        domain.clone(),
        Arc::new(ClosingMembership),
        Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
        Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone())),
    )
    .unwrap()
}

#[tokio::test]
async fn poisoned_closing_resource_releases_blocked_output_with_runtime_alive() {
    use classic_output::PreparedClassicSocketSend;
    use std::future::Future;
    use tokio::io::AsyncReadExt;
    let domain = dreamvm_term::VmIdentityDomain::new();
    let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let resource = dreamvm_resources::Resource::new_unregistered(
        SocketState::new(
            AcceptedStream::Unix(sender),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap(),
    );
    let inner = resource.with_value(SocketState::clone_inner).unwrap();
    let total = 1 << 20;
    let mut first = PreparedClassicSocketSend::prepare(inner.clone(), vec![7; total], false);
    first.admit();
    let queued = inner.stats.pending_output_bytes();
    assert!(queued > 0 && queued < u64::try_from(total).unwrap());
    let physical = total - usize::try_from(queued).unwrap();
    let mut second = PreparedClassicSocketSend::prepare(inner.clone(), b"stale".to_vec(), false);
    second.admit();
    let mut first = Box::pin(first.finish());
    let mut second = Box::pin(second.finish());
    assert!(std::future::poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx).is_pending())).await);
    assert!(std::future::poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx).is_pending())).await);
    let canonical = closing_resource(&resource, &domain);
    let alias = resource.as_resource_ref();
    let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
    canonical.close_with_reason(&normal, &normal).unwrap();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = resource.with_value(|_| panic!("poison the retained original value"));
        }))
        .is_err()
    );
    canonical.stop_output_flush();
    canonical.finish_output_flush();
    tokio::time::timeout(std::time::Duration::from_secs(3), first)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inner.stats.pending_output_bytes(), 0);
    drop(inner);
    let mut bytes = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        peer.read_to_end(&mut bytes),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(bytes, vec![7; physical]);
    assert!(alias.is_closed());
    // Both Resource aliases and the external Tokio runtime still exist here.
    tokio::task::yield_now().await;
}

#[tokio::test]
async fn receive_accounting_follows_active_frames_and_passive_remainders() {
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketDeliveryRegistry};

    let (inner, _peer) = loopback_pair_inner().await;
    inner.soft_opts.lock().unwrap().packet = PacketMode::Size(2);
    inner.arm_budget(ActiveMode::Once);
    let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
    let (tx, _rx) = std::sync::mpsc::channel();
    assert!(
        reader::publish_active_input(
            &inner,
            Ok(10),
            b"\0\x03one\0\x03two",
            &tx,
            &registry.waker(),
        )
        .await
    );
    assert_eq!(&inner.stats.snapshot()[..2], &[5, 1]);
    assert_eq!(
        socket_recv_framed(&inner, FrameMode::LenPrefix(2))
            .await
            .unwrap(),
        b"two"
    );
    assert_eq!(&inner.stats.snapshot()[..2], &[10, 2]);

    inner.soft_opts.lock().unwrap().packet = PacketMode::Named("line".into());
    assert!(reader::publish_active_input(&inner, Ok(4), b"held", &tx, &registry.waker(),).await);
    assert_eq!(&inner.stats.snapshot()[..2], &[10, 2]);
    inner.soft_opts.lock().unwrap().packet = PacketMode::Size(0);
    inner.arm_budget(ActiveMode::Once);
    assert!(reader::publish_buffered_input(&inner, &tx, &registry.waker()).await);
    assert_eq!(&inner.stats.snapshot()[..2], &[14, 3]);
    socket_close(&inner);
}

#[tokio::test]
async fn receive_accounting_keeps_partial_native_http_and_framed_input_uncounted() {
    use tokio::io::AsyncWriteExt;
    let (inner, mut peer) = loopback_pair_inner().await;
    peer.write_all(b"held").await.unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            socket_recv_framed(&inner, FrameMode::Line),
        )
        .await
        .is_err()
    );
    assert_eq!(&inner.stats.snapshot()[..2], &[0, 0]);
    peer.write_all(b"\n").await.unwrap();
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            socket_recv_framed(&inner, FrameMode::Line),
        )
        .await
        .unwrap()
        .unwrap(),
        b"held\n"
    );
    assert_eq!(&inner.stats.snapshot()[..2], &[5, 1]);

    peer.write_all(b"GET /").await.unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            socket_recv_http(&inner),
        )
        .await
        .is_err()
    );
    assert_eq!(&inner.stats.snapshot()[..2], &[5, 1]);
    peer.write_all(b" HTTP/1.1\r\n\r\n").await.unwrap();
    for _ in 0..2 {
        tokio::time::timeout(std::time::Duration::from_secs(3), socket_recv_http(&inner))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(&inner.stats.snapshot()[..2], &[23, 3]);
    socket_close(&inner);
}

#[tokio::test]
async fn sync_send_fast_path_preserves_accounting_contention_and_partial_continuation() {
    use tokio::io::AsyncReadExt;
    let domain = dreamvm_term::VmIdentityDomain::new();
    let accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (client_stream, accepted) =
        tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
    let client_stream = client_stream.unwrap();
    let (mut peer, _) = accepted.unwrap();
    crate::resource::socket_set_sndbuf(&client_stream, 4096);
    let source = dreamvm_resources::port_profile::PortActivitySource::new(
        domain.mint_port(1).expect("client port"),
        dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
            tokio::sync::Notify::new(),
        )),
    );
    let inner = SocketState::new(
        AcceptedStream::Tcp(client_stream),
        None,
        Arc::clone(&accounting),
    )
    .unwrap()
    .with_classic_activity(source.clone())
    .clone_inner();

    // 1. Uncontended send completes synchronously in-slot with exact accounting.
    let small = vec![0x42_u8; 80];
    match crate::resource::try_socket_send_port_command_now(&inner, small.clone(), 80 + 28) {
        crate::resource::SyncSocketSend::Completed(Ok(())) => {}
        _ => panic!("expected synchronous completion for 80-byte send"),
    }
    assert_eq!(source.io_snapshot().output, 108);
    assert_eq!(inner.stats.pending_output_bytes(), 0);
    let snap = inner.stats.snapshot();
    assert_eq!(&snap[5..7], &[80, 1]);
    let mut rx = vec![0_u8; 80];
    peer.read_exact(&mut rx).await.unwrap();
    assert_eq!(rx, small);

    // 2. Contended write half returns Contended without premature accounting.
    let held_guard = Arc::clone(&inner.write_half).try_lock_owned().unwrap();
    let contended_payload = vec![0x99_u8; 32];
    let returned =
        match crate::resource::try_socket_send_port_command_now(&inner, contended_payload, 32 + 28)
        {
            crate::resource::SyncSocketSend::Contended(data) => data,
            _ => panic!("expected Contended when write_half is locked"),
        };
    assert_eq!(returned.len(), 32);
    assert_eq!(source.io_snapshot().output, 108);
    assert_eq!(&inner.stats.snapshot()[5..7], &[80, 1]);
    drop(held_guard);

    // 3. Large buffer hitting WouldBlock hands remainder to async continuation without double-billing.
    let big = vec![0xab_u8; 2 * 1024 * 1024];
    let big_cmd = big.len() + 28;
    let reader = tokio::spawn(async move {
        let mut received = vec![0_u8; 2 * 1024 * 1024];
        peer.read_exact(&mut received).await.unwrap();
        received
    });
    match crate::resource::try_socket_send_port_command_now(&inner, big.clone(), big_cmd) {
        crate::resource::SyncSocketSend::Completed(Ok(())) => {}
        crate::resource::SyncSocketSend::Pending(sending) => {
            sending.await.unwrap();
        }
        crate::resource::SyncSocketSend::Completed(Err(err)) => {
            panic!("unexpected error: {err}");
        }
        crate::resource::SyncSocketSend::Contended(_) => {
            panic!("unexpected contention");
        }
    }
    let received = reader.await.unwrap();
    assert_eq!(received, big);
    assert_eq!(source.io_snapshot().output, (108 + big_cmd) as u64);
    assert_eq!(inner.stats.pending_output_bytes(), 0);
    assert_eq!(&inner.stats.snapshot()[5..7], &[(80 + big.len()) as u64, 2]);
    socket_close(&inner);
}
