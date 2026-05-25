//! Real-OTP integration tests for `rizer-port-info-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-port-info-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully.
//!
//! Per the scope doc Definition of done:
//! - `ports()` returns a non-empty list (every BEAM node has system ports).
//! - `info(port)` for one of the returned ports returns a `PortInfo` whose
//!   `id` field matches `port.id()`.
//! - `info_item(port, Item::Id)` returns `Some(PortInfoItem::Id(port.id()))`.
//! - `info_item(port, Item::RegisteredName)` returns
//!   `Some(PortInfoItem::RegisteredName(_))` without crashing.

use std::time::Duration;

use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use rizer_port_info_blocking::{Item, PortInfo, PortInfoClient, PortInfoClientError, PortInfoItem};

fn connect_to_fixture(fixture: &OtpFixture) -> PortInfoClient {
    fixture
        .connect_live_with_retry(
            "portinfoclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| PortInfoClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.ports() {
                Ok(_) => SentinelStep::Ready,
                Err(PortInfoClientError::NodeDown { .. })
                | Err(PortInfoClientError::RpcTimeout { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("ports sentinel: {e:?}")),
            },
        )
        .expect("warmed PortInfoClient within 10s")
}

/// End-to-end test: ports / info / info_item against a real OTP node.
#[test]
fn port_info_blocking_against_real_otp() {
    let spec = OtpNodeSpec::new("portinfotest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- ports() -> non-empty list --
    let ports = live.ports().expect("ports");
    eprintln!("ports: {} port(s)", ports.len());
    assert!(
        !ports.is_empty(),
        "every BEAM node has at least a few system ports"
    );

    // Pick the first port for subsequent queries.
    let port = ports[0].clone();
    eprintln!("selected port: {port}");

    // -- info(port) -> PortInfo with matching id --
    let info: PortInfo = live.info(port.clone()).expect("info");
    eprintln!("info: {info:?}");
    assert_eq!(
        info.id,
        Some(port.id()),
        "PortInfo.id should match port.id()"
    );
    // The `name` field is always populated by port_info/1.
    assert!(
        info.name.is_some(),
        "port_info/1 always includes the `name` key"
    );
    // The `connected` field is always populated by port_info/1.
    assert!(
        info.connected.is_some(),
        "port_info/1 always includes the `connected` key"
    );

    // -- info_item(port, Item::Id) -> Some(PortInfoItem::Id(id)) --
    let id_item = live
        .info_item(port.clone(), Item::Id)
        .expect("info_item Id");
    eprintln!("info_item(Id): {id_item:?}");
    assert_eq!(
        id_item,
        Some(PortInfoItem::Id(port.id())),
        "info_item(Id) should match port.id()"
    );

    // -- info_item(port, Item::RegisteredName) -> Some(...) without crash --
    let reg_item = live
        .info_item(port.clone(), Item::RegisteredName)
        .expect("info_item RegisteredName");
    eprintln!("info_item(RegisteredName): {reg_item:?}");
    // Either Some(RegisteredName(Some(name))) or Some(RegisteredName(None))
    // depending on whether the port has a name. Both are acceptable.
    assert!(
        matches!(reg_item, Some(PortInfoItem::RegisteredName(_)) | None),
        "RegisteredName should be Some(RegisteredName(_)) or None (dead port), got {reg_item:?}"
    );

    // -- info_item(port, Item::Name) -> Some(PortInfoItem::Name(..)) --
    let name_item = live
        .info_item(port.clone(), Item::Name)
        .expect("info_item Name");
    eprintln!("info_item(Name): {name_item:?}");
    assert!(
        matches!(name_item, Some(PortInfoItem::Name(_)) | None),
        "Name should be Some(Name(_)) or None (dead port)"
    );

    live.close();
}
