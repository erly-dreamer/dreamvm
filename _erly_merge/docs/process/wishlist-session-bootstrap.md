# Wishlist sweep -- session bootstrap (snapshot)

A point-in-time note for a fresh-context me. Captures the decisions
behind the in-flight "rizer-node tool upstream wishlist" sweep so a
post-compaction (or post-wipe) restart can re-orient without
re-deriving the reasoning. Not maintained -- treat as a snapshot.

## What this work is

The `rizer-node` operator tool (lives in the rizer-tools project,
**not** to be confused with the rizer-side `rizer-node-blocking` crate that
is the current Wave 4 *Now*) keeps a wishlist of upstream gaps it
hits in this project. Source of truth: the rizer-tools project's
upstream-wishlist doc for that tool.

This sweep works each entry to one of three outcomes:

- **Resolved upstream** -- new crate / method / fix; wishlist entry
  closes with a pointer + usage sketch.
- **Declined with shape** -- here's the alternative path and why we
  prefer it over the wish.
- **Deferred with engineering reason** -- what's blocking and what
  trips the trigger.

Final step rewrites the wishlist doc itself.

## What's already true in the codebase (verified during this session)

- `rizer-symbols::Port` already exists at `crates/rizer-symbols/src/
  port.rs` -- canonical OTP-26 `V4_PORT_EXT` shape, serde-gated,
  `creation = 0` accepted per ADR-0012. The Port-type wish closes
  as already done.
- `rizer-process-info` codec already has `Item::Backtrace` and
  `Item::Parent`; only `ProcessInfoKeys::DEFAULT` omits them.
  The backtrace / parent wish was closed by the wishlist already;
  verified.
- `ets_first_keys` exists on `rizer-cluster::Session` but needs the
  `rizer_companion` module loaded on the peer. The ETS-key-sampling
  wish is partial-resolved per the wishlist; not on our v1 critical
  path.
- The Adapter trait lives at the sans-io tier (ADR 0017); both
  `rizer-erldist-blocking::DistConnection` and
  `rizer-erldist-tls-blocking::TlsDistConnection` are impls. The
  TLS-capable-connect wish is a doc pass, not a code change.

## Load-bearing decisions made in this session

These are the calls that go into ADRs / scope docs but aren't yet
committed. A fresh agent needs to know them to avoid re-litigating.

### Mixing read + mutate in one crate is fine

The existing `rizer-sys` and `rizer-supervisor` scope docs name
hypothetical `rizer-sys-control` / `rizer-supervisor-control`
siblings "earned by a consumer profile that does not yet exist."
That text was forward-leaning placeholder, not a load-bearing
architectural commitment.

**Daniel's call this session: collapse the split.** Mutations
land in the existing `rizer-sys`, `rizer-sys-blocking`,
`rizer-supervisor`, `rizer-supervisor-blocking` crates. Same for the
new `rizer-code` / `rizer-code-blocking` pair (reads + `purge` /
`soft_purge` in one pair). Future work: tier-based crate feature
flags ("compile as read-only") if a consumer surfaces who wants
that property. Not earned yet. Don't pre-author.

Implication for scope-doc edits: remove the "future
rizer-sys-control" framing from `docs/crates/rizer-sys.md` lines
198-215 and the parallel text in `docs/crates/rizer-supervisor.md`
lines 198-220. Replace with "destructive verbs ship here; see the
*Destructive verbs* section." Update the by-design entries if any
exist.

### The shared-adapter wish is ADR-only this sweep

The `rizer-node-blocking` crate (Wave 4 *Now*) doesn't exist yet --
`Status: anticipated` in `docs/crates/rizer-node-blocking.md`. Without
`Node::allocate_client_pid` and `Rpc::with_node`, the `with_node`
constructors on `-blocking` crates have nothing to delegate to.

So the shared-adapter wish ships as a paper artifact only:
ADR-0024 ratifies the deferred-question text from ADR 0017 lines
292-296 and extends ADR 0022's wrapper-pattern section to be
load-bearing for adapter sharing across families, not just
identity. New `-live` crates built in this sweep ship with
`connect` + `with_adapter` per current convention; they gain
`with_node` when Wave 4 lands.

This sweep does **not** pre-empt Wave 4 to implement
`Rpc::with_node`. ADR-only.

