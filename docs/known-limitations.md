# Known limitations for BEAM users

A single-page reference for teams evaluating DREAM. Organized by
category; each entry names the gap, a workaround where one exists,
and a pointer into the backlog.

**DREAM version:** v0.6 target (current main; v0.5 shipped and is the
last tagged release).

**Stability note:** DREAM is pre-1.0. No backcompat shims, no
deprecation cycles -- see ADR 0007 (`docs/decisions/0007-versioning-and-stability.md`)
for the 1.0 trigger. The 1.0 soak period begins once v0.6's production-grade
gate (no known incompatibilities, comparable-or-better perf vs C BEAM,
empty BEAM-shaped backlog) is met and an external consumer is running in
production.

**Legend:**

- MISSING: not implemented; calls raise undef or fail to load.
- PARTIAL: some functions work; others raise undef or behave differently.
- STUBBED: intercepted with a no-op or synthetic return (documented divergence).
- DEFERRED: in the v0.6 backlog; actively planned.
- OUT: explicitly out of v0.6 scope (permanent, principled decision).

For the per-function detail, see `docs/beam-compat-matrix.md`.

---

## Language features / bytecode

**MISSING: Non-byte-aligned bitstrings (`bs_get_integer2` unaligned,
`bs_get_utf{8,16,32}`, `bs_skip_utf{16,32}`, `bs_get_float2`, `bs_create_bin`
with bit-level segments).**
Opcodes that operate on sub-byte boundaries surface as
`UnsupportedInstruction`. Code that uses binary pattern matching beyond
byte-aligned reads (crypto bit-packing, custom wire formats, some
`xmerl` paths) will fail.
Workaround: none at runtime; avoid bit-level binary construction in
code targeting DREAM until this lands.
Backlog: "Bit-level binary / sub-binary representation" in the v0.6 backlog.

**MISSING: `refc`-binary (reference-counted shared binary) repr.**
All binaries are heap-copied on send. For Phoenix HTML broadcast with
large payloads this is a measurable cost but not a correctness failure.
Workaround: none required for correctness.
Backlog: "Refc-binary repr" in the v0.6 backlog.

**PARTIAL: `erlang:error/3` (EEP-54 `error_info` map).**
The third argument is accepted and discarded. Stacktrace enrichment
does not materialise. Tools that inspect `error_info` (some Elixir
formatter paths) will see a plain error term instead.
Backlog: "`erlang:error/3` EEP-54 stacktrace enrichment" in the BIF
surface gap-fill cluster.

**PARTIAL: `maps` with more than 32 entries (HAMT).**
Correctness is preserved. Performance diverges on large maps because
DREAM uses a flat-map representation where OTP uses a HAMT. Observable
only under load with large maps.
Backlog: "HAMT transition for maps > 32 entries" (v0.6-CONTINGENT on perf bar).

**PARTIAL: `rand` sequence is not bit-identical to OTP.**
DREAM uses Xoshiro256++; OTP's default is `exsss`. Results are
uniformly distributed but not numerically identical. Property-based
tests that seed `rand` and assert on specific values will fail.
Workaround: seed explicitly with `rand:seed/1` specifying the
algorithm, or use `crypto:strong_rand_bytes/1` for cryptographic use.
Backlog: "`rand:` OTP-compat sequence" in Stdlib BIFs.

**PARTIAL: `re` module uses RE2, not PCRE2.**
Lookahead, lookbehind, and backreferences are not supported. Code
that relies on these PCRE2 features will raise an error or produce
wrong results.
Workaround: restructure regexes to avoid lookahead / lookbehind where
possible; use RE2-compatible patterns.
Backlog: "`re:` PCRE2 engine" in Stdlib BIFs.

---

## OTP modules

**MISSING: `telemetry` event delivery.**
`:telemetry.execute/3` calls are silently dropped. Phoenix request
logging, Ecto query telemetry, and custom instrumentation handlers
are never fired. Counters and dashboards fed by telemetry events
will show zeroes.
Workaround: instrument directly via `logger:info/2` or custom ETS
counters until this lands. The underlying blocker is the
`apply_fun` trap+resume substrate.
Backlog: "telemetry is no-op" in the compat matrix summary.

