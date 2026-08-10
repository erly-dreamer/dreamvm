# Term-heap kernel build authority

Status: temporary V0 production scaffolding plus the private term-only Slice 4
owner and both Slice 5a root-adapter proof packets. No production term
constructor, process storage, execution-word clone, drop, or trace behavior
changes in this packet.

## Decision

`dreamvm-term` is Cargo's convergence point for the term representation
contract. Its doc-hidden `term-heap-kernel-migration` feature selects the
temporary safe migration vertical. That feature cannot coexist with either:

- `unsafe-arena`, which is the old process-heap authority; or
- `legacy-owning-term-abi`, which is required by any generated native entry
  that still consumes owning `Term` words.

The second feature describes a term ABI requirement, not JIT policy. The
interpreter's `unsafe-jit` feature forwards it. Dynamic JIT entry and retained
AOT entry both use `CraneliftLeafJit`, which owns a zero-sized
`LegacyOwningTermAbi` and lends it to the raw invocation kernel. Adding an
opcode allowlist cannot bypass the contract. An arbitrary native argument,
literal, helper, exception, or return can carry a migrated word.

Safe Cranelift lowering, AOT object emission, and object inspection do not
transfer control to generated text and therefore do not request the legacy ABI
witness. They remain available in the migration build.

The feature also compiles the private Slice 4 `RegionSetOwner` core. It has no
independent or production constructor. A doc-hidden higher-ranked callback can
lend one empty owner to the completed Slice 5a scheduler proof, whose weak-only
scan stamp grants shallow exact-locus validation but no projection, mutation,
or ownership authority. The guarded append-only installer, nonowning
capability, borrowed projection, immediate tuple-and-cons scan, and root
adapter remain proof-only and have no runtime consumer. The owner is not stored
in `ProcessHeap`; physical replacement of legacy process storage occurs
atomically in 5b with no sidecar.

## Heap authority

The feature propagates from `dreamvm-cli` through the facade, scheduler,
interpreter, process, GC, and term crates. `ProcessHeap` owns a private,
non-cloneable `MigrationHeapAuthority` in that composition. The witness is
zero-sized and adds no process state, attachment table, or eager manifest.
The term-only Slice 4 owner does not replace that witness or add a parallel field.
External attachment metadata remains required to be lazy or sparse per process.

On a 64-bit target, the focused guards pin the safe `ProcessHeap` at 112 bytes
and the safe `Process` hot record at its current 824-byte baseline. Five
binary virtual-heap policy words account for the 40-byte increase from the
historical pre-vheap controls. A separate guard pins the migration witness at
zero bytes with alignment one. The migration feature therefore establishes
authority without adding process state before a constructor moves.

## CLI feature resolution

The CLI and host-runtime dependencies disable the `dreamvm` dependency's
implicit default features. The ordinary CLI default still selects
`unsafe-arena` and `unsafe-jit` explicitly, so its shipped runtime composition
is unchanged. A CLI invocation with `--no-default-features` no longer regains
the arena through a transitive dependency. Adding
`term-heap-kernel-migration` therefore produces the intended safe,
interpreter-only composition.

## Mechanical matrix

Run the focused check with:

```console
just term-heap-kernel-matrix
```

The reusable script enters through the worktree Cargo target guard and checks:

- the ordinary CLI still resolves the arena and legacy native ABI;
- the migration-only CLI resolves neither old authority;
- safe AOT object emission still runs in the migration build;
- `ProcessHeap` and `Process` retain their current safe layout baselines, and
  the migration witness remains zero-sized and alignment-neutral;
- migration plus `unsafe-arena` fails with the heap-authority diagnostic; and
- migration plus the CLI or direct Cranelift native entry fails with the exact
  legacy ABI diagnostic.

The expected-failure cases check diagnostic identity, not only Cargo's exit
status.

## Deletion condition

Both temporary features and both zero-sized witnesses are deleted after the
one-way family migration finishes and RA-6 makes every generated target use
the final non-owning term ABI. They are not permanent representation modes or
runtime policy switches.
