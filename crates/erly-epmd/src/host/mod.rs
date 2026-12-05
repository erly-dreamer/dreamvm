//! Sans-io server-side state machine for the Erlang Port Mapper Daemon
//! (EPMD) protocol.
//!
//! Answer the EPMD requests a BEAM node sends when it registers itself,
//! looks up another node, lists the table, or asks the daemon to stop.
//! The daemon owns a registration table and the reply codec; you feed
//! it decoded requests and connection-close events, and it returns reply
//! bytes plus a directive telling you what to do with the connection.
//!
//! ## Quick start
//!
//! ```rust
//! use erly_epmd::{NodeType, Protocol};
//! use erly_epmd::host::{
//!     Alive2Req, ConnDirective, ConnId, CreationClock, EpmdDaemon, Request,
//! };
//!
//! struct FixedClock(u32);
//! impl CreationClock for FixedClock {
//!     fn seed(&mut self) -> u32 { self.0 }
//! }
//!
//! let mut daemon = EpmdDaemon::new(4369, FixedClock(100));
//!
//! // Register a node from connection 1.
//! let outcome = daemon.handle(ConnId(1), Request::Alive2(Alive2Req {
//!     name: "alice".to_owned(),
//!     port: 9100,
//!     node_type: NodeType::Normal,
//!     protocol: Protocol::TcpIpv4,
//!     highest_version: 6,
//!     lowest_version: 6,
//!     extra: Vec::new(),
//! }));
//! assert_eq!(outcome.directive, ConnDirective::Keep);
//!
//! // Look up the node from a one-shot connection.
//! let outcome = daemon.handle(ConnId(2), Request::PortPlease2 {
//!     name: "alice".to_owned(),
//! });
//! assert!(outcome.reply.is_some());
//! assert_eq!(outcome.directive, ConnDirective::Close);
//!
//! // Closing connection 1 unregisters the node.
//! daemon.connection_closed(ConnId(1));
//! assert!(daemon.registry().lookup("alice").is_none());
//! ```
//!
//! ## Background
//!
//! EPMD is the Erlang Port Mapper Daemon. Every Erlang node registers
//! with a local EPMD on startup, telling it the node name, listen port,
//! and distribution-protocol version. When one node wants to talk to
//! another, it asks EPMD for the target's port, the same role DNS plays
//! for hostnames but for Erlang node names. A node stays registered for
//! as long as its registration TCP connection stays open; closing that
//! connection unregisters the node.
//!
//! **Sans-io** means this module takes decoded requests in and gives
//! reply bytes out, with no socket, no runtime, and no internal
//! threads. Your code accepts connections, reads frames, feeds the
//! daemon, and writes replies. The benefit is runtime neutrality: the
//! same daemon works under blocking I/O, tokio, or any custom runtime.
//!
//! ## Main types
//!
//! - [`EpmdDaemon`] - the daemon state machine. Construct with
//!   [`EpmdDaemon::new`], drive with [`EpmdDaemon::handle`] and
//!   [`EpmdDaemon::connection_closed`].
//! - [`Request`] / [`Alive2Req`] - decoded EPMD requests. Build
//!   directly or parse wire bytes with [`decode_request`].
//! - [`ConnDirective`] - what to do with the requesting connection
//!   after writing the reply (keep open, close, close another
//!   connection, stop the daemon).
//! - [`Registry`] / [`NodeRecord`] - the registration table and a
//!   single registered node's stored data.
//! - [`CreationClock`] - trait supplying the seed for a new node's
//!   creation counter. Inject a wall-clock in production, a fixed
//!   value in tests.
//! - [`RequestError`] - typed errors for malformed request frames.
//!
//! ## Related crates
//!
//! - [`crate`] - the client-side codec. Encodes requests and decodes
//!   responses; this daemon is its server-side counterpart.
//! - [`crate::tokio::EpmdHost`] (`features = ["host", "tokio"]`) -
//!   ready-made tokio driver that accepts TCP connections, frames
//!   requests, and drives this daemon.
//!
//! ## Runtime stance
//!
//! Sans-io: no sockets, no timers, no runtime. The only injected
//! dependency is [`CreationClock`]. The daemon does not do length-prefix
//! framing; the driver strips the 2-byte prefix before calling
//! [`decode_request`]. Responses carry no length prefix either; the
//! daemon writes reply bytes directly, matching OTP's `epmd_srv`.