**PARTIAL: `dets:foldl/3`, `dets:traverse/2`, `dets:select/*`, `dets:match/*`.**
Core dets operations work: `open_file`, `close`, `insert`, `lookup`, `member`,
`info/1,2`, `sync`, `first`, `next`, `delete`, `delete_all_objects`,
`safe_fixtable`.  The `prim_file:ipread_s32bu_p32bu/3` BIF was added to
support the `dets_utils:ipread/3` slot-lookup path.

The `dets:foldl/3`, `dets:traverse/2`, `dets:select/*`, and `dets:match/*`
operations use the dets scan path (`{match, ...}` + `{match_init, ...}`
gen_server protocol, `scan_read` via `pread_n`), which produces raw binary
chunks that `do_trav_bins` feeds to `binary_to_term/1`.  The chunks are
currently malformed (bad_object from do_trav_bins); the freelist-scan read path
is under investigation.  Applications that rely on dets table scanning will fail.
Workaround: use `first`/`next`/`lookup` iteration instead of `foldl`/`traverse`.
Backlog: "dets:foldl/traverse scan path" in Stdlib BIFs.

**MISSING: `:mnesia`.**
Not implemented. Trigger for implementation: any application using
mnesia for state.
Workaround: PostgreSQL + Ecto, or Redis via a client library.
Backlog: `:mnesia` (v0.6-CONTINGENT).

**MISSING: `:ssh` / `:ssh_sftp`.**
Not implemented. Trigger: any operator who wants SSH-based
introspection or any application using SSH.
Workaround: use TLS + distribution for secure cluster comms.
Backlog: `:ssh` (v0.6-CONTINGENT).

**MISSING: `io` interactive path (IEx, group leader, `io:get_line`).**
DREAM runs headless-only. `io:format/2` to the standard output
group leader works; interactive reads, the IEx REPL, and
`user_drv`-based remote shell do not.
Workaround: use `logger:info/2` or direct stdout for output. For
interactive debugging, use `dreamvm-cli cluster ping` and the
`DREAMVM_TRACE_*` env vars (see `docs/diagnostic-runbook.md`).
Backlog: "`user_drv` + `group` + `io_server` stack for remsh" in
Cluster ops.

**PARTIAL: `file` write path.**
Read operations (`file:read_file/1`, `list_dir/1`, etc.) are
faithful. The write path (`file:write_file/2`, `file:open/2` with
write mode, buffered I/O) routes through auto-loaded OTP `.beam`
code backed by DREAM's `prim_file` BIFs. The `file_server_2`
registered process and `file_io_server` (Pid-based IoDevice) are
not yet running.
Workaround: `file:write_file/2` and `file:read_file/1` work for
simple I/O; `File.touch/1` and `File.write_stat/3` work through
`file:write_file_info/{2,3}`. Streaming reads (`file:open/2` +
`file:read_line/1` loop) will fail (depends on `prim_buffer` NIF
surface).
Backlog: "file_server_2 registered process" and "file_io_server" in
File I/O.

**IMPLEMENTED: `zlib` module (bulk + streaming).**
The bulk functions (`compress/1`, `uncompress/1`, `zip/1`, `unzip/1`,
`gzip/1`, `gunzip/1`) and the streaming / port-based interface
(`zlib:open/0`, `deflateInit/1,2,6`, `deflate/2,3`, `deflateEnd/1`,
`inflateInit/1,2,3`, `inflate/2,3`, `safeInflate/2`, `inflateReset/1`,
`inflateEnd/1`, `deflateSetDictionary/2`) are all implemented natively
in `dreamvm-bif-erlang::zlib_mod` (canonical zlib via `libz-sys`, so
output is byte-identical to C BEAM). The transparent-gzip
`file:open([compressed])` path (OTP's `raw_file_io_inflate` /
`raw_file_io_deflate`) runs on top of this surface.

