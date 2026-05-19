# rizer-companion-beams

Status: ready
Release: v0.1
Layer: 2 (depends on `rizer-symbols`, `rizer-etf`, and
`rizer-beam-format`; all three are same-layer peers per ADR 0009;
the .beam payloads are bytes and the API is metadata over them)
Peer-OTP: targets the full supported peer-OTP range (see
*OTP-version compatibility* below)

## What this crate is

The Rust-side packaging crate that bundles `rizer_companion`
peer-side Erlang code (compiled `.beam` blobs) as `include_bytes!`
constants. The crate has a tiny API: enumerate supported peer
OTP versions, fetch the .beam bytes that match a given peer's
runtime version, query metadata (module name, exported
functions, `vsn` attribute). The crate ships compiled artifacts
so consumers can load the companion onto a peer at runtime via
`code:load_binary/3` over rpc, without requiring the peer to
have a build toolchain or a rebar3 / mix.exs dependency.

Three consumer profiles, all served by the same shape:

1. **`rizer-anchor`** -- needs the companion's
   `install_anchor/2` entry point loaded on the peer before it
   can install lifecycle cleanup. Today the scope doc says "the
   companion library must be on the peer's code path"; with
   this crate, `Anchor::install` brings its own companion.
2. **`rizer-cluster`** (widened scope) -- the
   `ets::first_keys` and `Session`-level codec delegation
   features depend on companion-side helpers. Same install
   pattern.
3. **Future tools that want peer-side helpers but cannot
   require BEAM-side build deps** -- observability agents
   connecting to customer-owned production nodes; long-running
   forensic probes against nodes we do not control.

This is a deployment-artifact crate, deliberately separated
from `rizer-anchor` (which owns the *lifecycle contract* with
the peer-side process) so that the deployment story is
recognisably its own piece of work. The .beam bytes evolve on a
different cadence than anchor's Rust API; mixing them invites
"unrelated change in anchor commit" review noise.

## Why bundling, not rebar3 / mix.exs / remote-compile

Three deployment shapes were considered:

- **(a) Bundled .beam (this crate).** rizer's build (xtask)
  compiles `rizer_companion.erl` to .beam against the
  `mise.toml`-pinned OTP. The .beam blobs ship as
  `include_bytes!()` constants. Consumers load via
  `code:load_binary/3` over rpc. Zero peer-side build
  dependency.

- **(b) Standalone OTP application** (rebar3 / mix.exs). Ship
  companion as an `application:start`-able OTP app; consumers
  add it as a build dep to their BEAM project. Familiar to
  BEAM developers but creates a dual-language build story and
  does not work for "Rust tool connects to a peer BEAM we do
  not own" (customer prod nodes, forensic targets,
  observability agents).

- **(c) Remote compile.** Ship .erl source via RPC, ask the
  peer to `compile:forms/2` and `code:load_module/1`.
  Self-bootstrapping but requires the `compiler` app loaded
  on the peer -- usually true on dev nodes, often stripped on
  production releases. Adds a fragile runtime dep.

(a) is the default at v0.1 because it matches the "Rust tool
connects to a peer we do not own" case the wider rizer toolbox
is designed for. (b) remains viable as a parallel path for
consumers who explicitly want rebar3 integration; the .erl
source ships in this crate's `companion/` directory and is
identical to what (b) would distribute. (c) is deferred --
becomes viable when rizer has enough AST / compile machinery
to bootstrap from Rust-side sources, which is years away.

## Scope

A `CompanionBeams` enumeration plus a small API for picking the
right .beam for a peer's OTP runtime.

### Public surface

```rust
/// One supported peer OTP major version, with the .beam blob
/// compiled against it.
pub struct CompanionBeam {
    /// OTP major version this .beam was compiled against
    /// (e.g. 26, 27, 28).
    pub otp_major: u32,
    /// Module name encoded in the .beam (always
    /// `rizer_companion`; exposed for asserting against the
    /// peer's `code:which/1` result post-load).
    pub module: Atom,
    /// Companion library version, parsed from the .beam's
    /// `vsn` attribute. Bumps when the companion's wire-shape
    /// protocol with rizer-anchor / rizer-cluster changes.
    pub companion_vsn: u32,
    /// The raw .beam bytes, ready to feed to
    /// `code:load_binary/3` on the peer.
    pub bytes: &'static [u8],
}

/// Iterate all bundled .beam variants, in ascending
/// `otp_major` order. The set is fixed at compile time
/// (`include_bytes!` constants); the slice is `'static`.
pub fn all() -> &'static [CompanionBeam];

/// Pick the .beam whose `otp_major` matches the peer's OTP
/// major version. Returns `None` if the peer is outside the
/// bundled range; consumers (typically `rizer-anchor`) surface
/// this as a typed error naming the OTP version they saw and
/// the range they support.
pub fn for_otp_major(major: u32) -> Option<&'static CompanionBeam>;

