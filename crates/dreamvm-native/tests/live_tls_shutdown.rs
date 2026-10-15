//! A synchronous SDK caller observes TLS alerts separately from transport EOF.
#![cfg(all(feature = "beam", unix))]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener};
use std::sync::{Arc, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use dreamvm_native::codec::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
use dreamvm_native::prelude::*;
use rustls::pki_types::PrivatePkcs8KeyDer;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
enum CloseAt {
    Explicit,
    OwnerExit,
    VmStop,
}

struct BodyDrop(mpsc::Sender<ThreadId>);
impl Drop for BodyDrop {
    fn drop(&mut self) {
        let _ = self.0.send(std::thread::current().id());
    }
}

fn decode_pid(source: OwnedTerm) -> Pid {
    let mut session = OwnedDecodeSession::<Pid>::new(source);
    loop {
        session = match session.resume(64) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve the original PID decoder cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the original TLS owner's PID"),
        };
    }
}

#[test]
fn explicit_tls_close_sends_close_notify_without_an_entered_host_runtime() {
    assert_tls_close(CloseAt::Explicit);
}

#[test]
fn ordinary_tls_owner_exit_sends_close_notify_before_vm_stop() {
    assert_tls_close(CloseAt::OwnerExit);
}

#[test]
fn vm_shutdown_releases_tls_transport_without_an_entered_host_runtime() {
    assert_tls_close(CloseAt::VmStop);
}

fn assert_tls_close(close_at: CloseAt) {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let peer_port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let (peer_ready, peer_ready_rx) = mpsc::channel();
    let (peer_closed, peer_closed_rx) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let deadline = Instant::now() + TIMEOUT;
        let (socket, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "the real TLS owner never connected"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("accept the original TLS connection: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(TIMEOUT)).unwrap();
        let connection = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = rustls::StreamOwned::new(connection, socket);
        let mut byte = [0];
        tls.read_exact(&mut byte)
            .expect("the actual TLS application record");
        assert_eq!(byte, [1]);
        peer_ready.send(()).unwrap();
        // rustls reports an alert-terminated stream as EOF and rejects a bare
        // transport EOF as UnexpectedEof. Do not infer an alert from TCP EOF.
        let clean = match tls.read(&mut byte) {
            Ok(0) => true,
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => false,
            other => panic!("observe the original TLS terminal: {other:?}"),
        };
        if clean {
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        }
        tls.sock.shutdown(Shutdown::Write).unwrap();
        assert_eq!(
            tls.sock.read(&mut byte).unwrap(),
            0,
            "the transport also closes"
        );
        peer_closed.send(clean).unwrap();
    });

    let otp = dreamvm_test::otp_root().expect("pinned OTP installation");
    let scratch = tempfile::tempdir().expect("on-disk fixture directory");
    let ebin = scratch.path().join("native_tls_shutdown-1/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join("native_tls_shutdown.beam"),
        dreamvm_test_fixtures::fixture_bytes("native_tls_shutdown"),
    )
    .unwrap();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs([otp.join("lib"), scratch.path().to_path_buf()])
            .start_application("ssl"),
    )
    .expect("boot the actual pinned OTP SSL application");
    let node = vm.node().clone();
    let (ready, ready_rx) = mpsc::channel();
    let (retired, retired_rx) = mpsc::channel();
    let owner = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let _body = BodyDrop(retired);
            let thread = std::thread::current().id();
            assert!(tokio::runtime::Handle::try_current().is_err());
            context.ready();
            let pid = decode_pid(
                context
                    .apply(
                        Atom::from_utf8(b"native_tls_shutdown").unwrap(),
                        Atom::from_utf8(b"open").unwrap(),
                        Vec::new(),
                    )
                    .expect("open real TLS on the original Thread process"),
            );
            assert_eq!(pid, context.self_pid());
            assert_eq!(thread, std::thread::current().id());
            ready.send(thread).unwrap();
            match close_at {
                CloseAt::VmStop => assert!(context.recv::<Atom>().is_none()),
                CloseAt::Explicit | CloseAt::OwnerExit => {
                    assert!(
                        matches!(context.recv::<Atom>(), Some(Delivery::Info(command))
                        if command == Atom::from_utf8(b"finish").unwrap())
                    );
                    if matches!(close_at, CloseAt::Explicit) {
                        let closed_pid = decode_pid(
                            context
                                .apply(
                                    Atom::from_utf8(b"native_tls_shutdown").unwrap(),
                                    Atom::from_utf8(b"close").unwrap(),
                                    Vec::new(),
                                )
                                .expect("complete the original explicit SSL close"),
                        );
                        assert_eq!(closed_pid, pid);
                    }
                }
            }
            assert!(tokio::runtime::Handle::try_current().is_err());
            Ok(())
        }))
        .unwrap();
    owner.send_blocking(peer_port).unwrap();
    let original_thread = ready_rx.recv_timeout(TIMEOUT).unwrap();
    peer_ready_rx.recv_timeout(TIMEOUT).unwrap();
    assert!(tokio::runtime::Handle::try_current().is_err());
    let retained_vm = if matches!(close_at, CloseAt::VmStop) {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        None
    } else {
        owner
            .send_blocking(Atom::from_utf8(b"finish").unwrap())
            .unwrap();
        Some(vm)
    };
    let clean = peer_closed_rx.recv_timeout(TIMEOUT).unwrap();
    if !matches!(close_at, CloseAt::VmStop) {
        assert!(clean, "ordinary SSL termination owes close_notify");
    }
    assert_eq!(retired_rx.recv_timeout(TIMEOUT).unwrap(), original_thread);
    peer.join().unwrap();
    // Keep public process and Node handles, and the running VM in ordinary
    // close cases, until both TLS and physical transport observations finish.
    drop((owner, node));
    if let Some(vm) = retained_vm {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
