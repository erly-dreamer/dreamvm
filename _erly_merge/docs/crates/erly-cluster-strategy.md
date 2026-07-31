# erly-cluster-strategy

Status: ready
Release: v0.1
Layer: 6 (see xtask layer map)
Dependencies: `erly-symbols`, `erly-net-kernel`,
`erly-epmd-blocking`. The DNS strategy uses `std::net` only (no
third-party DNS resolver at v0.1; see Open questions).

## What this crate is

A discovery adapter trait plus a small set of reference
implementations. A tool that needs to drive cluster connectivity
asks "what nodes should I be talking to right now?" by polling a
`DiscoveryStrategy`; the trait yields a typed diff
(`added` / `removed`) against the last poll. The output is
advisory: the caller decides whether to act on it (typically by
calling `add_peer(node)` / `remove_peer(node)` on the connection
pool the strategy feeds).

The design philosophy is inspired by Elixir's `libcluster`
(`https://github.com/bitwalker/libcluster`), which pioneered the
"swappable cluster strategy" shape in the BEAM ecosystem: a
single trait, a small set of in-tree strategies for the common
deployments, third-party strategies as separate libraries. We
adopt the shape because it is the right shape for the problem,
not because we are matching `libcluster` byte-for-byte; the
Rust trait surface, the polling cadence, and the typed diff
shape are this crate's own choices.

This crate is the discovery half of the dynamic-cluster picture.
The connection-pool half is `erly-dist-pool-blocking`. The two compose:
a caller wires a `DiscoveryStrategy` to a pool by polling on
the strategy's recommended interval and applying each
`DiscoveryUpdate` to the pool. Neither crate depends on the
other; the wiring is the caller's.

## Scope

### Re-exports

```rust
pub use erly_epmd_blocking::ConnectOptions as EpmdConnectOptions;
pub use erly_epmd_blocking::NamesResponse;  // EpmdLocalStrategy::apply_names
pub use erly_net_kernel::NameDomain;
pub use erly_symbols::NodeName;             // the unit of discovery
```

### The trait

```text
pub trait DiscoveryStrategy {
    /// Poll the strategy for cluster membership updates. Should return
    /// quickly; long-running discovery (DNS lookups, etc.) is the
    /// strategy's responsibility to bound internally.
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;

    /// Recommended interval between polls. Strategies pick what makes
    /// sense for the underlying source (Static = `Duration::MAX` after
    /// first poll, EpmdLocal = a few seconds, Dns = TTL-aligned).
    fn poll_interval(&self) -> Duration;
}
```

A strategy is `Send + 'static`; callers may move it across
threads but the trait does not require `Sync` -- a strategy is
polled by one driver at a time.

### `DiscoveryUpdate`

```text
pub struct DiscoveryUpdate {
    /// Nodes present in this poll that were absent in the previous
    /// poll. Empty when nothing changed.
    pub added: Vec<NodeName>,

    /// Nodes absent in this poll that were present in the previous
    /// poll. Empty when nothing changed.
    pub removed: Vec<NodeName>,

    /// True when the strategy reports membership it does not expect
    /// to change without external configuration. `StaticStrategy`
    /// sets this on every poll (the list is steady the moment it is
    /// loaded). `EpmdLocalStrategy` and `DnsStrategy` always leave
    /// it false (their sources are inherently dynamic).
    pub steady: bool,
}

impl DiscoveryUpdate {
    /// `true` when neither side of the diff carries entries.
    pub fn is_empty(&self) -> bool;
}
```

A strategy that has nothing to report returns
`DiscoveryUpdate { added: vec![], removed: vec![], steady: ... }`,
not an error. `steady = true` is the strategy telling the driver
"you can stop polling me until something external prompts a
reload." Drivers may honour the signal (sleeping until
SIGHUP / config reload) or ignore it (continuing to poll at the
interval); the strategy does not enforce.

Concretely: `steady` is *advisory*, not authoritative.
A strategy that flips `steady = true` may still produce
diffs on a later poll if its underlying state changes (rare
in `StaticStrategy`, never in the current `EpmdLocal` /
`Dns` shapes which always leave it `false`). Drivers
honouring `steady` should reset their polling cadence on
any external signal (SIGHUP, config reload, caller
command) rather than treating the strategy as permanently
quiescent.

### `DiscoveryError`

