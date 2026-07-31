# erly-port-info

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`port_info` fields `memory`, `monitors`, `monitored_by`, `parallelism`,
`queue_size`, `os_pid`, and `locking` were added in R16B / OTP 17;
`monitored_by` in OTP 19. All are in scope; the crate targets OTP 26+.)

## What this crate is

The sans-io codec in the ADR-0029 capability triplet for OTP's port
inspection BIFs. Covers three BIFs:

- `erlang:ports/0` -- list all live port identifiers on a node.
- `erlang:port_info/1` -- full property list for a single port
  (id, connected, links, name, input, output, registered_name, os_pid).
- `erlang:port_info/2` -- single-key query for any of the 14 documented
  items (adds memory, locking, monitors, monitored_by, parallelism,
  queue_size to the port_info/1 set).

No static-analysis counterpart. The wire shapes are simple enough that
this crate is at once the codec and the "offline" representation.
`erly-port-info-blocking` and `erly-port-info-tokio` drive its calls
through their runtime adapters.

Caller profile: tool builders writing operator dashboards, port leak
detectors, OS-process correlation tools, or any Rust service that needs
to enumerate and inspect BEAM ports from outside the VM. The sans-io
shape lets the same encoders and decoders appear in a sans-io caller
(a future `erly-cluster` delegation path) without pulling in the
blocking-I/O stack.

Reference: `erts/preloaded/src/erlang.erl:5085-5087, 12248-12322` and
`erts/doc/src/erlang_port_info.md`.

## Scope

### Crate-wide shape

Three public encoders, three public decoders, one key enum, two typed
reply types, and one error type. All functions are pure: `Term` in,
`Result<T, PortInfoError>` out. No I/O, no `Adapter`, no connection
management.

The blocking and tokio callers call these encoders, drive the round trip
through their runtime's adapter, and feed replies to these decoders.

### Encoders

- `encode_ports_call() -> RpcEnvelope` -- the `erlang:ports()` call.
  Args is `Nil` (no arguments).
- `encode_port_info_call_all(port: &Port) -> RpcEnvelope` -- the
  `erlang:port_info(Port)` form; returns a proplist.
- `encode_port_info_call_item(port: Port, item: &Item) -> RpcEnvelope`
  -- the `erlang:port_info(Port, Item)` form; returns `{Item, Value}`
  or `undefined`.

### Item enum

The `Item` enum covers the 14 documented keys for `port_info/2`:
`Connected`, `Id`, `Input`, `Links`, `Locking`, `Memory`, `Monitors`,
`MonitoredBy`, `Name`, `OsPid`, `Output`, `Parallelism`, `QueueSize`,
`RegisteredName`. Each variant encodes as its documented wire atom.

### Per-BIF reply shapes

**`ports/0`**

OTP returns `[port()]`. Decoded to `Vec<Port>` (the `erly-symbols`
type). An empty list returns `Ok(vec![])`.

**`port_info/1`**

OTP returns either the atom `undefined` (port not open) or a proplist
containing at minimum `id`, `connected`, `links`, `name`, `input`,
`output`. The item `registered_name` appears only when the port is
registered. All other keys are silently ignored (forward-compatibility).

`os_pid` is always present in the OTP 26-29 proplist: `ERTS_PORT_INFO_1_ITEMS`
(`erl_port.h:100-108`) unconditionally includes `am_os_pid`, and
`erts_bld_port_info` (`erl_bif_info.c:3801-3804`) always emits a value.
The value is `undefined` for non-spawned ports (fd, spawn_fd) and a
non-negative integer for ports opened via `spawn` or `spawn_executable`.

Decoded to `Option<PortInfo>`: `None` for a dead port, `Some(info)` for
a live port.

`PortInfo` fields:
- `id: Option<u64>` -- always present in OTP's default proplist.
- `connected: Option<Pid>` -- always present.
- `links: Vec<Pid>` -- always present; may be empty.
- `name: Option<String>` -- always present; charlist decoded to String.
- `input: Option<u64>` -- always present.
- `output: Option<u64>` -- always present.
- `registered_name: Option<Atom>` -- absent when the port has no name.
- `os_pid: Option<u64>` -- `None` when OTP returned `{os_pid, undefined}`
  (non-spawned ports); `Some(n)` for the OS pid of spawned ports.

