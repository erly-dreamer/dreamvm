# 14 -- Embedding: DREAM as a crate

The inverse deployment. Every other chapter assumes consumer code
compiles INTO the dreamvm binary; this one designs the direction the
vision names in a single sentence: **DREAM links INTO a Rust binary
the way SQLite links into an app.** Lua answered embeddable logic for
C; SQLite answered embeddable storage; nothing has answered embeddable
supervision + hot-reloadable orchestration + cluster membership for
Rust. That is this chapter's product frame -- and it is a frame over
machinery the other chapters already provide, not a new boundary.

The persona is real and independently attested twice in the design
archaeology: the Rust team that wants DREAM as *a crate they include*,
not *a runtime they deploy to*. Their binary, their `main()`, their
release process -- with a supervision tree, hot-reloadable `.beam`
logic, and BEAM cluster membership inside it.

## The surface

```rust
fn main() -> Result<(), BootError> {
    let dream = Dream::start(
        DreamConfig::node("gateway@10.0.0.7", cookie)
            .schedulers(4)
            .tokio_handle(handle)          // OR omit: DREAM owns a runtime
    )?;
    let node = dream.node();               // the same Node handle as 04

    // ... the host app runs; Rust processes spawn via node.spawn(spec),
    // BEAM code loads and supervises, the node clusters ...

    dream.stop()                           // graceful: supervision-tree
}                                          // shutdown, dist disconnect
```

- **`Dream::start(DreamConfig) -> Dream`** is the production
  constructor -- the promotion of the `Vm::headless()` mechanics the
  test facade already designs (`07`), with real boot profiles:
  - `DreamConfig::headless()` -- no distribution, no EPMD, minimal
    boot set. The "Lua mode": embedded logic + supervision only.
  - `DreamConfig::node(name, cookie)` -- a full cluster citizen.
  - Either profile takes the same knobs the runtime `dream.toml`
    exposes (the config STRUCT is the file's schema, programmatic).
- **Lifecycle ownership inverts honestly.** The host owns `main` and
  process lifetime; `Dream` is a value whose `stop()` (and `Drop`, as
  the loud-warning fallback) runs the supervision-tree shutdown. Two
  runtime modes, both first-class: DREAM owns its tokio runtime
  (default -- zero assumptions about the host), or the host lends one
  via `.tokio_handle(h)` (the embedded-in-an-async-app case; DREAM's
  tasks land on the host's runtime and the host's shutdown ordering
  must outlive `stop()` -- stated, not discovered).
- **Everything else is the same system.** The `Node` handle is `04`'s;
  `ProcessSpec` spawns are `01`'s; the panic contract requires
  `panic = "unwind"` in the HOST profile (checked at `Dream::start`,
  refusing loudly -- same rule as `dreamvm build`); typed imports,
  observability, the codec -- unchanged. Embedding adds a constructor,
  not a dialect.

## Feature-gating the footprint

The `dreamvm` library crate gates its heavy assets so an embedder pays
for what they use: `embedded-otp` (the bundled stdlib -- ON for
anything that loads BEAM code; a pure-native-supervision embedder can
drop it), `embedded-elixir`, distribution, and the JIT are features
with documented size/boot costs. The default feature set matches the
shipped binary's; the embedder's `Cargo.toml` is the knob.

**The idle-cost contract (commitments E7 verifies and publishes):**
an embedded DREAM that the host is not currently calling costs a
MEMORY FLOOR and BINARY SIZE, never host-path performance. Concretely:
no hooks in host code paths (nothing the host does routes through the
VM unless it calls in); no global-allocator takeover (jemalloc is a
CLI-binary default, not a library imposition -- the host's allocator
choice stands); scheduler threads park when idle and `.schedulers(1)`
is the floor; the process-fabric cost applies per call INTO the VM,
not ambiently. This is what makes "adopt for 1% of the system and
grow" an honest pitch (`docs/why-dream.md`): the un-adopted 99% runs
at exactly plain-Rust speed. E7 publishes the measured floor per
feature set (headless-no-OTP vs full embedded stdlib differ by tens
of MB).

## The adoption ladder

1. **Rung 1 -- embedded headless:** supervision + native processes +
   hot-reloadable `.beam` business rules inside one Rust binary. No
   network, no cluster. (Most embedders start and stay here.)
2. **Rung 2 -- embedded node:** the same binary joins a BEAM cluster
   -- `gateway.rs` from the archaeology's showcase: cross-node typed
   calls in the same five lines as local ones.
3. **Rung 3 -- inverted Phoenix:** the Rust binary hosts the full OTP
   application set (the single-binary bundle machinery, already
   shipped, reached programmatically).

## Honest limits (v1)

- **One `Dream` per process.** Per-VM statics make multi-instance a
  real project, not a flag -- stated as a `Dream::start` error on the
  second call, revisited only with a forcing consumer (the
  known-limitations posture, not a hidden panic).
- **The host's signal handling and DREAM's coexist by contract:**
  an embedder that installs its own handlers must forward or forgo
  the signals-as-messages surface (`04`); `DreamConfig` carries the
  choice explicitly.
- Fork-after-start is undefined (tokio's rule, inherited and stated).

## Increment

**E7** (`10-increments.md`): promote the headless-VM mechanics to
`Dream::start`/`DreamConfig`/`stop`, the two runtime modes, the boot
profiles, feature-gate documentation, and a `gateway`-shaped example
under test. Most of the cost is API commitment and docs, not
machinery -- which is exactly why it needs the chapter: the whitespace
was the product frame, not the code. [M]
