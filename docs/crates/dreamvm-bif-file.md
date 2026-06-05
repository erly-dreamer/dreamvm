# dreamvm-bif-file

Status: ready (v0.5 boot-substrate Phase 1)
Milestone: v0.5 (Phase 1 -- File I/O, erly-first)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`). Pure BIF surface: no
  scheduler / process-table dependency at v0.5 -- the `file_server_2`
  registered process and the streaming `file:open`/`file:read` surface are
  deferred until the empirical Phase 3-5 boot loop surfaces them.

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
  DREAM owns none of them. `fs_ops::cwd_raw()` is the no-sandbox escape hatch
  for callers (like DREAM's daemon) that have no configured `FileRoot`.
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

## Definition of done (Phase 1) -- shipped

- `prim_file:*` + `erl_prim_loader:read_file/1` BIFs registered and
  dispatched.
- All delegate to `erly_file_host_core::fs_ops` / `posix` (the erly-first
  semantics; this crate adds no file-system semantics of its own).
- `application:load/1` reads a real on-disk `.app` end to end against the
  mise-pinned OTP install (a real on-disk `.app`, not a committed fixture --
  the ADR 0010 discipline).
- Differential oracle entries for the reply-shape envelopes (`{ok, Bin}` /
  `{error, enoent}` etc.) per ADR 0008.
- All workspace gates green (fmt, clippy, build, test, check-layers).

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

- **`file_server_2` registered process + the streaming `file:open` surface
  + lazy-loading `file.beam` / `file_server.beam` / `prim_file.beam` /
  `erl_prim_loader.beam`.** Deferred to Phase 3-5 (the empirical boot
  loop): the Phase 1 DoD (`application:load/1`) does not exercise any of
  these. They land when a real consumer surfaces in iterative OTP /
  Elixir / Phoenix boot.
- **`FileHost` + `NodeSubstrate` consumption.** The eventual model for
  `file_server_2`'s gen-call routing once DREAM impls `NodeSubstrate` on
  its scheduler/process table (ADR 0034 + post-v0.5 north star). Not on
  Phase 1's critical path.
- **Async file I/O off the scheduler thread.** Blocking `std::fs` on the
  calling slot is acceptable at v0.x; the boot-path reads are small
  (`.app`, `sys.config`, certs). The K1 BIF trap/resume convention can
  later move long reads off the scheduler the same way socket I/O traps;
  not on the Phase 1 critical path. Engineering reason: no large-file
  boot read to justify trap wiring yet.
- **Full `prim_file` surface (raw file handles, sendfile, advise,
  datasync, symlinks, write verbs).** Register on demand as the empirical
  boot loop surfaces each `undef`; the Phase 1 set is the boot-path
  must-haves, not the whole module.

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

- The eventual `file_server_2` host-loop shape (driver-supplied waiting via
  `NodeSubstrate`) vs DREAM's K1 trap/resume convention -- confirm the seam
  matches the async-BIF trap model when async file I/O is eventually wired
  (deferred above).
