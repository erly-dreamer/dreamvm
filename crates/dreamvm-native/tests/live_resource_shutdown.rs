//! A synchronous SDK caller observes native owner-exit and VM-stop I/O release.

#![cfg(all(feature = "beam", unix))]

use std::future::Future;
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::mpsc;
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use dreamvm_native::codec::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
use dreamvm_native::prelude::*;
use dreamvm_native::process::SelectedNativeExitSource;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
enum CloseAt {
    VmStop,
    NormalOwnerExit,
    AbnormalOwnerExit,
}

#[derive(Decode)]
#[term(tuple)]
struct Ready {
    pid: Pid,
    listener_port: u16,
    datagram_port: u16,
    ports_owned: bool,
}

struct BodyDrop(mpsc::Sender<ThreadId>);

impl Drop for BodyDrop {
    fn drop(&mut self) {
        let _ = self.0.send(std::thread::current().id());
    }
}

fn decode_value<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(64) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve readiness cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the real resource owner's readiness"),
        };
    }
}

fn accept_peer(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match listener.accept() {
            Ok((peer, _)) => return peer,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "the actual owner never connected"
                );
                std::thread::yield_now();
            }
            Err(error) => panic!("accept the real owner connection: {error}"),
        }
    }
}

fn await_socket_rebind<T>(bind: impl Fn() -> std::io::Result<T>) -> T {
    // A process DOWN is not a physical descriptor receipt. Observe the actual
    // release separately while retaining the VM, as with the OS-port EOF below.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match bind() {
            Ok(socket) => return socket,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                assert!(
                    Instant::now() < deadline,
                    "the owned socket never released its address"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("rebind the actual released address: {error}"),
        }
    }
}

