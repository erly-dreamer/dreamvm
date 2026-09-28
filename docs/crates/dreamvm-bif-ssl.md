# dreamvm-bif-ssl

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-bif-ssl` provides the native operations used by OTP's `ssl`
application. It supports TLS 1.2 and TLS 1.3 through rustls and integrates
network waits with DREAM's scheduler.

Applications normally call OTP's `ssl` module. This crate is runtime
infrastructure rather than a Rust application API.

## Responsibilities

The crate owns:

- TLS listeners and client or server connections;
- certificate, private-key, CA, SNI, ALPN, verification, and session options;
- passive reads and active `{ssl, Socket, Message}` delivery;
- TLS socket ownership and process-exit cleanup;
- connection metadata, socket options, and encrypted-wire accounting;
- cipher-suite and TLS capability queries backed by rustls; and
- native dispatch for the `ssl` operations that cannot run as ordinary OTP
  bytecode over DREAM's socket substrate.

The current native surface includes:

- connection lifecycle: `listen/2`, `transport_accept/1,2`, `accept/1,2`,
  `connect/3,4`, `handshake/1,2,3`, `close/1,2`, and `shutdown/2`;
- data and ownership: `send/2`, `recv/2,3`, `controlling_process/2`,
  `setopts/2`, and `getopts/2`;
- connection inspection: `sockname/1`, `peername/1`, `peercert/1`,
  `negotiated_protocol/1`, `connection_information/1,2`, and `getstat/1,2`;
- capability and suite helpers: `versions/0`, `groups/0,1`, `eccs/0,1`,
  `signature_algs/2`, `cipher_suites/2,3`, `filter_cipher_suites/2`,
  `prepend_cipher_suites/2`, `append_cipher_suites/2`, `suite_to_str/1`,
  `suite_to_openssl_str/1`, `str_to_suite/1`, and `tls_version/1`; and
- post-handshake or maintenance entry points: `renegotiate/1`,
  `update_keys/2`, `export_key_materials/4`, `prf/5`,
  `handshake_continue/2,3`, `handshake_cancel/1`, `format_error/1`, and
  `clear_pem_cache/0`.

An exported function is not necessarily complete for every OTP-supported
state or option. The confirmed gaps are listed below.

## Runtime model

`TlsRegistry` is VM-owned. It stores listeners, accepted sockets across their
paused and connected states, and bounded client resumption state. Accept and
connect operations capture that registry before moving to an asynchronous
worker, so completion never depends on a thread-local fallback.

Operations that may wait for a peer use `dreamvm_bif_inet::trap_io`. The
scheduler parks the BEAM process while Tokio drives the handshake, read, write,
accept, or connect. Socket metadata and ordinary `getsockopt` or `setsockopt`
calls stay synchronous and do not block on a Tokio runtime.

Under the selected term kernel, those futures carry a closed, host-owned SSL
reply description containing atoms, bytes, resources, tuples, and lists. The
destination recipe builds the BEAM graph only after the exact process is
reinstalled. No `Term`, detached term, or process arena handle crosses the
Tokio or blocking-worker boundary. The default heap mode preserves the same
public BIF ABI and renders the same reply description through its existing
trap adapter.

Selected `verify_fun` callbacks receive the deep `'OTPCertificate'` value
produced by the crypto crate's typed DER walker. It renders the callback
argument directly as host ETF on the SSL worker, with the OTP record shape
and extension values intact. No process term is constructed on that worker.

File-backed `ssl:listen/2` configuration also parks the caller. Option-shape
validation remains synchronous, but CA, certificate, and key file reads, PEM
parsing, trust-store construction, signing-key validation, and rustls
`ServerConfig` construction run as one job on DREAM's bounded blocking pool.
The resumed process performs the bounded socket bind and publishes the
listener in its captured VM registry. If the caller exits first, cancellation
may not interrupt a file syscall already in progress, but its result is
discarded and no listener is bound or registered. Saturated blocking-work
admission raises `system_limit`.

Selected listener resume prepares an unregistered listener, reserves its
registry slot while holding the registry lock, commits `{ok, Listener}` to the
destination, and then performs the capacity-reserved insert before returning
the resume disposition. A destination build failure drops the prepared
listener, and a collision or capacity failure raises `system_limit` without
publishing it. Worker death follows the same destination-scoped exception
recipe.

Each connected socket splits its TLS stream into independently lockable read
and write halves. A parked receive therefore does not prevent a concurrent
send. Session metadata needed by inspection functions is captured before the
split. If retaining the descriptor used for synchronous socket options fails
under host descriptor pressure, connection setup returns the host's `emfile`
or `enfile` POSIX reason and leaves the runtime worker healthy.

Closing a socket or its read direction also *ends every wait already parked on
the read half*, with `{error, closed}`. This is the same close-wake obligation
`dreamvm-bif-inet` records for its listeners and datagram sockets — each
wait-bearing path clones the socket handle out of the resource before awaiting,
so emptying the resource leaves the wait on a descriptor no BEAM process can
reach — with one addition that makes it stricter here rather than merely
similar. `tls_socket_close` and `ssl:shutdown/2` are themselves asynchronous and
*take the very read-half lock a parked receive holds*, so a missing wakeup does
not merely strand the receiver: the close queues behind the wait it exists to
end and neither completes. Waking the receive is a precondition for closing the
socket at all.

Three rules keep that signal correct, and all three are load-bearing:

- The signal is raised **before** contending for the read half. A close that
  took the lock first would be waiting on the receive that is waiting on it.
- The wakeup is a **broadcast** (`Notify::notify_waiters`), because a close is a
  state transition every waiter must observe. Receives arm the signal before
  contending for the read half, so more than one is registered at a time and a
  single-waiter wakeup would leave the rest — and the close behind them — hung.
- The closed state is **durable** (`TlsSocketInner::read_closed`) and published
  before the broadcast, because a broadcast stores no permit for a waiter that
  arrives after it fires. Every waiter arms its `Notified` *before* reading that
  flag, so a close landing in the gap is caught by one of the two rather than
  missed by both.

`TlsSocketInner::close_read_side` is the single entry point that raises both
halves, so a new wait-bearing path on this socket inherits the discipline rather
than rediscovering it. The post-handshake control channel is deliberately *not*
part of this: it is a queue signal with one servicer, so it stays `notify_one`
and keeps its stored permit.

Listeners and accepted sockets retain their controlling pid. Active delivery
routes to the current owner, and process teardown closes resources still owned
by the exiting process. A server socket returned by `transport_accept/1,2`
supports `peername/1`, `sockname/1`, and ownership transfer before
`handshake/1,2,3`; the endpoint data and owner survive its in-place transition
to a connected socket. `ssl:controlling_process/2` follows two OTP paths:

- an accepted or connected TLS socket follows `ssl_gen_statem:new_user/2`; OTP
  permits the handoff from any caller and does not move messages already
  delivered to the old user's mailbox; and
- a TLS listener delegates to the TCP listener, so changing the owner requires
  the current owner. Requesting the already-current owner is an `ok` no-op.

`TlsRegistry::has_resources_owned_by` is a narrow, value-only scheduler
integration hook. It observes whether a live listener or socket is currently
attributed to one pid without removing the entry, changing its owner, closing
it, or retaining cleanup authority. The selected scheduler uses that answer
only to classify whether its prepared owner-exit transaction belongs to the
cohort that still requires an entered Tokio handle. The consuming close remains
`close_owned_sockets_for_owner`.

The process-aware BIF registration enforces the listener rule. A shared
inventory collects that entry into the scheduler's `ProcessBifTable`; there is
no crate-specific registry wiring step.

The selected stateless surface is collected from the canonical `#[bif]`
inventory. Its obsolete `BifFn` shim table is absent in that composition. The
old higher-order `SslHoBifTable` is also absent in the selected composition.
Pinned OTP `ssl.erl` exports `filter_cipher_suites/2` with its full closure
logic. Selected interpreter dispatch already omits the raw higher-order
fallback, so the BEAM body remains the producer and consumer for user filters.
The raw table and its staged callback continuation remain only in the old
inverse-gated composition until that compilation is retired.

