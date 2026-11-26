//! The EPMD daemon state machine: request in, response + directive out.
//!
//! `EpmdDaemon` owns a [`Registry`] and turns a decoded [`Request`] into
//! a [`RequestOutcome`]: the bytes to write back and a [`ConnDirective`]
//! telling the driver what to do with the connection afterwards. It owns
//! no sockets and no clock beyond the injected [`CreationClock`]; the
//! tokio driver does all I/O.
//!
//! The directives encode OTP's connection semantics from
//! `epmd_srv.c::do_request`:
//! - `ALIVE2_REQ` accepted -> `Keep` (OTP sets `s->keep`, `:841`): hold
//!   the connection open; its close unregisters the node.
//! - `ALIVE2_REQ` refused / `PORT2_REQ` / `NAMES_REQ` -> `Close`: a
//!   one-shot transaction; OTP closes after replying.
//! - `KILL_REQ` -> `StopDaemon` when no nodes are registered (OTP only
//!   honours kill with an empty table unless `brutal_kill`, `:1018-1037`);
//!   otherwise refuse with `b"NO"` and `Close`. OTP exits the process
//!   there, so nothing can register afterwards; the daemon commits
//!   `stopping` under the same lock that observed the empty table, and
//!   registrations that raced past the kill are refused.
//! - `STOP_REQ` -> reply, plus drop the named node and close its
//!   connection (`:1060-1073`).

use std::time::Duration;

use crate::host::registry::{ConnId, CreationClock, RegisterOutcome, Registry};
use crate::host::request::{Alive2Req, Request};
use crate::host::response;

/// What the driver should do with the requesting connection after writing
/// the response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnDirective {
    /// Keep the connection open. Its eventual close unregisters the node
    /// it registered. Applies to an accepted `ALIVE2_REQ`.
    Keep,
    /// Close this connection after writing the response (one-shot
    /// transactions, and a refused registration).
    Close,
    /// Close this connection *and* close the connection identified by the
    /// payload (a `STOP_REQ` that force-unregistered a node closes that
    /// node's own connection, mirroring `conn_close_fd`,
    /// `epmd_srv.c:1071`).
    CloseAlso(ConnId),
    /// The whole daemon should terminate after writing the response
    /// (an honoured `KILL_REQ`).
    StopDaemon,
}

/// The result of handling one request: bytes to write (if any) plus the
/// connection directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOutcome {
    /// Bytes to write back to the requester. `None` directs the driver
    /// to close without a reply.
    pub reply: Option<Vec<u8>>,
    /// What to do with the connection.
    pub directive: ConnDirective,
}

/// The EPMD daemon, parameterised over a creation clock.
#[derive(Debug)]
pub struct EpmdDaemon<C: CreationClock> {
    registry: Registry<C>,
    /// The TCP port the daemon itself listens on, echoed in `NAMES_RESP`
    /// (`epmd_srv.c:917`). Conventionally 4369.
    listen_port: u16,
    /// Set when an honoured `KILL_REQ` commits the daemon to shutdown.
    /// OTP exits its process at that point (`epmd_srv.c:1036`), so the
    /// observable contract is "no registration is ever admitted past an
    /// accepted kill"; this flag enforces it under the same lock that
    /// observed the empty table.
    stopping: bool,
}

impl<C: CreationClock> EpmdDaemon<C> {
    /// Build a daemon listening (logically) on `listen_port`, with an
    /// empty registry driven by `clock`.
    pub fn new(listen_port: u16, clock: C) -> Self {
        Self {
            registry: Registry::new(clock),
            listen_port,
            stopping: false,
        }
    }

    /// Borrow the registry (for inspection / NAMES rendering in tests).
    pub fn registry(&self) -> &Registry<C> {
        &self.registry
    }

    /// Handle a decoded request from connection `conn`.
    ///
    /// A directly constructed registration with a name or extra field
    /// exceeding its 16-bit wire length is closed without a reply.
    pub fn handle(&mut self, conn: ConnId, request: Request) -> RequestOutcome {
        match request {
            Request::Alive2(req) => self.handle_alive2(conn, req),
            Request::PortPlease2 { name } => self.handle_port_please2(&name),
            Request::Names => self.handle_names(),
            Request::Kill => self.handle_kill(),
            Request::Stop { name } => self.handle_stop(&name),
        }
    }

    /// Notify the daemon that connection `conn` closed. Drops any node
    /// bound to it (the connection-liveness model) and retires its
    /// creation history. The dropped names are not reported; inspect
    /// [`EpmdDaemon::registry`] to observe the table.
    pub fn connection_closed(&mut self, conn: ConnId) {
        self.registry.retire_connection(conn)
    }

