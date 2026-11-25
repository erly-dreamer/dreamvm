//! Unit tests for the sans-io EPMD daemon state machine (`host`).
//!
//! These cover the table-level rules that the driver round-trip tests
//! observe only indirectly: what the daemon commits under its own lock,
//! regardless of transport.

use erly_epmd::host::{ConnDirective, ConnId, CreationClock, EpmdDaemon, Request};
use erly_epmd::{NodeType, Protocol};

#[derive(Debug, Default, Clone, Copy)]
struct FixedClock(u32);

impl CreationClock for FixedClock {
    fn seed(&mut self) -> u32 {
        self.0
    }
}

fn alive2(name: &str) -> Request {
    Request::Alive2(erly_epmd::host::Alive2Req {
        name: name.to_owned(),
        port: 4711,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: Vec::new(),
    })
}

/// An honoured `KILL_REQ` commits the daemon to shutdown under the same
/// lock that observed the empty table. OTP exits the process there
/// (`epmd_srv.c:1031-1036`), so no later request can ever admit a
/// registration into a daemon that has accepted its kill; a request that
/// races past the kill gets no reply at all -- OTP's clients see a
/// closed connection, not a wire refusal -- and the table stays empty.
#[test]
fn kill_commits_stopping_and_late_registrations_are_refused() {
    let mut daemon = EpmdDaemon::new(4369, FixedClock(7));

    let kill = daemon.handle(ConnId(1), Request::Kill);
    assert_eq!(kill.directive, ConnDirective::StopDaemon);
    assert_eq!(kill.reply.as_deref(), Some(b"OK".as_slice()));

    let late = daemon.handle(ConnId(2), alive2("latenode"));
    assert_eq!(
        late.directive,
        ConnDirective::Close,
        "a registration past an accepted kill must not be served"
    );
    assert!(
        late.reply.is_none(),
        "the daemon is gone by then: no reply, just a closed connection"
    );
    assert!(
        daemon.registry().is_empty(),
        "a dropped registration must not enter the table"
    );
}

/// With registrations present the kill is refused and the daemon keeps
/// admitting (`epmd_srv.c:1019-1024`).
#[test]
fn kill_with_registrations_is_refused() {
    let mut daemon = EpmdDaemon::new(4369, FixedClock(7));

    let ok = daemon.handle(ConnId(1), alive2("node"));
    assert_eq!(ok.directive, ConnDirective::Keep);

    let kill = daemon.handle(ConnId(2), Request::Kill);
    assert_eq!(kill.directive, ConnDirective::Close);
    assert_eq!(kill.reply.as_deref(), Some(b"NO".as_slice()));

    // A refused kill leaves the daemon serving.
    let again = daemon.handle(ConnId(3), alive2("node2"));
    assert_eq!(again.directive, ConnDirective::Keep);
}