### ADR-0017 split stays for the three new pairs

`rizer-code`, `rizer-port-info`, `rizer-file` each get codec +
`-live` per ADR 0017. Codec value-add is real for each (typed
PortInfo property list, ModuleStatus enum + Purge result with
blocked-by-process surface, FileInfo + posix errors). Not
collapsing those.

### "Read-only-by-construction" via feature flags is future work

If a forensic-tool author later needs guaranteed-can't-mutate, a
`rizer-{crate}/features = ["mutate"]` Cargo-feature shape is the
intended path. Not built now -- over-engineering for a use case
that doesn't exist yet.

## Crate-by-crate disposition

| Wishlist | Status | Lands as |
|----------|--------|----------|
| batch process_info | Declined / deferred | Workaround documented (top-N limit). Real fix is RPC-tier pipelining; out of scope for this sweep. |
| backtrace / parent | Already resolved | No-op; already in `Item::*`. |
| last_calls | Out of scope | Requires mutating peer (`save_calls` flag); tier-3 action, not v1. |
| statistics(run_queue) | Already available | Via `Session::statistics`. Note in scope doc. |
| code loading status (read) | Superseded | Folded into the code-live pair below. |
| port_info | **New pair**: `rizer-port-info` + `rizer-port-info-blocking` | erlang:ports/0, port_info/1,2. |
| ETS key sampling | Already partial | `ets_first_keys` exists + companion module path documented. |
| file-read via RPC | **New pair**: `rizer-file` + `rizer-file-blocking` | file:read_file/1, list_dir/1, read_file_info/1. **Verify rizer-eprof-blocking first** -- the eprof-retrieval wish notes it already has internal file-read; extract rather than rewrite. |
| eprof retrieval | Already done | No-op; pattern documented. |
| cookie resolution | Tool-level concern | Declined upstream; future `rizer-cli-common` if a second tool surfaces. |
| hidden node connection | Already available | Via `HandshakeIdentity` dflags. |
| local node name gen | Tool-level concern | Same as cookie resolution. |
| code-live | **New pair**: `rizer-code` + `rizer-code-blocking` | all_loaded, which, module_status, purge, soft_purge. |
| logger-live | Out of scope | Not in v1; revisit when a log-shipping tool surfaces. |
| Port type | Already done | `rizer-symbols::Port` exists. |
| sys:suspend/resume | **Extension** to `rizer-sys` + `rizer-sys-blocking` | No new crate. |
| supervisor child mutations | **Extension** to `rizer-supervisor` + `rizer-supervisor-blocking` | No new crate. |
| compile_and_load | **New method** on `OtpFixture` | Mirrors rizer-companion-beams's offline pattern. |
| TLS-capable connect | **Doc pass** | Promote `with_adapter` to first-class. Don't embed TLS inside live crates. |
| shared adapter | **ADR-0024 only** | Implementation rides Wave 4. |

## Sequencing

Tasks 1-13 in TaskList capture the ordering. Phases:

**Phase 1 (paper + small additions):**
1. Bootstrap doc (this file).
2. Read remaining `docs/process/` and `docs/stewardship/` docs.
3. Update `docs/design/02-roadmap.md` with the three new pairs.
4. Update `docs/process/plan.md` with the wishlist-sweep wave.
5. Write ADR-0024 (the shared-adapter paper artifact).
6. Add `OtpFixture::compile_and_load`.
7. Doc pass on `with_adapter` (the TLS-capable-connect wish).

**Phase 2 (parallel new-crate dispatches, dispatched by PM, implemented by sonnet subagents):**
8. `rizer-port-info` pair.
9. `rizer-code` pair.
10. `rizer-file` pair (verify eprof-live reuse first).
11. `rizer-sys` extension (suspend / resume).
12. `rizer-supervisor` extension (child mutations).

Order within phase 2 by independence -- port-info + file first
(zero coupling to existing crates), then code, then sys + supervisor
extensions (working in existing crates means PM head needs the
existing read-only sibling fresh).

**Phase 3:**
13. Rewrite the wishlist doc.

## Disciplines (non-negotiable for this sweep)

- **Single-commit crate buildouts** (per memory): bundle skeleton +
  codec + tests + fixtures + oracle into one feat commit per crate.
  Review-fix and status-flip stay separate commits.