```text
pub type DiscoverySource = Box<dyn std::error::Error + Send + Sync + 'static>;

pub enum DiscoveryError {
    /// I/O failure reaching the underlying source (TCP connect to
    /// EPMD failed, DNS query socket failed).
    Io {
        source: DiscoverySource,
        context: String,
    },

    /// Resolution-level failure: the source responded but the
    /// response did not yield usable hostnames. DNS NXDOMAIN,
    /// empty A record set, EPMD reachable but daemon-side error.
    Resolution {
        target: String,
        source: DiscoverySource,
    },

    /// The strategy is misconfigured (empty static list, suffix
    /// produces invalid node names, requested feature not built
    /// at v0.1). Programmer error or configuration error rather
    /// than runtime failure.
    Configuration {
        reason: String,
    },
}
```

The error variants are intentionally coarse. A discovery error
is advisory in the same sense the success path is: the caller
typically logs and retries on the next poll interval. The boxed
`source` preserves the underlying backend error end-to-end so a
caller wanting fine-grained introspection can downcast via
`Error::source()`: `erly_epmd_blocking::EpmdBlockingError` for
`EpmdLocalStrategy`, `std::io::Error` for `DnsStrategy`, whatever
type a third-party strategy produces.

**Why `Box<dyn Error>` here when peer crates use per-variant
typed sources.** Most erly crates (`erly-erldist`,
`erly-supervisor`, `erly-rpc`) carry concrete typed source
fields on each variant -- the right idiom for closed adapters
that wrap a specific decode pipeline. This crate is deliberately
*not* a closed adapter: the `DiscoveryStrategy` trait is the
extension surface, and third-party strategies implementing it
return `DiscoveryError`. A per-variant-typed shape would force
third-party errors to either lose their typed identity (if
classified into an in-tree variant) or grow a new variant on
`DiscoveryError` for every backend, which defeats the trait. The
`Box<dyn Error + Send + Sync + 'static>` shape is the trade-off
that keeps the trait open while still letting in-tree callers
downcast the boxed source to the concrete backend type they know
about. Outlier in the codebase, but a justified one.

### `StaticStrategy`

A fixed list of nodes from configuration. Duplicate names are collapsed while
preserving their first input position. Emits the resulting list as
`added` on the first poll, then `steady = true` with empty
`added` / `removed` on every subsequent poll.

```text
pub struct StaticStrategy {
    nodes: Vec<NodeName>,
    emitted: bool,
}

impl StaticStrategy {
    /// Construct a static strategy over a fixed node list.
    pub fn new(nodes: Vec<NodeName>) -> Self;
}

impl DiscoveryStrategy for StaticStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;
    fn poll_interval(&self) -> Duration;
}
```

`poll_interval` returns `Duration::MAX` after the first poll;
before the first poll it returns `Duration::from_secs(0)` so a
driver that polls on interval picks up the initial list
immediately. An empty list at construction is allowed (a
deployment with no peers yet); the first poll returns an empty
update with `steady = true`.

### `EpmdLocalStrategy`

Queries the local EPMD for currently-registered nodes via
`epmd:names()` (sans-io codec in `erly-epmd`,
driven by `erly-epmd-blocking`). Useful for single-host
development and small deployments where every node runs on the
same EPMD host.

```text
pub struct EpmdLocalStrategy {
    host: String,
    name_domain: NameDomain,
    poll_interval: Duration,
    known: HashSet<NodeName>,
    epmd_options: erly_epmd_blocking::ConnectOptions,
}

impl EpmdLocalStrategy {
    /// Construct an EPMD-local strategy targeting `host` and explicitly
    /// select OTP shortnames or longnames.
    pub fn new(host: impl Into<String>, name_domain: NameDomain) -> Self;

    /// Override the EPMD port (default 4369 per
    /// `lib/kernel/src/erl_epmd.erl:47`).
    pub fn with_port(self, port: u16) -> Self;

    /// Override the poll interval (default 5 seconds).
    pub fn with_poll_interval(self, interval: Duration) -> Self;

    /// Replace the underlying `erly-epmd-blocking` connection options
    /// outright (custom timeouts, explicit address, family selection).
    /// The re-exported alias is `EpmdConnectOptions` (so callers can
    /// `use erly_cluster_strategy::EpmdConnectOptions` without
    /// pulling in `erly-epmd-blocking` directly).
    pub fn with_epmd_options(self, options: EpmdConnectOptions) -> Self;

    /// Apply a `NamesResponse` already obtained from EPMD and diff
    /// against the strategy's last-known set. Exposed so callers
    /// driving EPMD themselves can reuse the diff logic. Returns
    /// `DiscoveryError::Configuration` when `self.host` would cause
    /// every produced node name to fail to parse.
    pub fn apply_names(
        &mut self,
        response: &NamesResponse,
    ) -> Result<DiscoveryUpdate, DiscoveryError>;
}

impl DiscoveryStrategy for EpmdLocalStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;
    fn poll_interval(&self) -> Duration;
}
```