`ssl:clear_pem_cache/0` has a selected lexical terminal. DREAM reparses PEM
files for every TLS configuration, so it returns `ok` without retaining or
building an owning term. `ssl:groups/0,1` builds its fixed provider group list
in the destination process and validates the `default` argument lexically.
`ssl:tls_version/1` returns an already rooted TLS version tuple unchanged or
builds the corresponding DTLS result in the destination process. Its selected
guard follows OTP's first-element test, including unusual tuples that begin
with `3`. The selected metadata queries `sockname/1`, `peername/1`,
`negotiated_protocol/1`, and `peercert/1` retain the resource identity, read
the VM-owned registry, and build the reply in the caller's destination. A
non-resource argument falls through to the pinned `ssl.beam` clauses, including
ordinary `#sslsocket{}` values; native listener results follow the matching
`ssl.erl` clauses. The inverse-gated owning-term callbacks for these queries
are not selected. The selected module retains one VM-owned TLS registry, its
verifier cache, resource lookup, and owner-exit terminal, together with the
selected capability and metadata providers. Pinned OTP `ssl.beam` handles
native-table misses. The first missing native socket boundary exercised by the
existing TLS differentials is `ssl:listen/2`, which must capture options,
prepare a listener off-slot, and publish the resource in one destination-owned
terminal before the corresponding accept path can be enabled. Connect,
handshake, send, receive, close, and control operations still need complete
selected producers and consumers. This module split is a recoverable
structural checkpoint, not TLS acceptance parity. The old direct `sni_fun`
integration helper and raw pending-connect active arm remain in the
inverse-only socket implementation until their selected producers exist.

