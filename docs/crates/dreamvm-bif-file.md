# dreamvm-bif-file

Status: planned (v0.5 boot-substrate Phase 1; scope doc precedes the crate per
  ADR 0005)
Milestone: v0.5 (Phase 1 -- File I/O, erly-first)
Layer: projected 6-7 (a BIF surface that needs the scheduler-owned process
  table to host `file_server_2`; finalized at implementation against the
  `ets:*` / `code:*` interception precedent). The xtask `layer_map` is
  authoritative once the crate lands.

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

- **erly (`erly-file-host`):** the host-side file-server logic + the
  `prim_file` operation surface (open/close/read/write/read_file/write_file/
  list_dir/get_cwd/read_file_info/...), sans-io / driver-supplied-waiting in
  shape so any consumer (erly-node-blocking, erly-node-tokio, DREAM) can drive
  it. erly owns the semantics; DREAM owns none of them.
- **DREAM (this crate):** register the `file:` / `prim_file:` BIFs the
  interpreter dispatches; host the `file_server_2` process (a DREAM-supervised
  process whose body drives the erly host); lazy-load `file.beam` /
  `file_server.beam` from the on-disk code path (ADR 0010) so the real OTP
  `file.erl` forwarding logic runs on top of the erly-backed `prim_file`.

## Scope

- Register the low-level `prim_file:*` BIFs the boot path needs, backed by
  `erly-file-host`: `read_file/1`, `write_file/2`, `read_file_info/1-2`,
  `list_dir/1`, `get_cwd/0`, `set_cwd/1`, `open/2` / `close/1` /
  `read/2` / `write/2` / `position/2`, `delete/1`, `rename/2`,
  `make_dir/1`. (Final list driven by the empirical boot loop; the `.app` /
  `sys.config` / cert / priv-dir reads are the must-haves for Phase 1.)
- Host the `file_server_2` registered process: a DREAM process registered under
  the `file_server_2` atom (so `whereis(file_server_2)` resolves and the real
  `file.beam` forwards through it), whose body drives the erly host. The real
  OTP `file.beam` + `file_server.beam` are lazy-loaded from the code path and
  run on top -- DREAM does not reimplement `file.erl`'s forwarding logic.
- Prove `file:consult/1` of a real `.app` end to end (the Phase 1 DoD): the
  consult reads bytes via this crate's `prim_file:read_file`, and
  `erl_scan` / `erl_parse` (interpreted OTP) turn them into the
  `{application, Name, Keys}` term `application:load/1` consumes.

## Out of scope

### Out of domain

- **File-host semantics.** The actual `prim_file` operation behaviour, error
  taxonomy (`{error, enoent}` etc.), and the file-server protocol live in
  `erly-file-host`. This crate adapts and registers; it does not implement.
- **`file.erl` / `file_server.erl` forwarding logic.** These are the real OTP
  modules, lazy-loaded from the code path and run in the interpreter.
- **Config / artifact parsing.** `.app` / `sys.config` / `vm.args` parsing is
  `erly-app-resource` / `erly-config`, consumed via `dreamvm-code-server`. This
  crate supplies the *bytes*; it does not parse them.

### Deferred (with engineering reason)

- **Async file I/O off the scheduler thread.** Blocking file I/O on the calling
  slot is acceptable at v0.x (per the timer-and-io design: blocking file I/O on
  the calling slot is acceptable at this stage). The K1 BIF trap/resume
  convention can later move long reads off the scheduler thread the same way
  socket I/O traps; not on the Phase 1 critical path -- the boot-path reads are
  small (`.app`, `sys.config`, certs). Engineering reason: no large-file boot
  read to justify the trap wiring yet; revisit if a real workload blocks the
  scheduler on a file read.
- **Full `prim_file` surface (raw file handles, sendfile, advise, datasync,
  links/symlinks).** Register on demand as the empirical boot loop surfaces each
  `undef`; the Phase 1 set is the boot-path must-haves, not the whole module.

### Fallback (documented, not the default)

If the erly-first route proves heavier than the headline schedule can absorb,
the fallback is a DREAM-native `dreamvm-bif-file` implementing `prim_file`
directly over `std::fs`, with migration to `erly-file-host` post-v0.5. The
default is erly-first; the fallback exists so a Phase 1 stall on erly-side work
does not block the headline. Either way the crate name and the registration /
`file_server_2` wiring (the DREAM-side half) are unchanged.

## Definition of done (Phase 1)

- [ ] `erly-file-host` consumed (or the documented DREAM-native fallback in
      place) for the boot-path `prim_file:*` operations.
- [ ] `file:` / `prim_file:` BIFs registered and dispatched by the interpreter.
- [ ] `file_server_2` registered process hosting the erly file-host; real
      `file.beam` / `file_server.beam` lazy-loaded from the code path forward
      through it.
- [ ] `io_lib:format` adopted from `erly-io-lib` (the `dreamvm-bif-erlang`
      `io_format.rs` subset deleted) -- crash reports / error messages on the
      boot path use the complete oracle-tested formatter. (Tracked in
      `docs/crates/dreamvm-bif-erlang.md`; bundled with Phase 1 because both are
      boot-path I/O primitives.)
- [ ] `file:consult/1` of a real `.app` proven end to end against the mise OTP
      install (a real on-disk `.app`, not a committed fixture -- the ADR 0010
      discipline).
- [ ] Differential oracle entries for the `prim_file` error taxonomy
      (`{error, enoent}` / `{ok, Bin}` shapes) per ADR 0008.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Scope doc flipped to `Status: ready`.

## Dependencies (projected)

- `dreamvm-term` -- `Term`, `AtomIndex`.
- `dreamvm-process` -- the `file_server_2` registered process.
- `erly-file-host` (erly workspace) -- the file-server / `prim_file` host being
  wrapped (the erly-prep dependency; confirm landing before Phase 1).
- `erly-symbols` -- canonical identity (ADR 0004).
- `dreamvm-code-server` (consumer-side wiring) -- lazy-loads `file.beam` /
  `file_server.beam`; supplies the bytes path to the artifact parsers.

## Open questions

- The `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  K1 trap/resume convention -- confirm the seam matches the async-BIF trap
  model when async file I/O is eventually wired (deferred above).
- Whether `file_server_2` is one process or DREAM folds the host directly into
  the BIF dispatch (the way `code:*` intercepts skip a registered process) --
  decide at implementation; the real `file.beam` forwarding expects a registered
  `file_server_2`, which argues for the process.
