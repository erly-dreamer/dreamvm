//! The EPMD registration table and creation-counter machinery.
//!
//! Mirrors the node database in `epmd_srv.c`: a map of registered node
//! name -> record, plus the creation-counter state OTP keeps so that a
//! re-registered name gets a fresh `creation` value. OTP keeps an
//! `unreg` FIFO of recently-departed nodes purely so it can find the old
//! `cr_counter` and bump it on re-registration, bounded at
//! `MAX_UNREG_COUNT` (epmd_int.h:255); we keep the same information as a
//! `last_creation: name -> u32` map plus a `departed` FIFO that caps it
//! at [`MAX_DEPARTED_NAMES`] (`bump_creation` / `node_reg2`'s unreg-list
//! scan and steal-oldest, `epmd_srv.c:733-746`, `:1416-1477`,
//! `:1454-1465`).

use std::collections::{HashMap, VecDeque};

use erly_epmd::{NodeType, Protocol};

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

/// Source of the "random" seed OTP uses for a brand-new node's creation
/// counter (`node->cr_counter = current_time(g)`, `epmd_srv.c:1475`).
///
/// Sans-io: the core takes the seed from this trait so it owns no clock.
/// The tokio driver supplies a wall-clock implementation; tests supply a
/// deterministic one.
pub trait CreationClock {
    /// Return a seed value for a new node's creation counter. OTP uses
    /// the Unix time in seconds; any monotone-ish source works because
    /// the only observable contract is "a fresh registration of a name
    /// not seen before gets a creation >= 4".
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
    /// Departure order for the `last_creation` eviction policy: when a name
    /// departs it is enqueued here, and once the FIFO exceeds
    /// [`MAX_DEPARTED_NAMES`] the oldest departed name's creation history is
    /// discarded. Mirrors OTP's bounded `unreg` list (`MAX_UNREG_COUNT`,
    /// `epmd_srv.c:1454-1465`) so a long-lived daemon with high node-name
    /// churn does not retain a counter for every name it has ever seen.
    departed: VecDeque<String>,
    clock: C,
}

/// Cap on retained creation-counter history for departed node names.
///
/// Mirrors OTP's `MAX_UNREG_COUNT` (`epmd_int.h:255`, also 1000): once this
/// many departed names are remembered, the oldest is reclaimed to make room
/// for a fresh one. A re-registration of a name still in the FIFO bumps from
/// its last counter; a name evicted from the FIFO re-seeds from the clock.
///
/// The bound and the oldest-first eviction order match OTP; what the evicted
/// slot's counter becomes does not. OTP recycles the stolen `Node` struct
/// verbatim, so a brand-new name inherits the evicted node's `cr_counter`
/// without a `bump_creation` (`epmd_srv.c:1458-1466`, contrast the `malloc`
/// arm at `:1469-1476` which seeds from `current_time`). Both give the new
/// registration a counter unrelated to any live node, which is all the
/// creation value has to be; seeding from the clock is the same choice OTP
/// makes for every other new name, so it is the one taken here rather than
/// modelling the recycled-allocation detail.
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
    /// registered is accepted: if it was registered before, its creation
    /// counter resumes from the last value and is bumped; otherwise the
    /// counter is seeded from the clock and bumped. Either way
    /// `get_creation` floors the result at 4 for version-6 nodes
    /// (`epmd_srv.c:733-746`).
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

        // Resolve the raw counter. A name last seen departed reuses its
        // counter (the OTP "reuse slot" path) and leaves the departed FIFO,
        // since it is becoming live again. A name never seen before seeds
        // from the clock; if the departed history is at capacity, the oldest
        // departed entry is discarded first (the OTP "steal oldest" path,
        // epmd_srv.c:1454-1465). Both then bump_creation.
        let mut counter = if let Some(&prev) = self.last_creation.get(name) {
            self.departed.retain(|n| n != name);
            prev
        } else {
            while self.departed.len() >= MAX_DEPARTED_NAMES
                && let Some(old) = self.departed.pop_front()
            {
                self.last_creation.remove(&old);
            }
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
        // Keep the creation history so a re-registration bumps from here, and
        // record the departure so the bounded FIFO can evict it in order.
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
        // Keep the creation history for each just-departed name so a
        // re-registration bumps from where it left off, within the bounded FIFO.
        self.departed.extend(dropped.iter().cloned());
        dropped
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