/// The companion's wire-shape protocol version that *this
/// build of rizer-companion-beams* knows how to drive. The
/// `vsn` attributes inside each bundled .beam must all equal
/// this value at compile time (CI gate via `xtask
/// gen-companion-beams`); a mismatch is a packaging bug.
pub const COMPANION_PROTOCOL_VSN: u32 = /* set at build time */;
```

### Identity types

- `Atom` from `rizer-symbols`. The companion's module name is
  an atom; the API surfaces it via the canonical type to keep
  consumers from re-parsing.
- No other identity types appear at the public surface; the
  .beam bytes are opaque payloads.

### How consumers use this

`rizer-anchor::Anchor::install` (and parallel installers in
`rizer-cluster`, etc.) follow this sequence:

1. Query the peer's OTP major via `erlang:system_info(otp_release)`
   over rpc.
2. `for_otp_major(major)` to pick the right .beam.
3. `code:load_binary(rizer_companion, "rizer_companion.beam",
   <bytes>)` over rpc.
4. Verify the loaded `vsn` matches `COMPANION_PROTOCOL_VSN`
   (in case the peer already had an older companion loaded).
5. Proceed with `install_anchor/2`.

Each step's typed error variant lives in the consuming crate
(`AnchorError::PeerOtpUnsupported`, `AnchorError::CompanionLoadFailed`,
`AnchorError::CompanionVsnMismatch`), not here. This crate's
job is to ship bytes and metadata; it does not own the
network protocol.

## OTP-version compatibility

The companion `.erl` source compiles against multiple OTP
majors; rizer ships one .beam per supported OTP major. The
matrix grows linearly with the supported peer-OTP range
(per `docs/stewardship/peer-otp-range.md`), not with consumer
count.

**Build-time policy.** `xtask gen-companion-beams` invokes
`erlc` once per OTP major in the supported range, sourcing each
`erlc` from the mise registry. The xtask is idempotent: on a
clean tree, re-running produces no diff (CI gate). The xtask
fails loudly if any `erlc` invocation produces a different
`vsn` than the others -- the protocol version is a single
contract across the matrix, not per-OTP-version.

**Bumping the range.** Adding OTP 29 (when it ships) is a
mechanical xtask call plus a single commit. Dropping OTP 26
(when peer-otp-range drops it) is the same: delete the .beam
blob, update `for_otp_major`'s constant list, commit. The
range and the bundled matrix stay in lock-step.

**Why per-OTP-major, not a single .beam targeting the oldest.**
BEAM .beam files carry a min-OTP-version stamp and feature
flags; cross-version compat is typically backward only,
sometimes neither. Compiling against the oldest supported and
relying on forward-compat fails on (e.g.) calls to BIFs
introduced in newer OTPs. Shipping per-major .beams avoids the
"compiles fine on dev but fails to load on customer prod
running newer / older OTP" surprise. The cost is a small
matrix; the alternative is brittleness we cannot guarantee.

## Out of scope

### Out of domain

- **The companion's Erlang source-level API and lifecycle
  contract.** Owned by the consumer that calls into it
  (rizer-anchor, rizer-cluster, future). This crate ships
  bytes and an OTP-version selector; it does not document
  the `install_anchor/2` callback signature or the message
  protocol with peer-side processes.
- **Generic Erlang code distribution.** This crate ships
  exactly one Erlang library (`rizer_companion`). Tooling
  for shipping arbitrary Rust-generated Erlang code is the
  longer-term "remote-compile or Rust-side AST" story
  (deployment option (c)); not relevant here.

### Deferred (with engineering reason)

- **Source-side `companion/` directory shipped to consumers
  who want option (b).** The .erl source already lives in
  this crate's tree (it's what xtask compiles). Publishing a
  rebar3-installable package out of the same source is
  additional work (a `rebar.config`, an OTP app file, a
  release process for the standalone package) that earns its
  place when a consumer asks. Lower-cost path until then:
  this crate's `companion/` directory is reachable via
  `git` and a consumer who wants rebar3 integration can
  copy the source.
- **Hot upgrade of the companion on a peer that already has
  an older `vsn` loaded.** Initially, `Anchor::install`
  fails with `CompanionVsnMismatch` when the peer has a
  stale version; the operator manually purges it before
  retry. Implementing in-place upgrade (`code:purge` +
  `code:load_binary` chain) earns its place when an
  operator reports the manual purge as friction.

## Definition of done for v0.1

- `CompanionBeam` struct exists with the documented fields;
  `all()`, `for_otp_major(_)`, and
  `COMPANION_PROTOCOL_VSN` constant exist with the documented
  shapes.
- `companion/rizer_companion.erl` source committed; the
  source-level API surface (`install_anchor/2`, etc.) is
  documented inside the .erl file with doc comments and
  cross-referenced from `rizer-anchor.md` Companion library
  contract.
- `xtask gen-companion-beams` target produces .beam files for
  each peer-OTP-range major; the workspace `Cargo.toml`
  includes the .beams as `include_bytes!()` payloads.
- One .beam per supported peer-OTP major committed under
  `crates/rizer-companion-beams/beams/`. v0.1 targets OTP 26
  / 27 / 28 (the current peer-OTP range). Each .beam has the
  same `vsn` attribute equal to `COMPANION_PROTOCOL_VSN`.
- CI gate via `cargo xtask check-companion-beams`: re-running
  `gen-companion-beams` against the committed source produces
  no diff against the committed .beams (catches drift between
  source and bundled artifacts).
- All five workspace gates green: `cargo build --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`).
- Public API has no `unsafe`.  No `unwrap` on user-supplied
  input.  Framework-level invariant violations (corrupt bundled
  .beam, `vsn` mismatch between blob and `COMPANION_PROTOCOL_VSN`
  constant) panic loudly per the fail-fast rule in
  `docs/stewardship/resilience.md`; these are packaging bugs, not
  runtime conditions.
- Scope-doc Status is `ready`, Release is `v0.1`, and the
  per-crate at-a-glance row in `02-roadmap.md` is updated.

## Test strategy

- **Unit tests.** `tests/api.rs`. `all()` returns at least one
  entry; each entry's `otp_major` falls inside the documented
  range; each entry's `bytes` is non-empty; each entry's
  `module` parses as `rizer_companion`; each entry's
  `companion_vsn` equals `COMPANION_PROTOCOL_VSN`.
  `for_otp_major(_)` returns `Some` for every bundled major
  and `None` for one outside the range.
- **BEAM-file fixture validation.** A test feeds each
  bundled .beam through `rizer-beam-file` (or whichever crate
  parses BEAM containers) to assert the `Atom` / `Code` /
  `Attr` chunks parse cleanly and the `vsn` attribute matches
  what the API claims. This is the integration point with the
  rest of the format-crate stack -- if a .beam ever ships
  malformed, the test catches it before consumers do.
- **Cross-OTP-major round trip.** Optional, deferred: an
  integration test that, for each supported OTP major, spawns
  a real BEAM via mise, loads the matching .beam via
  `code:load_binary/3`, and confirms `code:which(rizer_companion)`
  reports the module loaded. Earns its place when the
  multi-OTP CI matrix lands (the plan.md "multi-OTP fixture
  infrastructure" parked thread).

## Runtime stance

This crate is data + a tiny picker function. No state machine,
no I/O, no async. The bundled .beams are `'static` byte slices.
The `CompanionBeam` struct is `Clone + Send + Sync + 'static`.
It is not `Copy`: `Atom` is `Arc<str>`-backed. Consumers integrate
with `rizer-rpc` to push the bytes over the wire; the
networking concerns live in those crates.

