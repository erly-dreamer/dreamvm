//! The EPMD registration table and creation-counter machinery.
//!
//! A map of live registrations and a bounded FIFO of departed names.
//! A returning name with retained history advances its creation counter,
//! following the same-name reuse path in OTP's `node_reg2`.

use std::collections::{HashMap, VecDeque};

use crate::{NodeType, Protocol};

/// Identifies the live connection a registration is tied to.
///
/// EPMD keeps the TCP connection that sent an `ALIVE2_REQ` open for the
/// node's whole lifetime and unregisters the node when that connection
/// closes (`epmd_srv.c:841` sets `s->keep`, `:615-635` + `:1309`
/// `node_unreg_sock` drop the node on close). The runtime driver assigns
/// a `ConnId` per accepted connection; the core uses it to bind each
/// registration to its connection and to evict on close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnId(pub u64);

/// A registered node, as held in the table and echoed in `PORT2_RESP`.
///
/// Field set mirrors `epmd_srv.c`'s `Node` struct (`epmd_int.h:315-327`,
/// the `struct enode` definition) for the fields that cross the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRecord {
    /// Distribution-protocol listen port.
    pub port: u16,
    /// Node type as registered (`Normal` / `Hidden`).
    pub node_type: NodeType,
    /// Distribution protocol as registered (`TcpIpv4`).
    pub protocol: Protocol,
    /// Highest distribution protocol version the node advertised. Selects
    /// the registration-reply shape (`>= 6` -> `ALIVE2_X_RESP`).
    pub highest_version: u16,
    /// Lowest distribution protocol version the node advertised.
    pub lowest_version: u16,
    /// Free-form extra bytes the node registered (OTP clients send none).
    pub extra: Vec<u8>,
    /// The creation value assigned at registration, per OTP's
    /// `get_creation` (`epmd_srv.c:738-746`).
    pub creation: u32,
    /// The connection this registration is bound to.
    pub conn: ConnId,
}

/// Source of the initial creation counter for a name without history.
///
/// Sans-io: the core takes the seed from this trait so it owns no clock.
/// The tokio driver supplies a wall-clock implementation; tests supply a
/// deterministic one.
pub trait CreationClock {
    /// Return a seed value. The registry increments it and floors the
    /// raw counter at 4; a version-6+ registration observes that raw
    /// counter, a pre-6 legacy registration observes
    /// `counter % 3 + 1` (1..=3). OTP seeds freshly allocated records
    /// from Unix time in seconds. Equal seeds can repeat a creation
    /// after history eviction or daemon restart.
    fn seed(&mut self) -> u32;
}

/// Outcome of attempting to register a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOutcome {
    /// Registration accepted; carries the assigned creation value.
    Accepted {
        /// The creation value to echo in the `ALIVE2_*_RESP`.
        creation: u32,
    },
    /// Registration refused because the name is already registered.
    ///
    /// OTP's `node_reg2` returns `NULL` and the handler replies with
    /// `result = 1` and `creation = 99` (`epmd_srv.c:819-820`).
    NameInUse,
}

/// The registration table plus creation-counter history.
///
/// Generic over a [`CreationClock`] so the core stays sans-io: no
/// `SystemTime`, no `Instant`, no runtime.
#[derive(Debug)]
pub struct Registry<C: CreationClock> {
    nodes: HashMap<String, NodeRecord>,
    /// Last creation value seen for each name, kept so a re-registration
    /// of a departed name bumps from where it left off
    /// (`bump_creation` on the reused slot, `epmd_srv.c:1447`).
    last_creation: HashMap<String, u32>,
    /// Departure order for eviction from `last_creation`.
    departed: VecDeque<String>,
    clock: C,
}

/// Cap on retained creation-counter history for departed node names.
///
/// At capacity, adding a departure evicts the oldest departed name.
const MAX_DEPARTED_NAMES: usize = 1000;

impl<C: CreationClock> Registry<C> {
    /// Create an empty registry driven by the given creation clock.
    pub fn new(clock: C) -> Self {
        Self {
            nodes: HashMap::new(),
            last_creation: HashMap::new(),
            departed: VecDeque::new(),
            clock,
        }
    }

    /// Number of currently-registered nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the registry holds no registrations.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Look up a node by name.
    pub fn lookup(&self, name: &str) -> Option<&NodeRecord> {
        self.nodes.get(name)
    }

