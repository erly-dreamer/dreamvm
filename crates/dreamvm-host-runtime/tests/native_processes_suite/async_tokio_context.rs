//! Async process bodies run inside a Tokio runtime: timers, I/O, and
//! `tokio::spawn` work, as the `async_task` home promises.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{ProcessSpec, ShutdownOutcome, Vm, VmConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Runs Tokio timers, a TCP round trip, and a spawned task inside a body.
async fn tokio_work() -> Result<u64, String> {
    tokio::time::sleep(Duration::from_millis(5)).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut buf = [0_u8; 4];
        socket
            .read_exact(&mut buf)
            .await
            .map_err(|e| e.to_string())?;
        socket.write_all(&buf).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    });
    let round_trip = async {
        let mut client = tokio::net::TcpStream::connect(address)
            .await
            .map_err(|e| e.to_string())?;
        client.write_all(b"ping").await.map_err(|e| e.to_string())?;
        let mut echoed = [0_u8; 4];
        client
            .read_exact(&mut echoed)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<[u8; 4], String>(echoed)
    };
    let echoed = match round_trip.await {
        Ok(echoed) => echoed,
        Err(client_err) => {
            // The server stays blocked in `accept` without its client; cancel
            // and join it so no task outlives this call on an error path.
            server.abort();
            let _ = server.await;
            return Err(client_err);
        }
    };
    server.await.map_err(|e| e.to_string())??;
    if &echoed != b"ping" {
        return Err(format!("echo returned {echoed:?}"));
    }

    let joined = tokio::spawn(async { 21_u64 * 2 })
        .await
        .map_err(|e| e.to_string())?;
    Ok(joined)
}

/// Runs [`tokio_work`] in an async task body and returns its result with the
/// id of the runtime the body ran on.
fn run_in_async_task(vm: &Vm) -> (Result<u64, String>, tokio::runtime::Id) {
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let runtime = tokio::runtime::Handle::current().id();
            let _ = tx.send((tokio_work().await, runtime));
            Ok(())
        }))
        .expect("async process starts");
    rx.recv_timeout(TIMEOUT).expect("the body reports")
}

#[test]
fn async_task_bodies_use_the_vms_own_runtime() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    assert_eq!(run_in_async_task(&vm).0, Ok(42));

    // Thread bodies run inside the same runtime context.
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = tx.send(tokio::runtime::Handle::try_current().is_ok());
            Ok(())
        }))
        .expect("thread process starts");
    assert!(rx.recv_timeout(TIMEOUT).expect("thread reports"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_lent_runtime_drives_async_task_bodies() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("host runtime");
    let vm = Vm::start_blocking(VmConfig::new().tokio_handle(runtime.handle().clone()))
        .expect("VM boots");
    let (result, body_runtime) = run_in_async_task(&vm);
    assert_eq!(result, Ok(42));
    assert_eq!(
        body_runtime,
        runtime.handle().id(),
        "the body runs on the lent runtime"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    drop(runtime);
}