**MISSING: `ets:tab2file/2` + `ets:file2tab/1` OTP-compatible format.**
DREAM writes ETS tables in a DREAM-native ETF format that
`ets:file2tab/1` in C BEAM cannot read, and vice versa.
Workaround: do not use `ets:tab2file/2` for interchange with OTP
nodes. For DREAM-only persistence, the current format is usable
but is not stable across DREAM versions.
Backlog: "`ets:tab2file/2` / `ets:file2tab/1`" in Stdlib BIFs.

**MISSING: `prim_file:sendfile/8`.**
`file:sendfile/2-5` (used by Bandit and Cowboy for static files)
is not implemented. Static file serving falls back to read-and-send.
Workaround: none required for correctness; performance cost on static
file heavy workloads.
Backlog: "`prim_file:sendfile/8`" in Stdlib BIFs.

**MISSING: `code:load_binary/3`.**
Used by `meck` (mock generation), `cover` (form-patch fallback),
and test frameworks that generate modules at runtime.
Workaround: pre-compile modules to `.beam` and use `code:load_file/1`.
Backlog: "`code:load_binary/3`" in Code loading.

**MISSING: OTP coverage BIFs (`code:coverage_support/0`,
`code:get_coverage_mode/0,1`, etc.).**
`code:coverage_support/0` must return `false` so `cover.erl` takes
its fallback path. Without this, any code that calls
`code:coverage_support/0` will crash instead of gracefully
disabling coverage.
Backlog: "OTP 27+ native coverage BIFs" in Stdlib BIFs.

**MISSING: `prim_buffer` NIF surface.**
Blocks `file:read_line/1` and buffered file I/O. Also blocks
line-by-line escript and config-file reading.
Backlog: "`prim_buffer` NIF surface" in Stdlib BIFs.

**MISSING: `stdlib:zstd` (OTP 28+ NIF-backed compression).**
Will undef on any call. Applications using `term_to_binary(T,
[{compressed, zstd}])` on OTP 28+ will fail.
Workaround: use `{compressed, 6}` (zlib) or no compression.
Backlog: "`stdlib:zstd`" in Stdlib BIFs.

---

## Distribution

**MISSING: `rpc:call/4` end-to-end.**
The `rpc:call/4` + `erpc:call/4` path is not wired. Calling a
function on a remote node via RPC fails.
Workaround: use explicit message passing (`!`) between named processes
or process groups. The `pg` module provides group-based dispatch.
Backlog: "`rpc:call/4` end-to-end" in Distribution; ERLY-OWNED
(`erly-rpc-tokio`).

**MISSING: DOP send-side fragmentation for messages > 64 KB.**
DREAM receives fragmented inbound messages correctly, but does not
fragment outgoing messages. Large Phoenix Presence state or large
term sends over distribution may be silently dropped by the far end.
Workaround: keep cross-node messages below 64 KB; chunk large payloads
at the application level.
Backlog: "DOP_FRAG send-side missing" in Distribution.

**MISSING: `net_adm:ping/1` + `names/0,1`.**
Gated on `rpc:call/4` from the ERLY-OWNED cluster. Use
`dreamvm-cli cluster ping <node>` as the operator alternative.
Backlog: "`net_adm:ping/1`" in Stdlib BIFs.

**MISSING: Cross-node `io:format` group-leader routing.**
`DOP_GROUP_LEADER` is wired at the wire level; the full IO device
routing to a remote group leader defers until the `user` process is
built. `io:format` in a remote RPC context outputs to the local node.
Backlog: "Distribution group leader + I/O routing" in Distribution.

**MISSING: OTP-28 `DOP_ALTACT_SIG_SEND` unified signal.**
Not implemented. Peer nodes running OTP 28+ with `DFLAG_ALTACT_SIG`
enabled may not receive signals via this path.
Backlog: "OTP-28 `DOP_ALTACT_SIG_SEND`" in Distribution.

---

## Observability / diagnostics