## Open questions

1. **Crate location vs sibling.** This crate sits alongside
   `rizer-anchor`; both are at layer 2 or 6 (anchor is layer 6
   due to its `rizer-erldist-blocking` dependency, this crate
   is layer 2 since it's data-only). The dependency direction
   is `rizer-anchor` -> `rizer-companion-beams` (anchor pulls
   in the bytes to install). No cycle. Documented here so a
   future reader does not propose merging the two.

2. **Should the source `companion/rizer_companion.erl` be
   visible to consumers as a `companion::SOURCE` constant
   (for documentation, audit, or option-(b) consumers)?** v0.1
   says no; the source is in the tree (under git) but not in
   the API. If a consumer asks for programmatic access, expose
   it as `pub const SOURCE: &'static str = include_str!(...);`.
   No cost to add later.

3. **What does `Anchor::install` do when no `.beam` matches the
   peer's OTP major?** Today's answer per *Out of scope*:
   `Anchor::install` returns
   `AnchorError::PeerOtpUnsupported { saw, range }`. The
   alternative (compile-on-load via deployment option (c))
   is deferred indefinitely; this crate's matrix is the
   first-class path.

## Notes on design choices

Three load-bearing decisions:

- **Bytes-as-data, not a runtime artefact fetcher.** An
  alternative shape: have rizer-anchor fetch the .beam from a
  CDN or build-output URL at install time. Rejected. The
  rizer-tool author cannot guarantee their consumers have
  network access to a CDN, and audit trails for "what bytes
  did we load onto the peer" become impossible if the source
  is mutable. `include_bytes!` is reproducible, auditable, and
  works in air-gapped environments.

- **One .beam per supported OTP major, not one universal
  .beam.** Rejected the "compile against the oldest, rely on
  forward compat" shape -- BEAM `.beam` files do not promise
  forward compat across major releases. The matrix is small
  (3 .beams at v0.1; one per major OTP in the supported
  range) and the cost is mechanical.

- **Layer 2 placement.** This crate is data + a picker
  function; it does not orchestrate anything. The `Atom`
  type dependency is the only reason it's at layer 2 rather
  than layer 0. Keeping it low means application-tier crates
  can depend on it without dragging the protocol stack
  along.

## Notes on shape

The `.beam` bytes are not a rizer abstraction -- they are
exactly what `erlc` produces, byte-for-byte. We do not
post-process them, strip them, or annotate them. Whatever
shape `erlc` emits is what we ship. This is deliberate: the
audit trail is "rerun xtask gen-companion-beams against the
committed source and the mise-pinned OTP; diff against the
committed .beams. Identical = no tampering." Any
post-processing would break that audit shape.