`NameDomain` is re-exported from `erly-net-kernel`, which owns the
`shortnames | longnames` representation also returned by
`net_kernel:get_state/0`. EPMD does not include this information in a
`NAMES_RESP`, so the constructor requires the caller to provide it instead of
guessing. In `Shortnames` mode the host portion of each discovered node is
truncated before its first dot, matching OTP `net_adm:uptodot/1`. In
`Longnames` mode the full configured host is retained. The full host is always
used to connect to EPMD; truncation applies only when assembling `name@host`.

`poll` connects to EPMD, issues `NAMES_REQ`, parses the reply
into the typed `NamesResponse { epmd_port, entries:
Vec<NamesEntry> }` from `erly-epmd`, constructs
`NodeName::parse` from each entry name plus the mode-adjusted host, and diffs
against `self.known`. The diff is `added = new - known`,
`removed = known - new`; `self.known` is replaced with `new`
for the next poll. `steady` is always `false` (EPMD's
registration set is inherently dynamic). Reference:
`~/github/erlang/otp/lib/kernel/src/erl_epmd.erl:660-721` for
the `NAMES_REQ` / `NAMES_RESP` semantics.

The host portion of every produced `NodeName` is the
configured `self.host`, not a per-entry value. This is
correct by construction: an EPMD daemon answers for exactly
one host (its own); `NAMES_RESP` carries name + port pairs,
not name + host pairs. A caller that wants to survey
multiple EPMD daemons instantiates one `EpmdLocalStrategy`
per host and merges the updates externally (or wraps them in a
`CombinedStrategy`).

Each call opens a fresh TCP connection (matches OTP's own
behaviour: EPMD closes the socket after `NAMES_RESP`). The
poll's cost is dominated by the round trip; on loopback this is
sub-millisecond.

### `DnsStrategy`

Resolves a hostname's A / AAAA records and constructs node names
from the returned host strings plus a configured suffix. Useful
for Kubernetes headless-Service deployments where the cluster
membership is whatever pods currently resolve under a stable
DNS name.

```text
pub struct DnsStrategy {
    query: DnsQuery,
    node_name_prefix: String,
    suffix: String,
    poll_interval: Duration,
    known: HashSet<NodeName>,
}

pub enum DnsQuery {
    /// Resolve A / AAAA records for the hostname; the
    /// resolved IP addresses are stringified into the node
    /// name's host portion (combined with `suffix`).
    AHost { hostname: String },
}

impl DnsStrategy {
    /// Construct a DNS strategy. The constructed node name
    /// for each resolved IP is
    /// `NodeName::parse(&format!("{node_name_prefix}@{ip}{suffix}"))`.
    /// Example: prefix `"my-app"`, suffix `""`, resolved IP
    /// `10.0.0.7` yields `my-app@10.0.0.7`. With a non-empty
    /// suffix the IP becomes a sub-component:
    /// prefix `"my-app"`, suffix `".cluster"`, IP `10.0.0.7`
    /// yields `my-app@10.0.0.7.cluster` (rarely useful at
    /// the IP level; the suffix is more natural with future
    /// SRV / hostname-yielding queries).
    pub fn new(
        query: DnsQuery,
        node_name_prefix: impl Into<String>,
        suffix: impl Into<String>,
    ) -> Self;

    /// Override the poll interval (default 10 seconds).
    pub fn with_poll_interval(self, interval: Duration) -> Self;

    /// Apply a set of resolved addresses and diff against the
    /// strategy's last-known set. Exposed so callers driving
    /// resolution themselves (custom resolver, SRV polyfill, test
    /// harness) can reuse the diff logic. Returns
    /// `DiscoveryError::Configuration` when `node_name_prefix` or
    /// `suffix` would cause every produced node name to fail to parse.
    pub fn apply_addresses<I>(
        &mut self,
        addresses: I,
    ) -> Result<DiscoveryUpdate, DiscoveryError>
    where
        I: IntoIterator<Item = SocketAddr>;
}

impl DiscoveryStrategy for DnsStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;
    fn poll_interval(&self) -> Duration;
}
```