All fields are `Option` or `Vec` rather than `T`; the decoder populates
from the proplist and leaves absent keys at their `Default` value.

**`port_info/2`**

OTP returns either the atom `undefined` (port dead) or a `{Key, Value}`
tuple (live port). Special case: `port_info(P, registered_name)` returns
`[]` when the port has no registered name.

Decoded to `Option<PortInfoItem>`:
- `None` when OTP returned `undefined` (port dead).
- `Some(item)` when the port is alive.

`PortInfoItem` variants match 1-to-1 with the `Item` enum:
- `Id(u64)`, `Input(u64)`, `Output(u64)`, `Memory(u64)`,
  `QueueSize(u64)` -- non-negative integers.
- `Connected(Pid)` -- the connected process.
- `Links(Vec<Pid>)`, `MonitoredBy(Vec<Pid>)` -- process lists.
- `Monitors(Vec<Pid>)` -- decoded from `[{process, Pid}]`.
- `Locking(Locking)` -- typed enum: `None`, `PortLevel`, or
  `DriverLevel` (all three atoms from the OTP type spec at
  `erts/preloaded/src/erlang.erl:12284`).
- `Parallelism(bool)` -- `true` or `false` atom.
- `Name(String)` -- charlist decoded to String.
- `OsPid(Option<u64>)` -- inner `None` for `{os_pid, undefined}`.
- `RegisteredName(Option<Atom>)` -- `None` when OTP returned `[]`.

### Error type

`PortInfoError` covers the codec-side failure modes:
- `BadRpc { call, reason }` -- `{badrpc, Reason}` remote-crash envelope
  from `rpc:call/4`; moves the full reason term into the error verbatim,
  preserving its nested storage.
- `UnexpectedReply { call, got }` -- wrong top-level shape (not a list,
  not `undefined`, etc.).
- `MalformedPropertyList { call, got }` -- proplist entry is not a
  two-element atom-keyed tuple.
- `WrongValueType { key, call, got }` -- value has the wrong type for
  its key.
- `NonPidInList { key, call, got }` -- a list-typed field (links,
  monitored_by) contains a non-pid element.
- `UnknownLockingValue { value, call }` -- `locking` atom is not
  `port_level` or `driver_level`.

All error variants carry `TermDescription` (from `erly-etf`) for
diagnostic payloads -- never raw `Term` clones (too large) and never
synthesised string fallbacks (fabrication). The blocking error type
`PortInfoClientError` wraps `PortInfoError` via `#[from]`.

### Behavioural guarantees

- **No fabrication.** Any unexpected wire shape returns a typed error;
  nothing is coerced or defaulted from a bad value.
- **Forward-compatible.** Unknown proplist keys in `port_info/1` replies
  are silently ignored so the crate keeps decoding when a newer OTP
  version adds keys.
- **Dead-port signal.** OTP's `undefined` reply decodes to `Ok(None)`,
  never to an error; the error variants cover shape mismatches only.
- **`[]` for unregistered name.** OTP's `port_info(P, registered_name)`
  returns `[]` (not `undefined`) when the port has no name. The decoder
  handles this at `parse_port_info_item_reply` before entering the
  tuple-matching path; it surfaces as `Some(RegisteredName(None))`.
