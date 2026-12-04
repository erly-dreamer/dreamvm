//! Typed sans-io model of Erlang inet socket options.
//!
//! Erlang's `gen_tcp` / `gen_udp` / `inet` API carries socket options
//! as `{Name, Value}` tuples in a proper list -- for example
//! `[{active, once}, {nodelay, true}, {packet, 4}]`. This crate models
//! the common core of that option set as typed Rust values and encodes
//! / decodes them to and from [`erly_etf::Term`].
//!
//! It exists so that a distribution entry point's `setopts/2` (and any future
//! socket-option-carrying BIF codec) has a typed argument to draw from
//! instead of hand-rolling option tuples inline. Nothing in the
//! workspace modeled inet options before this crate.
//!
//! ## Quick start
//!
//! ```
//! use erly_dist::inet_opts::{Active, InetOpt, opts_to_term, opts_from_term};
//!
//! let opts = vec![
//!     InetOpt::Active(Active::Once),
//!     InetOpt::NoDelay(true),
//!     InetOpt::Buffer(65536),
//! ];
//! let term = opts_to_term(&opts);
//! let decoded = opts_from_term(&term).unwrap();
//! assert_eq!(decoded, opts);
//! ```
//!
//! ## Design
//!
//! - **Sans-io.** Pure functions over `Term`; no I/O, no connection
//!   management, no runtime dependency (ADR 0002 in spirit). A caller
//!   that wants to set options on a live socket hands the encoded term
//!   to its RPC / dist driver.
//! - **Fail loud on decode.** [`InetOpt::from_term`] and
//!   [`opts_from_term`] never coerce or fabricate: an unknown option
//!   name, a wrong-shaped value, or an out-of-range integer surfaces as
//!   a typed [`InetOptError`] carrying an [`erly_etf::TermDescription`]
//!   (or the offending integer). See `CONTRIBUTING.md` (resilience
//!   discipline).
//! - **Round-trips.** For every typed value `x`,
//!   `InetOpt::from_term(&x.to_term()) == Ok(x)`. Verified by property
//!   test in `tests/round_trip.rs`.
//!
//! ## Scope
//!
//! The modeled set is the common gen_tcp / gen_udp option core, the
//! options `net_kernel:setopts/2` accepts, and the IP-level / TCP
//! keepalive tuning scalars from `prim_inet.erl::type_opt_1/1`:
//! `active`, `nodelay`, `keepalive`, `packet`, `packet_size`, `buffer`,
//! `recbuf`, `sndbuf`, `reuseaddr`, `delay_send`, `send_timeout`,
//! `send_timeout_close`, `high_watermark`, `low_watermark`, `linger`,
//! `mode`, `deliver`, `exit_on_close`, `dontroute`, `broadcast`,
//! `recvtos`, `recvtclass`, `recvttl`, `nopush`, `ipv6_v6only`,
//! `show_econnreset`, `read_ahead`, `debug`, `tos`, `tclass`, `ttl`,
//! `priority`, `line_delimiter`, `high_msgq_watermark`,
//! `low_msgq_watermark`, `keepcnt`, `keepidle`, `keepintvl`, `header`,
//! `read_packets`, and `user_timeout`. Exotic / rare options (raw
//! socket opts, multicast membership, netns, bind-to-device, SCTP) are
//! deferred honestly -- see `erly-dist` crate docs.
//!
//! Reference: OTP `erts/preloaded/src/prim_inet.erl::type_opt_1/1`
//! (the per-option value-type table) and
//! `enc_opt_val/2` (the `{active, N}` integer clause), plus
//! `lib/kernel/src/inet.erl`'s option documentation.

mod error;
mod opt;

pub use error::{InetOptError, TermDescription};

// `InetOpt::to_term` / `opts_to_term` hand back `Term`s and
// `opts_from_term` takes them.
pub use erly_etf::Term;
pub use opt::{
    Active, Deliver, InetOpt, Linger, Mode, Packet, SendTimeout, opts_from_term, opts_to_term,
};
