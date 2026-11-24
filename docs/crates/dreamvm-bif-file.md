# dreamvm-bif-file

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-file` implements DREAM's native `prim_file`,
`erl_prim_loader`, and `file:native_name_encoding/0` BIF surface on
`dreamvm-core-bif` (`src/core_file.rs`), backed by `erly_inspect::file` shapes and
in-crate host `std::fs` / `posix` handlers (`src/fs_ops.rs`, `src/posix.rs`) in
safe Rust, apart from one necessary-FFI module (see [Unsafe code](#unsafe-code)).

Application code calls Erlang's `file`, `prim_file`, and `io` modules; VM
composition roots attach a per-VM `CoreFileRegistry` onto `BifCtx::file_subsystem`
(`CoreBifEnv::file_subsystem`, resolved with zero process-global custom registry
locks) and retain static BIF registrations via
`dreamvm_bif_file::core_bif_link_anchor()`.

## Architecture and ownership boundaries

- **`src/core_file.rs` (`CoreFileRegistry`, `BoundedMemFs`, `CoreVfsPolicy`)**: owns open raw file handles,
  virtual archive readers for embedded `.beam`/application bundles, sandboxed
  per-isolate VFS policies (`Disabled`, quota-bounded in-memory `BoundedMemFs`,
  and traversal-safe `PreopenDir` reporting virtual `"/"` working directories),
  controlling process checks (`error:not_on_controlling_process`), owner-exit
  handle cleanup, and all registered `prim_file:*`, `erl_prim_loader:*`, and
  `file:native_name_encoding/0` `CoreBifRegistration` leaves. Its
  `duplicate_sendfile_source` hands the modern `socket` and classic `tcp_inet`
  writers a [`SendfileSource`](dreamvm-resources.md) (either a duplicated OS
  descriptor or shared `Arc<[u8]>` immutable archive bytes) that survives
  closing the original handle without extracting a host file.
- **`src/encoding.rs`**: implements per-VM `+fnu` / `+fnl` / `+fna` filename
  encoding (`NativeNameEncoding`) and `+fn{u,l}{w,i,e}` undecodable-filename
  warning modes (`FilenameWarningMode`), plus `prim_file:internal_name2native/1`
  and `internal_native2name/1` conversions with embedded-NUL rejection.
- **`src/errno.rs`**: maps OS `errno` values and `erly_inspect::file::PosixError`
  variants to exact `erl_errno_id()` atoms (`enoent`, `eacces`, `eisdir`,
  `enotdir`, `eexist`, `ebadf`, `einval`, `enospc`, `enotsup`, and `errno_<N>`
  fallbacks).
- **`src/fs_ops.rs` and `src/posix.rs`**: own host filesystem operations,
  handle metadata (`fstat`), directory reading, symlink resolution, and
  `std::io::Error -> PosixError` mapping over `erly_inspect::file` shapes.

## Supported surface and OTP compatibility

`src/core_file.rs` backs the private and public leaves expected by OTP 29's
`prim_file.beam`, `file.beam`, `file_io_server.beam`, and `erl_prim_loader.beam`:

- **Raw descriptor lifecycle and sequential I/O**: `open_nif/2`, `close_nif/1`,
  `read_nif/2`, `write_nif/2`, `read_line/1` (and `prim_file` high-level handle
  routes), `seek_nif/3` (`bof`, `cur`, `eof`), `truncate_nif/1`, `sync_nif/2`
  (`fsync` and `fdatasync`), `read_handle_info_nif/1`, `get_handle_nif/1`,
  `advise_nif/4`, `allocate_nif/3`, and `ipread_s32bu_p32bu_nif/3`.
- **Inherited descriptors**: `file_desc_to_ref_nif/1` (`prim_file:file_desc_to_ref/2`,
  which `application_controller` uses for `-configfd`) adopts a descriptor
  number as `efile_from_fd` does: `{error, ebadf}` for one the process does not
  have open, `badarg` for a non-`int`, and the handle owns and closes it.
- **Positioned I/O**: `pread_nif/3`, `pwrite_nif/3`, and list `pread`/`pwrite`
  forms preserving progressive prefix writes and `{error, {CompletedCount,
  Posix}}` reporting while invalidating sequential read-ahead caches on write.
- **Path and metadata operations**: `read_file/1`, `write_file/2`,
  `read_file_info/{1,2}`, `read_link_info/{1,2}`, `write_file_info/{2,3}`
  (`posix`, `local`, and `universal` timestamp forms in OTP validation order),
  `list_dir/1`, `list_dir_all/1`, `make_dir/1`, `del_dir/1`, `delete/1`,
  `rename/2`, `make_link/2`, `make_symlink/2`, `read_link/1`, `read_link_all/1`,
  `get_cwd/0`, `set_cwd/1`, `get_device_cwd_nif/1` (`{error, enotsup}` on Unix
  after integer validation), and `altname/1`.
- **Virtual/embedded archive files**: read-only `open`, `read`, `read_line`,
  `pread`, `seek`, `advise`, `sync`, `read_file`, `list_dir`, `read_file_info`,
  `file:sendfile/2,5`, and `socket:sendfile/5` seamlessly serve embedded
  application archive entries in memory (`write`/`append` opens return
  `{error, eacces}`, descriptor writes and `truncate` return `{error, ebadf}`,
  and `read_handle_info_nif/1` returns `{error, enotsup}`).
  An entry reports access `read` and `undefined` times in every time format,
  since bundles carry no timestamps. A host file's access comes from
  `access(2)`, as OTP's `efile_read_info` reports it. See
  [Embedded asset sendfile](../design/embedded-asset-sendfile.md).
- **Boot loader leaves**: `erl_prim_loader:read_file/1`, `get_file/1`,
  `list_dir/1`, `read_file_info/1`, and `get_cwd/0` returning OTP's bare `error`
  atom on host failure.

Key compatibility invariants:

- Any filename containing a NUL byte (`0`) returns `{error, badarg}` before
  reaching the OS kernel.
- Non-`#file_descriptor{}` arguments to `prim_file` handle operations raise
  `error:function_clause`, while cross-process handle use raises
  `error:not_on_controlling_process` (caught as `{error, badarg}` by
  `read_handle_info/{1,2}` per OTP's wrapper).
- Write iodata flattening uses an iterative heap work stack so deeply nested
  improper byte-aligned binary tails never overflow the native call stack.

## Unsafe code

The crate sets `unsafe_code = "deny"` and opens it in one module under
ADR 0021: `src/adopt_fd.rs` turns a caller's descriptor number into an owned
`File` for `file_desc_to_ref_nif/1`. `std`, `rustix`, and `erly_inspect::file`
construct a descriptor from a number only through `BorrowedFd::borrow_raw` and
`OwnedFd::from_raw_fd`, both `unsafe`. Calendar time formatting in `src/fs_ops.rs`
uses safe `chrono` without `libc` FFI.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term words, region builders, cold handles, and
  `CoreBifRegistration`.
- `dreamvm-resources` (layer 5): `prim_buffer` and per-VM file encoding state.
- `chrono`, `erly-inspect`, `erly-symbols`, `rustix`, and `inventory`.

## Verification

- `tests/core_file_otp29.rs` runs OTP 29 differential tests covering raw open
  modes, sequential and positioned I/O, `read_line`, `truncate`, `advise`,
  `allocate`, `ipread_s32bu_p32bu`, `read_file_info` time modes, symlinks,
  controlling-process enforcement, NUL-byte rejection, and `+fn` encoding rules.
- `benches/dirty_offload.rs` benchmarks `fs_ops` raw read/write
  throughput.

```bash
mise exec -- cargo nextest run -p dreamvm-bif-file
mise exec -- cargo bench -p dreamvm-bif-file --bench dirty_offload --no-run
```
