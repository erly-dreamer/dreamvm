# Scope-doc vs code axis-1 audit -- batch 14 (2026-06)

12 crates. Closes axis 1: batches 1-14 cover all 149 crates in
`docs/crates/`.

---

## erly-cover-tokio

Status: ready (v0.1). Layer 7.

**FINDING: `with_adapter` constructor absent from scope doc.**

`src/client.rs` exposes `pub fn with_adapter(adapter: A, rpc: Rpc,
peer_info: PeerInfo) -> Self`, the ADR-0024 caller-built-adapter
constructor (first-class entry point for TLS dist and tests). The
scope doc's `### Public surface` block lists only `connect` and the
lifecycle methods; `with_adapter` is not mentioned in the Identity
sources section, the Scope section, or the public-surface code block.
The entry point is code-complete and used in `tests/reply_unwrapping.rs`
via `MockAsyncAdapter`. The scope doc should document it alongside
`connect`.

No other drift. Test counts match: 23 `#[tokio::test]` in
`tests/reply_unwrapping.rs`, 13 unit tests in `src/error.rs`. Layer 7
entry confirmed in xtask layer map.

---

## erly-msacc

Status: ready. Layer 3.

**FINDING: Public API block shows 2-variant `MsaccCounter`; code has
4 variants.**

The `### Public API` code block in the scope doc declares:

```text
pub enum MsaccCounter {
    Microseconds(u64),
    Percent { thread: f64, system: f64 },
}
```

`src/types.rs` has 4 variants: `Microseconds`, `MicrosecondsWithCount`,
`Percent`, `PercentWithCount`. The two extra variants handle the
`ERTS_MSACC_STATE_COUNTERS` build flag path. The deferred section
(line ~286) correctly names the variants and describes the code, but
the Public API block was not updated when the variants were implemented.
This is a scope doc drift: the DoD section lists the 2-base types
without mentioning the extra variants. The scope doc's Public API block
must be brought in line with the 4-variant reality.

No other drift. Fixtures, oracle, property tests, and layer entry all
confirmed.

---

## erly-node-substrate

Status: ready (v0.1). Layer 6.

Clean. Trait surface in `src/substrate.rs` matches the scope doc's In
Scope list exactly: `local_pid`, `local_ref`, `spawn_local`,
`spawn_local_named`, `terminate_local`, `send`, `monitor`, `demonitor`,
`link`, `unlink`, `exit`, `register`, `unregister`, `whereis`,
`is_process_alive`, `is_local_pid`, `reply_gen_call`,
`reply_spawn_request`. All value types named in scope doc are present
in `src/value_types.rs` and `src/spawn.rs`. No `async fn` on the
trait, no `recv`. Layer 6 confirmed. DoD criteria fully satisfied.

---

## erly-node-substrate-conformance

Status: ready. Test-only (excluded from layer map).

**MINOR OMISSION: `DownTarget` re-exported from crate root but not
listed in the scope doc's public surface.**

`src/lib.rs` re-exports `DownTarget` via
`pub use observe::{DownTarget, Observed}`. The scope doc's
`## Scope` section lists `Observed`, `ConformanceSubject`,
`StubSubstrate`, `StubError`, `StubOpLog`, `StubSubstrateOp`,
`EchoHost`, `run_all`, `run_identity`, `run_signals` but does not
mention `DownTarget`. `DownTarget` is part of the `Observed::Down`
payload type -- consumers matching a `Down` event need it to interpret
the `target` field. Not documenting it is an oversight in the scope doc
surface list, not a gap in the code.

Battery coverage, scenario table, and DoD are otherwise complete and
consistent with the code.

---

## erly-pg-blocking

Status: ready. Layer 5.

**FINDING: `with_adapter` constructor absent from scope doc.**

