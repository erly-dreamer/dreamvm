<!-- Maintainer-only internal record. Not part of the public learning path. -->

# Public API contract review, 2026-07

Maintainer-only internal record. Not part of the public learning path.

A pre-1.0 whole-surface read of `dreamvm-native`: where the contracts did not
compose, what was fixed outright, and the decisions that remain open. The
fixes landed with this review are summarized at the end so the open items can
be read against the surface as it now stands. Evidence lines cite the external
consumers (`tests/external-consumers/`) and examples because they are the
"does it compose from outside" proof the SDK maintains.

## Open decisions, ranked

Decisions 1 and 2 were researched and resolved after the review landed; the
resolutions are recorded inline below. Decision 3 stands as written.

### 1. `NamedNodeBootError` is typed but unreachable by type — RESOLVED: Option A, amended

Adopted with one correction the review missed: the accessor cannot live on
`BeamBootError` itself because `dreamvm-host-runtime` sits below
`dreamvm-node` in the layer graph and cannot name `NamedNodeBootError`. The
landed shape is the extension trait `BeamBootErrorNodeExt` in `dreamvm-node`
(the `VmConfigNodeExt` precedent), whose `as_named_node_source()` performs
the downcast once, beside the type it projects. Its rustdoc records the
pattern for future DREAM-shipped runtime services: the typed projection
lives in the crate that owns the service's error type. The external
consumer proves reachability by type with no caller-side downcast.

`VmConfigNodeExt::named_node` registers a runtime service; its failure
(`NamedNodeBootError`: empty cookie, invalid ticktime, `net_kernel` name
collision, process limit, EPMD, node coordination) surfaces on `Vm::start` as
`BootError::Beam` with `BeamBootStage::RuntimeService`, whose typed accessor
returns only `&dyn Error`. The variants are genuinely distinct recovery paths
and each carries a real source chain, yet an application reaches them only by
downcast. The facade re-exports the type, which advertises matchability it
does not deliver on the boot path.

- Option A (recommended): add a typed accessor on `BeamBootError`
  (`as_named_node_source() -> Option<&NamedNodeBootError>`), mirroring the
  existing `as_application_boot_source` / `as_kernel_application_source`
  pattern. One item added, downcast removed, feature-invariance untouched
  (the accessor is `beam`-gated like its siblings).
- Option B: a dedicated `BeamBootStage::NamedNode` stage. Heavier: stage is a
  feature-invariant classifier and adding stages for each runtime service does
  not scale.
- Option C: status quo, document the downcast. Weakest: it contradicts the
  "match the enum, never parse text" rule stated in
  [Failures and cancellation](05-lifecycle.md).

### 2. `BootExecError` and `BootScriptError` leak executor layering — RESOLVED: Option A

`BootScriptError` is no longer re-exported from `embed`. The verified basis:
the external consumer's only uses were an `Error`-trait assertion and a
source extractor — no variant was ever matched for a distinct action.
`BootExecError::Script(_)` remains matchable and its payload reachable
through `Error::source`; `BootExecError` itself stays, as recommended
(`HaltRequested(i32)` and the detached `OwnedTerm` reasons are matched
today).

Neither is ever a standalone facade return. `BootExecError` exists publicly
only behind `BeamBootError::as_application_boot_source`; `BootScriptError`
only as the `#[from]` source inside `BootExecError::Script`. Their variant
richness (driver liveness, apply wedges, boot-script grammar) is diagnostic,
not recovery-distinct: at the facade the actionable signal is
`BeamBootStage::ApplicationBoot`.

- Option A (recommended): stop re-exporting `BootScriptError` from `embed`;
  its content remains reachable through `Error::source` display chains, and
  nothing external can take a different action on `EtfDecode` vs
  `PrimLoadFailed` (all three variants are packaging failures with string
  payloads). Two levels of leaked layering become one.
- Option B: also collapse `BootExecError` to an opaque wrapper. Not
  recommended yet: `HaltRequested(i32)` is a real, distinct outcome (embedded
  boot scripts can halt deliberately) and the detached `OwnedTerm` reasons
  follow the same decode-the-reason contract as `EvalError::Raised`.