`poll` resolves the configured hostname via
`std::net::ToSocketAddrs` (which delegates to the system
resolver), takes the *IP addresses* it returns, formats each
into a string, applies the suffix, constructs
`NodeName::parse(&format!("{prefix}@{ip}{suffix}"))` for each, and diffs against
`self.known`. `steady` is always `false`. The implementation
passes a dummy port (`0`) to `ToSocketAddrs` because we only
care about the address; the port that comes back is discarded.
An empty system-resolver result is a `DiscoveryError::Resolution`;
the last-known set is retained so a transient empty DNS answer
does not evict every peer. `apply_addresses` remains the lower-level
manual diff seam: callers supplying their own authoritative resolver
output may pass an empty set when they deliberately mean to remove
all known peers.

**Why IP-as-host, not reverse-resolved hostname.**
`std::net::ToSocketAddrs` returns `SocketAddr` values --
IPs plus ports -- with no hostname information; the
resolution direction is forward only. Reverse-resolving each
IP to a hostname would be a second DNS round trip per peer
(N + 1 queries), would fail or stall on hosts without PTR
records (common in Kubernetes), and would couple the
strategy's correctness to PTR-record hygiene the operator
cannot always control. Kubernetes headless-Service
deployments work fine with IP-as-host because the cookie
handshake uses the IP-form node name directly. Callers
who genuinely need hostname-form node names (because their
cookie / TLS cert presents a hostname identity) implement
their own strategy or wait for the SRV variant (which does
yield hostnames; see Deferred). This is a deliberate scope
cut, not an oversight: the IP form is correct for the
common case, and adding optional reverse-resolution would
trade correctness in the common case for a feature few
deployments need.

**IPv4 vs IPv6 caveat.** `DnsStrategy` produces structurally-
valid node names from whatever IP family the system resolver
returns. IPv6 node names like `node@::1` parse cleanly: OTP's
`is_node_name` (erts/emulator/beam/dist.c:802-812) validates
only that exactly one `@` is present and does not inspect the
host part. Reaching such a peer is a different question. The
default dist transport `inet_tcp_dist` calls
`inet:ipv4strict_address` on the host portion of the node name
at TCP setup (lib/kernel/src/inet_tcp_dist.erl:506-522, via
`inet_tcp:parse_address`, lib/kernel/src/inet_tcp.erl:59-60)
and rejects IPv6 literals with `?shutdown(Node)`. IPv6
deployments need the non-default `inet6_tcp_dist`
(`ipv6strict_address`, lib/kernel/src/inet6_tcp.erl:61-62) or
the family-agnostic `inet_epmd_dist`. `DnsStrategy` does not
choose the dist module; that selection belongs to the caller
(typically via `-proto_dist` on the BEAM command line or the
`net_kernel:start/2` options). Producing `node@::1` from an
AAAA result is therefore correct at the discovery layer; the
operator decides whether the rest of the stack can talk to
that address.

DNS SRV record lookup is not part of v0.1; the implementation
requires a real DNS resolver (`trust-dns` or similar) which is
not a workspace dependency yet. See Out of scope / Deferred and
Open questions.

### `CombinedStrategy`

Composes multiple `DiscoveryStrategy` impls under additive-union
semantics: a node is present if any inner reports it; a node is
`removed` only once no inner still reports it. Useful when a
deployment has multiple authoritative sources (e.g. a static
bootstrap list plus a DNS-based dynamic set), where the union of
all sources is the desired cluster view.

```text
pub struct CombinedStrategy {
    inner: Vec<Box<dyn DiscoveryStrategy>>,
    // per-inner last-known state; reconstructed from diffs
    // reporter count per node; updated from the same diffs
}

impl CombinedStrategy {
    /// Construct a combined strategy over `inner`. Each element is
    /// polled independently; their membership sets are unioned.
    pub fn new(inner: Vec<Box<dyn DiscoveryStrategy>>) -> Self;

    /// Number of inner strategies.
    pub fn len(&self) -> usize;

    /// True when there are no inner strategies.
    pub fn is_empty(&self) -> bool;
}

impl DiscoveryStrategy for CombinedStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;
    fn poll_interval(&self) -> Duration;
}
```

`poll_interval` returns the minimum interval across all inners
(so the combined strategy polls as fast as the fastest inner
requests). `poll` propagates errors only when every inner fails;
a single-inner failure retains that inner's last-known set
(anti-flap). `steady` is `true` only when every inner's poll
succeeds and every inner returns `steady = true`.

## Out of scope

### Out of domain

- **Kubernetes API integration.** A sibling crate
  `erly-cluster-strategy-k8s` watches Pod / Service / Endpoint
  resources via the Kubernetes API. Substantial dependency
  surface (Kubernetes API client, watch-stream plumbing, RBAC
  considerations) that does not belong in a foundation crate.
  A sibling is the right shape; it ships when its scope doc is
  nailed down.