mod daemon;
mod error;
mod registry;
mod request;
mod response;

// The wire vocabulary this module's own surface hands back.
pub use crate::{NameLimitKind, NodeType, Protocol};

pub use daemon::{ConnDirective, EPMD_PORT, EpmdDaemon, PACKET_TIMEOUT, RequestOutcome};
pub use error::RequestError;
pub use registry::{ConnId, CreationClock, NodeRecord, RegisterOutcome, Registry};
pub use request::{Alive2Req, MAX_REQUEST_BODY, Request, decode_request};
pub use response::{
    encode_alive2_resp, encode_names_resp, encode_port2_resp_found, encode_port2_resp_not_found,
    encode_stop_resp_noexist, encode_stop_resp_stopped,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NameLimitKind, NodeType, PortResponse, Protocol, RegisterRequest, decode_names_response,
        decode_port_response, decode_register_response, encode_names, encode_port_please,
        encode_register,
    };

    /// Deterministic creation clock for tests: hands out a fixed seed so
    /// assertions on the creation value are stable.
    struct FixedClock(u32);
    impl CreationClock for FixedClock {
        fn seed(&mut self) -> u32 {
            self.0
        }
    }

    /// Strip the 2-byte length prefix the client encoders prepend; the
    /// daemon decoder works on the request body (the driver does framing).
    fn body(frame: &[u8]) -> &[u8] {
        &frame[2..]
    }

    fn alive2_body_with(name: &[u8], extra: &[u8], node_type: u8, protocol: u8) -> Vec<u8> {
        let mut body = vec![crate::tags::ALIVE2_REQ];
        body.extend_from_slice(&9100u16.to_be_bytes());
        body.push(node_type);
        body.push(protocol);
        body.extend_from_slice(&6u16.to_be_bytes());
        body.extend_from_slice(&6u16.to_be_bytes());
        body.extend_from_slice(&(name.len() as u16).to_be_bytes());
        body.extend_from_slice(name);
        body.extend_from_slice(&(extra.len() as u16).to_be_bytes());
        body.extend_from_slice(extra);
        body
    }

    fn alive2_body(name: &[u8], extra: &[u8]) -> Vec<u8> {
        alive2_body_with(name, extra, NodeType::Normal as u8, Protocol::TcpIpv4 as u8)
    }

    fn port2_body(name: &[u8]) -> Vec<u8> {
        let mut body = vec![crate::tags::PORT2_REQ];
        body.extend_from_slice(name);
        body
    }

    fn stop_body(name: &[u8]) -> Vec<u8> {
        let mut body = vec![crate::tags::STOP_REQ];
        body.extend_from_slice(name);
        body
    }

    /// The headline round-trip, end to end through this crate's client
    /// and daemon codecs: the client encodes a registration, the daemon
    /// registers it and the client decodes the daemon's reply; the client
    /// looks the node up via PORT_PLEASE2 and the daemon answers with the
    /// registered port; NAMES lists it; then the connection closes and the
    /// node is gone. The lookup match asserts the selected fields most
    /// load-bearing for routing (port, name); sibling tests below pin the
    /// remaining response fields, and the committed epmd_oracle suite
    /// pins the client codec against captured OTP bytes.
    #[test]
    fn register_lookup_names_then_connection_close_drops_it() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let conn = ConnId(1);

        // --- REGISTER: client encodes ALIVE2_REQ, daemon handles it. ---
        let reg_frame = encode_register(&RegisterRequest::new("alice".to_owned(), 9100)).unwrap();
        let req = decode_request(body(&reg_frame)).unwrap();
        let outcome = daemon.handle(conn, req);
        assert_eq!(
            outcome.directive,
            ConnDirective::Keep,
            "accepted registration keeps the connection open"
        );
        // The CLIENT decodes the daemon's ALIVE2_X_RESP.
        let reg_resp =
            decode_register_response(&outcome.reply.expect("registration replies")).unwrap();
        assert!(reg_resp.accepted(), "registration accepted");
        // version-6 node -> creation floored at 4; seed 100 bumps to 101.
        assert_eq!(reg_resp.creation, 101);

        // --- PORT_PLEASE2: client encodes lookup, daemon answers port. ---
        let port_frame = encode_port_please("alice").unwrap();
        let req = decode_request(body(&port_frame)).unwrap();
        let outcome = daemon.handle(ConnId(2), req);
        assert_eq!(outcome.directive, ConnDirective::Close);
        match decode_port_response(&outcome.reply.unwrap()).unwrap() {
            PortResponse::Found(reg) => {
                assert_eq!(reg.port, 9100);
                assert_eq!(reg.name, "alice");
            }
            PortResponse::NotFound { .. } => panic!("expected the node to be found"),
        }

        // --- NAMES: daemon lists the registered node. ---
        let names_frame = encode_names();
        let req = decode_request(body(&names_frame)).unwrap();
        let outcome = daemon.handle(ConnId(3), req);
        let names = decode_names_response(&outcome.reply.unwrap()).unwrap();
        assert_eq!(names.epmd_port, u32::from(EPMD_PORT));
        assert_eq!(names.entries.len(), 1);
        assert_eq!(names.entries[0].name, "alice");
        assert_eq!(names.entries[0].port, 9100);

        // --- CONNECTION CLOSE: the registration is bound to `conn`. ---
        daemon.connection_closed(conn);
        assert!(daemon.registry().lookup("alice").is_none());

        // Now a lookup misses.
        let port_frame = encode_port_please("alice").unwrap();
        let req = decode_request(body(&port_frame)).unwrap();
        let outcome = daemon.handle(ConnId(4), req);
        match decode_port_response(&outcome.reply.unwrap()).unwrap() {
            PortResponse::NotFound { result } => assert_eq!(result, 1),
            PortResponse::Found(_) => panic!("node should be gone after connection close"),
        }
        assert!(daemon.registry().is_empty());
    }

    #[test]
    fn register_with_hidden_node_and_extra_is_echoed_in_port2_resp() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let req = RegisterRequest {
            node_type: NodeType::Hidden,
            extra: vec![0xDE, 0xAD],
            ..RegisterRequest::new("hidden", 9101)
        };
        let reg_frame = encode_register(&req).unwrap();
        let outcome = daemon.handle(ConnId(1), decode_request(body(&reg_frame)).unwrap());
        assert_eq!(outcome.directive, ConnDirective::Keep);

        let port_frame = encode_port_please("hidden").unwrap();
        let outcome = daemon.handle(ConnId(2), decode_request(body(&port_frame)).unwrap());
        match decode_port_response(&outcome.reply.unwrap()).unwrap() {
            PortResponse::Found(reg) => {
                assert_eq!(reg.port, 9101);
                assert_eq!(reg.node_type, NodeType::Hidden);
                assert_eq!(reg.protocol, Protocol::TcpIpv4);
                assert_eq!(reg.extra, vec![0xDE, 0xAD]);
            }
            PortResponse::NotFound { .. } => panic!("expected hidden node to be found"),
        }
    }

    #[test]
    fn names_response_encodes_multiple_entries() {
        let reply = encode_names_resp(EPMD_PORT, [("alice", 9100), ("bob", 9101)]);
        let names = decode_names_response(&reply).unwrap();

        assert_eq!(names.epmd_port, u32::from(EPMD_PORT));
        assert_eq!(names.entries.len(), 2);
        assert_eq!(names.entries[0].name, "alice");
        assert_eq!(names.entries[0].port, 9100);
        assert_eq!(names.entries[1].name, "bob");
        assert_eq!(names.entries[1].port, 9101);
    }

    #[test]
    fn names_response_is_empty_when_registry_is_empty() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let names_frame = encode_names();
        let outcome = daemon.handle(ConnId(1), decode_request(body(&names_frame)).unwrap());
        let names = decode_names_response(&outcome.reply.unwrap()).unwrap();

        assert_eq!(outcome.directive, ConnDirective::Close);
        assert_eq!(names.epmd_port, u32::from(EPMD_PORT));
        assert!(names.entries.is_empty());
    }

    #[test]
    fn duplicate_name_is_refused_and_closes() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(50));
        let reg = encode_register(&RegisterRequest::new("dup".to_owned(), 1)).unwrap();
        let first = daemon.handle(ConnId(1), decode_request(body(&reg)).unwrap());
        assert_eq!(first.directive, ConnDirective::Keep);

        // Second registration of the same name, different connection.
        let reg2 = encode_register(&RegisterRequest::new("dup".to_owned(), 2)).unwrap();
        let second = daemon.handle(ConnId(2), decode_request(body(&reg2)).unwrap());
        assert_eq!(
            second.directive,
            ConnDirective::Close,
            "a refused registration does not keep the connection"
        );
        let resp = decode_register_response(&second.reply.unwrap()).unwrap();
        assert!(!resp.accepted(), "duplicate name is refused");
        assert_eq!(resp.raw_result, 1, "refusal carries the raw result byte 1");
        assert_eq!(resp.creation, 99, "OTP sends creation=99 on refusal");
        // The original registration is untouched.
        assert_eq!(daemon.registry().lookup("dup").unwrap().port, 1);
    }

    #[test]
    fn re_registration_after_close_bumps_creation() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let reg = encode_register(&RegisterRequest::new("rejoin".to_owned(), 1)).unwrap();
        let first = daemon.handle(ConnId(1), decode_request(body(&reg)).unwrap());
        let c1 = decode_register_response(&first.reply.unwrap())
            .unwrap()
            .creation;
        assert_eq!(c1, 101); // seed 100, bumped once

        daemon.connection_closed(ConnId(1));

        // Re-register: resumes from the last counter (101) and bumps again.
        let reg2 = encode_register(&RegisterRequest::new("rejoin".to_owned(), 1)).unwrap();
        let second = daemon.handle(ConnId(2), decode_request(body(&reg2)).unwrap());
        let c2 = decode_register_response(&second.reply.unwrap())
            .unwrap()
            .creation;
        assert_eq!(c2, 102, "re-registration bumps the creation counter");
    }

    #[test]
    fn legacy_low_version_node_gets_alive2_resp_and_small_creation() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        // A node advertising highest_version 5 -> legacy ALIVE2_RESP,
        // creation in 1..3.
        let req = RegisterRequest {
            highest_version: 5,
            lowest_version: 5,
            ..RegisterRequest::new("old".to_owned(), 7)
        };
        let frame = encode_register(&req).unwrap();
        let outcome = daemon.handle(ConnId(1), decode_request(body(&frame)).unwrap());
        let reply = outcome.reply.unwrap();
        // Legacy reply is 4 bytes; the client decoder accepts both tags.
        assert_eq!(reply.len(), 4);
        let resp = decode_register_response(&reply).unwrap();
        assert!(resp.accepted());
        // counter 101 -> 101 % 3 + 1 = 3.
        assert_eq!(resp.creation, 3);
    }

    #[test]
    fn kill_refused_when_nodes_present_honoured_when_empty() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let reg = encode_register(&RegisterRequest::new("n".to_owned(), 1)).unwrap();
        daemon.handle(ConnId(1), decode_request(body(&reg)).unwrap());

        // KILL with a node registered -> refused.
        let outcome = daemon.handle(ConnId(2), Request::Kill);
        assert_eq!(outcome.reply.as_deref(), Some(&b"NO"[..]));
        assert_eq!(outcome.directive, ConnDirective::Close);

        // Drop the node, then KILL with an empty table -> honoured.
        daemon.connection_closed(ConnId(1));
        let outcome = daemon.handle(ConnId(3), Request::Kill);
        assert_eq!(outcome.reply.as_deref(), Some(&b"OK"[..]));
        assert_eq!(outcome.directive, ConnDirective::StopDaemon);
    }

    #[test]
    fn stop_unregisters_and_closes_the_nodes_connection() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let reg = encode_register(&RegisterRequest::new("victim".to_owned(), 5)).unwrap();
        daemon.handle(ConnId(7), decode_request(body(&reg)).unwrap());

        // STOP a registered node from a different connection.
        let outcome = daemon.handle(
            ConnId(8),
            Request::Stop {
                name: "victim".to_owned(),
            },
        );
        assert_eq!(outcome.reply.as_deref(), Some(&b"STOPPED"[..]));
        assert_eq!(
            outcome.directive,
            ConnDirective::CloseAlso(ConnId(7)),
            "STOP closes the stopped node's own connection"
        );
        assert!(daemon.registry().lookup("victim").is_none());

        // STOP a name that does not exist -> NOEXIST.
        let outcome = daemon.handle(
            ConnId(9),
            Request::Stop {
                name: "ghost".to_owned(),
            },
        );
        assert_eq!(outcome.reply.as_deref(), Some(&b"NOEXIST"[..]));
        assert_eq!(outcome.directive, ConnDirective::Close);
    }

    #[test]
    fn drop_connection_removes_all_matching_nodes_and_ignores_empty_connections() {
        let mut registry = Registry::new(FixedClock(10));
        assert!(registry.drop_connection(ConnId(99)).is_empty());

        assert_eq!(
            registry.register(
                "a",
                1,
                NodeType::Normal,
                Protocol::TcpIpv4,
                6,
                6,
                Vec::new(),
                ConnId(1)
            ),
            RegisterOutcome::Accepted { creation: 11 }
        );
        registry.register(
            "b",
            2,
            NodeType::Hidden,
            Protocol::TcpIpv4,
            6,
            6,
            Vec::new(),
            ConnId(1),
        );
        registry.register(
            "c",
            3,
            NodeType::Normal,
            Protocol::TcpIpv4,
            6,
            6,
            Vec::new(),
            ConnId(2),
        );

        let mut dropped = registry.drop_connection(ConnId(1));
        dropped.sort();

        assert_eq!(dropped, vec!["a".to_owned(), "b".to_owned()]);
        assert!(registry.lookup("a").is_none());
        assert!(registry.lookup("b").is_none());
        assert_eq!(registry.lookup("c").unwrap().port, 3);
        assert!(registry.drop_connection(ConnId(99)).is_empty());
    }

    #[test]
    fn retire_connection_matches_drop_connection_without_the_name_list() {
        let mut registry = Registry::new(FixedClock(10));
        for (name, conn) in [("a", 1u64), ("b", 1), ("c", 2)] {
            registry.register(
                name,
                1,
                NodeType::Normal,
                Protocol::TcpIpv4,
                6,
                6,
                Vec::new(),
                ConnId(conn),
            );
        }
        registry.retire_connection(ConnId(1));
        assert!(registry.lookup("a").is_none());
        assert!(registry.lookup("b").is_none());
        assert!(registry.lookup("c").is_some());
        // The retired names keep their creation history for re-registration.
        assert_eq!(
            registry.register(
                "a",
                1,
                NodeType::Normal,
                Protocol::TcpIpv4,
                6,
                6,
                Vec::new(),
                ConnId(3)
            ),
            RegisterOutcome::Accepted { creation: 12 }
        );
    }

    /// Creation clock that advances on every seed, so distinct fresh names get
    /// distinct counters (unlike `FixedClock`, which always returns the same).
    struct AdvancingClock(u32);
    impl CreationClock for AdvancingClock {
        fn seed(&mut self) -> u32 {
            let v = self.0;
            self.0 = v.wrapping_add(1);
            v
        }
    }

    #[test]
    fn retirement_evicts_oldest_departed_history_at_capacity() {
        const DEPARTED_CAPACITY: usize = 1000;
        for mode in 0..3u8 {
            let mut registry = Registry::new(AdvancingClock(1000));
            let admit = |registry: &mut Registry<AdvancingClock>, name: &str, conn| {
                registry.register(
                    name,
                    1,
                    NodeType::Normal,
                    Protocol::TcpIpv4,
                    6,
                    6,
                    Vec::new(),
                    conn,
                )
            };
            // Admit all names before retirement so admission cannot enforce
            // the history limit on behalf of either cleanup path.
            for i in 0..=DEPARTED_CAPACITY {
                admit(&mut registry, &format!("n{i}"), ConnId(i as u64));
            }
            for i in 0..=DEPARTED_CAPACITY {
                match mode {
                    0 => {
                        registry.unregister_by_name(&format!("n{i}"));
                    }
                    1 => {
                        registry.drop_connection(ConnId(i as u64));
                    }
                    _ => {
                        registry.retire_connection(ConnId(i as u64));
                    }
                }
            }
            assert_eq!(
                admit(&mut registry, "n0", ConnId(0)),
                RegisterOutcome::Accepted { creation: 2002 },
            );
        }
    }

    #[test]
    fn typed_daemon_refuses_unrepresentable_registration_fields() {
        let mut daemon = EpmdDaemon::new(EPMD_PORT, FixedClock(100));
        let max = usize::from(u16::MAX);
        for (name, extra) in [
            ("x".repeat(max + 1), Vec::new()),
            ("x".to_owned(), vec![0; max + 1]),
        ] {
            let conn = ConnId(1);
            let outcome = daemon.handle(
                conn,
                Request::Alive2(Alive2Req {
                    name: name.clone(),
                    port: 1234,
                    node_type: NodeType::Normal,
                    protocol: Protocol::TcpIpv4,
                    highest_version: 6,
                    lowest_version: 6,
                    extra,
                }),
            );
            assert_eq!(outcome.directive, ConnDirective::Close);
            assert_eq!(outcome.reply, None);
            assert!(daemon.registry().lookup(&name).is_none());
        }
    }

    #[test]
    fn public_response_encoders_check_wire_widths() {
        let max = usize::from(u16::MAX);
        assert!(encode_alive2_resp(0, u32::from(u16::MAX) + 1, 5).is_err());
        let legacy = encode_alive2_resp(0, u32::from(u16::MAX), 5).unwrap();
        assert_eq!(
            decode_register_response(&legacy).unwrap().creation,
            u32::from(u16::MAX)
        );
        let modern = encode_alive2_resp(0, u32::MAX, 6).unwrap();
        assert_eq!(
            decode_register_response(&modern).unwrap().creation,
            u32::MAX
        );

        let mut record = NodeRecord {
            port: 1234,
            node_type: NodeType::Normal,
            protocol: Protocol::TcpIpv4,
            highest_version: 6,
            lowest_version: 6,
            extra: vec![0; max],
            creation: 4,
            conn: ConnId(1),
        };
        let name = "x".repeat(max);
        let reply = encode_port2_resp_found(&record, &name).unwrap();
        assert_eq!(reply.len(), 14 + 2 * max);
        assert!(matches!(
            encode_port2_resp_found(&record, &"x".repeat(max + 1)),
            Err(crate::EpmdError::NameLengthExceeded { .. })
        ));
        record.extra.push(0);
        assert!(matches!(
            encode_port2_resp_found(&record, &name),
            Err(crate::EpmdError::ExtraLengthExceeded { .. })
        ));
    }

    #[test]
    fn creation_history_is_bounded_and_evicts_oldest_departed() {
        let mut registry = Registry::new(AdvancingClock(1000));

        // Fill the departed FIFO to capacity: each name registers fresh
        // (distinct advancing seeds -> distinct counters), then departs.
        for i in 0..1000 {
            let name = format!("n{i}");
            let RegisterOutcome::Accepted { creation } = registry.register(
                &name,
                1,
                NodeType::Normal,
                Protocol::TcpIpv4,
                6,
                6,
                Vec::new(),
                ConnId(i as u64),
            ) else {
                panic!("register {name} should be accepted");
            };
            assert_eq!(
                creation,
                1001 + i as u32,
                "fresh seed {i} bumps to a distinct counter"
            );
            registry.unregister_by_name(&name);
        }

        // With the departed history full, retiring newborn evicts n0.
        assert!(matches!(
            registry.register(
                "newborn",
                1,
                NodeType::Normal,
                Protocol::TcpIpv4,
                6,
                6,
                Vec::new(),
                ConnId(1000),
            ),
            RegisterOutcome::Accepted { .. }
        ));
        assert_eq!(registry.unregister_by_name("newborn"), Some(ConnId(1000)));

        // n0 was evicted: re-registration re-seeds (the next advancing seed is
        // 2001, so the bumped counter is 2002) rather than bumping from its old
        // counter (1001 -> 1002).
        let RegisterOutcome::Accepted {
            creation: n0_creation,
        } = registry.register(
            "n0",
            1,
            NodeType::Normal,
            Protocol::TcpIpv4,
            6,
            6,
            Vec::new(),
            ConnId(1001),
        )
        else {
            panic!("n0 re-register should be accepted");
        };
        assert_eq!(
            n0_creation, 2002,
            "evicted n0 re-seeds instead of bumping from 1001"
        );

        // Only one departure exceeded capacity. Both surviving names
        // advance their retained counters when they register again.
        for (name, creation, conn) in [("n1", 1003, 1002), ("n999", 2001, 1003)] {
            assert_eq!(
                registry.register(
                    name,
                    1,
                    NodeType::Normal,
                    Protocol::TcpIpv4,
                    6,
                    6,
                    Vec::new(),
                    ConnId(conn),
                ),
                RegisterOutcome::Accepted { creation },
            );
        }
    }

    #[test]
    fn unknown_tag_and_truncated_frames_are_typed_errors() {
        assert_eq!(decode_request(&[]).unwrap_err(), RequestError::Empty);
        assert_eq!(
            decode_request(&[0xFF]).unwrap_err(),
            RequestError::UnknownTag { tag: 0xFF }
        );
        // ALIVE2_REQ with a body too short for even a 1-char name.
        let mut short = vec![crate::tags::ALIVE2_REQ];
        short.extend_from_slice(&[0u8; 12]);
        assert!(matches!(
            decode_request(&short).unwrap_err(),
            RequestError::Truncated { .. }
        ));
    }

    #[test]
    fn decode_port_please2_rejects_empty_nul_bad_utf8_and_long_names() {
        let port2_max_name = "\u{00E9}".repeat(254);
        assert_eq!(
            decode_request(&port2_body(port2_max_name.as_bytes())).unwrap(),
            Request::PortPlease2 {
                name: port2_max_name
            }
        );
        // A bare tag, and a tag plus a stripped trailing NUL, both
        // normalize to an empty name: `got` reports the normalized
        // extent (1) so it does not equal `needed`.
        assert_eq!(
            decode_request(&port2_body(&[])).unwrap_err(),
            RequestError::Truncated {
                tag: crate::tags::PORT2_REQ,
                needed: 2,
                got: 1
            }
        );
        assert_eq!(
            decode_request(&port2_body(&[0])).unwrap_err(),
            RequestError::Truncated {
                tag: crate::tags::PORT2_REQ,
                needed: 2,
                got: 1
            }
        );
        assert_eq!(
            decode_request(&port2_body(b"a\0b")).unwrap_err(),
            RequestError::NameContainsNul { position: 1 }
        );
        assert_eq!(
            decode_request(&port2_body(&[0xFF])).unwrap_err(),
            RequestError::BadUtf8InName
        );
        let port2_too_long_name = "\u{00E9}".repeat(255);
        assert_eq!(
            decode_request(&port2_body(port2_too_long_name.as_bytes())).unwrap_err(),
            RequestError::NameLengthExceeded {
                kind: NameLimitKind::Chars,
                len: 255,
                max: 254
            }
        );
    }

    #[test]
    fn decode_stop_req_rejects_empty_and_bad_utf8_but_treats_nul_as_terminator() {
        // Both empty-name shapes report the normalized extent (1).
        assert_eq!(
            decode_request(&stop_body(&[])).unwrap_err(),
            RequestError::Truncated {
                tag: crate::tags::STOP_REQ,
                needed: 2,
                got: 1
            }
        );
        assert_eq!(
            decode_request(&stop_body(&[0])).unwrap_err(),
            RequestError::Truncated {
                tag: crate::tags::STOP_REQ,
                needed: 2,
                got: 1
            }
        );
        assert_eq!(
            decode_request(&stop_body(&[0xFF])).unwrap_err(),
            RequestError::BadUtf8InName
        );
        assert_eq!(
            decode_request(&stop_body(b"victim\0ignored")).unwrap(),
            Request::Stop {
                name: "victim".to_owned()
            }
        );
    }

    #[test]
    fn decode_alive2_req_rejects_malformed_name_extra_and_discriminators() {
        let max_name = "\u{1F600}".repeat(255);
        assert!(matches!(
            decode_request(&alive2_body(max_name.as_bytes(), &[])).unwrap(),
            Request::Alive2(Alive2Req { name, .. }) if name == max_name
        ));

        assert_eq!(
            decode_request(&alive2_body(b"a\0b", &[])).unwrap_err(),
            RequestError::NameContainsNul { position: 1 }
        );
        assert_eq!(
            decode_request(&alive2_body(&[0xFF], &[])).unwrap_err(),
            RequestError::BadUtf8InName
        );
        assert_eq!(
            decode_request(&alive2_body(&[b'a'; 1021], &[])).unwrap_err(),
            RequestError::NameLengthExceeded {
                kind: NameLimitKind::Bytes,
                len: 1021,
                max: 1020
            }
        );
        assert_eq!(
            decode_request(&alive2_body("\u{00E9}".repeat(256).as_bytes(), &[])).unwrap_err(),
            RequestError::NameLengthExceeded {
                kind: NameLimitKind::Chars,
                len: 256,
                max: 255
            }
        );
        assert_eq!(
            decode_request(&alive2_body(b"ok", &[0; 1021])).unwrap_err(),
            RequestError::ExtraLengthExceeded {
                len: 1021,
                max: 1020
            }
        );

        let mut name_overrun = alive2_body(b"ok", &[]);
        name_overrun[9..11].copy_from_slice(&5u16.to_be_bytes());
        assert_eq!(
            decode_request(&name_overrun).unwrap_err(),
            RequestError::FieldOverrun { field: "name" }
        );

        let mut extra_overrun = alive2_body(b"ok", &[]);
        extra_overrun[13..15].copy_from_slice(&5u16.to_be_bytes());
        assert_eq!(
            decode_request(&extra_overrun).unwrap_err(),
            RequestError::FieldOverrun { field: "extra" }
        );

        assert_eq!(
            decode_request(&alive2_body_with(b"ok", &[], 0xFF, Protocol::TcpIpv4 as u8))
                .unwrap_err(),
            RequestError::UnknownNodeType { value: 0xFF }
        );
        assert_eq!(
            decode_request(&alive2_body_with(b"ok", &[], NodeType::Normal as u8, 0xFF))
                .unwrap_err(),
            RequestError::UnknownProtocol { value: 0xFF }
        );
    }
}