## TLS configuration

Server configuration accepts PEM certificate and private-key files, static
`sni_hosts`, and dynamic `sni_fun` selection. Client and server peer
verification use rustls root stores and DREAM's PKIX helpers. Client and server
certificate authentication, ALPN, OCSP validation, TLS-version selection, and
the supported rustls cipher/group set have focused tests.

Automatic TLS 1.2 and TLS 1.3 session reuse uses a VM-local session cache.
`session_tickets = manual` retains tickets without automatically offering
them on the next connection, matching OTP's opt-in policy.

rustls records weak references to the certificate-verifier and client-credential
identities that created each session. DREAM therefore retains matching
`verify_peer` verifier identities beyond connection teardown so a later
connection can resume without weakening verification. That cache belongs to
the same `TlsRegistry`, admits concurrent hits, and is bounded to 32 root-set
and depth combinations, matching the number of server names represented by
rustls's 256-session cache. The 33rd distinct combination evicts the oldest.
An evicted, failed, or cancelled connection can at worst lose resumption and
perform a fresh verified handshake; it cannot reuse another VM's trust roots or
skip certificate verification. Dropping the VM registry releases both caches.

`clear_pem_cache/0` returns `ok`. DREAM reparses PEM inputs for each listener or
connection and has no persistent PEM cache to clear.

## Compatibility requirements

Behavior visible through OTP's `ssl` module must match the `mise.toml`-pinned
OTP release. Error shapes, option validation, active-mode messages, ownership,
timeouts, certificate decisions, negotiated parameters, and socket cleanup are
part of that contract. A rustls limitation does not turn a successful OTP
operation into an acceptable permanent `notsup` result.

The following differences are confirmed and remain work:

- **DTLS is absent.** OTP supports `{protocol, dtls}` over UDP. rustls and the
  current transport path support only TLS over TCP. Closing this requires a
  DTLS engine and datagram integration; it is a compatibility gap, not an
  out-of-domain feature.
- **Client-side ClientHello pauses are absent.** Server sockets use the staged
  `transport_accept` and `handshake` flow, including `{handshake, hello}`,
  `handshake_continue/2,3`, and `handshake_cancel/1`. The reported extension
  map contains the SNI and ALPN fields rustls exposes and omits OTP-internal
  fields it cannot derive. DREAM's client connector cannot pause at its own
  ClientHello.
