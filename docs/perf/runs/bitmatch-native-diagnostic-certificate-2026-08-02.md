# Bit-match native diagnostic certificate: 2026-08-02

The maintained `jit_bitmatch:sum32/2` diagnostic proof remains equal across
retained-AOT and live-JIT compilation after the unique match-context repair.
The repair changes term ownership below `NativeHelper::BsMatch`; it does not
change shared native lowering.

The proof compiles entry label 2 from the committed real `.beam` fixture
through both native producers with one comparison key. Capture refuses to
persist either record unless canonical completed CLIF, the dense source table,
the ordered semantic decision log, the helper projection, and the helper ABI
all agree. The focused test also changes the live `BsMatch` identity to
`BsGetBinary2` and requires the comparison to fail closed.

The current certificate is:

| Dimension | Matched evidence |
| --- | --- |
| Canonical completed CLIF | SHA-256 `e5b688283ce6a3fd0f3ae71019d9429385f21a3247a53e568526119d6db35ff8` |
| Source mapping | 34 shared source sites |
| Semantic decisions | 14 ordered shared decisions |
| Match setup helper | `BsStartMatch`, catalog ordinal 13, BEAM offset 4 |
| Match execution helper | `BsMatch`, catalog ordinal 14, BEAM offset 5 |
| Helper ABI | Static producer, live producer, comparison key, and linked xtask inventory agree |

These exact counts and hashes are recorded evidence, not golden compiler
output. The maintained assertion compares the freshly produced values and
requires the two named helper identities; a deliberate Cranelift or lowering
change may update the recorded values after review.

The proof is compiler-front-half evidence. Static and live VCode, machine
bytes, placement, and machine-offset source ranges remain tier-specific by
design. Runtime helper addresses are likewise not identity: the stable helper
ordinal plus the versioned helper ABI fingerprint is the cross-product
contract. Retained-AOT and live-JIT activation, semantics, and performance are
covered by their separate execution and measurement lanes.

Run the focused certificate with:

```console
cargo test -p xtask \
  capture_native_code::tests::real_sum32_capture_certifies_the_matched_native_front_halves \
  -- --exact
```

For an inspectable pair, run `cargo xtask capture-native-code` with the
committed `jit_bitmatch.beam`, a current runtime artifact manifest, entry label
2, role `entry`, and an empty output directory. The command prints the matched
certificate and paths to both strict `.ndg` records.