- **BigInt byte counters.** Very long-running ports can accumulate byte
  counts that overflow `i32`. `term_to_u64` from `erly-etf` handles
  all three integer shapes (`SmallInteger`, `Integer`, `BigInt`) for any
  field typed `u64`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom`, `Pid`, `Port` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Port control / port_command.** Write operations; this crate is
  read-only inspection. Write operations require a separate
  safety-and-ownership design not appropriate for a read-only codec.
- **Port ownership transfer.** `erlang:port_connect/2` is a side-
  effecting BIF; out of domain for a pure codec.
- **Async / tokio.** ADR 0002. Foundation crates are sans-io; runtime
  choice belongs to the client tier (`erly-port-info-blocking`,
  `erly-port-info-tokio`).
- **Salsa.** ADR 0003. Foundation crates are pure data.

### Deferred (with engineering reason)

- **Port link-list order guarantee.** OTP does not guarantee a stable
  ordering of the `links` list. Tests assert list length, not order.
  A normalisation utility (sort by pid fields) is useful but deferred;
  no caller has asked for it yet and the tool-builder test does not
  demand it for v0.1. <!-- allowed-no-caller --> The `links` surface
  itself is complete; this would be a sort helper layered on top --
  speculative ergonomics on a complete surface per
  `docs/stewardship/scope-and-completeness.md`.

## Definition of done for v0.1

- [x] `encode_ports_call`, `encode_port_info_call_all`,
  `encode_port_info_call_item` produce correct `RpcEnvelope` values
  (module, function, args, label).
- [x] `parse_ports_reply` decodes port lists and typed errors.
- [x] `parse_port_info_reply` decodes proplists, the `undefined` dead-
  port signal, unknown-key forward-compat, and all typed error paths.
- [x] `parse_port_info_item_reply` decodes all 14 `Item` variants
  including the `[]`-for-unregistered-name special case.
- [x] `PortInfoError` covers all codec failure modes with
  `TermDescription` payloads; display strings name the call and shape.
- [x] `tests/encoding.rs` -- encoder shape tests; no `Adapter`.
- [x] `tests/decoding.rs` -- decoder happy path + typed-error paths
  for all three parse functions.
- [x] `tests/oracle.rs` -- ADR-0008 differential oracle over a
  committed `tests/fixtures/port_info_oracle.toml` captured from the
  pinned OTP (regenerated by `cargo xtask gen-port-info-oracle`).
- [x] Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] No `erly-erldist-blocking` dep in `Cargo.toml`.
- [x] `just gate` passes (fmt-check + check-layers).
- [x] `cargo clippy -p erly-port-info --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Format-crate tier. The decoder trusts that the remote node is one the
caller chose to connect to; it does not defend against adversarial
BEAM replies. Decode errors surface as typed `PortInfoError` values;
no panics on malformed input. `unwrap` after a length guard is fine;
`unwrap` on user-supplied input is never.

Same-access caveat: a user attacking their own toolchain is out of scope.

## Performance budget

**Workload.** Operators typically call `ports/0` once to enumerate, then
`port_info/1` or `port_info/2` for each port of interest. Realistic N:
tens to low hundreds per query cycle.

**Budget.** "Don't be embarrassing" for cold paths. The decoder is
allocation-proportional to the proplist length and the charlist string
for `name`. Proplist keys are borrowed without temporary `String`
allocations, and known-length lists use `Vec::with_capacity`. Extracting
a `Port` or `Pid` retains one shared-backing clone because `Term`'s
stack-safe `Drop` prevents moving variant fields in safe Rust. The
single-item encoder consumes its `Port` and moves it into the request.
The all-items encoder borrows because clients retain that identity for a
possible `PortDead` error.

**Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a second
caller whose performance profile makes the codec a bottleneck.

## Test strategy

**`tests/encoding.rs`** (12 tests). Verify module, function, args,
and label for all three encoders. Each `Item` variant wire atom is
tested. Pure-function; no `Adapter`, no `PortInfoClient`.

**`tests/decoding.rs`** (53 tests). Verify happy paths and typed-
error paths for all three parse functions. Covers:
- `ports/0`: empty, non-empty, non-list, non-port element.
- `port_info/1`: `undefined`, bare nil (rejected as `UnexpectedReply` --
  `/1` is `[ResultItem] | undefined`, never a bare `[]`), full proplist,
  `registered_name`, `os_pid` present, `os_pid` undefined, unknown keys,
  non-list, malformed entry, wrong types.
- `port_info/2`: all 14 `Item` variants; `undefined`; `[]` for
  registered_name; wrong key; wrong value types; non-pid in lists.

**`src/error.rs` inline tests** (5 tests). Per-`PortInfoError` variant
`Display` and `From` coverage.