- **Consul integration.** A sibling crate
  `erly-cluster-strategy-consul` queries the Consul agent for
  service membership. Same reasoning as the k8s case: heavy
  external dep, focused responsibility, sibling-crate shape.
- **Gossip-based discovery.** A sibling crate
  `erly-cluster-strategy-gossip` runs a SWIM-style or similar
  membership protocol among peers. A protocol on top of dist,
  not a discovery adapter; sibling-crate.
- **Multicast / broadcast discovery.** UDP multicast or
  broadcast announces ("hi, I'm node X at host Y") were a
  common pre-Kubernetes pattern and are still used in some
  embedded / lab deployments. A sibling crate
  `erly-cluster-strategy-multicast` is the right shape:
  multicast brings its own socket-management surface
  (multicast-group join / leave, TTL config, interface
  selection) and security posture (multicast announces are
  inherently unauthenticated and trivially spoofable on a
  shared L2). Foundation-crate scope-cut for the same
  reasons as gossip; sibling-crate when a caller needs it.
- **Ad-hoc / custom strategies.** Callers with deployment-
  specific discovery (a proprietary registry, a shared database
  table, a config-file watcher) implement `DiscoveryStrategy`
  directly. That is the value of the trait shape; the crate is
  not in the business of growing a strategy for every possible
  source.
- **Membership tracking and node liveness.** "Is node X
  currently up?" is the connection pool's question
  (`erly-dist-pool-blocking`). Discovery says "node X should be in the
  cluster"; the pool says "node X is reachable and the dist
  handshake succeeded." Conflating the two would make this
  crate responsible for connection state it does not own.
- **Connection-pool wiring.** The caller takes the
  `DiscoveryUpdate` and calls `pool.add_peer` / `pool.remove_peer`
  themselves. A built-in driver loop that owns both sides would
  push this crate into application territory.
- **Salsa, async runtimes, logging.** Sans-io discipline per
  ADR 0002 applies at the trait level: the trait is blocking,
  callers choose their adapter. An async variant of the
  trait (push-event based) is its own design conversation;
  see Open questions.

### Deferred (with engineering reason)

