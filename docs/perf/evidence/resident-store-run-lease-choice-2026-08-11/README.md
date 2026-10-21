# Resident-store and run-lease evidence archive

This directory preserves the reviewed safe Rust prototype and retained result
files behind the
[resident-store and run-lease decision](../../runs/resident-store-run-lease-choice-2026-08-11.md).
It is historical performance evidence. It is not a workspace member, a
production crate, an inactive resident owner, or a runtime selector.

## Preserved execution boundary

The original prototype and results were produced at these external paths:

```text
/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype
/home/devuser/dream-slot-2-disk/tmp/resident-choice-results
/home/devuser/dream-slot-2-disk/resident-choice-target/release/resident-choice-prototype
```

The archive keeps the original manifest as `Cargo.toml.original`, the original
lock file, source, evidence scripts, [reviewed report](results/REPORT.md), raw perf CSV, stdout,
validation output, fault output, environment records, and the original
complete manifest. Their bytes are unchanged. The original release binary is
not committed. Its SHA-256 remains
`0fd02c67cd8f6c4ac41865b27129c42740fbb44488cd5be37ffcf059fa6255e8`.

The reviewed provenance values are:

| Artifact | SHA-256 |
| --- | --- |
| Original `Cargo.toml` | `106282a7917dc816ca280b1b5c3268c686f0df9b5f4ecd922f743c20aad360a3` |
| Original `Cargo.lock` | `02f293c12c8aaa9db151e335d3526ed68eb83748882f1e9757aa132f85209aaf` |
| Prototype source | `5c6545b67f8697b13e6b149329b5077057bd754339ea94a4acc6e4950565bdaa` |
| Reviewed report | `30ec90990c1120468981171f45a6d64f557a5322a651b23afcfe34016b75a7a9` |
| Original complete manifest | `9ad4bc94bfcaf6e793e84d58478a6cc3d2f06e84aaf718c48d2dd2ba3a5a9d9c` |

The original manifest contains absolute execution-time paths and the omitted
binary. Run `python3 verify-original-manifest.py` from this directory to map
every retained entry to its archived location, verify each digest, and verify
the recorded digest of the omitted binary without pretending the binary is
present. `archived-file-sha256.txt` separately covers every committed file in
this directory except itself.

## Replay build

The replay `Cargo.toml` semantically differs from the preserved original only
by adding an empty `[workspace]` table. It also normalizes the original final
blank line, which Cargo ignores. The workspace table makes this nested
historical crate build independently instead of joining DREAM's workspace.
The source has no DREAM dependency.

From this directory:

```console
CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo build --locked --release

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- layout

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- a abnormal 10000 1

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- b abnormal 10000 1
```

The two `run-evidence` scripts are preserved byte for byte as provenance. They
still name their original external paths and must not be presented as portable
replay wrappers. The dated run record contains the exact historical commands,
environment, arithmetic, scope, and decision.