- **PM dispatches fresh-eyes review at chunk boundaries**, doesn't
  delegate it. Per loop.md Q9. PM-rework counts as a chunk; do not
  skip the review pass on touched code.
- **PM does design + dispatch + review; sonnet subagents do
  implementation.** PM = me on opus, subagents on sonnet. If PM is
  implementing directly, PM is overcommitted.
- **just gate pre-commit; just preflight pre-push.** Five gates:
  fmt-check, build, clippy -D warnings, test, check-layers.
- **ADR-0017 split for each new pair.** Codec at layer 4, `-live`
  at layer 5. Live crate does not pull `rizer-erldist-blocking`
  into the sans-io tier.
- **ADR 0008 oracle** for each new codec crate. `cargo xtask
  gen-<crate>-oracle` generates committed BEAM bytes via pinned
  OTP. Property tests against our own model do not substitute.
- **ADR 0005 release-readiness walk** for the status flip on each
  new crate. Walk the checklist, don't skip because it feels
  routine.
- **Don't coerce malformed input.** Decoder failures are typed
  errors with `TermDescription` payloads, never fabricated
  fallbacks. Especially relevant for `code:soft_purge`'s
  blocked-by-process surface -- typed variant, not `Ok`-coerced.
- **No SHAs in durable docs.** Reference work by what it did.
- **Subagent briefing:** scope-doc reads are grep + offset/limit,
  never full-file (rizer scope docs are 20-30k tokens). Brief for
  commit-then-continue cadence per step, not pile-then-commit-at-
  end. Stage specific files; don't `git add -A`. Verify
  commit-message claims with `git diff` at review time.

## Per-crate quick design notes

### rizer-port-info / rizer-port-info-blocking

- `erlang:ports/0` -> `Vec<Port>` (rizer-symbols::Port).
- `erlang:port_info/1` -> typed `PortInfo` struct; well-known keys:
  `id`, `name`, `connected`, `links`, `monitors`, `registered_name`,
  `input`, `output`, `queue_size`, `memory`, `parallelism`,
  `locking`, `os_pid`. Property-list decode.
- `erlang:port_info/2` -> single-item variant; `Option<PortInfoItem>`
  to handle the `undefined`-when-port-is-dead reply.
- Codec value-add: typed `PortInfo` + Item enum.
- Oracle: ports list captured from a fixture node with a few stable
  ports open (init_ack, file_io_server-ish setup).
- Live: trigger-and-collect; `client.list()`, `client.info(port)`,
  `client.info_item(port, item)`.

### rizer-code / rizer-code-blocking

- `code:all_loaded/0` -> `Vec<ModuleEntry { module: Atom, source:
  ModuleSource }>` where `ModuleSource = File(String) | Preloaded |
  CoverCompiled`.
- `code:which/1` -> `ModuleSource` (same enum) or
  `non_existing` -> `Option<ModuleSource>`.
- `code:module_status/1,2` -> `ModuleStatus` enum:
  `NotLoaded | Loaded | Modified | Removed`.
- `code:purge/1` -> `PurgeResult { did_kill: bool }`.
- `code:soft_purge/1` -> `SoftPurgeResult` enum:
  `Purged | BlockedByProcess`. Do NOT coerce `false` -> `Ok` -- the
  `false` arm carries semantic meaning and must surface typed.
- Scope doc: destructive verbs in their own section; trust model
  notes the mutation impact on peer.
- Oracle: covers all five wire shapes.

### rizer-file / rizer-file-blocking

- `file:read_file/1` -> `Result<Vec<u8>, FileError>` with
  `FileError::Posix(PosixError)` carrying typed atom enum (enoent,
  eacces, eisdir, enotdir, ...).
- `file:list_dir/1` -> `Result<Vec<String>, FileError>`. List of
  Unicode filenames; charlist decode.
- `file:read_file_info/1` -> typed `FileInfo` struct (size, type,
  access, atime, mtime, ctime, mode, links, major_device,
  minor_device, inode, uid, gid).
- Trust-model cap: `read_file` accepts an optional `max_bytes` cap
  (default e.g. 16 MiB) -- correctness bound, not a security limit.
  Larger files require explicit opt-in to avoid silently truncating
  or holding multi-GiB binaries in RPC reply buffers.
