//! EPMD wire-protocol message tag bytes.
//!
//! Single source of truth for the EPMD request and response tag bytes,
//! shared by the client encoders/decoders in this crate and the daemon
//! state machine in `erly-epmd-host-core` (which decodes the requests this
//! crate's client encodes, and encodes the responses this crate's client
//! decodes).
//!
//! Values from `erts/epmd/src/epmd.h:28-38`.

/// `ALIVE2_REQ` -- register a node. `'x'`. `epmd.h:28`.
pub const ALIVE2_REQ: u8 = 120;
/// `PORT_PLEASE2_REQ` -- look up a node by name. `'z'`. `epmd.h:29`.
pub const PORT2_REQ: u8 = 122;
/// `NAMES_REQ` -- dump all registered names. `'n'`. `epmd.h:33`.
pub const NAMES_REQ: u8 = 110;
/// `DUMP_REQ` -- dump the full registry (local peers only). `'d'`.
/// `epmd.h:36`.
pub const DUMP_REQ: u8 = 100;
/// `KILL_REQ` -- ask the daemon to terminate. `'k'`. `epmd.h:37`.
pub const KILL_REQ: u8 = 107;
/// `STOP_REQ` -- force-unregister a node by name (relaxed-command mode
/// only, local peers only). `'s'`. `epmd.h:38`.
pub const STOP_REQ: u8 = 115;

/// `ALIVE2_RESP` -- legacy registration reply with a 16-bit creation.
/// `'y'`. `epmd.h:30`. Emitted when the registering node advertises a
/// highest distribution version below 6.
pub const ALIVE2_RESP: u8 = 121;
/// `ALIVE2_X_RESP` -- registration reply with a 32-bit creation. `'v'`.
/// `epmd.h:31`. Emitted (OTP 23+) when the registering node advertises a
/// highest distribution version of 6 or above.
pub const ALIVE2_X_RESP: u8 = 118;
/// `PORT2_RESP` -- node-lookup reply. `'w'`. `epmd.h:32`.
pub const PORT2_RESP: u8 = 119;