**MISSING: `:dbg`, `:observer_cli`, `:recon`, `:redbug`.**
Standard BEAM tracing and inspection tools are not yet wired. The
`erlang:trace/3` + `erlang:trace_pattern/3` BIFs have landed; the
`:dbg` Erlang module that drives them will auto-load once the BIF
surface is sufficient.
Workaround: use `DREAMVM_TRACE_*` env vars (see
`docs/diagnostic-runbook.md`) for substrate-level diagnostics.
Backlog: "`:dbg`", "`:recon` / `:redbug`" in Observability.

**IMPLEMENTED: `:cprof`.**
Call-count profiling via `:cprof` is wired and works. See
`docs/profilers-guide.md` for usage.

**PARTIAL: `:tprof`.**
Time profiling via `:tprof` is partially implemented; some call paths
produce results, others do not. See `docs/profilers-guide.md` for the
known gaps.

**MISSING: `:fprof`, `:eprof`.**
These profilers are not yet wired; they depend on an ERLY-OWNED
scheduling hook that has not landed.
Workaround: use criterion benchmarks outside the VM, or the
`DREAMVM_TRACE_DISPATCH` env var for coarse call tracing.
Backlog: profiling tools in Observability; ERLY-OWNED (`erly-fprof`,
`erly-eprof`, `erly-msacc`).

**PARTIAL: crashdump format.**
DREAM writes crashdumps in CBOR format, not OTP's text
`erl_crash.dump` format. `crashdump_viewer` and `:recon` dump tools
cannot read DREAM dumps.
Workaround: `dreamvm-cli crashdump erl_crash.dump | jq '.'` to read
DREAM dumps. For OTP-compatible text dumps, see the diagnostic
runbook (backlogged item).
Backlog: "OTP-compatible text `erl_crash.dump`" in Observability.

**STUBBED: `telemetry` handlers.**
Registered but never fired. Phoenix metrics and request-logging
counters are silent. This is listed under "OTP modules" above and
here for completeness.

---

## Packaging / tooling

**MISSING: `mix test` against DREAM.**
Current probe (2026-06-17): `File.touch/1`, direct
`mix compile.elixir`, and a fresh `mix compile` project are green. A
fresh `mix test` project compiles the app and starts ExUnit, then test
compilation fails at `doctest Sample` because module `Sample` is not
loaded or found; ExUnit then reports `ExUnit.Server` shutdown. The older
expected blockers may still remain downstream: `apply_fun` trap+resume
for ExUnit async tests, `telemetry` for instrumented test assertions, and
`code:load_binary/3` for `meck`-based mocking.
Workaround: run unit tests in C BEAM; use DREAM for integration and
acceptance workloads where the blockers don't apply.
Backlog: "`mix test` against DREAM" in Migration documentation.

**MISSING: `mix release` embedded mode.**
The `embedded` load mode flag (used by `mix release` to pre-load all
modules) conflicts with DREAM's lazy-load model. DREAM starts in
lazy-load mode regardless; the `--boot` flag drives a `.boot` script
but the `embedded` mode gate is not enforced.
Workaround: use the `interactive` or `daemon` release flavor with
DREAM; avoid `embedded` mode until the gate is wired.
Backlog: "`mix release` embedded mode" in Application / OTP.

**MISSING: `escript` runner.**
Part of the compat-binary tree (v0.6 work cluster). `escript`
invocations that are not pre-loaded as `.beam` files will fail.
Workaround: compile scripts to `.beam` and use `dreamvm-cli run`.
Backlog: Compat-binary tree cluster in the v0.6 backlog.

**IMPLEMENTED: `systools:make_tar` + transparent gzip via
`file:open(F, [compressed])`.**
`systools:make_tar/2` runs OTP's `systools.beam` on DREAM and produces
a byte-size-identical `.tar.gz` that C BEAM's `erl_tar` reads cleanly
(differential-verified). The transparent read/write side is now wired:
`file:open(File, [read, compressed])` transparently gunzips and
`[write, compressed]` transparently gzips, so
`erl_tar:table(F, [compressed])` and `erl_tar:extract(F, [compressed])`
read a gzip tar end to end (differential-verified against OTP 29.0.1,
`crates/dreamvm-cli/tests/dream_file_compressed_diff.rs`). This is not
a DREAM-native intercept: DREAM auto-loads OTP's own `raw_file_io_inflate`
/ `raw_file_io_deflate` bytecode, which wraps the `prim_file` handle in
a streaming `zlib` stream -- the `prim_file:*` handle BIFs plus DREAM's
native streaming `zlib:*` port surface (see the `zlib` entry above) make
it work without any efile-driver or erly-device change.