- **DNS SRV record lookup.** Tool-builder test: an operations
  tool deploying BEAM nodes against a Consul-managed DNS
  service or a Kubernetes Service with SRV records configured
  would expect this. Engineering reason for deferral: SRV
  record lookup requires a real DNS resolver crate
  (`hickory-resolver` is the current canonical Rust DNS
  resolver -- it absorbed `trust-dns-resolver` upstream);
  `std::net::ToSocketAddrs` only resolves A / AAAA via the
  system resolver and exposes no record-type knob. Adding
  the third-party dep is a deliberate workspace decision
  worth its own discussion -- `hickory-resolver` pulls in
  its own async / tokio surface, so the integration would
  need a careful sans-io / blocking wrapper to match this
  crate's posture. The `AHost` variant covers the common
  A-record case, which is what most Kubernetes
  headless-Service deployments use today. The blocker clears
  when a DNS resolver crate enters the workspace (whether for
  this feature or another reason); the integration wrapper
  design follows at that point. The additive change
  is a new `DnsQuery::Srv { service: String }` variant on
  the existing enum; the SRV path naturally yields hostnames
  (the SRV record's target is a hostname, not an IP),
  closing the "we always have to use IPs" cut documented
  under `AHost` above. See Open question 1.

## Definition of done for v0.1

- The `DiscoveryStrategy` trait, the `DiscoveryUpdate` struct,
  the `DiscoveryError` enum, and the four reference
  implementations (`StaticStrategy`, `EpmdLocalStrategy`,
  `DnsStrategy` with `DnsQuery::AHost` only, and
  `CombinedStrategy`) implemented per the surface above. No
  `unsafe`, no `panic!` on user input, no `unwrap` outside tests.
- `CombinedStrategy` combines inner strategies under
  **additive-union** semantics: a node reported by any inner is
  present; a node is `removed` only once no inner still reports
  it. It reconstructs each inner's absolute membership from its
  diffs and maintains per-node reporter counts, deriving the
  combined diff only from changed nodes. A single inner poll
  failure retains that inner's
  last-known set (anti-flap); `poll` errors only when every
  inner fails. `steady` requires all inners successful and
  steady; `poll_interval` is the minimum inner interval.
- Unit tests covering each strategy's diff logic:
  - `StaticStrategy` emits the full list on first poll, then
    `steady = true` with empty diffs.
  - `EpmdLocalStrategy` diffs correctly across simulated EPMD
    responses (added / removed / unchanged combinations), truncates a dotted
    host for shortnames, and preserves it for longnames.
  - `DnsStrategy` diffs correctly across simulated resolver
    output (added / removed / unchanged combinations).
  - `CombinedStrategy`: present-if-any, removed-only-when-none,
    single-inner-failure retains peers, all-inners-fail errors,
    steady-only-when-all-steady, `poll_interval` is the minimum.
- One `DiscoveryError`-variant test per failure-classification
  path the strategy surfaces (EPMD unreachable / connection
  refused / family mismatch -> `DiscoveryError::Io`; malformed
  EPMD reply / daemon-side rejection -> `DiscoveryError::
  Resolution`; empty prefix or prefix/suffix containing `@`
  in `DnsStrategy::new` -> `DiscoveryError::Configuration`).
  Empty EPMD response after a populated state is covered by
  the in-crate diff-logic tests, not the error-variant tests.
- Integration test against a real EPMD daemon
  (`tests/realepmd.rs`, self-skipping when `epmd` is absent):
  starts `epmd` directly via `std::process::Command`, registers
  a synthetic node entry via `erly_epmd_blocking::register`,
  runs `EpmdLocalStrategy::poll`, asserts the entry appears in
  `added`, then unregisters and asserts the subsequent poll
  reports it in `removed`.
- Integration test for `DnsStrategy` against `localhost` /
  `127.0.0.1` (`tests/realdns.rs`): the loopback resolution is
  stable across hosts and exercises the resolver code path
  without needing a controlled DNS server.
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-net-kernel`,
  `erly-epmd-blocking`). All five
  gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Discovery output is advisory. The caller (typically
`erly-dist-pool-blocking`) decides whether to trust a discovered node by
attempting the dist handshake; an attacker-controlled DNS
server returning bogus hostnames causes failed connections, not
silent attacker traffic. Per stewardship trust model, dist-level
authentication (the cookie handshake) is the trust boundary;
discovery sits below that boundary and is not the right layer to
defend against name forgery.

Concretely:

- A `StaticStrategy` trusts its configuration (no external
  source to attack).
- An `EpmdLocalStrategy` trusts the local EPMD daemon. EPMD is
  unauthenticated by design but is local-only by default; per
  `erly-epmd`'s trust model, attacker-tuned EPMD impersonation
  is out of scope.
- A `DnsStrategy` trusts the system resolver. A malicious DNS
  response causes failed dist handshakes (cookie mismatch,
  unreachable host), not a security breach.

## Performance budget

- Workload: cold path. A strategy is polled on its declared
  interval (seconds to minutes); the cost per poll is dominated
  by the external lookup (EPMD round trip, DNS query). The
  crate's own work -- a `HashSet` symmetric-difference plus a
  small post-hoc sort for stable output -- is microseconds for
  any realistic cluster size. `HashSet` rather than `BTreeSet`
  for `O(1)` membership during the set difference; deterministic
  output is restored by a post-hoc `sort` (`NodeName` derives
  `Ord`).
- Budget: "don't be embarrassing." Diff computation is
  `O(n)` set intersection plus `O(n log n)` final sort; for
  clusters in the hundreds this is negligible.
- `EpmdLocalStrategy` pre-sizes and reuses one scratch string
  while composing EPMD entry names with the configured host.
  Each accepted entry allocates only its retained `NodeName`
  identity rather than another temporary formatting string.
- `DnsStrategy` likewise reuses one node-name buffer and writes
  each resolved IP into it directly. IPv4 and IPv6 responses do
  not create intermediate host and full-name strings.
- `CombinedStrategy` adds one heap allocation per inner strategy
  (the `Box<dyn DiscoveryStrategy>`) at construction plus dynamic
  dispatch per inner poll, and holds one `HashSet` per inner to
  reconstruct absolute membership. A reporter-count map updates
  the combined union from each inner diff, so unchanged polls do
  no full-union allocation or traversal and membership work is
  proportional to changed nodes. All cold-path (discovery polls
  are seconds-to-minutes apart). Not benchmarked, same rationale
  as above.
- Benchmarks: not earned. If a workload surfaces where a
  strategy is polled at sub-second rates against a wide-cluster
  source, reconsider; the measurement target would be diff
  computation for a thousand-node update.

## Test strategy

- **Per-strategy in-crate unit tests** (`#[cfg(test)] mod tests`
  inside `src/static_strategy.rs`, `src/epmd_local.rs`,
  `src/dns.rs`, `src/combined.rs`). Each module exercises its own
  diff logic against a controlled inner source:
  - `StaticStrategy`: assert first-poll emits the full list,
    subsequent polls return empty diffs with `steady = true`,
    empty list is accepted.
  - `EpmdLocalStrategy`: hand-construct `NamesResponse` values
    (the typed shape from `erly-epmd`), feed via a test
    constructor that bypasses the live EPMD call, assert
    correct diffs across a sequence of polls and exact shortname /
    longname host rendering.
  - `DnsStrategy`: hand-construct resolver output via a test
    constructor that bypasses the system resolver, assert
    correct diffs across a sequence of polls.
  - `CombinedStrategy`: a scripted inner strategy replays canned
    poll results; assert present-if-any, removed-only-when-none,
    single-inner-failure retains peers, all-inners-fail errors,
    `steady` only when all inners steady, and `poll_interval` is
    the minimum inner interval.
