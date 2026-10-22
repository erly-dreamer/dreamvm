# erly-test-epmd

Status: ready
Layer: not in the layer map (INTERNAL test-infra, like `xtask` and
`erly-otp-harness`; excluded via the `cmd_check_layers` exclusion
set)
Publish: no (`publish = false`)

## What this crate is

INTERNAL test infrastructure -- the workspace EPMD coordinator. It
is NOT a caller-facing crate: it has no runtime callers, is
never published, and is excluded from the layer map. Its only
callers are `xtask` (the `test-epmd start` / `stop` subcommands and
the `preflight` bracket) and `erly-otp-harness` (the `SHARED_EPMD`
port-file handshake).

It owns ONE `epmd -daemon` for a whole `xtask preflight` run so the
realotp test binaries share it instead of each spawning (and
leaking) their own.

## Why it exists

Each test binary otherwise spawns its own `epmd -daemon` via the
per-binary `SHARED_EPMD` static in `erly-otp-harness`. Rust does not
run `Drop` on statics at process exit, and `epmd -daemon`
double-forks and reparents to init, so those daemons LEAK --
thousands accumulate across preflight runs and exhaust the cgroup
pid budget, surfacing as `EAGAIN` fork/exec flakiness. One
coordinator daemon with an explicit start/stop lifecycle collapses
the per-run spawn count from `O(M binaries)` to `O(1)` and never
leaks, because the lifecycle is explicit rather than
RAII-through-a-static.

The alternatives were declined. A system EPMD on 4369 is hostile to
CI sandboxing and to hosts where 4369 is already bound.

An in-process Rust EPMD was declined for a specific, load-bearing
reason -- **not** because it is heavier. The workspace already ships
one: `erly-epmd-host-{core,tokio}` (`EpmdHost`), and dreamvm's
`dreamvm-test-epmd` wraps exactly that in-process instead of
spawning a daemon. That is correct *for dreamvm* -- it controls both
ends of its own distribution tests and is not the OTP oracle. It is
deliberately WRONG here: erly's realotp suite is the differential
oracle against real OTP, whose entire discipline is "test against
the genuine thing, do not trust your own model." Routing the realotp
path through erly's own `EpmdHost` would have erly partly grading its
own homework on the EPMD component. So this coordinator manages the
lifecycle of the **real** `epmd -daemon` rather than substituting
erly's own server. **Do not "simplify" this crate by swapping in
`EpmdHost`** -- that quietly weakens the oracle. (dreamvm consuming
`EpmdHost` is the right direction; erly's *oracle* using the real
daemon is also right. Both, for opposite reasons.)

## Scope

### Public surface

```rust
/// Basename of the coordinator port file, under the resolved
/// target directory.
pub const PORT_FILE_NAME: &str;

/// Operational failure of the coordinator. Callers log or
/// downgrade these; the `io::Error` source is preserved (not
/// stringified). Variants: `Spawn` (`mise exec -- epmd` could not
/// spawn), `NoBind` (spawned but never bound within the probe
/// budget across every retry), `Io` (port-file filesystem error).
pub enum Error { /* Spawn, NoBind, Io */ }

/// Absolute, cwd-independent path to the coordinator port file:
/// an absolute `CARGO_TARGET_DIR` if set, else
/// `<workspace-root>/target`, joined with `PORT_FILE_NAME`. This is
/// the single source of truth `xtask` and `erly-otp-harness` share.
pub fn port_file_path() -> PathBuf;

/// Read + parse the port file. `None` on every failure mode
/// (absent, unreadable, malformed, zero port). Does NOT probe
/// liveness -- the caller verifies the daemon is up.
pub fn read_port_file() -> Option<u16>;

/// `read_port_file` against an explicit path (unit-testable
/// without a live EPMD or the real target directory).
pub fn read_port_file_at(path: &Path) -> Option<u16>;

/// Spawn one coordinator `epmd` on a fresh ephemeral port (with
/// bind-race retries), probe it, write the port file. Returns the
/// chosen port.
pub fn start() -> Result<u16, Error>;

/// Read the port file, kill the daemon via `epmd -kill`, remove
/// the file. Idempotent: an absent file is a no-op.
pub fn stop() -> Result<(), Error>;
```

### The handshake and the bulletproof fallback

`start` spawns the daemon via `mise exec -- epmd` (matching the
mise.toml-default OTP the realotp test stage uses; EPMD's wire
protocol is version-stable), probes it with a plain TCP connect,
and writes the port. `erly-otp-harness` reads the port via
`read_port_file` before spawning its own daemon and probes it with
its existing `port_please` check; on ANY failure -- file absent,
unreadable, malformed, or the port unreachable -- it falls back to
spawning its own daemon. So a broken or absent coordinator degrades
every test to the pre-coordinator behaviour, and plain `cargo test`
(no coordinator, no port file) always spawns-own.

### Preflight lifecycle

`xtask preflight` brackets its stages with a `PreflightEpmd` stack
guard (in `xtask`, wrapping `start` / `stop`). `start` is
best-effort -- a failure logs a warning and leaves no port file, so
a coordinator problem never fails preflight. The guard's `Drop`
runs `stop` on every exit path (ok return, an early `Err(...)` from
a failed stage, or an unwinding panic), because a stack local
DOES run its destructor -- unlike the leaking `SHARED_EPMD` static.

## Out of scope

- **An in-process Rust EPMD.** Declined here; that is a separate
  effort (dreamvm's `dreamvm-test-epmd` runs the erly-owned EPMD
  host in-process). This crate deliberately shells out to the real
  `epmd` so preflight exercises the same daemon the tests would use
  otherwise.
- **A general EPMD client.** The liveness probe is a plain TCP
  connect; the crate pulls in neither the EPMD client crate nor a
  runtime. Richer probing lives in `erly-otp-harness`
  (`port_please`) and `erly-epmd-blocking`.

## Dependencies

None beyond `std`. The coordinator spawns `epmd` as a subprocess
via `mise exec` and probes it with `std::net::TcpStream`, keeping
the crate a leaf in the (test-infra) dependency graph.

## Testing

Unit tests cover the port-file round trip (write then read), the
`None` fallback on absent / malformed / zero-port files (via the
injectable-path `read_port_file_at`), the absolute + correctly-named
path resolution, default and relative-target fallback, absolute-target
selection without process-environment mutation, and that `free_port` yields
a non-zero port. The
end-to-end start/kill lifecycle against a real `epmd` is exercised
by `xtask preflight` itself.