`src/client.rs` exposes `pub fn with_adapter(adapter: A, rpc: Rpc,
peer_info: PeerInfo) -> Self` per ADR 0024. The scope doc's
`## Identity sources` section lists only the standalone `connect`
constructor and the anticipated Node-bound `Node::start_pg_blocking`
constructor; the ADR-0024 caller-built-adapter constructor is not
documented. `with_adapter` is used in the mock-adapter test suite
and is the first-class path for TLS dist consumers. The scope doc's
Identity sources and Scope sections should be updated to include it
alongside `connect`.

No other drift. `peer()`, `close()`, and the three BIF methods all
match. Test files (`lifecycle.rs`, `reply_unwrapping.rs`, `realotp.rs`)
match the DoD. Layer 5 in xtask layer map confirmed.

---

## erly-port-info

Status: ready (ADR 0017 pair). Layer 4.

**FINDING: "Notes on design choices" section claims
`PortInfo::os_pid` is `Option<Option<u64>>`; actual field type and the
`### Per-BIF reply shapes` body are both `Option<u64>`.**

The `### Per-BIF reply shapes` section (line ~99) documents
`os_pid: Option<u64>` with the correct semantics: `None` when OTP
returned `{os_pid, undefined}`. The code (`src/types.rs` line 92)
confirms `pub os_pid: Option<u64>`. The "Notes on design choices"
section (line ~300) then contradicts both, claiming:

> `PortInfo::os_pid` is therefore `Option<Option<u64>>`: outer `None` =
> key absent, inner `None` = key present with value `undefined`.

This was the earlier design intent that was resolved to a simpler
`Option<u64>` before shipping: OTP always emits `os_pid` in the
`port_info/1` proplist (`erl_port.h:100-108` unconditionally includes
`am_os_pid`), so the outer-None "key absent" case is unreachable.
The Notes section was not updated when the simpler type was adopted.
The Notes section's `Option<Option<u64>>` claim is incorrect; delete
that paragraph and replace with the correct `Option<u64>` framing that
is already in the Per-BIF reply shapes section.

`PortInfoItem::OsPid(Option<u64>)` is consistent between scope doc and
code.

No other drift. Encoders, decoders, Item enum, error variants, and DoD
all match.

---

## erly-port-info-blocking

Status: ready. Layer 5.

Clean. `PortInfoClient` has `connect`, `with_adapter` (documented
in the Entry points section per ADR 0024), and the three methods
(`ports`, `info`, `info_item`). `PortInfoClientError` variants
(`Connect`, `Adapter`, `BadRpc`, `Codec(_)`, `RpcTimeout`, `NodeDown`,
`PortDead`, `ZeroCreation`) match the scope doc exactly. Test files
(`lifecycle.rs`, `reply_unwrapping.rs`, `realotp.rs`) are present.
Layer 5 confirmed.

---

## erly-process-info

Status: ready (post-ADR-0017 split). Layer 4.

**FINDING: Scope doc `### Error type` block defines a local
`TermDescription` enum; code uses the canonical
`pub use erly_etf::TermDescription`.**

The scope doc's `### Error type` block (lines ~157-165) shows:

```text
pub enum TermDescription {
    Atom(String), Integer(i64), Tuple(usize),
    List, Pid, Port, Map, Binary, OtherShape,
}
```

This is a copy of the `erly-etf::TermDescription` shape, implying a
local redefinition. The code (`src/error.rs` line 14) has:

```rust
pub use erly_etf::TermDescription;
```

The scope doc block is outdated template text that was never the
implementation. The scope doc should replace the local enum block with
a reference to `erly-etf::TermDescription` (identical to the canonical
idiom established in `erly-supervisor` and documented in CLAUDE.md).

No other drift. All three error variants match. 41-variant `Item` enum
order matches `pi_args[]`. Encoder and decoder public functions match.
Layer 4 confirmed.

---

## erly-project

Status: ready. Layer 3.

