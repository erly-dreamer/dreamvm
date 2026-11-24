# `erly-storage`

**Layer:** 2 (offline BEAM persistence formats)

## Purpose and ownership

`erly-storage` reads and writes on-disk BEAM storage artifacts without booting a node: ETS `tab2file` snapshots (`ets`), DETS v9 tables (`dets`), `disk_log` internal and wrap logs (`disk-log`), and Mnesia `schema.DAT` / commit logs (`mnesia`).

## Boundaries

- **In scope:** Sans-I/O and bounded-memory format codecs, MD5/size trailer verification, and corruption diagnostics.
- **Out of scope:** Live in-memory concurrent ETS table execution (`dreamvm-ets`).

## Testing

Bidirectional differential round-trips against pinned OTP `ets:tab2file/file2tab`, `dets`, `disk_log`, and `mnesia`.