**MISSING: `dialyzer` / `typer`.**
Not yet scoped for v0.6. These are pure Erlang toolchain tools;
blockers are bit-binary repr + HAMT maps + the ~30-module compiler
auto-load chain.
Workaround: run dialyzer against C BEAM on the same OTP version
DREAM targets (the pinned OTP in `mise.toml`).
Backlog: "`dialyzer` + `typer`" in the Compat-binary tree cluster.

**MISSING: `common_test` (`ct_run`).**
Common Test runner is not yet scoped for v0.6. Requires a separate
scoping pass.
Workaround: use C BEAM for CT-suite execution.
Backlog: "`ct_run`" in Compat-binary tree.

**MISSING: `mise install dream@0.6` / `asdf-dream` plugin.**
Version-manager plugins are in the compat-binary tree work cluster.
Until they land, install via `cargo install dreamvm-cli` (see
`docs/install.md` Method 1).
Backlog: "asdf / mise / kerl plugin" in Compat-binary tree.

**PARTIAL: `erl` compat wrapper.**
The `erl` binary in the compat tree accepts `-name`, `-sname`,
`-setcookie`, `-config`, `-pa`, `-pz`, expands `-args_file` chains,
resolves named `-boot` values through the pinned OTP root, and dispatches
`-eval` through stdlib's `erl_eval:eval_str/1` when the stdlib code path is
available. Remaining partial pieces include stubbed `+K` / `+M*` VM flags
and the lazy-load `.erlang` startup-file hook.
Backlog: "`erl` remaining gaps" in the Compat-binary tree cluster.

---

## Hot upgrade / release handler

**PARTIAL: `release_handler` deterministic query/parse surface works;
live multi-version hot upgrade is the deep boundary.**
The `release_handler` *query* surface runs OTP's own
`release_handler.beam` UNMODIFIED on DREAM and is byte-faithful to
C BEAM (differential-tested): the gen_server boots, parses the
on-disk `RELEASES` file (`consult` + `transform_release`), and
serves `which_releases/0,1` (the `[{Name, Vsn, Apps, Status}]` shape,
`Status = permanent | current | unpacked | old`) plus the
deterministic error returns -- `{error, {no_such_release, Vsn}}`,
`{error, {permanent, Vsn}}`, `{error, {enoent, RelFile}}`. See
`crates/dreamvm/tests/release_handler_query_probe.rs`. The R4
probe additionally proves the `RELEASES`-file *byte* output across
the set_unpacked / make_permanent / fallback lifecycle.
What is NOT done: the *live* hot code upgrade itself
(`release_handler:install_release/1` driving an actual running
multi-version system end to end -- suspend / load / code_change /
resume across the supervision tree). ERLY-OWNED scaffolding is the
planned path. Workaround: rolling restarts. DREAM's
hot-reload-at-module-level (`code:purge/1` + `code:load_file/1`) is
wired and tested; the full `release_handler` orchestration above it
is not. See `docs/mix-release-guide.md` for the recommended
rolling-restart procedure.
Backlog: "`release_handler` live install_release / relup / appup" in
Application / OTP; ERLY-OWNED (`erly-release`).

---

## Security / crypto

**MISSING: C NIF ABI (`erlang:load_nif/2`).**
DREAM does not support the C NIF ABI. Community NIFs (`:argon2_elixir`,
`:bcrypt_elixir`, `:comeonin`, `:ex_cldr_numbers`, any NIF-backed Hex
package) will fail to load.
Workaround: DREAM ships curated Rust reimplementations of the most
common NIF surfaces (`crypto`, `jiffy`, `ssl`, `asn1`). For
password hashing, the strategy is under review (see backlog entry
"Password hashing strategy" under Crypto); the minimum acceptable
for v0.6 is clear documentation of the gap.
Backlog: "C NIF ABI compatibility" -- OUT of v0.6 scope (permanent
decision); curated per-NIF surfaces land as needed.