- **Scripted-listener integration tests** (`tests/unit.rs`).
  A `TcpListener` bound to `127.0.0.1:0` accepts one
  connection per test, reads the client request bytes, writes
  a canned reply, then closes. Exercises every
  `DiscoveryError` classification path through
  `EpmdLocalStrategy::poll` without requiring a real `epmd`
  on the test host.
- **Integration test against real EPMD** (`tests/realepmd.rs`,
  self-skipping via `epmd_available()` when `epmd` is absent
  from PATH). Starts `epmd` directly via
  `std::process::Command`; registers a synthetic node entry via
  `erly_epmd_blocking::register`; constructs
  `EpmdLocalStrategy` against `localhost`; polls; asserts the
  entry appears in `added`. Tears down; asserts a subsequent
  poll reports the entry in `removed`.
- **Integration test against system DNS** (`tests/realdns.rs`).
  Constructs `DnsStrategy` with `DnsQuery::AHost { hostname:
  "localhost" }`; polls; asserts the resolved loopback address
  surfaces. Loopback resolution is stable across hosts so this
  test does not require a controlled DNS server.
- **No oracle**. Discovery strategies are not parsing a wire
  format owned by an external authority; the format-crate
  oracle discipline (ADR 0008) does not apply. The
  `EpmdLocalStrategy` does parse EPMD wire output, but that
  parsing lives in `erly-epmd` which carries its own oracle.
  This crate consumes the typed `NamesResponse` value.

## Runtime stance

Blocking, `Send + 'static`. Strategies own no state beyond what
they cache between polls (the `known` set, configuration
fields). The trait does not require `Sync` because a strategy is
polled by a single driver at a time; callers needing
concurrent polling wrap in a `Mutex` themselves. Std-only at the
public surface plus `erly-symbols` and
`erly-epmd-blocking`. No async, no salsa, no logging.

## Open questions

1. **DNS SRV record support.** Deferred. Engineering blocker:
   no DNS resolver crate in the workspace. The blocker clears
   when a DNS resolver enters the workspace (for this feature
   or another reason); the sans-io / blocking wrapper design
   follows at that point. When it lands, the additive change
   is a new `DnsQuery::Srv { service: String }` variant on
   the existing `DnsQuery` enum.
2. **Change-driven discovery shape.** The current trait is
   poll-driven: drivers call `poll` on an interval, the
   strategy returns the current snapshot. Sources with native
   change-event APIs (etcd watch, Kubernetes watch, Consul
   blocking queries) fit awkwardly into the poll model -- the
   strategy ends up doing pseudo-polling against an inherently
   streaming source. A second trait shape -- `AsyncStrategy`
   with `next_event() -> impl Future<Output =
   DiscoveryUpdate>` -- might serve those sources better.
   Trigger: when the first event-driven sibling crate
   (`erly-cluster-strategy-k8s`, most likely) is scoped, the
   trait shape gets a second look. The split mirrors the
   pattern elsewhere in erly (sans-io codec + live client per
   ADR 0017; blocking adapter + async adapter per ADR 0002).
3. **`DnsStrategy` debounce / steady-state.** Currently `steady`
   is always `false` for `DnsStrategy`. A more sophisticated
   posture would set `steady = true` after N consecutive
   identical polls, signalling to drivers that the source has
   stabilised. The trade-off: a transient DNS hiccup that flips
   one record and back would briefly flip `steady` off, which
   might be noisier than just leaving it always false. Trigger:
   a caller surfaces a load profile where extending the poll
   interval after steady-state would meaningfully reduce DNS
   traffic.