- Option C: status quo. Costs two inventory items whose variants no consumer
  can act on differently.

### 3. `LocalClusterStartError` duplicates the Tokio-task failure shape

`StartTaskCancelled` / `StartTaskPanicked` / `TokioRuntime` structurally
mirror `BootError::HostTaskCancelled` / `HostTaskPanicked` / `Runtime`. Same
information, different owning layer. Not proposed for merging -- a cluster
start is not a VM boot, and reusing `BootError` variants would couple the
types -- but recorded so the next error-taxonomy pass sees the duplication
was deliberate, not accidental. No action recommended before 1.0.

## Reviewed, resolved as no-change

These were flagged by the review hunt and are recorded here so they are not
re-litigated without new evidence.

- **Off-VM calls cannot express an infinite timeout.** `Node::call`,
  `ProcessHandle::call`, eval, imports, and every `*_blocking` twin require a
  finite `Duration`; only fiber operations accept `FiberTimeout::infinity()`.
  This is the documented stance ([05-lifecycle](05-lifecycle.md): blocking
  variants "never wait without a deadline"), and it is the right one: a fiber
  is a VM process where `infinity` is BEAM-idiomatic and killable; a host
  thread parked forever has no supervisor. No consumer wanted infinity
  off-VM (no `Duration::MAX` workarounds exist in any consumer or example).
- **`raw` module name parallels** (`raw::ReplyTo`, `raw::ReplyError`,
  `raw::Timeout` vs their typed-tier namesakes). The raw tier is a deliberate
  OTP-shaped parallel vocabulary; its `Timeout` is OTP's integer-millisecond
  gen_server action re-exported from `erly-genserver-core`, and its `ReplyTo`
  wraps `messaging::ReplyTo` plus self-routing VM state (it can reply from
  any thread without a `Node`, which the typed capability cannot). Values
  never need to flow between the namesakes, and module-qualified same names
  are Rust-idiomatic (`std::io::Error` / `std::fmt::Error`). Renaming to
  `RawReplyTo` etc. would fight the module system for no composition gain.
- **`Bytes` / `ByteList` / `IoData`** is not duplication: binary vs
  intentional integer-list wire shape vs decode-only iodata flattening, with
  the `Vec<u8>` compile-time acknowledgement catching the classic binary/list
  typo. The external consumer exercises all three conversions explicitly.
- **Async / blocking / fiber operation twins** (`call` / `call_blocking`,
  `recv` / `recv_timeout`, typed vs `_terms` eval). The suffix keeps the
  scheduling decision visible at the call site; the scope doc records why a
  `BlockingNode` token cannot replace the per-call-site guard.
- **`AtomLimitError` / `AtomInternError` / `AtomTableError`** each carry
  distinct information (config-time range vs VM lifecycle vs table policy);
  `AtomInternError::Rejected` already exposes `AtomTableError` directly. No
  third shape is hiding in the pair.

## Fixed during this review

Recorded so the open items above read against the current surface. Details
live in the commit messages on the integration branch.

- `classify` now takes its `KernelMask` explicitly; the
  `classify`/`classify_with_kernel` flag-pair is gone. The pair was a recorded
  footgun: plain `classify` silently never yielded the kernel events a
  process had subscribed to.
- `EnvOps` has one facade home (`env`, tier candidate). It was previously
  also exported through `bif` (tier experimental) -- one item, two stability
  signals.
- The single-item `interception` module folded into `bif`;
  `register_nif_interception` consumes the `*_BIF` constants that `#[bif]`
  generates, so it is part of the same authoring workflow.
- The fiber wait deadline is `FiberTimeout`, matching every other fiber-owned
  re-export (`FiberCallError`, `FiberRecvTimeout`, ...). The bare name
  `Timeout` now appears exactly once in the facade, as raw's OTP action.
- `dreamvm_dist:connect_node/1` became `dreamvm_internal:connect_node/1`.
  Internal Erlang-visible plumbing now has exactly one module namespace.

The generated surface inventory was verified current at each step
(197 items at the start of the review; 195 items across 11 modules after).
The "missing `n` factory module" seed finding was checked and is stale: no
such module exists anywhere in the workspace, and the inventory is accurate.
