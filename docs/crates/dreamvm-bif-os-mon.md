# dreamvm-bif-os-mon

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

OTP reference: the version pinned in `mise.toml`

## Scope

`dreamvm-bif-os-mon` provides the native Linux `/proc` and `statvfs(2)` readers,
portable ETF value shapers, and `os_mon` application lifecycle callbacks behind
DREAM's `os_mon` support. An embedded DREAM runtime therefore needs neither
OTP's private `cpu_sup` and `memsup` port executables nor an external `df`
process.

OTP's public `cpu_sup`, `memsup`, and `disksup` modules remain ordinary BEAM
bytecode and communicate with registered worker processes via `os_mon:call/3`.
Those supervised workers live in `dreamvm` (`CoreVm`) and `dreamvm-host-runtime`
and call this crate's readers and shapers. See
[`docs/design/otp-surface/os-mon.md`](../design/otp-surface/os-mon.md) for the
broader service architecture.

## Rust surface

- **`src/proc.rs`**: parses and reads `/proc/loadavg` (`LoadAvg`, `sunify` as
  `round(Load * 256)`), `/proc/meminfo` (`MemInfo`), and `/proc/stat`
  (`CpuStat`).
- **`src/disksup.rs`**: parses `/proc/mounts` (decoding octal escapes while
  skipping remote, `squashfs`, and `autofs` trigger mounts) and queries local
  filesystem usage via safe `rustix` `statvfs(2)` (`DiskUsage`, `df_capacity`),
  with cooperative cancellation between mount syscalls.
- **`src/util.rs`**: computes per-caller CPU utilization deltas (`util_rel` in
  aggregate, `detailed`, `per_cpu`, and combined forms using exact wide
  intermediates), validates `os_mon` application environment settings
  (`OsMonitorEnv`, `config_from_env`), and shapes portable `erly_etf::Term`
  replies (`cpu_sup_util_for_process`, `memsup_system_memory_data`,
  `memsup_memory_data_tuple`, `disksup_disk_data`, `disksup_disk_info`,
  `disksup_disk_info_path`) promoting large KiB/byte totals to bignums.
- **`src/core_bifs.rs`**: registers `os_mon:init/1` and `os_mon:stop/1` on
  `dreamvm-core-bif` (`CoreBifRegistration`) and exports
  `core_bif_link_anchor()`. `os_mon:init/1` accepts `[]` (raising
  `function_clause` on other inputs) and returns OTP's `{one_for_one, 4, 3600}`
  supervisor specification; `os_mon:stop/1` clears the VM's active monitoring
  state.

## Non-Linux behavior and boundaries

Linux is the live metrics backend. On non-Linux hosts, the readers return OTP's
documented fallback shapes (`0`, `[]`, `{0, 0, undefined}`, `{"none", ...}`) so
`os_mon` still starts and answers calls cleanly.

Emulating OTP's private `cpu_sup`/`memsup` port byte protocols or `sh -s
disksup` is out of domain. Safe Rust (`#![forbid(unsafe_code)]` via workspace
lints) is enforced throughout.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term construction and `CoreBifRegistration`.
- `dreamvm-resources` (layer 5): per-VM `OsMonitorConfig` and `OsMonitorState`.
- `erly-etf` and `erly-symbols`: portable ETF terms and canonical atoms.
- `rustix`, `num-bigint`, `num-traits`, and `inventory`.

## Verification

```bash
mise exec -- cargo nextest run -p dreamvm-bif-os-mon
mise exec -- cargo test --doc -p dreamvm-bif-os-mon
```

Unit tests feed fixed `/proc` and `/proc/mounts` snapshots through all parsers
and bignum ETF shapers, verify `statvfs` against the local filesystem, and check
`cpu_sup:util/1` option validation. Full-VM integration probes in `dreamvm` and
`dreamvm-core-jit` exercise the supervised `os_mon` workers against OTP 29.
