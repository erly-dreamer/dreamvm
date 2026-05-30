# Architecture

DREAM's structural shape: the layer map, the crate tiers, and the
v0.1 dependency graph. Per `~/projects/dreamvm-docs/crate-map/`,
adapted for the workspace.

## Layer map

Layer numbers are enforced by `cargo xtask check-layers` (ADR
0001). A crate at layer N may depend on workspace crates at layer
<= N. Same-layer DAGs are allowed; no upward dependencies.

### v0.1 (current workspace)

```
Layer 9: dreamvm-cli                       (binary, CLI surface)
         |
Layer 7: dreamvm-interp, dreamvm           (interpreter + Vm facade)
         |
Layer 6: dreamvm-ir, dreamvm-bif-erlang    (IR + BIF surface)
         |
Layer 5: dreamvm-atom-table, dreamvm-error (subsystems)
         |
Layer 4: dreamvm-term, dreamvm-loader      (foundation)
         |
Layer ~: (erly crates -- see ../erly/crates/xtask layer map)
```

Note: layers 8 and 9 were introduced at v0.3 for the distribution tier.
`dreamvm-cli` was originally at layer 8; it was moved to layer 9 at v0.4
(post-mortem #7 restructure) to give `dreamvm-distribution` a clean layer 8
of its own. See the v0.3+ section below.

Test-infrastructure crates (`dreamvm-test-harness`,
`dreamvm-test-fixtures`) and the build-time crate (`xtask`) are
exempt from the layer rule per ADR 0001.

### v0.2 (projected; lands when v0.2 work begins)

Adds layers for the process model:

- Layer 5 grows: `dreamvm-mailbox`, `dreamvm-resources`,
  `dreamvm-bif-macro` (proc-macro; technically build-time).
- Layer 6 grows: `dreamvm-gc`, `dreamvm-process`.
- Layer 7 grows: `dreamvm-sched` (consumes processes + gc).

### v0.3+ (shipped)

The distribution tier shipped at v0.3 and was restructured at v0.4
(post-mortem #7):

- Layer 7 grows: `dreamvm-sched`, `dreamvm-ets`, `dreamvm-code-server`,
  `dreamvm-port` (all ship at v0.3).
- Layer 8: `dreamvm-distribution` (pure wire-format; no execution loop),
  `dreamvm-jit-cranelift` (v0.4 stub), `dreamvm-bif-pg` (v0.4 stub).
- Layer 9: `dreamvm-node` (coordinator; depends on distribution at 8),
  `dreamvm-cli` (binary; depends on dreamvm at 7). Both moved from 8
  to 9 at v0.4 to give distribution a clean layer. See post-mortem #7.

The curated NIF crates (`dreamvm-bif-crypto`, `dreamvm-bif-jiffy`, etc.)
sit at layer 6 or 7 depending on their deps (see `layer_map` in
`crates/xtask/src/main.rs`).

### v0.5 (planned; boot-substrate program)

The v0.5 boot-substrate program (`docs/process/plan.md`) adds, when
implemented:

- Layer 6: `dreamvm-bif-file` -- the `file:` / `prim_file:` BIF surface +
  `file_server_2` wiring; a thin wrapper over erly's `erly-file-host`
  (erly-first per `docs/stewardship/erly-boundary.md`).
- `dreamvm-node-substrate` -- DREAM's scheduler / process-table as an
  impl of erly's `NodeSubstrate` trait (the post-v0.5 Rust-path
  substrate; the ADR 0011 north star). Layer set when built (above the
  process tier).

The dual application-controller (ADR 0011) adds no crate: the OTP-path
`.boot` executor lives in `dreamvm-code-server`, and the selector is
boot-time wiring threaded from `dreamvm-config` / `dreamvm-cli`.

## v0.1 dependency graph

The runtime crates form this DAG (siblings co-exist at the same
layer; arrows go upward):

```
                     dreamvm (layer 7)
                  /     |        \
                 /      |         \
       dreamvm-loader   dreamvm-interp   dreamvm-bif-erlang
       (layer 4)        (layer 7)        (layer 6)
                            |
                        dreamvm-ir (layer 6)
                            |
                  /---------+---------\
       dreamvm-atom-table  dreamvm-error
       (layer 5)           (layer 5)
                  \         /
                   dreamvm-term (layer 4)
                       |
                       v
       (erly-symbols, erly-etf, erly-beam-format, erly-beam-disasm)
```

`dreamvm-cli` sits above `dreamvm` at layer 9.

`dreamvm-test-harness` consumes `dreamvm`; `dreamvm-test-fixtures`
is a leaf carrying committed `.beam` bytes plus their `.erl`
sources. Both are dev-dependency-only consumers; the layer rule
excludes them.

## Runtime tiers and the sans-io discipline

Per ADR 0002:

- **Foundation tier** (layers 4-5): sans-io. Pure data and
  algorithms. No tokio, no async-std, no socket dependencies.
  Includes: `dreamvm-term`, `dreamvm-loader`, `dreamvm-atom-table`,
  `dreamvm-error`.
- **IR / bytecode tier** (layer 6): sans-io. The IR is a data
  type; the BIF surface is a synchronous dispatch table.
  Includes: `dreamvm-ir`, `dreamvm-bif-erlang`.
- **Runtime tier** (layer 7): synchronous by design (the
  interpreter dispatch loop). The top-level `dreamvm` library may
  eventually expose async surfaces for embedded deployment shapes
  (v0.2+).
- **Distribution tier** (layer 8): async wire-format crate
  (`dreamvm-distribution`). Sans-io codecs consumed by tokio-backed
  adapters. erly's tokio adoption per its ADR 0028 applies here; DREAM
  consumes the `-tokio` adapter crates. Sits at layer 8 so layer-7
  runtime crates can depend on it.
- **Application tier** (layer 9): runtime-agnostic. `dreamvm-node`
  (coordinator) and `dreamvm-cli` (binary). The CLI picks whatever
  runtime fits; the coordinator delegates the tokio runtime to the
  caller.

## Identity types

Per ADR 0004:

- `AtomId`, `Pid`, `Ref`, `Port`, `NodeName` live canonically in
  `erly-symbols`.
- `dreamvm-term` wraps each in an in-VM packed shape
  (`dreamvm_term::AtomIndex` carries the 24-bit index + 16-bit
  generation needed for atom-table dispatch).
- Wrappers are zero-cost when layouts match; conversions are
  explicit; the canonical identity is never forked.

## BIF surface

Per ADR 0003:

- v0.1: hand-written BIFs in `dreamvm-bif-erlang`. 16 BIFs
  covering the factorial run path (arithmetic, comparison, list
  basics, `is_*` guards, `+`, `-`, `*`, `==`, `=:=`).
- v0.2+: the `#[bif]` macro from `dreamvm-bif-macro` is the
  canonical way to ship a BIF. The macro generates dispatch glue,
  inventory registration, reduction-cost annotation, and panic-
  isolation.

The BIF inventory is built per-instance at startup; `BifRef` (a
`u32` index into the inventory) is the in-IR reference shape.

## Term representation

Per `~/projects/dreamvm-docs/term-representation/discussion.md`:

- v0.1: `Term(Repr)` newtype with a boxed-tagged variant. The
  `Repr` discriminant carries the tag; the payload is per-variant.
- v0.2-v0.3: stays the same. The shape is observable from BIFs
  and the interpreter; representation changes are opaque.
- v0.4+: JIT may use type-specialized representations at call
  sites where the type lattice proves the value is a known
  type. The BEAM-facing surface stays as `Term`; representation
  is a JIT detail.

## Loader and IR

- `dreamvm-loader` reads `.beam` IFF chunks (via `erly-beam-format`)
  and decodes the bytecode (via `erly-beam-disasm`) into a
  `ModuleRepr` in-memory shape.
- `dreamvm-ir` lowers the raw `erly_beam_disasm::Instruction`
  stream into a fixed-size DREAM instruction shape. Per-opcode
  lowering functions validate operand shape and produce typed
  fields.

The IR is fixed-size per instruction (decision #5 from the
decision deck). This costs some memory but pays back at dispatch
time -- the interpreter does not need to dispatch on operand
shape per instruction; the shape is in the type.

## Interpreter

`dreamvm-interp` runs the IR. v0.1 is the simplest threaded
interpreter:

- One process, no scheduler. The "process" at v0.1 is the main
  thread.
- No GC. The factorial run fits in a small heap; no collection
  needed.
- Synchronous BIF dispatch through the inventory.
- Reduction counting present but not yet driving fairness
  (single-process v0.1).

v0.2+ grows the interpreter to per-pool monomorphized dispatchers
(per `~/projects/dreamvm-docs/dispatcher-internals/`); v0.4+ adds
the JIT integration via patchpoints and stack maps.

## Top-level library

`dreamvm` is the embeddable Vm facade. v0.1 surface:

```rust
let vm = Vm::new()?;
vm.load("factorial.beam")?;
let result = vm.call("factorial", "fact", &[Term::Int(20)])?;
```

The `Vm::call` shape is non-generic; per-pool / per-policy
machinery sits behind an opaque handle for v0.2+ growth (per
`~/projects/dreamvm-docs/crate-map/`'s `Vm` opaque
`ProcessHandle`).

## CLI

`dreamvm-cli` is the v0.1 success-criterion binary:

```sh
dreamvm-cli run factorial.beam fact 20
```

The CLI surface (subcommands, flags, exit codes) is specified in
`~/projects/dreamvm-docs/cli-and-config/discussion.md`. v0.1 ships
the `run` subcommand; later milestones add `inspect`, `daemon`,
`run-release`, `reload`, `migrate`.

## Test infrastructure

- `dreamvm-test-fixtures` carries committed `.beam` files and the
  `.erl` sources that produced them. Generation via
  `cargo xtask gen-fixtures` (lands with v0.1 implementation work).
- `dreamvm-test-harness` provides the BDD-shaped helpers that
  per-crate tests consume: spawn a Vm, load a fixture, run a
  call, assert against the differential oracle.

Both crates are dev-dependency-only consumers from the runtime
crates' perspective; the layer rule excludes them.

## What this document does not cover

- **Distribution wire format** (v0.3+): covered by erly's
  `erly-erldist` plus `~/projects/dreamvm-docs/distribution/`.
- **JIT integration** (v0.4+): covered by
  `~/projects/dreamvm-docs/jit-cranelift/`.
- **Hot reload protocol** (v0.3+): covered by
  `~/projects/dreamvm-docs/hot-reload-protocol/`.
- **GC strategy** (v0.2+): covered by
  `~/projects/dreamvm-docs/gc-strategy/`.
- **Multi-tenant primitives** (v0.5+): covered by
  `~/projects/dreamvm-docs/multi-tenant-security/`.

When implementation reaches a milestone, the relevant topic doc
gets read end-to-end and the milestone-specific architecture
notes land here as an appendix or a separate doc.
