# erly-inet-opts

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-etf` and `erly-symbols`)

## What this crate is

A typed sans-io model of Erlang inet socket options. Erlang's
`gen_tcp` / `gen_udp` / `inet` API carries socket options as
`{Name, Value}` tuples in a proper list -- for example
`[{active, once}, {nodelay, true}, {packet, 4}]`. This crate models the
common core of that option set as typed Rust values (an `InetOpt` enum
plus typed sub-enums) and encodes / decodes them to and from
[`erly_etf::Term`].

It exists so that `erly-net-kernel::setopts/2` (and any future
socket-option-carrying BIF codec) has a typed argument to draw from
instead of hand-rolling option tuples inline. Nothing in the workspace
modeled inet options before this crate; the type is the missing
building block that unblocks a typed `setopts` surface.

Reference: OTP `erts/preloaded/src/prim_inet.erl::type_opt_1/1` (the
per-option value-type table), `enc_opt_val/2` (the `{active, N}`
integer clause, N in `-32768..=32767`), and `lib/kernel/src/inet.erl`'s
option documentation (`{active, ...}` at inet.erl around the
`option-active` doc anchor).

## Scope

A copyable `InetOpt` enum with a variant for each modeled option, plus
typed sub-enums for the non-scalar value shapes:

- `Active` -- `False | True | Once | Count(i16)`. The `i16` domain of
  `Count` matches OTP's `{active, N}` range (`-32768..=32767`) exactly.
- `Packet` -- `Raw | Size1 | Size2 | Size4 | Asn1 | Cdr | Sunrm | Fcgi
  | Tpkt | Line | Http | HttpH | HttpBin | HttpHBin | SslTls`. Encode is
  canonical: `Raw` -> atom `raw`, `Size1/2/4` -> integers `1/2/4`,
  `SslTls` -> atom `ssl_tls`. Decode accepts OTP's aliases (integer `0`
  -> `Raw`, obsolete atom `ssl` -> `SslTls`).
- `Mode` -- `List | Binary`.
- `Deliver` -- `Port | Term`.
- `SendTimeout` -- `Infinity | Millis(u32)`.
- `Linger` -- struct `{ on: bool, seconds: u32 }`, encoded as the
  `{OnOff, Seconds}` 2-tuple.

`InetOpt` variants and their term shapes:

- `Active(Active)` -- `{active, false | true | once | N}`.
- `NoDelay(bool)` -- `{nodelay, bool}` (TCP_NODELAY).
- `KeepAlive(bool)` -- `{keepalive, bool}` (SO_KEEPALIVE).
- `Packet(Packet)` -- `{packet, PacketType}`.
- `PacketSize(u32)` -- `{packet_size, N}`.
- `Buffer(u32)` -- `{buffer, N}`.
- `RecBuf(u32)` -- `{recbuf, N}` (SO_RCVBUF).
- `SndBuf(u32)` -- `{sndbuf, N}` (SO_SNDBUF).
- `ReuseAddr(bool)` -- `{reuseaddr, bool}` (SO_REUSEADDR).
- `DelaySend(bool)` -- `{delay_send, bool}`.
- `SendTimeout(SendTimeout)` -- `{send_timeout, N | infinity}`.
- `SendTimeoutClose(bool)` -- `{send_timeout_close, bool}`.
- `HighWatermark(u32)` -- `{high_watermark, N}`.
- `LowWatermark(u32)` -- `{low_watermark, N}`.
- `Linger(Linger)` -- `{linger, {OnOff, Seconds}}`.
- `Mode(Mode)` -- `{mode, list | binary}`.
- `Deliver(Deliver)` -- `{deliver, port | term}`.
- `ExitOnClose(bool)` -- `{exit_on_close, bool}`.

IP-level and TCP keepalive tuning options (all `bool` / `u32` scalars
matching `prim_inet.erl::type_opt_1/1`):

- `DontRoute(bool)` -- `{dontroute, bool}` (SO_DONTROUTE).
- `Broadcast(bool)` -- `{broadcast, bool}` (SO_BROADCAST).
- `RecvTos(bool)` -- `{recvtos, bool}` (IP_RECVTOS).
- `RecvTClass(bool)` -- `{recvtclass, bool}` (IPV6_RECVTCLASS).
- `RecvTtl(bool)` -- `{recvttl, bool}` (IP_RECVTTL).
- `NoPush(bool)` -- `{nopush, bool}` (TCP_NOPUSH).
- `Ipv6V6Only(bool)` -- `{ipv6_v6only, bool}` (IPV6_V6ONLY).
- `ShowEconnreset(bool)` -- `{show_econnreset, bool}`.
- `ReadAhead(bool)` -- `{read_ahead, bool}`.
- `Debug(bool)` -- `{debug, bool}`.
- `Tos(u32)` -- `{tos, N}` (IP_TOS).
- `TClass(u32)` -- `{tclass, N}` (IPV6_TCLASS).
- `Ttl(u32)` -- `{ttl, N}` (IP_TTL).
- `Priority(u32)` -- `{priority, N}` (SO_PRIORITY).
- `LineDelimiter(u32)` -- `{line_delimiter, N}`.
- `HighMsgqWatermark(u32)` -- `{high_msgq_watermark, N}`.
- `LowMsgqWatermark(u32)` -- `{low_msgq_watermark, N}`.
- `KeepCnt(u32)` -- `{keepcnt, N}` (TCP_KEEPCNT).
- `KeepIdle(u32)` -- `{keepidle, N}` (TCP_KEEPIDLE).
- `KeepIntvl(u32)` -- `{keepintvl, N}` (TCP_KEEPINTVL).
- `Header(u32)` -- `{header, N}`.
- `ReadPackets(u32)` -- `{read_packets, N}`.
- `UserTimeout(u32)` -- `{user_timeout, N}` (TCP_USER_TIMEOUT).

Entry points:

- `InetOpt::to_term(&self) -> Term` -- encode one option as its
  `{Name, Value}` tuple.
- `InetOpt::from_term(t: &Term) -> Result<InetOpt, InetOptError>` --
  decode one option, failing loud on any mismatch.
- `opts_to_term(&[InetOpt]) -> Term` -- encode a slice as a proper list
  (`Term::Nil` for the empty slice, matching OTP's `term_to_binary([])`).
- `opts_from_term(&Term) -> Result<Vec<InetOpt>, InetOptError>` --
  decode a proper list; propagates the first per-option decode error.

The `u32` value domains (buffer / watermark / packet_size / linger
seconds) are a typed narrowing of OTP's `int` metatype: these are all
byte counts or durations that are non-negative in practice. Decode of a
value beyond `u32::MAX` surfaces `ValueOutOfRange` rather than
truncating; a negative integer surfaces `BadValue` (via the
`expect_nonneg_integer` shape check). This is a deliberate typed choice
documented under Notes on design choices.

`InetOptError` variants (fail-loud decode; no coercion, no
fabrication):

- `NotOptionTuple { got: TermDescription }` -- the term is not a
  `{Name, Value}` 2-tuple.
- `NonAtomName { got: TermDescription }` -- the tuple's first element is
  not an atom.
- `UnknownOption { name: String }` -- the option-name atom is valid but
  not modeled by this crate.
- `BadValue { option: &'static str, got: TermDescription }` -- a known
  option's value has the wrong shape.
- `ValueOutOfRange { option: &'static str, value: i64 }` -- a known
  option's value is the right type but out of range (e.g. an `active`
  count outside `-32768..=32767`, a buffer beyond `u32::MAX`).