4. **`CombinedStrategy` refinements.** The base
   `CombinedStrategy` ships now with additive-union semantics
   (a node is present if any inner reports it, removed only when
   none does; a failing inner retains its peers; the combined
   errors only when all inners fail). What remains open is
   refinement for the cases additive-union deliberately does not
   model: prompt-drop-on-failure (vs the current anti-flap
   retention of a failing inner's peers) and active-disagreement
   conflict resolution (two inners with contradictory views).
   Both fall due only if a caller profile surfaces a real need;
   the additive-union default is safe and complete for the common
   static-bootstrap-plus-dynamic shape.
5. **Per-strategy retry backoff on `DiscoveryError`.** Today a
   strategy returning `DiscoveryError` is the caller's
   problem -- the caller typically retries on the next
   poll interval. A built-in backoff (extend the poll
   interval after consecutive failures, reset on success)
   would centralise that logic. Trade-off: drivers that
   already have their own retry / circuit-breaker policy
   would be fighting the strategy. Trigger: a caller
   surfaces a load profile where naive constant-interval
   polling against a failing source is the operational
   problem.
6. **`DnsStrategy::poll` `Io` vs `Resolution` classification.**
   Today every `std::net::ToSocketAddrs` failure maps to
   `DiscoveryError::Resolution`. The semantically cleaner split
   would route "network unreachable / socket I/O" failures to
   `DiscoveryError::Io` and only NXDOMAIN-shaped failures to
   `Resolution`. `std::io::Error::kind` does not surface enough
   detail to make the split clean (the system resolver flattens
   too much), and the typed source is preserved on the boxed
   `source` either way. Trigger: when a real DNS resolver crate
   (`hickory-resolver`) enters the workspace -- its error type
   does carry the record-level distinction -- the split becomes
   cheap and the classification can be tightened.

## Notes on design choices

Three load-bearing decisions:

- **Trait-based, not enum-based.** A `Strategy::Static(...) |
  Strategy::EpmdLocal(...) | ...` enum would foreclose
  third-party strategies (callers would have to fork the
  crate to add their own variant). The trait shape lets a
  caller implement `DiscoveryStrategy` for their proprietary
  registry, their config-file watcher, their database-backed
  membership table -- whatever discovery source their
  deployment has -- without forking. That extensibility is
  the value the trait adds over a hard-coded set of variants.
- **Poll-driven, not push-driven.** Polling matches the
  sans-io discipline that runs through the rest of the erly
  foundation: the driver is in control of when work happens,
  the strategy does not spawn threads / hold timers /
  callback. Sources with native streaming APIs are a real
  shape; they get their own trait (Open question 2) rather
  than being shoehorned into a callback-shaped variant of
  this one.
- **Three reference implementations in-tree, not one.** The
  tool-builder test: a third-party tool reaching for the
  discovery crate would expect at least the basics, and any
  one of `{Static, EpmdLocal, Dns}` alone is incomplete. A
  static list is the only zero-infrastructure deployment; an
  EPMD query is the natural fit for single-host development; a
  DNS lookup is the natural fit for Kubernetes / cloud
  deployments. Each covers a deployment shape the others do
  not, and a tool builder shipping against any single shape
  would bounce off if the crate covered only one of the three.
- **Sibling crates for heavyweight backends.** Kubernetes,
  Consul, gossip all have substantial integration surfaces
  (large external dependencies, deployment-specific
  configuration, watch-stream plumbing) that do not fit the
  foundation-crate shape. Sibling crates (`erly-cluster-
  strategy-k8s`, `erly-cluster-strategy-consul`,
  `erly-cluster-strategy-gossip`) are the right shape; they
  ship when their scope docs are nailed down.

## Notes on shape

The public API is designed against:

- Elixir's `libcluster`
  (`https://github.com/bitwalker/libcluster`) as the
  acknowledged design influence for the swappable-strategy
  pattern in the BEAM ecosystem.
- `lib/kernel/src/erl_epmd.erl:660-721` for the `NAMES_REQ` /
  `NAMES_RESP` wire shape `EpmdLocalStrategy` consumes (via
  `erly-epmd-blocking`).
- `std::net::ToSocketAddrs` documentation for the system-
  resolver semantics `DnsStrategy::AHost` uses.

The trait, the `DiscoveryUpdate` shape, the typed error enum,
and the four reference implementations are this crate's
choices; the wire-format claims (EPMD reply parsing) come from
`erly-epmd`'s own oracle-backed coverage.
