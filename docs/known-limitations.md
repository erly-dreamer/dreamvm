# Known limitations for BEAM users

A single-page reference for teams evaluating DREAM. Organized by
category; each entry names the gap, a workaround where one exists,
and a pointer into the backlog.

**DREAM version:** v0.7 target (current main). **v0.6.0 is tagged**
(2026-06-30, an internal milestone gate -- not a public release): full
OTP parity with no known incompatibilities and an empty BEAM-shaped
parity backlog. v0.7 is the performance + native-code release; the
remaining entries below are the residual behavioural gaps, not the perf
program (which lives in `docs/perf/`).

**Stability note:** DREAM is pre-1.0. No backcompat shims, no
deprecation cycles -- see ADR 0007 (`docs/decisions/0007-versioning-and-stability.md`)
for the 1.0 trigger. v0.6's production-grade gate (no known
incompatibilities, empty BEAM-shaped backlog) is met; the 1.0 soak
period follows v0.6 per ADR 0007 once an external consumer is running
in production.

**Legend:**

- MISSING: not implemented; calls raise undef or fail to load.
- PARTIAL: some functions work; others raise undef or behave differently.
- STUBBED: intercepted with a no-op or synthetic return (documented divergence).
- DEFERRED: in the v0.6 backlog; actively planned.
- OUT: explicitly out of v0.6 scope (permanent, principled decision).

For the per-function detail, see `docs/beam-compat-matrix.md`.

---

## Language features / bytecode

**PARTIAL: Non-byte-aligned bitstrings -- one residual opcode.**
Sub-byte bitstring construction and matching now work: unaligned
`bs_get_integer2` reads (e.g. `<<A:3, B:5>> = <<255>>` yields
`{7, 31}`), `bs_get_utf{8,16,32}` / `bs_skip_utf8`, `bs_get_float2`, and
`bs_create_bin` with bit-level segments (`<<1:1, 2:3, 3:4>>`) all execute
(probed against OTP 29.0.1 semantics). The one residual gap is
`i_bs_match_string` against a *sub-byte-length literal* prefix
(matching a compile-time bit constant of non-byte-aligned length), which
still raises `UnsupportedInstruction`; byte-aligned literal matches work.
Workaround: for the residual, express the literal as an integer segment
match (`<<N:Bits, Rest/bits>>`) rather than a literal binary pattern.
Backlog: "`i_bs_match_string` sub-byte literal prefix" in the bytecode
gap-fill cluster.