Clean. Detection functions, `Project`, `App`, `Dep`, `SourceRoot`,
`BeamDir`, `GleamArtefactDir`, `BuildTool`, `ProjectError` all match.
Open question 4 about the always-empty `pub deps: Vec<Dep>` field is
documented in the scope doc itself and is not a drift: the field exists
in code as described. Five fixture project trees confirmed under
`tests/fixtures/`. Layer 3 in xtask layer map confirmed.

---

## erly-project-lock

Status: ready. Layer 4.

Clean. `parse_rebar_lock`, `parse_mix_lock`, `Lockfile`,
`LockedPackage`, `PackageSource` (Hex/Git/Unrecognised variants), and
`LockfileError` all match scope doc. Five fixture files confirmed under
`tests/fixtures/` (`observer_cli_rebar.lock`, `rebar3_empty_rebar.lock`,
`rebar3_git_deps_rebar.lock`, `uniq_mix.lock`, `postgrex_mix.lock`).
Layer 4 confirmed.

---

## erly-project-probe

Status: ready. Layer 4.

**FINDING: Scope doc says live tests use `#[ignore]`; code uses the
self-skip pattern.**

The `## Test strategy` section (lines ~364-367) documents:

> A single integration test under `tests/live.rs` shells out to each
> tool via the wrapper, runs the same assertion, and is marked
> `#[ignore]` by default so CI without the toolchain skips it.

The code (`tests/live.rs` header) uses the project-standard self-skip
pattern: each test calls `tool_available(name)` and returns early
(without failing) when the binary is not on PATH. No `#[ignore]`
attribute is used, and the live tests run automatically in
`cargo test --workspace` when `mise install` has been run. The scope
doc should be updated to match the self-skip description (identical to
the OtpFixture family pattern), not the forbidden `#[ignore]` pattern.

No other drift. All subprocess wrappers and pure parsers match the
documented surface. Oracle fixtures confirmed under
`tests/fixtures/oracle/`. Layer 4 confirmed.

---

## erly-system-info

Status: ready (post-ADR-0017 split). Layer 4.

Clean. All encoders, decoders, `SystemInfoKey`, `StatisticsKey`,
`MemoryType`, `NodeFilter`, `NodesInfoOptions`, `SystemFlag`,
`SystemInfoValue`, `StatisticsValue`, `MemorySnapshot`, `SystemInfo`,
and `SystemInfoError` (5 variants: `BadRpc`, `UnexpectedReply`,
`DecodeKey`, `FlagValueOverflow`, `NestedMultiFilter`) match the scope
doc. `pub use erly_etf::TermDescription` in `src/error.rs` (canonical
pattern). `apply_system_info_value` exposed as documented. Layer 4
confirmed.

---

## Cross-crate patterns observed

Two instances of the `with_adapter` (ADR 0024) undocumented-constructor
pattern: `erly-cover-tokio` and `erly-pg-blocking`. Both have the
constructor in code but absent from their scope doc surface blocks. The
`erly-port-info-blocking` scope doc correctly documents all three
constructors (`connect`, `with_adapter`, `Node::start_*`) and is the
reference. When scope docs for the Phase-9.5 blocking family are
updated, the ADR-0024 constructor should be added to all blocking
clients that implement it.

The `erly-process-info` `TermDescription` local-copy drift is the same
shape flagged in prior batches for other BIF-codec crates. The canonical
`pub use erly_etf::TermDescription;` idiom (per CLAUDE.md pitfalls)
is correct in the code; only the scope doc's API block is wrong.

---

## Axis-1 closure status

Batches 1-14 cover all 149 crates in `docs/crates/`. Axis 1 is
effectively closed.

Findings summary across all batches: the most recurrent patterns have
been (a) `with_adapter` ADR-0024 constructor undocumented in scope docs,
(b) local `TermDescription` copies in scope doc API blocks where the
code uses the canonical `erly-etf` re-export, and (c) deferred-but-
implemented variants not reflected in scope doc public-surface blocks.