    fn handle_alive2(&mut self, conn: ConnId, req: Alive2Req) -> RequestOutcome {
        let Alive2Req {
            name,
            port,
            node_type,
            protocol,
            highest_version,
            lowest_version,
            extra,
        } = req;

        // Past an accepted kill the daemon is committed to shutdown, so
        // the registration is dropped without a reply: OTP's daemon is
        // already gone by then (`epmd_srv.c:1036`), and its clients see
        // a closed connection, not a wire refusal.
        if self.stopping
            || name.len() > usize::from(u16::MAX)
            || extra.len() > usize::from(u16::MAX)
        {
            return RequestOutcome {
                reply: None,
                directive: ConnDirective::Close,
            };
        }

        let (result, creation, directive) = match self.registry.register(
            &name,
            port,
            node_type,
            protocol,
            highest_version,
            lowest_version,
            extra,
            conn,
        ) {
            RegisterOutcome::Accepted { creation } => (0, creation, ConnDirective::Keep),
            RegisterOutcome::NameInUse => (1, 99, ConnDirective::Close),
        };
        let reply = response::encode_alive2_resp(result, creation, highest_version)
            .expect("registry creation and refusal value fit the selected reply version");
        RequestOutcome {
            reply: Some(reply),
            directive,
        }
    }

    fn handle_port_please2(&self, name: &str) -> RequestOutcome {
        let reply = match self.registry.lookup(name) {
            Some(rec) => response::encode_port2_resp_found(rec, name)
                .expect("registration bounds both PORT2 field lengths"),
            None => response::encode_port2_resp_not_found(),
        };
        RequestOutcome {
            reply: Some(reply),
            directive: ConnDirective::Close,
        }
    }

    fn handle_names(&self) -> RequestOutcome {
        let entries: Vec<(&str, u16)> = self
            .registry
            .iter()
            .map(|(name, rec)| (name, rec.port))
            .collect();
        let reply = response::encode_names_resp(self.listen_port, entries);
        RequestOutcome {
            reply: Some(reply),
            directive: ConnDirective::Close,
        }
    }

    /// `KILL_REQ`: OTP honours it only when no nodes are registered (and
    /// always under `brutal_kill`, which we do not model; a relaxed
    /// command-check mode is out of scope). With nodes present it replies
    /// `b"NO"`; with an empty table it replies `b"OK"`, commits `stopping`
    /// under this lock, and directs the driver to stop.
    ///
    /// Reference: `epmd_srv.c:1018-1037`.
    fn handle_kill(&mut self) -> RequestOutcome {
        if self.registry.is_empty() {
            self.stopping = true;
            RequestOutcome {
                reply: Some(b"OK".to_vec()),
                directive: ConnDirective::StopDaemon,
            }
        } else {
            RequestOutcome {
                reply: Some(b"NO".to_vec()),
                directive: ConnDirective::Close,
            }
        }
    }

    /// `STOP_REQ`: force-unregister the named node. If it existed, reply
    /// `b"STOPPED"` and close both this connection and the stopped node's
    /// connection; otherwise reply `b"NOEXIST"`.
    ///
    /// Reference: `epmd_srv.c:1060-1082`.
    fn handle_stop(&mut self, name: &str) -> RequestOutcome {
        match self.registry.unregister_by_name(name) {
            Some(node_conn) => RequestOutcome {
                reply: Some(response::encode_stop_resp_stopped()),
                directive: ConnDirective::CloseAlso(node_conn),
            },
            None => RequestOutcome {
                reply: Some(response::encode_stop_resp_noexist()),
                directive: ConnDirective::Close,
            },
        }
    }
}

/// The TCP port a stock EPMD daemon listens on (`epmd.h:ERLANG_EPMD_PORT`
/// = 4369).
pub const EPMD_PORT: u16 = 4369;

/// How long a connection the daemon has *not* asked to keep may sit idle
/// before the driver closes it.
///
/// OTP's epmd closes any connection whose `keep` flag is false once its
/// last activity is older than `g->packet_timeout`
/// (`epmd_srv.c::main_loop`, the `keep == EPMD_FALSE` arm of the
/// connection sweep). `packet_timeout` defaults to `CLOSE_TIMEOUT`, 60
/// seconds (`epmd_int.h`), and is overridable with
/// `epmd -packet_timeout Seconds`. A registered node's connection carries
/// `keep` and is never swept -- staying idle *is* the registration.
///
/// The sans-io daemon owns no timers; this is the value drivers honour.
/// [`ConnDirective::Keep`] is the `keep` flag: a connection that has been
/// kept is exempt.
pub const PACKET_TIMEOUT: Duration = Duration::from_secs(60);