- **Some post-handshake control edges differ.** The reader-mediated control
  path supports TLS 1.3 `update_keys/2`, `export_key_materials/4`, and canonical
  `prf/5`. rustls can only send a key update that asks the peer to rotate too,
  so `update_keys(Socket, write)` has the wire behavior of `read_write` even
  though both return `ok`. DREAM declines the legacy non-canonical `prf/5`
  form, and returns `notsup` for TLS 1.2 multi- or empty-export requests where
  OTP crashes its caller.
- **`connection_information/1,2` omits `session_id`.** OTP reports 32 bytes
  (default `middlebox_comp_mode = true` keeps the legacy session id, TLS 1.3
  included, per `ssl_session:legacy_session_id/1`).

  Reporting the real value is what DREAM should do, and it is blocked upstream,
  not declined here. rustls 0.23 keeps the negotiated legacy session id in
  private handshake state and exposes it through no public API: not on the
  connection types, and not on `server::ClientHello`, whose accessors stop at
  `server_name`, `signature_schemes`, `alpn`, `cipher_suites`, the two
  cert-type lists, `certificate_authorities`, and `named_groups`. With no way
  to read the value, the only remaining choice is between omitting the key and
  inventing one, and `<<>>` would read as a real answer. So DREAM omits it, the
  same shape `peer_cert` already uses.

  **Condition for closing: an upstream rustls accessor for the negotiated
  legacy session id.** Until that exists, this cannot be fixed in DREAM, and a
  local workaround would mean fabricating a value. Re-check on rustls upgrades.
- **TLS 1.2 renegotiation is absent.** TLS 1.3 correctly returns `notsup`, but
  OTP can renegotiate a TLS 1.2 connection and rustls cannot.
- **Manual ticket export and replay are absent.** DREAM does not deliver OTP's
  `{ssl, session_ticket, Ticket}` message or accept `{use_ticket, [Ticket]}`.
  rustls does not expose the ticket PSK needed to reconstruct OTP's ticket map.
  Explicit TLS 1.2 `reuse_session` references and 0-RTT early data remain tied
  to the same missing ticket boundary.
- **Capability enumeration is the rustls subset.** Cipher, group, signature,
  and version queries must remain explicit about unavailable algorithms. They
  should not claim the full OpenSSL-backed OTP set.
- **A closed listen socket still answers queries as if it were live.** Only the
  accept path carries the closed-handle tombstone. On a listener that
  `ssl:close/1` has already taken, `ssl:getopts/2` answers `{ok, Opts}` and
  `ssl:setopts/2` answers `ok`, where OTP fails both against the departed
  connection process; `ssl:sockname/1` answers `{error, badarg}` and
  `ssl:peername/1` raises `badarg`, where OTP answers `{error, einval}` for
  both. The `getopts` / `setopts` pair is the one that matters, because
  reporting success for an option read on a dead descriptor is a silent wrong
  answer rather than a loud one. Matching OTP's error *term* there is a
  separate question from matching its error/success shape: OTP's tuple embeds
  the pid of the `ssl` gen_server that no longer exists
  (`{error, {options, {socket_options, _, {noproc, {gen_server, call, _}}}}}`),
  which DREAM has no counterpart for and must not invent. Closing this means
  extending the tombstone
  (`is_closed_tls_listener`) across the listener query surface, the way
  `dreamvm-bif-inet::tcp::is_closed_handle` already covers `gen_tcp`.
- **A connected socket's non-receive queries do not carry the tombstone.**
  `ssl:close/1` now leaves the socket allocation behind so `ssl:recv/2,3`
  answers `{error, closed}` rather than raising `badarg`, but only the receive
  path consults it. The same question is open for the connected socket's
  `getopts` / `setopts` / `sockname` / `peername` surface as for the listener
  above, and for the same reason: reporting success for an option read on a
  closed socket is a silent wrong answer. It is one piece of work with the
  listener entry, not two.