**MISSING: `crypto:generate_key/2` (ECDH / DH / RSA key generation).**
Called by `public_key:generate_key/1`, OTP TLS key exchange, and JWT
libraries using ECDH-ES. Not implemented.
Workaround: generate keys with `openssl` CLI and load as PEM; avoid
runtime key generation in code targeting DREAM.
Backlog: "`crypto:generate_key/2`" in Crypto.

**PARTIAL: `public_key:pkix_path_validation/3`.**
The native leaf the chain calls per certificate -- `crypto:verify/{5,6}`
for RSA and ECDSA signatures -- is correct (any digest paired with any
wired curve; KAT-verified against OTP 29.0.1). The earlier breakage was
an ECDSA `crypto:verify/5` that hard-coupled digest to curve and raised
`notsup` on common pairings (e.g. a P-256 leaf under SHA-384), silently
failing chain validation; that is fixed. Remaining leaf gaps that would
still break a non-standard chain: DSS / EdDSA / ML-DSA leaf signature
algorithms and RSASSA-PSS certs needing a distinct MGF1 md -- both raise
loud (`notsup`), not a silent wrong answer. The pure-BEAM chain logic
above the leaf (name-constraint / policy processing) runs OTP
`public_key.beam` bytecode and is covered by acceptance tests, not the
crypto unit tests.
Workaround for the residual: use TLS via `ssl:listen/2` and
`ssl:connect/3,4` where rustls handles chain validation internally.
Backlog: residual leaf-algorithm gaps under the `:public_key` surface.

**PARTIAL: `ssl` (client mutual TLS).**
Server-side TLS (Bandit listener, Phoenix HTTPS, distribution over
TLS) is faithful. Client-side mutual TLS (`ssl:connect/3,4` with
a client certificate) and SNI server-side `{sni_fun, F}` callbacks
are not implemented.
Backlog: "Mutual TLS client cert on the client side" in Network / TLS.

---

## Multi-tenant / embedding (out of scope)

**OUT: Multi-tenant primitives.**
Per-tenant atom partitioning, ETS quotas, reduction budgets, sandbox
policies, and audit logs are permanently out of v0.6 scope. DREAM
is single-tenant.

**OUT: WASM, embedded microcontroller, unikernel.**
Permanently out of v0.6 scope.

**OUT: C NIF ABI compatibility.**
Curated Rust reimplementation is the strategy. Not deferred; permanent.

**OUT: wxErlang GUI bindings.**
Headless only.

---

## Scheduler / runtime (v0.6 in-progress)

**MISSING: Multi-scheduler / threaded pool execution.**
DREAM currently runs a single scheduler. CPU-bound workloads will
not scale across cores. This is the headline v0.6 substrate item.
Workaround: run multiple DREAM nodes (one per core) behind a load
balancer, using distribution for coordination.
Backlog: "Multi-scheduler / threaded pool execution" in Substrate /
scheduler readiness.

**MISSING: Mid-run preemption.**
A CPU-bound process holds its scheduler slot to completion. BEAM
yields at function boundaries via `fcalls` accounting. This is a
fairness divergence: a tight loop in one process can starve others.
Workaround: break long loops into shorter steps with explicit yields
(`erlang:yield/0` or `receive after 0 -> ok end`) where fairness matters.
Backlog: "Mid-run preemption" in Substrate / scheduler readiness.

---

## How to interpret "DEFERRED" vs "OUT"

- **DEFERRED / backlogged:** planned for v0.6; has a concrete backlog
  entry with a known engineering path. Will close before v0.6 ships.
- **v0.6-CONTINGENT:** lands only if a perf or consumer trigger fires.
  Listed in the backlog with an explicit trigger condition.
- **OUT:** permanently and principally out of scope. Not "we'll get
  to it later." These are principled decisions that would need a new
  ADR and a concrete trigger to reverse.

For the full classification and backlog state, see
`docs/process/backlog.md`.