**`tests/oracle.rs`** (1 test). ADR-0008 differential oracle.
`cargo xtask gen-port-info-oracle` drives `oracles/port-info/probe.erl`
against the pinned OTP: the probe opens one live `cat` port (spawned,
real os_pid), captures `ports/0`, the full `port_info/1` proplist, and
`port_info/2` for every documented item (including `registered_name`
absent vs present), then closes a second port for the dead-port
`undefined` reply. Each raw reply is committed as `term_to_binary` hex
in `tests/fixtures/port_info_oracle.toml`. The test decodes each reply
via erly-etf, runs it through the matching `parse_*_reply` decoder, and
asserts the typed result against the scenario's declared shape. The
committed bytes run by default; no live OTP at test time.

Real-OTP integration tests live in `erly-port-info-blocking` and
`erly-port-info-tokio`.

## Runtime stance

Sans-io. No threads, no async executor, no I/O handles. Pure
transformations on `erly_etf::Term` values.

## Open questions

None outstanding for v0.1.

## Notes on design choices

**`[]` for unregistered `registered_name`.** OTP's `port_info/2`
returns `[]` (the nil list) -- not `{registered_name, undefined}` and
not the atom `undefined` -- when a port has no registered name. This is
distinct from the dead-port signal (atom `undefined`). The decoder
handles this before the generic `{Key, Value}` path by matching
`Term::Nil` when `item == Item::RegisteredName` and returning
`Some(PortInfoItem::RegisteredName(None))`. The `port_info/1` form
simply omits the `registered_name` key from the proplist entirely for
anonymous ports; there is no `[]` confusion on that path.
Reference: `erts/doc/src/erlang_port_info.md` and
`erts/preloaded/src/erlang.erl:12309`.

**BigInt for byte counters.** Very long-running ports can emit byte
counts that do not fit in `i32`. The `term_to_u64` helper from
`erly-etf` handles `SmallInteger(u8)`, `Integer(i32)`, and
`BigInt` (little-endian, up to 8 digits). Counters beyond `u64::MAX`
are astronomically unlikely and surface as `WrongValueType`.

**`os_pid` is `Option<u64>`.** OTP unconditionally includes `am_os_pid`
in the `port_info/1` proplist (`erl_port.h:100-108` includes `am_os_pid`
in `ERTS_PORT_INFO_1_ITEMS` without a conditional); the "key absent"
case for `port_info/1` is therefore unreachable in practice, and the
type is `Option<u64>`: `None` when OTP returned `{os_pid, undefined}`
(non-spawned port), `Some(n)` for a spawned port with an OS pid.
`PortInfoItem::OsPid(Option<u64>)` from `port_info/2` carries the same
inner semantics.

**`Locking` enum types all three documented atoms.** OTP's type
spec at `erts/preloaded/src/erlang.erl:12284` (and
`erts/preloaded/src/erts_internal.erl:269`) declares
`Locking :: 'false' | 'port_level' | 'driver_level'`. The decoder
maps all three: `false -> None`, `port_level -> PortLevel`,
`driver_level -> DriverLevel`. The in-tree C emitter at
`erts/emulator/beam/erl_bif_info.c:3863` currently only branches
on the two driver-locking modes -- so `Locking::None` is
unreachable from a stock OTP build today -- but a future
driver-model change or a third-party port driver could still
produce `false` per the spec. The spec is the contract per
`docs/stewardship/ecosystem-citizenship.md` ("Cite OTP source as
authority"); decoder follows the spec, not the emitter.

**Monitors decoded from `[{process, Pid}]`.** OTP documents
`{monitors, [{process, Pid}]}` for port monitors. The decoder extracts
the pid from each `{process, Pid}` tuple and returns `Vec<Pid>`. If the
format tag is not `process`, the entry surfaces as
`PortInfoError::NonPidInList`. Future OTP versions might add
`{port, PortId}` entries to this list; those would surface as the same
error until the crate is extended. Documented here as a forward-compat
note.

**Charlist to String.** OTP's `name` field is a charlist
(`[non_neg_integer()]`). The decoder iterates over the list, converts
each `SmallInteger(u8)` or `Integer(i32 >= 0)` to a Unicode scalar, and
builds a `String`. Port command names in practice are ASCII; the OTP
docs do not restrict to ASCII, so the decoder accepts any valid Unicode
scalar. An invalid scalar (code point out of range) surfaces as
`WrongValueType { key: "name", ... got: OtherShape }`.
