//! `dreamvm-bif-inet`: `gen_tcp`, `inet`, and `socket` BIFs for HTTP/HTTPS transport.
//!
//! ## What this crate is
//!
//! Provides the TCP listener and socket BIFs that OTP's `:gen_tcp` and `:inet`
//! modules expose to BEAM programs. At v0.4 the target surface is the subset
//! needed for inbound HTTP/HTTPS connections as exercised by Phoenix's HTTP
//! transport (Cowboy or Bandit listener loop).
//!
//! ## Erly-consumption decision (A6)
//!
//! No `erly-tcp-tokio` or `erly-net-tokio` crate exists in the erly crate
//! inventory at `~/projects/erly/crates/`. The nearest candidates
//! (`erly-dist-pool-tokio`, `erly-io-host-tokio`) are distribution-protocol
//! and BEAM distribution abstractions, not raw TCP socket wrappers. Therefore
//! this crate consumes `tokio::net` directly. If erly adds a host-tier TCP
//! adapter in the future, `dreamvm-bif-inet` should be updated to consume it
//! per the bootstrap-next-release-plan.md toolbox model.
//!
//! ## Trap-and-resume (deferred to v0.5)
//!
//! `gen_tcp:accept/1` and `gen_tcp:recv/2,3` are blocking operations. The
//! clean v0.5+ approach is a trap sentinel that parks the BEAM process in the
//! scheduler and resumes it when the async I/O completes. At v0.4 the
//! trap-resume machinery is not wired in `dreamvm-interp` (A1c added
//! `apply_fun` re-entry but not full trap-resume). The v0.4 stance: blocking
//! BIFs call `tokio::runtime::Handle::current().block_on(...)` synchronously,
//! matching the pattern used by `dreamvm-port`. This blocks the current
//! BEAM scheduler thread for the duration of the I/O operation.
//!
//! Engineering consequence: with a single-threaded scheduler, `accept/1` and
//! `recv/2,3` will stall all BEAM processes until the operation completes.
//! This is acceptable at v0.4 for HTTP acceptance loop testing but must be
//! replaced by trap-resume before multi-process Phoenix workloads land at v0.5.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `dreamvm-bif-traits` (layer 5), `dreamvm-resources` (layer 5). External
//! crates (tokio, erly-symbols) are not workspace crates and are not subject
//! to layer enforcement. This is consistent with `dreamvm-port` (layer 7) and
//! `dreamvm-bif-crypto` (layer 6), both of which use external async crates.
//!
//! ## OTP citations
//!
//! - `gen_tcp:listen/2`:    `lib/kernel/src/gen_tcp.erl:listen/2`
//! - `gen_tcp:accept/1,2`:  `lib/kernel/src/gen_tcp.erl:accept/1,2`
//! - `gen_tcp:connect/3,4`: `lib/kernel/src/gen_tcp.erl:connect/3,4`
//! - `gen_tcp:send/2`:      `lib/kernel/src/gen_tcp.erl:send/2`
//! - `gen_tcp:recv/2,3`:    `lib/kernel/src/gen_tcp.erl:recv/2,3`
//! - `gen_tcp:close/1`:     `lib/kernel/src/gen_tcp.erl:close/1`
//! - `gen_tcp:controlling_process/2`: `lib/kernel/src/inet.erl:4584`
//!   (`tcp_controlling_process/2`)
//! - `inet:setopts/2`:      `lib/kernel/src/inet.erl:setopts/2`
//! - `inet:getopts/2`:      `lib/kernel/src/inet.erl:getopts/2`
//! - `inet:peername/1`:     `lib/kernel/src/inet.erl:peername/1`
//! - `inet:sockname/1`:     `lib/kernel/src/inet.erl:sockname/1`
//! - `inet:port/1`:         `lib/kernel/src/inet.erl:port/1`
//! - `inet:close/1`:        `lib/kernel/src/inet.erl:close/1`
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-bif-inet.md`.

mod atoms;
mod dispatch;
mod resource;
mod tcp;
mod trap;
pub(crate) mod udp;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use resource::{ListenerState, SocketState};
// Owner-EOL cleanup: closes sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tcp::close_owned_sockets_for_owner;
// Cross-crate socket-fd extraction for prim_file:sendfile/8.
pub use tcp::extract_socket_fd;
// UDP equivalent of the above.
pub use udp::close_owned_udp_for_owner;
// The K1 blocking-I/O trap helper, shared with `dreamvm-bif-ssl`.
pub use trap::trap_io;
