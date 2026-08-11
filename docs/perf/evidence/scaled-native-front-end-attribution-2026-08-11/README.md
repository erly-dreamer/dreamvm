# Scaled native front-end attribution evidence

This directory preserves the compact raw evidence behind the
[scaled native front-end attribution](../../runs/scaled-native-front-end-attribution-2026-08-11.md).
It is an evidence archive, not a workspace member, executable crate, runtime
observer, optimization, or native-text authority.

## Preserved boundary

The historical external result directory was:

```text
/home/devuser/dream-slot-3-disk/perf-c5-front-end
```

That directory contained the raw CSV, stdout, and stderr rows, smoke outputs,
three event-block manifests, the complete raw-row manifest, and two copied
release binaries. This archive retains every compact file byte for byte. It
omits only the two compiled binaries:

| Omitted file | SHA-256 |
| --- | --- |
| `dreamvm-interp` | `906f56684f7b32879f9ba8e6acb0c2c2d60199c7553fb2cc18b826caeed4b027` |
| `dreamvm-jit` | `a590a6f665ebde55d2da5f875cb136d86ce04592d3e88d1bf35a16c22be32be6` |

No source, Cargo manifest, Cargo lock, or separate environment record existed
in the external result directory. The workspace code, lock, fixture inputs,
and build commands remain in the repository revision that owns the run record.
The run record pins their relevant identities and the measured environment.
This archive therefore adds no duplicate source tree or portable binary.

`committed-subset-sha256.txt` covers every archived file except itself. From
this directory, verify it with:

```console
sha256sum -c committed-subset-sha256.txt
```

## Original manifests

`raw-artifacts.sha256` is the original 72-row absolute-path manifest. The
three `block-*.sha256` files contain the corresponding 24 rows for event blocks
A, B, and C. Their bytes and absolute paths remain unchanged for provenance.
To map the original raw manifest onto this archive, run:

```console
sed 's#  /home/devuser/dream-slot-3-disk/perf-c5-front-end/#  #' \
  raw-artifacts.sha256 | sha256sum -c -
```

The same prefix substitution verifies each block manifest. The smoke outputs
were retained even though the original raw-row manifest did not enumerate
them. Arithmetic and derived conclusions remain in the durable run Markdown
and JSON; this archive does not recompute or reinterpret them.