fn await_port_marker(marker: &Path) {
    // Port close releases descriptors asynchronously on its admitting runtime.
    // Match the existing PortTable shutdown control's bounded EOF observation.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::read(marker) {
            Ok(contents) if contents == b"closed" => return,
            Ok(contents) if contents.is_empty() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            other => panic!("read the actual port EOF marker: {other:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "the OS child never received command EOF"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn vm_shutdown_releases_live_io_without_an_entered_host_runtime() {
    assert_live_resource_close(CloseAt::VmStop);
}

#[test]
fn normal_owner_exit_releases_live_io_before_vm_stop() {
    assert_live_resource_close(CloseAt::NormalOwnerExit);
}

#[test]
fn abnormal_owner_exit_releases_live_io_before_vm_stop() {
    assert_live_resource_close(CloseAt::AbnormalOwnerExit);
}

fn assert_live_resource_close(close_at: CloseAt) {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let otp = dreamvm_test::otp_root().expect("pinned OTP installation");
    let scratch = tempfile::tempdir().expect("on-disk fixture directory");
    let ebin = scratch.path().join("native_resource_shutdown-1/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join("native_resource_shutdown.beam"),
        dreamvm_test_fixtures::fixture_bytes("native_resource_shutdown"),
    )
    .expect("install the committed resource fixture");
    let marker = scratch.path().join("port-closed");
    let peer_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let peer_port = peer_listener.local_addr().unwrap().port();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs([otp.join("lib"), scratch.path().to_path_buf()])
            .start_application("kernel"),
    )
    .expect("boot the actual OTP socket wrappers");
    let node = vm.node().clone();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (drop_tx, drop_rx) = mpsc::channel();
    let owner = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let _body = BodyDrop(drop_tx);
            let original_thread = std::thread::current().id();
            assert!(tokio::runtime::Handle::try_current().is_err());
            ctx.ready();
            let source = ctx
                .apply(
                    Atom::from_utf8(b"native_resource_shutdown").unwrap(),
                    Atom::from_utf8(b"open").unwrap(),
                    Vec::new(),
                )
                .expect("open actual resources as this admitted thread process");
            let ready: Ready = decode_value(source);
            assert_eq!(ready.pid, ctx.self_pid());
            assert!(
                ready.ports_owned,
                "every real Port has the original connected owner"
            );
            assert_eq!(std::thread::current().id(), original_thread);
            assert!(tokio::runtime::Handle::try_current().is_err());
            ready_tx.send((ready, original_thread)).unwrap();
            match close_at {
                CloseAt::VmStop => {
                    assert!(
                        ctx.recv::<Atom>().is_none(),
                        "VM close ends the real receive"
                    );
                    Ok(())
                }
                CloseAt::NormalOwnerExit | CloseAt::AbnormalOwnerExit => {
                    let Some(Delivery::Info(command)) = ctx.recv::<Atom>() else {
                        panic!("the original owner receives its exit command");
                    };
                    assert_eq!(command, Atom::from_utf8(b"finish").unwrap());
                    if matches!(close_at, CloseAt::AbnormalOwnerExit) {
                        Err(SelectedNativeExitSource::stop(
                            Atom::from_utf8(b"resource_owner_failed").unwrap(),
                        ))
                    } else {
                        Ok(())
                    }
                }
            }
        }))
        .expect("admit the original resource owner");
    owner
        .send_blocking((
            peer_port,
            Bytes::from(marker.to_string_lossy().as_bytes().to_vec()),
        ))
        .expect("send setup through the owner's actual mailbox");
    let (ready, original_thread) = ready_rx.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(&ready.pid, owner.pid());
    let mut peer = accept_peer(&peer_listener);
    peer.set_nonblocking(true).unwrap();
    let mut byte = [0];
    assert_eq!(
        peer.read(&mut byte).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, ready.listener_port)).is_err());
    assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, ready.datagram_port)).is_err());
    assert!(!marker.exists(), "the live OS port still owns its stdin");

    assert!(tokio::runtime::Handle::try_current().is_err());
    let retained_vm = match close_at {
        CloseAt::VmStop => {
            assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
            None
        }
        CloseAt::NormalOwnerExit | CloseAt::AbnormalOwnerExit => {
            // Poll the actual external monitor before publishing the exit command.
            // This isolated readiness cut has consumed all prior host requests.
            // Both new requests use the original host ingress in FIFO order;
            // poll-once is not a registration receipt under full capacity.
            let mut exit = std::pin::pin!(owner.wait());
            let mut context = Context::from_waker(Waker::noop());
            assert!(exit.as_mut().poll(&mut context).is_pending());
            owner
                .send_blocking(Atom::from_utf8(b"finish").unwrap())
                .unwrap();
            let deadline = Instant::now() + TIMEOUT;
            let reason = loop {
                match exit.as_mut().poll(&mut context) {
                    Poll::Ready(reason) => break reason.unwrap(),
                    Poll::Pending => {
                        assert!(Instant::now() < deadline, "the original owner never exited");
                        std::thread::yield_now();
                    }
                }
            };
            let reason: Atom = decode_value(reason);
            let expected = if matches!(close_at, CloseAt::NormalOwnerExit) {
                b"normal".as_slice()
            } else {
                b"resource_owner_failed".as_slice()
            };
            assert_eq!(reason, Atom::from_utf8(expected).unwrap());
            Some(vm)
        }
    };
    assert!(tokio::runtime::Handle::try_current().is_err());
    assert_eq!(drop_rx.recv_timeout(TIMEOUT).unwrap(), original_thread);
    await_port_marker(&marker);
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    assert_eq!(
        peer.read(&mut byte).unwrap(),
        0,
        "the TCP peer sees closure"
    );
    let _listener =
        await_socket_rebind(|| TcpListener::bind((Ipv4Addr::LOCALHOST, ready.listener_port)));
    let _datagram =
        await_socket_rebind(|| UdpSocket::bind((Ipv4Addr::LOCALHOST, ready.datagram_port)));
    // Owner-exit cases retain the VM until after all I/O evidence.
    if let Some(vm) = retained_vm {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    // Keep the original process handle and Node until after all I/O evidence.
    drop(owner);
    drop(node);
}