These items must stay visible in the compatibility matrix and user-facing
limitations until executable parity tests close them. Returning a loud error
is preferable to silent success, but it is still a difference when OTP
succeeds.

One difference is deliberate rather than outstanding work. `update_keys/2` on a
TLS 1.2 socket returns `{error, not_supported}` and leaves the connection
usable, where OTP 29 exits the calling process: OTP does not version-guard the
call despite documenting it as TLS-1.3-only, so the request reaches
`tls_sender`, which rejects it and crashes the `gen_statem` caller. DREAM's
resilience discipline prefers the typed error. The deviation is pinned by
`ssl_update_keys_diff::update_keys_tls12_dream_declines_gracefully_where_otp_crashes`
and reported upstream.

## Boundaries

This crate does not own:

- TCP or UDP socket primitives, which belong to `dreamvm-bif-inet`;
- certificate and ASN.1 data structures, which belong to the public-key and
  ASN.1 crates;
- cryptographic primitives, which belong to `dreamvm-bif-crypto`;
- scheduler process tables or mailbox delivery; or
- the Erlang `ssl` application's supervision and state machines.

The crate may expose narrow runtime hooks for scheduler integration, such as
owner-exit cleanup, migration checks, connect-time active-mode arming, and the
dynamic SNI callback bridge. Those hooks are not application APIs.

## Dependencies and layer

`dreamvm-bif-ssl` is a layer-7 crate. Important dependencies are:

- `dreamvm-bif-inet` for scheduler-aware I/O traps;
- `dreamvm-bif-crypto` for certificate and OCSP verification support;
- `dreamvm-process` for the process-aware listener handoff;
- `dreamvm-resources` for typed resources, socket delivery, and wire
  accounting;
- `dreamvm-node-substrate` for VM callbacks used by dynamic SNI and verify
  functions;
- `dreamvm-term` and `dreamvm-etf` for BEAM values; and
- rustls, tokio-rustls, rustls-pemfile, socket2, and Tokio for TLS and I/O.

The crate contains no unsafe code.

## Performance and fairness

Peer waits must always trap; they may not call `Handle::block_on` from a BIF.
Encrypted wire counters live below rustls and include TLS framing. Listener and
accepted-socket counters retain their originating VM's accounting handle.

Reduction costs currently use operation-class baselines. Work proportional to
payload or enumerated options should receive a measured proportional charge
when the scheduler-cost audit reaches this surface.

## Verification

Run the crate suite with:

```console
cargo test -p dreamvm-bif-ssl
```

The suite covers real loopback handshakes, certificate and hostname decisions,
client and server authentication, TLS-version restrictions, SNI, ALPN, session
reuse, socket modes and options, ownership, timeout paths, and post-handshake
error behavior. `tests/oracle.rs` covers deterministic `ssl` error shapes, and
`tests/tls_handshake_oracle.rs` compares negotiated handshake outcomes with
the pinned OTP release.

Scheduler integration tests cover dynamic SNI and verification callbacks,
process-BIF aggregation, active delivery, resource cleanup, and TLS-serving
process placement. The HTTP/2, HTTPS, Phoenix, and Tokenboard acceptance tests
exercise the crate through OTP's real `ssl` application rather than by calling
its Rust functions directly.

Close-wake behavior is pinned by two differentials in `dreamvm-cli`:
`ssl_listener_close_accept_diff` for the listener and
`ssl_socket_close_recv_diff` for the connected socket. The second runs **one
shape per VM invocation** on purpose. An earlier draft ran every shape in one
escript and reported `{error, closed}` for three shapes that, run alone, park
forever: close traps wedged by earlier shapes changed how later ones behaved, so
batching turned real hangs into false passes. A probe for a hang must not share a
VM with another shape that can hang.

When changing BEAM-visible behavior, add a failing differential or live OTP
probe first. The relevant reference implementations are in
`lib/ssl/src/ssl.erl`, `ssl_gen_statem.erl`, `tls_socket.erl`, and
`lib/kernel/src/inet.erl` in the pinned OTP source tree.