- **Before building**: check `crates/rizer-eprof-blocking/src/*.rs` for
  the file-read helper the eprof-retrieval wish references. Extract
  into rizer-file rather than rewriting. If the helper isn't
  extractable cleanly,
  build fresh and migrate eprof-live to depend on rizer-file in a
  follow-up.
- Oracle: covers ok/error variants for each verb.

### rizer-sys / rizer-sys-blocking extension

- Add `sys:suspend/1` and `sys:resume/1` to codec + blocking.
- Reply shape: both return `ok` (and may surface `{badrpc, ...}` /
  `{badcall, ...}` on bad name -- decoder maps to typed error).
- Scope-doc edit: rewrite the *Out of domain* mutating-ops bullet
  (lines 298-315) to keep only the verbs we still consider
  out-of-domain (`replace_state`, `change_code`, `terminate`,
  `install`, `remove`, `no_debug`). `suspend` and `resume` move
  into a new *Destructive verbs* in-scope section. Update
  by-design / triage references if any exist.

### rizer-supervisor / rizer-supervisor-blocking extension

- Add `supervisor:restart_child/2`, `terminate_child/2`,
  `delete_child/2`.
- Reply shapes per OTP:
  - `restart_child` -> `{ok, Pid} | {ok, Pid, Info} | {error,
    running | restarting | not_found | term()}`. Typed result enum.
  - `terminate_child` -> `ok | {error, not_found |
    simple_one_for_one}`.
  - `delete_child` -> `ok | {error, running | restarting |
    not_found | simple_one_for_one}`.
- Same scope-doc treatment: move the *Mutating supervisor
  operations* bullet (lines 198-208) into an in-scope *Destructive
  verbs* section. Keep `start_child` and `start_link` / `stop` /
  `check_childspecs` as out-of-domain for now (none asked by
  rizer-node, no other consumer asking).

### rizer-otp-harness: compile_and_load

- New method:
  ```rust
  impl OtpFixture {
      pub fn compile_and_load(&mut self, source: &str)
          -> Result<Atom, HarnessError>;
  }
  ```
- Write source to temp dir.
- Invoke pinned `erlc` via `mise exec -- erlc -o <tmpdir>
  <tmpdir>/<module>.erl`. Mirror rizer-companion-beams's xtask
  invocation pattern.
- Parse module name from source (`-module(Name).`) for return value
  and beam filename.
- Read `<tmpdir>/<module>.beam` bytes.
- RPC `code:load_binary(Module, Path, Bin)` to the fixture's peer.
- Return `Atom` of the loaded module.
- Test: roundtrip with a trivial `-module(t). -export([f/0]).
  f() -> ok.` then RPC-call `t:f/0` and assert `ok`.

## Things to verify before building

- **rizer-eprof-blocking file-read extraction** -- read its source for
  a reusable helper; decide extract-vs-fresh-build for rizer-file.
- **Existing oracle xtask infrastructure** -- look at how
  `rizer-process-info`'s oracle is generated; mirror that pattern
  for each new pair.
- **Layer rule on rizer-otp-harness::compile_and_load** -- the
  method shells out to `mise exec erlc` and does file I/O; confirm
  this fits the harness's tier (it's a test crate, not a runtime
  one, so this should be fine, but verify).
- **Whether ADR-0019 (canonical MFA) interacts with any new
  surface** -- particularly rizer-code's `code:which` reply shape
  if it ever returns MFA-shaped data.

## Pointers (read these on cold restart)

1. This file.
2. `CLAUDE.md` at repo root.
3. `docs/process/bootstrap.md`.
4. `docs/process/loop.md`, `docs/process/plan.md`.
5. The wishlist source: the rizer-tools project's upstream-wishlist
   doc for the rizer-node operator tool.
6. ADRs 0005, 0008, 0017, 0022. ADR-0024 once it lands.
7. `docs/stewardship/capability-family-shape.md`,
   `docs/stewardship/scope-and-completeness.md`.
8. The two existing scope docs being extended:
   `docs/crates/rizer-sys.md`, `docs/crates/rizer-supervisor.md`.
9. `TaskList` for the active task graph (tasks 1-13).
