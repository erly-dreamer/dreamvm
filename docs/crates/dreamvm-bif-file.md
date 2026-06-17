# dreamvm-bif-file

Status: ready (v0.5 Phase 1 + v0.6 Chain F)
Milestone: v0.6 Chain F (write side + file:* intercept)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`). Pure BIF surface: no
  scheduler / process-table dependency. The `file_server_2` process as a
  running gen_server depends on Chain A; the `file:*` module-level intercept
  in dreamvm-interp provides the same API surface without it.

## What this crate is

DREAM's **thin file-I/O wrapper** over erly's file-host. Booting a real OTP
application needs file I/O immediately: `application:load/1` reads the `.app`
via `file:consult`, and `prim_file:*` / `file:read_file` are on the boot path
for `sys.config`, certificates, priv-dir assets, and crash reports. Through v0.4
none of these existed (`undef`), which is the hard first blocker for the Phoenix
headline (plan Phase 1, task #70).

Per the erly-first policy (`docs/stewardship/erly-boundary.md`), file I/O is a
**leaf primitive that belongs in erly**: a Rust developer building something
that is not DREAM still wants a `prim_file` host. erly has `erly-file` (a codec
plus a `-blocking` *client*) but **no local file-server / `prim_file` host**,
and it is not on erly's roadmap. The decision (canonical brief §5) is to build
the host in erly (`erly-file-host`, per erly's declared file/io domain) and have
DREAM consume it through this thin crate. DREAM does not grow a DREAM-native
file subsystem as the default.

### Design background

OTP's file I/O is layered: user code calls `file:*` (`lib/kernel/src/file.erl`),
which for most operations forwards through the `file_server_2` registered
process to `prim_file:*` (`lib/kernel/src/prim_file.erl`), the low-level
port/NIF surface that actually touches the filesystem. `application_controller`
reads a `.app` via `file:consult/1` -> `file_server_2` ->
`prim_file:read_file` + `erl_scan` / `erl_parse`. To boot, DREAM needs:

1. the `prim_file:*` low-level operations (the actual filesystem syscalls), and
2. the `file_server_2` registered process that `file.beam` forwards through.

### erly-first split (what lives where)

- **erly (`erly-file-host-core`):** the `std::fs` operation surface
  (`fs_ops::read_file` / `read_file_info` / `read_link_info` / `list_dir` /
  `fs_ops::cwd_raw` / write verbs) plus the `std::io::Error -> PosixError`
  mapping (`posix::io_error_to_posix`). At v0.5 these are consumed *directly*
  as pub modules, not through the `FileHost` gen-server routing -- the boot
  path's whole-file reads do not need the gen-call envelope machinery. erly
  owns the semantics (posix taxonomy, encoding-on-read, link semantics);
  DREAM owns none of them. `fs_ops::cwd_raw()` is for callers (like
  DREAM's daemon) that have no configured `FileRoot` (no path restriction
  imposed; not related to multi-tenant sandboxing).
- **DREAM (this crate):** register the `prim_file:*` BIFs the interpreter
  dispatches at the NIF boundary (matching how OTP's `prim_file.erl` wraps
  `read_file_nif` etc.) plus `erl_prim_loader:read_file/1` (the gen_server's
  external entry, intercepted directly so the boot path does not require
  loading `prim_file.beam` / `erl_prim_loader.beam` at Phase 1). Reply terms
  shaped per `file.erl`'s posix() type (`file.erl:315-333`).

### What is NOT in this crate at v0.5

- **`file_server_2` registered process.** Deferred to Phase 3-5 where the
  empirical boot loop will surface a real consumer (a `file:*` facade call
  from interpreted Erlang). The DoD for Phase 1 is `application:load/1`,
  which goes through `application_controller:prim_consult` ->
  `erl_prim_loader:read_file` -> `prim_file:read_file` -- a whole-file read
  with no `file_server_2` involvement (the application_controller source
  even has the "We can't use file:consult/1 here. Too bad." comment for
  this reason).
- **Streaming file handles (`file:open`/`read`/`pwrite` etc.).** Deferred
  for the same reason: not on the application:load boot path. Surfaces in
  Phase 3-5 if a real consumer needs them.
- **Lazy-loading `file.beam` / `file_server.beam` / `prim_file.beam` /
  `erl_prim_loader.beam`.** Deferred until the empirical boot loop needs
  them (Phase 3-5). The Phase 1 BIF intercepts cover the boot path
  directly, equivalent to how DREAM already intercepts `code:*` natively.
- **`FileHost` + `NodeSubstrate` consumption.** The `FileHost` machinery
  in `erly-file-host-core` is the eventual answer for `file_server_2`'s
  gen-call routing once DREAM impls `NodeSubstrate` on its process table
  (post-v0.5 north-star path, ADR 0034). Not on Phase 1's critical path.

## Scope (v0.5 Phase 1 -- shipped)

- **`prim_file:read_file/1`** -> `{ok, Binary} | {error, Posix}`. Whole-file
  read; on the boot path via `erl_prim_loader -> prim_file`.
- **`prim_file:read_file_info/1`** -> `{ok, #file_info{}} | {error, Posix}`.
  Posix-integer times (`prim_file_nif.c` uses `enif_make_int64`; the
  calendar-tuple conversion is `file.erl`'s client-side job).
- **`prim_file:list_dir/1`** -> `{ok, [Charlist]} | {error, Posix}`. Names
  decoded as UTF-8 (latin-1 byte-per-char fallback for non-UTF-8 bytes).
  OTP `list_dir/1` is `list_dir_1(Name, true)` (SkipInvalid=true); the
  undecodable-name *skip* under `+fnuw` is a latent erly `fs_ops` gap (see
  Deferred). On the supported UTF-8 target the result is byte-identical to
  OTP.
- **`prim_file:get_cwd/0`** -> `{ok, Charlist} | {error, Posix}`. Returns
  the daemon's current working directory.
- **`prim_file:set_cwd/1`** -> `ok | {error, Posix}`. Updates the daemon's
  current working directory.
- **`erl_prim_loader:read_file/1`** -> `{ok, Bin} | error`. The
  gen_server entry's external API, intercepted natively. Delegates to
  `prim_file:read_file/1` and downgrades any `{error, Posix}` to the bare
  `error` atom that `erl_prim_loader`'s gen_server contract requires.

All BIFs delegate to `erly_file_host_core::fs_ops` for the `std::fs` calls
and `erly_file_host_core::posix::io_error_to_posix` for the error mapping.
The reply-encoding (atom() error name) lives in `erly_file::PosixError`'s
`to_atom_str` helper; the reply *term* construction (the `{ok, ...}` /
`{error, ...}` shape) is this crate's responsibility.

## Scope (v0.6 Chain F -- shipped)

### prim_file write side

- **`prim_file:write_file/2`** -> `ok | {error, Posix}`. Whole-file write.
- **`prim_file:write_file/3`** -> `ok | {error, Posix}`. Whole-file write
  with mode list (`append`, `exclusive` honoured; others inert).
- **`prim_file:write_file_info/{2,3}`** -> `ok | {error, Posix | badarg}`.
  Sets the writable `#file_info{}` fields OTP consumes: `mode`, `uid`,
  `gid`, `atime`, and `mtime` (with `ctime` parsed for badarg parity).
  `{time, posix | local | universal}` is supported; `File.touch/1` and
  `File.write_stat/3` now route through this surface.
- **`prim_file:delete/1`** -> `ok | {error, Posix}`. Remove file.
- **`prim_file:rename/2`** -> `ok | {error, Posix}`. Rename / move.
- **`prim_file:make_dir/1`** -> `ok | {error, Posix}`. Create directory
  (single level, non-recursive; use `filelib:ensure_dir` for recursive).
- **`prim_file:del_dir/1`** -> `ok | {error, Posix}`. Remove empty directory.
- **`prim_file:make_link/2`** -> `ok | {error, Posix}`. Hard link.
- **`prim_file:make_symlink/2`** -> `ok | {error, Posix}`. Symbolic link
  (Unix only; `{error, enotsup}` on non-Unix).
- **`prim_file:read_link/1`** -> `{ok, Charlist} | {error, Posix}`. Read
  symlink target; `{error, einval}` for non-symlinks.
- **`prim_file:read_link_all/1`** -> `{ok, Charlist | Binary} | {error, Posix}`.
  Like `read_link/1` but accepts raw (non-UTF-8) target bytes.
- **`prim_file:read_link_info/1`** -> `{ok, #file_info{}} | {error, Posix}`.
  lstat (does not follow symlinks). Default time: `local`.
- **`prim_file:read_link_info/2`** -> `{ok, #file_info{}} | {error, Posix}`.
  lstat with `{time, posix | local | universal}` option.

### prim_file stdlib sweep continuation (v0.6)

- **`prim_file:read_line/1`** -> `{ok, Binary} | eof | {error, Posix}`.
  Reads one line from an open raw file handle, up to and including the
  trailing `\n` (or to EOF). CRLF (`\r\n`) is normalised to `\n` per
  OTP `prim_file.erl:239`. Returns `eof` at end of file with no bytes
  buffered. OTP 29.0.1 probe shapes pinned by 5 integration tests.
  Reference: `erts/preloaded/src/prim_file.erl:206`.
- **`prim_file:read_handle_info/1`** -> `{ok, #file_info{}} | {error, Posix}`.
  fstat on an already-open file handle; returns the same `#file_info{}`
  shape as `read_file_info/1` with `{time, local}` default. Implemented
  via `/proc/self/fd/{N}` routing through `erly_file_host_core::fs_ops::
  read_file_info` to reuse the `localtime_r`-backed calendar conversion.
  Reference: `erts/preloaded/src/prim_file.erl:667`.
- **`prim_file:read_handle_info/2`** -> `{ok, #file_info{}} | {error, Posix}`.
  fstat with `{time, posix | local | universal}` option. Stat-first +
  badarg ordering matches OTP (`read_handle_info_1/2` `catch error:_`
  arm). Reference: `erts/preloaded/src/prim_file.erl:669`.
- **`prim_file:altname/1`** -> `{error, enotsup}`. The Windows 8.3
  short-name NIF is not implemented on Linux; returns `{error, enotsup}`
  unconditionally per OTP 29.0.1 probe. Reference:
  `erts/preloaded/src/prim_file.erl:842`.
- **`prim_file:list_dir_all/1`** -> `{ok, [Charlist | Binary]} | {error, Posix}`.
  `list_dir_1(Name, false)` (SkipInvalid=false): returns every entry,
  using the raw `binary()` name for undecodable entries. `fs_ops::list_dir`
  already returns the raw bytes of every entry without skipping, so this
  maps directly to the all-names contract; on the supported UTF-8 target
  it is byte-identical to `list_dir/1` (probed against OTP 29.0.1).
  Reference: `erts/preloaded/src/prim_file.erl:610,632`.

### prim_file streaming handle surface

- **`prim_file:open/2`** -> `{ok, #file_descriptor{}} | {error, Posix}`.
  Opens a file and returns `{file_descriptor, prim_file, <Resource>}` where
  `<Resource>` is a `Repr::Resource(PrimFileHandle)` (DREAM-native
  `Arc<Mutex<File>>` resource). Accepts `write`, `append`, `read`,
  `read_write`, `binary`, `raw` modes; others are inert per OTP.
- **`prim_file:write/2`** -> `ok | {error, Posix}`. Write iolist to handle.
  `{error, ebadf}` on a closed handle.
- **`prim_file:close/1`** -> `ok`. Close handle; idempotent.

### file:* module-level intercept (dreamvm-interp)

`dispatch_file_bif` in `dreamvm-interp` intercepts `file:*` module calls
directly, bypassing `gen_server:call(file_server_2, Req)`. The intercept
delegates to registered `prim_file:*` BIFs and covers the full common
read + write surface. Unrecognised `file:*` MFAs fall through to autoload
(which raises loudly if `file_server_2` is not registered -- a clear signal).

### file:native_name_encoding/0 honors +fnl / +fnu / +fna

`file:native_name_encoding/0` returns the encoding the boot path resolved
from the `+fnl` / `+fnu[wie]` / `+fna[wie]` emulator flag, mirroring OTP's
`file_native_name_encoding_0` (`erl_unicode.c`), which reports the value ERTS
fixed at boot in `erts_init_sys_common_misc`.

The resolution chain (matching OTP exactly):

- `+fnl` -> `latin1`.
- `+fnu[wie]` -> `utf8`.
- `+fna[wie]` or **no flag** -> auto (`ERL_FILENAME_UNKNOWN`): a locale probe
  of `LC_ALL`, `LC_CTYPE`, `LANG` for "UTF-8" (matching OTP's
  `PRIMITIVE_UTF8_CHECK` branch). `utf8` on a UTF-8 Linux locale, `latin1`
  otherwise. Defaults to `utf8` when no locale variable is set.

`dreamvm-config` parses the flag into a `FilenameEncoding` and the daemon's
`configure_vm_flags` installs the resolved value via
`dreamvm_bif_file::set_native_name_encoding` (a process-global, mirroring how
ERTS keeps the encoding in one static). For `+fnl`/`+fnu` it installs the
concrete value; for `+fna` and the no-flag case it leaves the override unset
so the BIF runs the locale probe -- byte-identical to today's behaviour, so
the default is unchanged (BEAM-compat, ADR 0008).

**Residual (parsed, not honored): the `w|i|e` warning-mode suffix.** OTP's
`+fnu{w|i|e}` / `+fna{w|i|e}` suffix selects how *wrongly-coded* filenames are
reported (warn / ignore / error) -- a separate channel from the encoding. The
suffix is parsed (so the flag is recognised, not warned-as-unknown) and
discarded; DREAM does not yet surface the wrongly-coded-name warning channel
(see the `list_dir/1` undecodable-name skip residual below). The base encoding
`native_name_encoding/0` reports is fully honored.

### `{time, bogus}` badarg parity + chrono removal

`read_file_info/2` and `read_link_info/2` previously coerced any
unrecognised `{time, T}` value to `local` and returned `{ok, #file_info{}}`.
OTP's `prim_file.erl:read_info_1/3` stats first, then calls `adjust_times/2`,
which routes any non-`posix` `TimeType` to `from_posix_seconds/2`
(`prim_file.erl:909-911`); that has clauses only for `local` / `universal`,
so an unknown time atom raises `function_clause`. `read_info_1`'s
`catch error:_` converts that to `{error, badarg}`. A missing path still
returns `{error, enoent}` because the stat runs before the conversion.

Fix: `time_opt_from_opts` resolves opts to `TimeOpt::Known(f)` or
`TimeOpt::Badarg`; `read_file_info_with_time_opt` and
`read_link_info_with_time_opt` stat first, then check `TimeOpt::Badarg`
before returning. Pinned by four new integration tests:
- `prim_file_read_file_info_2_bogus_time_on_existing_file_is_badarg`
- `prim_file_read_file_info_2_bogus_time_on_missing_file_is_enoent`
- `prim_file_read_link_info_2_bogus_time_on_existing_file_is_badarg`
- `prim_file_read_link_info_2_bogus_time_on_missing_file_is_enoent`

The fix also retires the duplicate chrono time rendering in `reply.rs`:
time conversions (`localtime_r` / `gmtime_r`) are delegated to
`erly_file_host_core::fs_ops::read_file_info`, which uses the same syscall
path as C BEAM. chrono is removed as a dependency; `reply.rs`'s
`file_time_term` now directly encodes the `FileTime::Posix` /
`FileTime::Calendar` variants that `fs_ops` returns. This also retires
chrono's second edge divergence: its `Local` falls back to UTC on a missing
or unparseable `TZ` environment variable, where OTP and erly use
`localtime_r`.

### NIF-surface fabricated-shape sweep -- swept clean

The full `prim_file` NIF surface was audited against
`erts/preloaded/src/prim_file.erl` (the Erlang wrapper's expected NIF reply
shapes) and re-probed against the mise-pinned OTP 29.0.1. Every return shape
and arg-acceptance contract matches:

- **Path-op wrappers** (`read_file/1`, `delete/1`, `rename/2`, `make_dir/1`,
  `del_dir/1`, `make_link/2`, `make_symlink/2`, `read_link/1`,
  `read_link_all/1`, `list_dir/1`, `list_dir_all/1`, `set_cwd/1`, `altname/1`)
  each wrap `encode_path/1` in `try ... catch error:badarg -> {error, badarg}`,
  so a non-path argument is the *tuple* `{error, badarg}`, never a raise
  (`prim_file.erl:564-846`). DREAM's `extract_path` returns `Err(badarg)` and
  every body translates that to `error_named_reason("badarg")` -- verified by
  `prim_file_path_bifs_return_badarg_tuple_for_non_path_input` and the
  per-op badarg tests. Probed: `set_cwd({a,b,c})`, `set_cwd(42)`,
  `delete({a,b})`, `read_file_info({a,b})` all return `{error, badarg}` on
  OTP -- the `no_translation` path is for valid-shape-but-untranslatable
  names, not tuples/ints, so DREAM's `{error, badarg}` matches.
- **`read_link/1` / `read_link_all/1`** non-symlink -> `{error, einval}`
  (probed); symlink -> `{ok, Charlist}`. Matches.
- **`altname/1`** -> `{error, enotsup}` unconditionally on Linux (probed for
  both existing and missing paths). Matches.
- **`read_{file,link}_info/2` `{time, T}`** -> `{error, badarg}` for an
  unknown atom or non-atom value on an existing file; `{error, enoent}` for a
  missing path (stat-first). Probed: `{time, bogus}` -> `{error, badarg}`,
  `{time, 123}` -> `{error, badarg}`, missing + `{time, bogus}` ->
  `{error, enoent}`. Matches (see the badarg section above).
- **Non-list `Opts`** -> `function_clause` (raised, from `proplist_get_value/3`)
  -- probed and matched.

All shape tests drive the **registered** BIF through `BIF_REGISTRY` (the
`lookup(module, function, arity)` helper invokes `entry.func` -- the
macro-generated shim merged into the real `BifTable`), against the OTP
wrapper's exact call shapes, using real temp files. No test drives an inner
helper with a self-invented shape -- the anti-pattern the test-discipline
stewardship note names is absent from this crate.

The one surface addition from the sweep was `list_dir_all/1` (it was missing;
the OTP NIF surface includes it). It is registered and pinned by five tests.

## Definition of done (Phase 1) -- shipped

- `prim_file:*` + `erl_prim_loader:read_file/1` BIFs registered and
  dispatched.
- All delegate to `erly_file_host_core::fs_ops` / `posix` (the erly-first
  semantics; this crate adds no file-system semantics of its own).
- `application:load/1` reads a real on-disk `.app` end to end against the
  mise-pinned OTP install (a real on-disk `.app`, not a committed fixture --
  the ADR 0010 discipline).
- Reply-shape envelopes (`{ok, Bin}` / `{error, Posix}` / `{error, badarg}` /
  closed-handle `{error, einval}` etc.) are pinned by real on-disk
  round-trip tests asserting the OTP-verified shape, each citing the OTP
  source (`prim_file.erl` / `prim_file_nif.c`) it matches. A *generated*
  ADR 0008 differential oracle (committed artifact + `gen-file-oracle`
  xtask) is not yet wired -- see `Test strategy` below.
- All workspace gates green (fmt, clippy, build, test, check-layers).

## Definition of done (v0.6 Chain F) -- shipped

- All prim_file write-side and streaming BIFs registered, dispatched, and
  tested with real on-disk round-trips (integration suites in `tests/` plus
  per-module unit tests under `src/`).
- `file:*` module-level intercept in dreamvm-interp routes common ops to
  `prim_file:*` BIFs without requiring `file_server_2` to be running.
- `file:native_name_encoding/0` honors `+fnl`/`+fnu`/`+fna` (boot-installed
  override), falling back to the OS locale probe when no flag is given.
- Workspace gate green.

## Performance budget

This crate is a thin marshalling layer; it adds no algorithmic work of its
own. The cost model:

- Whole-file and stat operations (`read_file/1`, `read_file_info/*`,
  `list_dir/1`, `write_file/*`, the metadata ops) are O(bytes) /
  O(dirents) in the underlying `std::fs` syscall plus the Term marshalling
  of the result. They run synchronously on the calling slot; the boot-path
  reads they serve are small, so blocking the slot for the syscall duration
  is acceptable (a sub-millisecond `.app` / `sys.config` read).
- The potentially long-running positioned / streaming operations (`pread`,
  `pwrite`, `sync`, `datasync`, `copy/3`, `sendfile/8`) MUST NOT block the
  scheduler thread. They offload the blocking I/O to the tokio blocking
  pool and `BifReturn::Trap` so other BEAM processes keep running while a
  large copy / sendfile is in flight.

No dedicated criterion suite yet: the operations bottom out in single
syscalls, so the meaningful budget is "do not wedge the scheduler", which
the trap design enforces structurally rather than by a measured bound. A
criterion harness is warranted only if a profile shows marshalling
overhead dominating a realistic boot or static-file-serving workload.

## Test strategy

- **Real fixtures.** Every BIF is exercised against real on-disk state
  under a `tempfile::TempDir` (no mocks): integration suites in `tests/`
  (`prim_file_bifs.rs`, `prim_file_copy.rs`, `prim_file_sendfile.rs`) plus
  per-module unit tests under `src/` for the streaming ops. The reply
  shapes asserted are the OTP-verified envelopes, and each non-obvious case
  cites the OTP source (`prim_file.erl` / `prim_file_nif.c` /
  `prim_inet.erl`) it matches -- the test bodies are the documentation of
  the BEAM contract.
- **Behaviour-must-match focus.** The error discipline is the spine:
  non-path args -> `{error, badarg}`, closed descriptors -> `{error,
  einval}` (and `pwrite/2` -> `{error, {0, einval}}`), malformed `Opts` ->
  `function_clause`, `exclusive` open of an existing file -> `{error,
  eexist}`, non-integer `sendfile/8` `Bytes` -> `{error, badarg}`. Each is
  pinned by a failing-test-before-fix case.
- **Generated differential oracle (ADR 0008): not yet wired.** There is no
  committed `dreamvm-bif-file` oracle artifact and no `gen-file-oracle`
  xtask subcommand; the real-fixture OTP-shape tests above stand in for it.
  Wiring a generated file-oracle is xtask-layer work (a new oracle module +
  generator + committed artifacts) tracked outside this crate.

## Runtime stance

Async-permitted, slot-aware. Synchronous `std::fs` for whole-file / stat
ops on the calling slot (per `docs/stewardship/resilience.md`: sync
syscalls wrapped in tokio types must use `std::fs` directly, never
`Handle::block_on`). Genuinely long-running positioned / streaming I/O
returns `BifReturn::Trap(future)` and runs on the tokio blocking pool so
the scheduler thread is not frozen, with an off-slot synchronous fallback
for unit tests. Inherits the BIF trap/resume convention from ADR 0011's
amendment in ADR 0012.

## Out of scope

### Out of domain

- **File-host semantics.** The actual `std::fs` -> `PosixError` mapping and
  the documented OTP posix atom set live in `erly-file-host-core` (and the
  posix taxonomy in `erly-file::PosixError`). This crate adapts and
  registers; it does not implement.
- **Config / artifact parsing.** `.app` / `sys.config` / `vm.args` parsing
  is `erly-app-resource` / `erly-config`, consumed via
  `dreamvm-code-server`. This crate supplies the *bytes*; it does not parse
  them.

### Deferred (with engineering reason)

- **`file_server_2` as a proper running gen_server.** Chain A dependency:
  the OTP kernel supervisor must be running (full AC boot) to spawn
  `file_server.beam` as a registered process. The `file:*` module-level
  intercept in `dreamvm-interp` provides the common API surface without
  requiring the gen_server. The `file_io_server` streaming path (OTP's
  Pid-based IoDevice for `file:open/2` returning a Pid) depends on this.
  v0.6-IN deferred to Chain A.
- **`file_io_server` streaming path (Pid-based IoDevice).** OTP's
  `file_server_2` starts a `file_io_server` process per `file:open/2` call,
  returning a Pid. Higher-level OTP modules (`io:format(Fd, ...)`,
  `erl_syntax_lib`, etc.) use Pid-based IoDevices. DREAM's `file:open/2`
  intercept returns a `#file_descriptor{module=prim_file}` handle which
  works for `file:write/2` and `file:close/1` but not for general `:io`
  calls on that device. Depends on Chain A (file_server_2 process).
- **`FileHost` + `NodeSubstrate` consumption.** The eventual model for
  `file_server_2`'s gen-call routing once DREAM impls `NodeSubstrate` on
  its scheduler/process table (ADR 0034). v0.6 architectural item.
- **`prim_file:advise/5`, `allocate/4`.** Niche `posix_fadvise(2)` /
  `posix_fallocate(2)` hints not on any current boot or acceptance path.
  Register on demand when a real consumer surfaces. (`sendfile/8`,
  `datasync/1`, `sync/1`, `position/2`, `truncate/1`, `pread/{2,3}`,
  `pwrite/{2,3}`, `read/2`, `copy/3`, `ipread_s32bu_p32bu/3` are NO LONGER
  deferred -- they ship in Chain F; see `BIF_REGISTRY` in `dispatch.rs`.)
- **`list_dir/1` undecodable-name skip (`+fnuw` SkipInvalid=true).**
  ERLY-OWNED. OTP's `list_dir/1` (`list_dir_1(Name, true)`) *drops* entries
  whose raw names cannot be decoded under the active `+fn{u|a}{i|e|w}` flag;
  `list_dir_all/1` (`SkipInvalid=false`) keeps them as raw binaries. erly's
  `fs_ops::list_dir` returns the raw bytes of every entry without skipping, so
  DREAM's `list_dir/1` and `list_dir_all/1` currently share the same
  no-skip path -- byte-identical to OTP on the supported UTF-8 target and
  diverging only for the rare raw-byte (non-UTF-8) filename, where `list_dir/1`
  renders (latin-1 fallback) instead of skipping. The faithful skip semantics
  need a SkipInvalid-aware variant in `erly_file_host_core::fs_ops`; trigger:
  a consumer relies on undecodable-name filtering. The `+fn*` flag itself is
  now parsed and `native_name_encoding/0` honors it (see above); the residual
  here is the *warning-mode* (`w|i|e`) and SkipInvalid channels, which this
  skip behaviour is part of -- the `w|i|e` suffix is parsed but discarded.

## Dependencies

- `dreamvm-term` -- `Term`, `AtomIndex`, `Repr`.
- `dreamvm-error` -- `Exception`.
- `dreamvm-bif-traits` -- `BifEntry` registration shape.
- `dreamvm-bif-macro` -- `#[bif]` proc-macro (ADR 0003).
- `dreamvm-atom-table` -- `AtomTable` for cached atom indices.
- `erly-file-host-core` -- `fs_ops` + `posix` (the `std::fs` handlers and
  posix-error mapping; the erly-first dependency).
- `erly-file` -- `PosixError` / `FileInfo` typed shapes.
- `erly-symbols` -- canonical identity (ADR 0004).

## Open questions

- **DECIDED (2026-06-12).** The `file_server_2` host-loop shape
  (driver-supplied waiting via `NodeSubstrate`) vs DREAM's K1 trap/resume
  convention. They do not conflict: the erly `FileHost` loop runs in a
  tokio task supervised by a DREAM `RustProcess` (the pg-host pattern in
  `dreamvm-host-runtime`, registered as `file_server_2`); the trap model
  lives on the **caller** side, where a BEAM process doing
  `gen_server:call(file_server_2, ...)` parks on the reply message via
  the process model, not on a `BifReturn::Trap`. The pure `prim_file:*`
  BIFs here keep their existing direct-`fs_ops` path; `file:open/2` + the
  Pid-device streaming surface route through the registered process under
  Chain A. Full seam in `docs/crates/dreamvm-host-runtime.md`
  (*`file_server_2` host seam -- DECIDED*). Now queued Chain-A work, not an
  open question.
- The `dispatch_file_bif` intercept lives in `dreamvm-interp`; if the
  `file:*` BIF surface grows substantially it may warrant moving to a
  separate intercept module. Currently co-located with the other module
  intercepts (`code`, `init`, `erl_prim_loader`) -- no reason to split yet.
- `read_handle_info` uses `/proc/self/fd/{N}` to route through
  `fs_ops::read_file_info` (Linux-only procfs symlink). The cleaner
  cross-platform alternative is a new `pub fn read_handle_info(file:
  &File, fmt: FileTimeFormat) -> Result<FileInfo, PosixError>` in
  `erly-file-host-core::fs_ops`. Proposing to erly when the need for
  non-Linux portability arises; fine for v0.6 (Linux target).