**IMPLEMENTED: `refc`-binary (reference-counted shared binary) repr.**
Binaries larger than 64 bytes use a refc representation (an `Arc<[u8]>`
byte backing, matching OTP's `ERL_REFC` layout). On inter-process send /
term copy the byte payload is *shared* (an `Arc` refcount bump), not
deep-copied -- only the small outer box is copied
(`dreamvm-term::tagged::deep_copy_boxed`, test
`deep_copy_binary_shares_inner_bytes_in_a_fresh_outer_box`). Phoenix
HTML broadcast of large payloads shares the backing store across
recipients.

**PARTIAL: `erlang:error/3` (EEP-54 `error_info` map).**
The third argument is accepted and discarded. Stacktrace enrichment
does not materialise. Tools that inspect `error_info` (some Elixir
formatter paths) will see a plain error term instead.
Backlog: "`erlang:error/3` EEP-54 stacktrace enrichment" in the BIF
surface gap-fill cluster.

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

**WORKS: `telemetry` event delivery.**
`:telemetry.attach/4` + `:telemetry.execute/3` dispatch into attached
handlers; the `apply_fun` trap+resume substrate that blocked it has
landed. Exercised by the committed `telemock` and `fleet` mix
differentials (real `:telemetry` handler tables + `execute/3` into a
stateful aggregator GenServer) and the Phoenix acceptance suite
(`phoenix_features.rs` asserts the attach/execute/handler path fires a
non-zero event count). Note: the `telemock`/`fleet` mix suites pull the
`:telemetry` hex package and so need it in the local offline hex cache
to run -- see the `mix test` entry under Packaging / tooling.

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

**PARTIAL: `:mnesia` (single-node).**
Single-node mnesia runs as auto-loaded OTP `mnesia.beam` on DREAM's
substrate. Probed against OTP 29.0.1: `create_schema/1`,
`create_table/2` (both `ram_copies` and `disc_copies`), `dirty_write/1`,
`dirty_read/2`, and `transaction/1` (write + read) all work
(`transaction` returns the OTP-shaped `{atomic, [{Rec, Key, Val}]}`).
What is NOT verified: distributed / replicated mnesia across nodes,
`qlc` queries, table fragmentation, and reload of `disc_copies` tables
across a VM restart (the on-disk reload can exercise the `dets` scan
path, which is still broken -- see the `dets` entry above).
Workaround for the unverified surfaces: PostgreSQL + Ecto, or Redis
via a client library.
Backlog: distributed mnesia + cross-restart disc reload (v0.6-CONTINGENT).

**IMPLEMENTED: `:ssh` / `:ssh_sftp`.**
DREAM runs OTP's own `ssh.beam` / `ssh_sftp.beam` (+ `ssh_transport`,
`ssh_connection`, `ssh_auth`, `ssh_file`, `ssh_sftpd`, `ssh_xfer`)
auto-loaded from the code path, on native `crypto` / `public_key` /
`gen_tcp` BIFs. Differential-tested DREAM<->DREAM against OTP 29.0.1
(the `dreamvm-cli` `dream_ssh_*` + `dream_sftp_differential` suites):
kex `mlkem768x25519-sha256` (PQ-hybrid) + curve25519 fallback,
rsa-sha2-512 host key, userauth password + publickey (ed25519, rsa,
ecdsa-nistp256), the `exec` session channel, direct-tcpip forwarding
+ host-key verification, and the full SFTP file surface
(open/read/write/close, dir listing, attrs, symlinks, multi-packet
transfer).
No known residual. The earlier "DREAM ssh *client* against a *foreign*
(OTP / OpenSSH) daemon times out `ssh:connect` under load -- gen_tcp
reader-starvation" note was a MISDIAGNOSIS and is closed: the true cause
was the active-mode framing bug fixed in #150 (the reader framed eagerly
and could not re-frame a raw remainder after a mode switch), not a
scheduler-I/O cliff. Verified 19/19 against a foreign OTP 29.0.1
`ssh:daemon` including under 40-way CPU saturation on 32 cores, zero
timeouts (`dream_ssh_client_handshakes_against_otp_daemon`, un-`#[ignore]`d).
The separate escript / `erl -eval` `gen_tcp` sustained-stream stall
(task #32) -- every socket trap paying a ~10 ms boot-eval idle-poll
interval -- is also fixed (the boot-eval driver now wakes on trap
completion; see `docs/perf/runs/gentcp-deadlock-fix-2026-07-10.md`).

**MISSING: `io` interactive path (IEx, group leader, `io:get_line`).**
DREAM runs headless-only. `io:format/2` to the standard output
group leader works; interactive reads, the IEx REPL, and
`user_drv`-based remote shell do not.
Workaround: use `logger:info/2` or direct stdout for output. For
interactive debugging, use `dreamvm-cli cluster ping` and the
`DREAMVM_TRACE_*` env vars (see `docs/diagnostic-runbook.md`).
Backlog: "`user_drv` + `group` + `io_server` stack for remsh" in
Cluster ops.

**IMPLEMENTED: `file` read + write + streaming path.**
The `file_server_2` registered process and `file_io_server` (the
Pid-based IoDevice) are running, booted through `kernel_sup`. Probed
against OTP 29.0.1: whole-file `file:write_file/2` + `file:read_file/1`,
streaming `file:open/2` in read mode + a `file:read_line/1` loop
(returns `{ok, Line}` ... `eof` matching C BEAM), and streaming
`file:open/2` in write mode + `file:write/2` + `file:close/1` all work.
`File.touch/1` and `File.write_stat/3` work through
`file:write_file_info/{2,3}`. The `prim_buffer` NIF surface that
streaming reads depend on is implemented natively. The higher-level
positioned/streaming `file:*` ops (`position/2`, `pread/3`, `pwrite/3`,
`truncate/1`, `sync/1`) are differential-tested in
`crates/dreamvm/tests/file_streaming_diff_probe.rs`.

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

**IMPLEMENTED: `prim_file:sendfile/8`.**
`file:sendfile/2-5` (used by Bandit and Cowboy for static files) is
wired: `prim_file:sendfile/8` extracts the socket fd from the inet
BIFs and issues a zero-copy `sendfile(2)` on Linux via
`rustix::fs::sendfile`, falling back to a chunked `pread` + `write`
loop otherwise (`crates/dreamvm-bif-file/src/sendfile.rs`). `Bytes = 0`
means "send from Offset to EOF" (OTP `sendfile_1/4`).

**IMPLEMENTED: `code:load_binary/3`.**
Runtime code loading from an in-memory `.beam` binary is wired in the
interpreter's `code:*` dispatch: it parses the binary, verifies the
module name, auto-purges the old generation (OTP's `Purge=true`), and
installs into the two-version model. Probed against OTP 29.0.1:
`compile:forms/1` + `code:load_binary(M, File, Bin)` returns
`{module, M}` and the loaded module's exports are callable. This is the
path `meck` mock generation, `cover`'s form-patch fallback, and runtime
module generation use. Charlist and atom (`cover_compiled`) filenames
are recorded verbatim so `code:which/1` reports them unchanged.

**STUBBED: OTP coverage BIFs (`code:coverage_support/0`,
`code:get_coverage_mode/0,1`, etc.).**
The six OTP 27+ coverage BIFs are registered and return the no-substrate
fallback values: `coverage_support/0` -> `false`,
`get_coverage_mode/0,1` -> `none`, `get_coverage/2` -> `[]`,
`reset_coverage/1` -> `ok`, `set_coverage_mode/1` -> `none`. Because
`coverage_support/0` returns `false`, `cover.erl:has_native_coverage/0`
routes to its form-patch code path (the C BEAM non-BEAMASM behaviour).
Probed against OTP 29.0.1: `code:coverage_support()` = `false`,
`code:get_coverage_mode()` = `none` -- no crash. DREAM has no native
coverage substrate, so these are synthetic (documented divergence),
not a native coverage engine.

**MISSING: `zstd` NIF-backed compression.**
The zstd NIF surface is not wired. Probed against the pinned OTP 29.0.1:
`term_to_binary(hello, [{compressed, zstd}])` raises `error:badarg`
(the option is rejected, not silently ignored). Applications using
`{compressed, zstd}` will fail.
Workaround: use `{compressed, 6}` (zlib) or no compression.
Backlog: "`zstd`" in Stdlib BIFs (NIF-5 first consumer).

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

**IMPLEMENTED: `net_adm:ping/1` + `names/0,1`.**
`net_adm:ping/1` returns `pong`/`pang` from inside the VM: the
`gen:call({net_kernel, Node}, ...)` it issues auto-connects (monitoring
the remote registered name enqueues the dial, and the peer's
`net_kernel` surrogate answers `is_auth`); an unreachable node is `pang`
with no hang. `net_adm:names/0,1` queries epmd (`{ok, []}` on a node
with no registered peers). `dreamvm-cli cluster ping <node>` remains as
the out-of-VM operator alternative.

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

**WORKS: `:tprof`.**
The OTP 26+ unified profiler works end-to-end across all three
measurement types (`call_count`, `call_time`, `call_memory`); the
per-MFA summary is differentially verified against C BEAM. See
`docs/profilers-guide.md` for usage.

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

---

## Packaging / tooling

**WORKS: `mix test` against DREAM.**
`mix test` runs on DREAM and matches the OTP+Elixir oracle. The
committed differential is `dream_elixir_mix_project_diff.rs`: the
`otp_zoo` fixture -- a multi-module OTP-behaviour suite (GenServer with
every callback, `Agent`, `Task`/`Task.Supervisor`, `Registry`,
`Supervisor` restart, doctest, `assert_receive`/`setup`/`on_exit`) --
compiles and runs `mix test` on DREAM with the SAME ExUnit summary line
as the oracle. The earlier `doctest`/`ExUnit.Server` shutdown blockers
and the `apply_fun` trap+resume gap for ExUnit async tests are closed.
Residual (test-environment, not a DREAM gap): the harder
`telemetry`-instrumented + `meck`-style code-swap fixtures (`telemock`,
`fleet`) pull the `:telemetry` hex package, so they require it in the
local offline hex cache to run (`mix deps.get` under `HEX_OFFLINE=1`);
the DREAM-side divergences they pin -- stale code after a
`:code.load_binary/3` swap, and an `is_process_alive/1` signal-order
race -- are fixed and unit-covered (`dream_code_reload_diff`,
`dreamvm-process` `observed_alive_is_false_for_a_queued_fatal_link_exit`).
These fixtures are `#[ignore]` (heavy: `mix compile` + `mix test` twice).

**MISSING: `mix release` embedded mode.**
The `embedded` load mode flag (used by `mix release` to pre-load all
modules) conflicts with DREAM's lazy-load model. DREAM starts in
lazy-load mode regardless; the `--boot` flag drives a `.boot` script
but the `embedded` mode gate is not enforced.
Workaround: use the `interactive` or `daemon` release flavor with
DREAM; avoid `embedded` mode until the gate is wired.
Backlog: "`mix release` embedded mode" in Application / OTP.

**IMPLEMENTED: `escript` runner.**
`dreamvm escript <file>` runs a `.escript` end to end: it compiles the
script source, boots the VM, and runs `main/1`. Every empirical probe in
this document was run through `dreamvm escript`, including in-VM
`compile:forms/1` + `code:load_binary/3` and `file:*` streaming.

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
Not yet scoped for v0.6. These are pure Erlang toolchain tools; the
former substrate blockers (bit-binary repr, HAMT maps) have both landed,
so the remaining blocker is the ~30-module compiler/PLT auto-load chain
plus a dedicated scoping pass.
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
TLS) is faithful, including dynamic SNI server-side `{sni_fun, F}`
callbacks (the fun runs on the VM per ClientHello and its chosen cert
is served; one fidelity gap -- an `unrecognized` return drops the
connection rather than emitting the exact `unrecognized_name` alert).
Client-side mutual TLS (`ssl:connect/3,4` with a client certificate)
is not implemented.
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

## Scheduler / runtime

**IMPLEMENTED: Multi-scheduler execution.**
DREAM runs one scheduler per logical core with work-stealing. Probed
against OTP 29.0.1: `erlang:system_info(schedulers)` and
`schedulers_online` both report the host core count (32 on the probe
host). CPU-bound workloads scale across cores. v0.7's R6 work continues
to tune scheduler scaling (see `docs/perf/`); the single-scheduler
limitation is closed.

**IMPLEMENTED: Reduction-based preemption.**
Processes yield at function-call boundaries via reduction (`fcalls`)
accounting, matching BEAM's fairness model: a tight recursive loop
yields its slot rather than running to completion. Reductions are
tallied (`process_info(self(), reductions)` returns a live count), and
boundary-op overshoot is carried into the tally. A tight loop no longer
starves peers.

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