- `NotOptionList { got: TermDescription }` -- the option-list term is
  neither `Nil` nor a proper list.

`TermDescription` and `Term` are re-exported from `erly-etf` at the
crate root (`pub use erly_etf::{Term, TermDescription};`): callers
pattern-matching an error variant that carries the first, or feeding /
reading the `opts_from_term` / `opts_to_term` and `InetOpt::to_term`
surfaces that carry the second, can name both without a direct
`erly-etf` dependency.

## Out of scope

### Out of domain

- **Reading options (`getopts`).** This crate models the *set* side:
  the `{Name, Value}` tuples `setopts/2` accepts. The `getopts/2` read
  side returns the same tuples for a queried option list, so the same
  `InetOpt` type serves both directions; a dedicated getopts request
  encoder (the `[Name]` query list) belongs in the `erly-net-kernel`
  codec that owns the RPC, not here.
- **RPC / dist plumbing.** This crate is a sans-io type model. Sending
  the encoded option list to a live socket is the job of
  `erly-net-kernel` (and its `-blocking` / `-tokio` clients). No
  `is_badrpc`, no `RpcEnvelope`, no connection state -- there is no I/O
  model here to attach them to.
- **Address / IP-valued options.** `multicast_if`, `add_membership`,
  `drop_membership`, and the `addr` metatype carry IP tuples
  (`{A,B,C,D}` / `{A,B,C,D,E,F,G,H}`) and membership records. These
  belong to a socket-address model, not the scalar option core, and
  none of the setopts targets this crate unblocks needs them.
