//! Lifecycle regression for the acceptance harness's private EPMD process.

mod harness;

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use harness::EpmdGuard;

#[test]
fn private_epmd_remains_owned_and_releases_its_listener_on_drop() {
    let Some(mut epmd) = EpmdGuard::start() else {
        return;
    };
    let address: SocketAddr = epmd.address().parse().expect("valid EPMD address");

    assert!(
        epmd.owns_running_process(),
        "the guard must own the foreground EPMD process, not a completed daemon launcher"
    );
    assert!(
        TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok(),
        "private EPMD must accept connections while its guard is alive"
    );

    drop(epmd);

    let deadline = Instant::now() + Duration::from_secs(2);
    while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_ok() {
        assert!(
            Instant::now() < deadline,
            "private EPMD listener remained open after its guard was dropped"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
