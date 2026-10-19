# Slot-scoped storage access, 2026-10-19

[ADR 0060](../../decisions/0060-slot-scoped-storage-access.md) as implemented:
one storage segment per scope, in-place cons and tuple construction, one
dispatch obligations word, and cheaper microstate accounting.

## Method

- Executable: `--release` `dreamvm-cli`, default features, separate target
  directory; base is the tree before the change. Frame-pointer builds for the
  attribution.
- Counter: `perf stat -e instructions:u`, median of three interleaved runs
  per side; attribution with `perf record -c 1000003 --call-graph fp`.
- Workloads: `ring` (1000 processes, 750000 messages), `gs` (300000
  gen_server calls), counters, binary parse, ETF, and boot.

## Result

Frame-pointer builds of the base and the final tree, median of three
interleaved runs per side.

| Row | Base Minstr | New Minstr | Instructions |
| --- | ---: | ---: | ---: |
| ring | 48408 | 43941 | -9.2% |
| gs | 306448 | 287531 | -6.2% |
| ETF | 203914 | 196038 | -3.9% |
| parse | 18409 | 18058 | -1.9% |
| boot | 675 | 664 | -1.5% |
| counters | 21410 | 21412 | 0.0% |

Task-clock on the shared host moved by -18% to +32% between runs and is not
reported as evidence. Against the v0.8 binary, ring goes from 4.25x to 3.86x
and gen_server from 7.05x to 6.61x.

## Per-bucket attribution (Minstr, frame-pointer builds)

| Bucket | ring base | ring new | gs base | gs new |
| --- | ---: | ---: | ---: | ---: |
| custody, leases, directory | 11016 | 9387 | 57435 | 53960 |
| read loans and term validation | 5524 | 4228 | 48039 | 46987 |
| interpreter dispatch | 9145 | 8188 | 39552 | 33957 |
| msacc, clock and global locks | 1716 | 802 | 3508 | 2191 |
| term build, copy, fragment | 1826 | 2039 | 57762 | 57584 |

## Laws

Per ring hop: 45 source openings (was about 60), 2 domain upgrades, 2 wire
reads, 0 slow prologues. Per cons cell: 1.0 opening (was 3.0), 0 construction
requests. Selective receive: 0 openings, upgrades and wire reads on the
receive side.

## What is left

A ring hop still opens storage 45 times (0.6 percent of instructions in total): the send copy (14), ingress and
install (13), the cohort detach (6), the `self()` pid build (4), and the
first open of each scope (about 4). Those call term functions that qualify the
owner themselves rather than using the segment's geometry, so the read-loan
bucket stays at 4.2e9 on ring. Custody and leases (S1) and the message copy
(S3) dominate gen_server.