- **SCTP options.** The `sctp_*` family
  (`prim_inet.erl::type_opt_1(sctp_*)`) carries records
  (`#sctp_status{}`, `#sctp_paddrinfo{}`, `#sctp_rtoinfo{}`, ...) with a
  distinct value grammar. SCTP is a separate transport; modeling its
  option records is out of the gen_tcp / gen_udp option domain this
  crate covers.

### Deferred (with engineering reason)

- **`{raw, Protocol, Option, Value}` raw socket options.** OTP's `raw`
  option is a 4-tuple of integers plus a binary value
  (`prim_inet.erl::type_opt(_, raw) -> {int,int,binary}`) that passes an
  arbitrary setsockopt through to the OS. Engineering reason: its value
  grammar is unlike every other option (a 4-tuple, not `{Name, Value}`),
  and it is a power-user escape hatch none of the setopts targets this
  crate unblocks use. Deferred until a concrete caller needs a raw
  option; adding it means a distinct `InetOpt::Raw` shape and its own
  encode/decode, which is self-contained work.
- **`netns` and `bind_to_device`.** Both carry a filesystem path /
  device-name binary (`prim_inet.erl` `INET_LOPT_NETNS` /
  `INET_OPT_BIND_TO_DEVICE`) and are Linux-namespace / interface-binding
  controls set at socket-open time, not the runtime `setopts` tuning
  knobs this crate targets. Deferred until a namespace-aware caller
  surfaces.
- **Bare-atom option shorthands (`list`, `binary`, `inet`, `inet6`).**
  In a gen_tcp options list, a bare `binary` atom is shorthand for
  `{mode, binary}`, and `inet` / `inet6` select the address family.
  Modeling these as bare-atom `InetOpt` values would break the
  `to_term` / `from_term` bijection (both `binary` and `{mode, binary}`
  would decode to `Mode::Binary`, but only one can be the canonical
  encode form). Engineering reason: round-trip cleanliness. Callers that
  have a bare shorthand normalise it to the tuple form
  (`{mode, binary}`) before decoding; the address-family atoms belong to
  a connect-option model, not the setopts tuning set.

## Definition of done

### v0.1

- `InetOpt` enum + `Active` / `Packet` / `Mode` / `Deliver` /
  `SendTimeout` / `Linger` sub-types + the IP-level / TCP keepalive
  scalar variants + `InetOptError` landed per the surface above. All
  types `Copy` (Linger included) except the error.
- `to_term` / `from_term` for a single option and `opts_to_term` /
  `opts_from_term` for a list. No `panic!` on decode input; no `unwrap`
  outside tests.
- Decode fails loud on every mismatch (unknown name, non-tuple,
  non-atom name, wrong value shape, out-of-range integer, improper
  list) with a typed `InetOptError` carrying a `TermDescription` or the
  offending integer. Matches the no-fabrication discipline in
  `docs/stewardship/resilience.md`.
- Round-trip property test: `from_term(to_term(x)) == Ok(x)` for every
  variant, plus the list-level round-trip, plus a fail-loud suite
  asserting each malformed shape returns the right typed error.