    /// Iterate over registered `(name, record)` pairs. Order is
    /// unspecified (OTP walks a linked list; `NAMES_RESP` callers do
    /// not depend on order).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &NodeRecord)> {
        self.nodes.iter().map(|(n, r)| (n.as_str(), r))
    }

    /// Register a node, assigning a creation value per OTP's policy.
    ///
    /// Refuses a name that is already registered (OTP `node_reg2`'s
    /// duplicate check, `epmd_srv.c:1409-1414`). A name not currently
    /// registered is accepted. Its creation counter advances from retained
    /// history or starts from the clock seed. Version 6 and later receive
    /// the counter (at least 4). Older versions receive a value in 1..=3.
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &mut self,
        name: &str,
        port: u16,
        node_type: NodeType,
        protocol: Protocol,
        highest_version: u16,
        lowest_version: u16,
        extra: Vec<u8>,
        conn: ConnId,
    ) -> RegisterOutcome {
        if self.nodes.contains_key(name) {
            return RegisterOutcome::NameInUse;
        }

        let mut counter = if let Some(&prev) = self.last_creation.get(name) {
            self.departed.retain(|n| n != name);
            prev
        } else {
            self.clock.seed()
        };
        bump_creation(&mut counter);

        let creation = get_creation(counter, highest_version);

        self.last_creation.insert(name.to_owned(), counter);
        self.nodes.insert(
            name.to_owned(),
            NodeRecord {
                port,
                node_type,
                protocol,
                highest_version,
                lowest_version,
                extra,
                creation,
                conn,
            },
        );

        RegisterOutcome::Accepted { creation }
    }

    /// Unregister a node by name, returning the connection it was bound to
    /// (so the driver can close that connection, mirroring
    /// `STOP_REQ` -> `conn_close_fd`, `epmd_srv.c:1060-1073`).
    ///
    /// Returns `None` if no node by that name is registered.
    pub fn unregister_by_name(&mut self, name: &str) -> Option<ConnId> {
        let conn = self.nodes.remove(name).map(|rec| rec.conn)?;
        self.make_room_in_departed();
        self.departed.push_back(name.to_owned());
        Some(conn)
    }

    /// Drop every registration bound to `conn`: the connection-liveness
    /// model. The runtime driver calls this when a connection closes
    /// (`epmd_srv.c:615-635` -> `node_unreg_sock`, `:1309`).
    ///
    /// Returns the names that were dropped (typically zero or one; a
    /// well-behaved node registers a single name per connection).
    pub fn drop_connection(&mut self, conn: ConnId) -> Vec<String> {
        let dropped: Vec<String> = self
            .nodes
            .extract_if(|_, rec| rec.conn == conn)
            .map(|(name, _)| name)
            .collect();
        for name in &dropped {
            self.make_room_in_departed();
            self.departed.push_back(name.clone());
        }
        dropped
    }

    /// Drop every registration bound to `conn`, retiring their creation
    /// history like [`Registry::drop_connection`] without building the
    /// dropped-name list. For the crate's own cleanup paths that discard
    /// that list (the daemon and the tokio driver); callers outside the
    /// crate use [`Registry::drop_connection`].
    pub(crate) fn retire_connection(&mut self, conn: ConnId) {
        let Registry {
            nodes,
            last_creation,
            departed,
            ..
        } = self;
        nodes
            .extract_if(|_, rec| rec.conn == conn)
            .for_each(|(name, _)| {
                evict_oldest_departed(departed, last_creation);
                departed.push_back(name);
            });
    }

    fn make_room_in_departed(&mut self) {
        evict_oldest_departed(&mut self.departed, &mut self.last_creation);
    }
}

/// Steal the oldest departed name's history slot once the FIFO is at
/// capacity, so a retirement appends into a bounded queue.
fn evict_oldest_departed(
    departed: &mut VecDeque<String>,
    last_creation: &mut HashMap<String, u32>,
) {
    if departed.len() == MAX_DEPARTED_NAMES
        && let Some(oldest) = departed.pop_front()
    {
        last_creation.remove(&oldest);
    }
}

/// OTP's `bump_creation` (`epmd_srv.c:733-737`): increment, then floor
/// at 4 (wrapping increment matches the C `unsigned int` overflow, which
/// then re-floors).
fn bump_creation(counter: &mut u32) {
    *counter = counter.wrapping_add(1);
    if *counter < 4 {
        *counter = 4;
    }
}

/// OTP's `get_creation` (`epmd_srv.c:738-746`): version-6+ nodes get the
/// raw counter (4..2^32-1); older nodes get `counter % 3 + 1` (1..3).
fn get_creation(counter: u32, highest_version: u16) -> u32 {
    if highest_version >= 6 {
        counter
    } else {
        counter % 3 + 1
    }
}