- Value types and term shapes match OTP `prim_inet.erl::type_opt_1/1`
  and the `{active, N}` clause in `enc_opt_val/2`.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`. Gates green:
  `cargo build -p erly-inet-opts`, `cargo clippy -p erly-inet-opts
  --all-targets`, `cargo test -p erly-inet-opts`, `cargo fmt`,
  `cargo xtask check-layers`, `cargo xtask check-scope-docs`.

## Performance budget

- Workload: cold path. Called when a caller assembles or parses a
  `setopts` option list -- a handful of options per call, not a hot
  loop.
- Budget: "don't be embarrassing." Each option is a small tuple build
  or a match over a name atom plus one value decode. Linear in the
  option-list length; sub-microsecond per option.
- Benchmarks: not earned. Revisit if a workload surfaces where option
  encoding becomes hot.

## Test strategy

- **Round-trip property test** (`tests/round_trip.rs`). A proptest
  generator covers every `InetOpt` variant and every sub-enum variant
  (including the full `i16` range for `Active::Count` and the full
  `u32` range for the size / buffer / watermark / timeout / linger
  fields). The property asserts `from_term(to_term(x)) == Ok(x)` for
  single options and for generated option lists of length 0..12.
- **Encoded-shape assertions.** Hand-written tests lock the wire shape
  of representative options (`active`, `packet`, `linger`,
  `send_timeout`, a `u32::MAX` buffer that must encode as a positive
  `BigInt` and decode back without truncation) so a future encode-side
  change that still round-trips but changes the term shape is caught.
- **Decode-alias tests.** `{packet, 0}` decodes to `Raw`, `{packet,
  ssl}` decodes to `SslTls` -- OTP's documented synonyms.
- **Fail-loud suite.** One test per error variant: unknown option name,
  non-tuple term, wrong-arity tuple, non-atom name, bool option with an
  integer value, `active` count out of `i16` range, `active` with an
  unknown atom, `linger` with a non-tuple value, and an improper option
  list.

## Oracle stance

No read-side OTP differential oracle applies here. `setopts/2` is a
mutation, not a readable projection: there is no BIF that returns "the
term encoding this crate would produce" to diff against. The faithful
discipline is round-trip property testing plus modeling the value-type
table directly against `prim_inet.erl` (cited above), which is what
this crate does.

A *potential* oracle exists but is deliberately not built in v0.1: an
escript could `inet:setopts(S, Opts)` then `inet:getopts(S, Names)` on a
real socket and diff the readback against our decode. That is a live
BEAM integration test, not a term-encoding oracle, and it is worth
standing up only if a wire-divergence finding shows our encoded option
tuples are not what OTP's `setopts` accepts. No such finding exists;
the trigger for building it is that finding.

## Runtime stance

Sans-io per ADR 0002: pure functions over `Term`, no I/O, no async, no
salsa (ADR 0003), no logging dependency. `Send + Sync + 'static` value
types; every public type except `InetOptError` is `Copy`. Suitable for
any runtime -- the runtime-specific `setopts` client that consumes this
lives in `erly-net-kernel` and its `-blocking` / `-tokio` siblings.

## Notes on design choices

- **`u32` for size / buffer / watermark fields, not OTP's signed
  `int`.** OTP types `buffer`, `recbuf`, `sndbuf`, `high_watermark`,
  `low_watermark`, `packet_size`, and `linger` seconds as the `int`
  metatype (`is_integer`, any sign). These are byte counts and
  durations that are non-negative in every real use. Modeling them as
  `u32` gives callers a domain that cannot express a nonsensical
  negative buffer, and decode surfaces a negative wire value as a typed
  `BadValue` rather than silently accepting it. The cost is that this
  crate will not decode a (malformed) negative buffer size that OTP's
  looser type would technically accept -- an acceptable trade for a
  typed surface, and consistent with failing loud on shapes that should
  not occur.
- **Distinct `Packet::Raw` / `Packet::Size1/2/4` variants.** OTP maps
  both integer `0` and atom `raw` to `TCP_PB_RAW`, and framing sizes
  `1/2/4` to distinct byte-header modes. The typed enum keeps `Raw` and
  the numeric sizes as separate variants (canonical encode: `Raw` ->
  `raw`, sizes -> integers), and decode folds the integer-`0` alias into
  `Raw`. This preserves the `from_term(to_term(x))` round-trip while
  still accepting OTP's alias on the read side.
- **`Active::Count(i16)`.** The `i16` domain encodes OTP's
  `-32768..=32767` range as a type invariant, so an out-of-range count
  cannot be constructed on the Rust side at all; decode of an
  out-of-range wire integer surfaces `ValueOutOfRange`.
- **Empty list encodes to `Term::Nil`.** OTP's `term_to_binary([])`
  produces `Nil`, not an empty `LIST_EXT`; the encoder matches, and the
  decoder accepts both `Nil` and a proper `LIST_EXT` for robustness.

## Notes on shape

The public API is designed against
`erts/preloaded/src/prim_inet.erl::type_opt_1/1` (the per-option
value-type table) and `enc_opt_val/2` (the `{active, N}` clause) in the
OTP source tree as canonical references, plus the option documentation
in `lib/kernel/src/inet.erl`. The value grammar for each modeled option
(`bool`, `int`, `uint`, `time`, the `active` / `packet` / `mode` /
`deliver` enums, and the `{bool, int}` linger tuple) comes from that
table verbatim. The `InetOpt` enum, the typed sub-enums, and the typed
`InetOptError` are this crate's choices.
